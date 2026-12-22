//! SSRF guard for outbound web fetches (PRD invariant I-4).
//!
//! Blocks non-HTTP(S) schemes, `localhost`, loopback, RFC 1918 private ranges,
//! link-local, CGNAT, unspecified, multicast, IPv6 unique-local/link-local,
//! IPv4-mapped IPv6 addresses, and redirect hops targeting any blocked address.

use async_trait::async_trait;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use thiserror::Error;

/// Errors produced when validating or performing a guarded outbound fetch.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SsrfError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("blocked URL scheme '{0}' (only http/https allowed)")]
    BlockedScheme(String),
    #[error("blocked host '{0}'")]
    BlockedHost(String),
    #[error("blocked IP address '{0}'")]
    BlockedIp(IpAddr),
    #[error("too many redirects (limit {0})")]
    TooManyRedirects(usize),
    #[error("DNS resolution failed for '{0}': {1}")]
    DnsFailed(String, String),
    #[error("fetch failed: {0}")]
    FetchFailed(String),
}

/// Parsed URL components relevant to SSRF validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub raw: String,
}

/// Validates and parses an HTTP/HTTPS URL without performing DNS resolution.
pub fn parse_http_url(raw: &str) -> Result<ParsedUrl, SsrfError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SsrfError::InvalidUrl("empty URL".to_owned()));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(SsrfError::InvalidUrl("missing '://'".to_owned()));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(SsrfError::BlockedScheme(scheme));
    }
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return Err(SsrfError::InvalidUrl("missing host".to_owned()));
    }
    // Strip optional userinfo (`user:pass@host`) — disallowing `@` confusion.
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp);

    let (host, port) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6_str, tail)) = after_bracket.split_once(']') else {
            return Err(SsrfError::InvalidUrl("unclosed IPv6 bracket".to_owned()));
        };
        let port = if let Some(p) = tail.strip_prefix(':') {
            Some(
                p.parse::<u16>()
                    .map_err(|_| SsrfError::InvalidUrl(format!("invalid port '{p}'")))?,
            )
        } else if tail.is_empty() {
            None
        } else {
            return Err(SsrfError::InvalidUrl(format!("unexpected tail '{tail}'")));
        };
        (ipv6_str.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| SsrfError::InvalidUrl(format!("invalid port '{p}'")))?;
        (h.to_ascii_lowercase(), Some(port))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };

    if host.is_empty() {
        return Err(SsrfError::InvalidUrl("empty host".to_owned()));
    }

    Ok(ParsedUrl {
        scheme,
        host,
        port,
        raw: trimmed.to_owned(),
    })
}

/// Returns `true` if `ip` belongs to a loopback, private, link-local, CGNAT,
/// unspecified, multicast, documentation, or IPv4-mapped blocked range.
#[must_use]
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

#[must_use]
fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        // 0.0.0.0/8 ("this network")
        || octets[0] == 0
        // 100.64.0.0/10 (Carrier-grade NAT / Tailscale)
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        // 198.18.0.0/15 (Benchmarking)
        || (octets[0] == 198 && (18..=19).contains(&octets[1]))
        // 240.0.0.0/4 (Reserved)
        || octets[0] >= 240
}

#[must_use]
fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local address fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
        // Documentation 2001:db8::/32
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        // IPv4-compatible deprecated ::x.x.x.x
        || (segs[0..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] == 1))
}

/// Checks if a hostname is a known local/internal alias or a blocked IP literal.
pub fn validate_host_literal(host: &str) -> Result<(), SsrfError> {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized == "metadata.google.internal"
    {
        return Err(SsrfError::BlockedHost(normalized));
    }

    if let Ok(ip) = normalized.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(SsrfError::BlockedIp(ip));
        }
        return Ok(());
    }

    // Block obfuscated single-integer / hex IPv4 literals such as `2130706433` or `0x7f000001`.
    if let Some(hex) = normalized.strip_prefix("0x") {
        if let Ok(val) = u32::from_str_radix(hex, 16) {
            let ip = Ipv4Addr::from(val);
            if is_blocked_ipv4(ip) {
                return Err(SsrfError::BlockedIp(IpAddr::V4(ip)));
            }
        }
    } else if normalized.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(val) = normalized.parse::<u32>() {
            let ip = Ipv4Addr::from(val);
            if is_blocked_ipv4(ip) {
                return Err(SsrfError::BlockedIp(IpAddr::V4(ip)));
            }
        }
    }

    Ok(())
}

/// DNS resolver abstraction for SSRF testing without real network calls.
#[async_trait]
pub trait DnsResolver: Send + Sync {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// Raw single-hop HTTP fetch abstraction (redirects must NOT be auto-followed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpHopResponse {
    pub status: u16,
    pub location: Option<String>,
    pub body: String,
}

#[async_trait]
pub trait RawHttpFetcher: Send + Sync {
    async fn get_once(&self, url: &str) -> Result<HttpHopResponse, String>;
}

/// SSRF-guarded fetcher that validates every hop and every resolved IP.
#[derive(Clone)]
pub struct SsrfGuard {
    max_redirects: usize,
    max_body_bytes: usize,
}

impl Default for SsrfGuard {
    fn default() -> Self {
        Self {
            max_redirects: 5,
            max_body_bytes: 512 * 1024,
        }
    }
}

impl SsrfGuard {
    #[must_use]
    pub fn new(max_redirects: usize, max_body_bytes: usize) -> Self {
        Self {
            max_redirects,
            max_body_bytes,
        }
    }

    /// Validates a single URL (scheme, host literal, and all resolved IP addresses).
    pub async fn validate_url(
        &self,
        raw_url: &str,
        resolver: &dyn DnsResolver,
    ) -> Result<ParsedUrl, SsrfError> {
        let parsed = parse_http_url(raw_url)?;
        validate_host_literal(&parsed.host)?;

        if parsed.host.parse::<IpAddr>().is_err() {
            let ips = resolver
                .resolve(&parsed.host)
                .await
                .map_err(|e| SsrfError::DnsFailed(parsed.host.clone(), e))?;
            if ips.is_empty() {
                return Err(SsrfError::DnsFailed(
                    parsed.host.clone(),
                    "no addresses returned".to_owned(),
                ));
            }
            for ip in ips {
                if is_blocked_ip(ip) {
                    return Err(SsrfError::BlockedIp(ip));
                }
            }
        }

        Ok(parsed)
    }

    /// Fetches `raw_url` hop-by-hop, re-validating every redirect target against SSRF rules.
    pub async fn safe_fetch(
        &self,
        raw_url: &str,
        resolver: &dyn DnsResolver,
        fetcher: &dyn RawHttpFetcher,
    ) -> Result<String, SsrfError> {
        let mut current = raw_url.to_owned();
        for hop in 0..=self.max_redirects {
            let _validated = self.validate_url(&current, resolver).await?;
            let resp = fetcher
                .get_once(&current)
                .await
                .map_err(SsrfError::FetchFailed)?;
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if hop == self.max_redirects {
                    return Err(SsrfError::TooManyRedirects(self.max_redirects));
                }
                let Some(next) = resp.location else {
                    return Err(SsrfError::FetchFailed(format!(
                        "redirect status {} without Location header",
                        resp.status
                    )));
                };
                current = next;
                continue;
            }
            if resp.body.len() > self.max_body_bytes {
                let mut truncated = resp.body;
                let mut end = self.max_body_bytes;
                while end > 0 && !truncated.is_char_boundary(end) {
                    end -= 1;
                }
                truncated.truncate(end);
                return Ok(truncated);
            }
            return Ok(resp.body);
        }
        Err(SsrfError::TooManyRedirects(self.max_redirects))
    }
}
