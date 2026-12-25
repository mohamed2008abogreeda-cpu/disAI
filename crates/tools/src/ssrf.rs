//! SSRF guard for outbound web fetches (PRD invariant I-4).
//!
//! Blocks non-HTTP(S) schemes, backslashes, userinfo (`@`), non-canonical IPv4
//! literals, `localhost`, loopback, RFC 1918 private ranges, link-local, CGNAT,
//! unspecified, multicast, documentation, IPv6 unique-local/link-local/zone IDs,
//! IPv4-mapped/IPv4-compatible/NAT64/6to4/Teredo IPv6 addresses, mixed DNS
//! responses containing any blocked IP, and redirect hops (absolute, relative,
//! or protocol-relative) targeting any blocked address.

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

fn is_forbidden_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{FEFF}'
    )
}

fn parse_port(raw_port: &str) -> Result<u16, SsrfError> {
    if raw_port.is_empty() || !raw_port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SsrfError::InvalidUrl(format!("invalid port '{raw_port}'")));
    }
    let port = raw_port
        .parse::<u16>()
        .map_err(|_| SsrfError::InvalidUrl(format!("invalid port '{raw_port}'")))?;
    if port == 0 {
        return Err(SsrfError::InvalidUrl("port 0 is not allowed".to_owned()));
    }
    Ok(port)
}

/// Validates and parses an HTTP/HTTPS URL without performing DNS resolution.
pub fn parse_http_url(raw: &str) -> Result<ParsedUrl, SsrfError> {
    if raw.is_empty() {
        return Err(SsrfError::InvalidUrl("empty URL".to_owned()));
    }
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || is_forbidden_format_char(c))
    {
        return Err(SsrfError::InvalidUrl(
            "URL contains whitespace, control, or format characters".to_owned(),
        ));
    }
    if raw.contains('\\') {
        return Err(SsrfError::InvalidUrl(
            "backslash ('\\') is not allowed in URLs".to_owned(),
        ));
    }
    let Some((scheme_raw, rest)) = raw.split_once("://") else {
        return Err(SsrfError::InvalidUrl("missing '://'".to_owned()));
    };
    if !scheme_raw.is_ascii() {
        return Err(SsrfError::InvalidUrl(
            "non-ASCII characters are not allowed in URL scheme".to_owned(),
        ));
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(SsrfError::BlockedScheme(scheme));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(SsrfError::InvalidUrl("missing host".to_owned()));
    }
    if !authority.is_ascii() {
        return Err(SsrfError::InvalidUrl(
            "non-ASCII characters are not allowed in URL host or port".to_owned(),
        ));
    }
    if authority.contains('@') {
        return Err(SsrfError::InvalidUrl(
            "userinfo ('@') is not allowed in URLs".to_owned(),
        ));
    }
    let host_port = authority;

    let (host, port) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6_str, tail)) = after_bracket.split_once(']') else {
            return Err(SsrfError::InvalidUrl("unclosed IPv6 bracket".to_owned()));
        };
        if ipv6_str.contains('%') {
            return Err(SsrfError::InvalidUrl(
                "IPv6 zone ID is not allowed".to_owned(),
            ));
        }
        ipv6_str
            .parse::<Ipv6Addr>()
            .map_err(|_| SsrfError::InvalidUrl(format!("invalid IPv6 literal '{ipv6_str}'")))?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            Some(parse_port(p)?)
        } else if tail.is_empty() {
            None
        } else {
            return Err(SsrfError::InvalidUrl(format!("unexpected tail '{tail}'")));
        };
        (ipv6_str.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            return Err(SsrfError::InvalidUrl("unbracketed IPv6 literal".to_owned()));
        }
        let port = parse_port(p)?;
        (h.to_ascii_lowercase(), Some(port))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };

    if host.is_empty() {
        return Err(SsrfError::InvalidUrl("empty host".to_owned()));
    }
    if host.contains('%') {
        return Err(SsrfError::InvalidUrl(
            "percent-encoding is not allowed in host".to_owned(),
        ));
    }

    Ok(ParsedUrl {
        scheme,
        host,
        port,
        raw: raw.to_owned(),
    })
}

/// Returns `true` if `ip` belongs to a loopback, private, link-local, CGNAT,
/// unspecified, multicast, documentation, or special/transition IPv6 range.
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
        // 192.0.0.0/24 (IETF Protocol Assignments, RFC 6890)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        // 198.18.0.0/15 (Benchmarking)
        || (octets[0] == 198 && (18..=19).contains(&octets[1]))
        // 240.0.0.0/4 (Reserved)
        || octets[0] >= 240
}

#[must_use]
fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // IPv4-mapped ::ffff:0:0/96 (fail closed)
        || ip.to_ipv4_mapped().is_some()
        // IPv4-translated ::ffff:0:0:0/96 (RFC 2765)
        || segs[0..6] == [0, 0, 0, 0, 0xffff, 0]
        // IPv4-compatible deprecated ::/96
        || segs[0..6] == [0, 0, 0, 0, 0, 0]
        // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052)
        || segs[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
        // NAT64 local-use prefix 64:ff9b:1::/48 (RFC 8215)
        || segs[0..3] == [0x0064, 0xff9b, 0x0001]
        // Discard-only prefix 100::/64 (RFC 6666)
        || segs[0..4] == [0x0100, 0, 0, 0]
        // Teredo 2001:0000::/32 (RFC 4380)
        || (segs[0] == 0x2001 && segs[1] == 0x0000)
        // Benchmarking 2001:2::/48 (RFC 5180)
        || (segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000)
        // ORCHID 2001:10::/28 & ORCHIDv2 2001:20::/28
        || (segs[0] == 0x2001
            && ((segs[1] & 0xfff0) == 0x0010 || (segs[1] & 0xfff0) == 0x0020))
        // Documentation 2001:db8::/32
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        // 6to4 2002::/16 (RFC 3056)
        || segs[0] == 0x2002
        // Documentation 3fff::/20 (RFC 9637)
        || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0x0000)
        // Unique local address fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
        // Deprecated site-local fec0::/10 (RFC 3879)
        || (segs[0] & 0xffc0) == 0xfec0
}

#[must_use]
fn is_numeric_ipv4_part(part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    if let Some(hex) = part.strip_prefix("0x") {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    part.bytes().all(|b| b.is_ascii_digit())
}

#[must_use]
fn is_non_canonical_ipv4(normalized_host: &str) -> bool {
    let parts: Vec<&str> = normalized_host.split('.').collect();
    !parts.is_empty() && parts.len() <= 4 && parts.iter().all(|part| is_numeric_ipv4_part(part))
}

/// Checks if a hostname is a known local/internal alias, a blocked IP literal,
/// or a non-canonical IPv4 literal (octal, hex, decimal integer, or short-form).
pub fn validate_host_literal(host: &str) -> Result<(), SsrfError> {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(SsrfError::InvalidUrl("empty host".to_owned()));
    }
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

    if is_non_canonical_ipv4(&normalized) {
        return Err(SsrfError::InvalidUrl(format!(
            "non-canonical IPv4 literal '{normalized}'"
        )));
    }

    Ok(())
}

fn format_origin(base: &ParsedUrl) -> String {
    let host = if base.host.contains(':') {
        format!("[{}]", base.host)
    } else {
        base.host.clone()
    };
    match base.port {
        Some(port) => format!("{}://{host}:{port}", base.scheme),
        None => format!("{}://{host}", base.scheme),
    }
}

fn has_scheme_prefix(value: &str) -> bool {
    let before_delim = value.split(['/', '?', '#']).next().unwrap_or(value);
    let Some((scheme, _)) = before_delim.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn extract_after_authority(raw: &str) -> &str {
    let after_scheme = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    match after_scheme.find(['/', '?', '#']) {
        Some(idx) => &after_scheme[idx..],
        None => "/",
    }
}

fn normalize_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::from("/");
    out.push_str(&stack.join("/"));
    if trailing_slash {
        out.push('/');
    }
    out
}

fn resolve_redirect_url(base: &ParsedUrl, location: &str) -> Result<String, SsrfError> {
    if location.is_empty() {
        return Err(SsrfError::InvalidUrl("empty redirect Location".to_owned()));
    }
    if location.contains('\\')
        || location
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || is_forbidden_format_char(c))
    {
        return Err(SsrfError::InvalidUrl(
            "invalid characters in redirect Location".to_owned(),
        ));
    }
    if has_scheme_prefix(location) {
        return Ok(location.to_owned());
    }
    if location.starts_with("//") {
        return Ok(format!("{}:{location}", base.scheme));
    }
    let origin = format_origin(base);
    if location.starts_with('/') {
        return Ok(format!("{origin}{location}"));
    }
    let base_tail = extract_after_authority(&base.raw);
    let base_without_fragment = base_tail.split('#').next().unwrap_or(base_tail);
    let base_path = base_without_fragment
        .split('?')
        .next()
        .unwrap_or(base_without_fragment);
    if location.starts_with('?') {
        return Ok(format!("{origin}{base_path}{location}"));
    }
    if location.starts_with('#') {
        return Ok(format!("{origin}{base_without_fragment}{location}"));
    }
    let dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    let (rel_path, suffix) = match location.find(['?', '#']) {
        Some(idx) => (&location[..idx], &location[idx..]),
        None => (location, ""),
    };
    let merged = normalize_path(&format!("{dir}{rel_path}"));
    Ok(format!("{origin}{merged}{suffix}"))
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

    /// Validates a single URL (scheme, host literal, and all resolved IP addresses)
    /// and returns the parsed URL alongside all validated IP addresses.
    pub async fn validate_url_with_ips(
        &self,
        raw_url: &str,
        resolver: &dyn DnsResolver,
    ) -> Result<(ParsedUrl, Vec<IpAddr>), SsrfError> {
        let parsed = parse_http_url(raw_url)?;
        validate_host_literal(&parsed.host)?;

        let normalized_host = parsed.host.trim_end_matches('.');
        let resolved_ips = if let Ok(ip) = normalized_host.parse::<IpAddr>() {
            if is_blocked_ip(ip) {
                return Err(SsrfError::BlockedIp(ip));
            }
            vec![ip]
        } else {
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
            for &ip in &ips {
                if is_blocked_ip(ip) {
                    return Err(SsrfError::BlockedIp(ip));
                }
            }
            ips
        };

        Ok((parsed, resolved_ips))
    }

    /// Validates a single URL (scheme, host literal, and all resolved IP addresses).
    pub async fn validate_url(
        &self,
        raw_url: &str,
        resolver: &dyn DnsResolver,
    ) -> Result<ParsedUrl, SsrfError> {
        let (parsed, _ips) = self.validate_url_with_ips(raw_url, resolver).await?;
        Ok(parsed)
    }

    /// Fetches `raw_url` hop-by-hop, resolving relative/protocol-relative redirects
    /// and re-validating every redirect target against SSRF rules.
    pub async fn safe_fetch(
        &self,
        raw_url: &str,
        resolver: &dyn DnsResolver,
        fetcher: &dyn RawHttpFetcher,
    ) -> Result<String, SsrfError> {
        let mut validated = self.validate_url(raw_url, resolver).await?;
        for hop in 0..=self.max_redirects {
            let resp = fetcher
                .get_once(&validated.raw)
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
                let next_url = resolve_redirect_url(&validated, &next)?;
                let next_validated = self.validate_url(&next_url, resolver).await?;
                if validated.scheme == "https" && next_validated.scheme == "http" {
                    return Err(SsrfError::InvalidUrl(
                        "https to http redirect downgrade blocked".to_owned(),
                    ));
                }
                validated = next_validated;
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
