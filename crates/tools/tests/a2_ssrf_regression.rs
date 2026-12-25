use async_trait::async_trait;
use std::collections::HashMap;
use std::net::IpAddr;
use tools::{
    is_blocked_ip, parse_http_url, DnsResolver, HttpHopResponse, RawHttpFetcher, SsrfError,
    SsrfGuard,
};

struct FakeDns(HashMap<String, Vec<IpAddr>>);

#[async_trait]
impl DnsResolver for FakeDns {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        self.0
            .get(host)
            .cloned()
            .ok_or_else(|| "nxdomain".to_owned())
    }
}

struct FakeHttp(HashMap<String, HttpHopResponse>);

#[async_trait]
impl RawHttpFetcher for FakeHttp {
    async fn get_once(&self, url: &str) -> Result<HttpHopResponse, String> {
        self.0
            .get(url)
            .cloned()
            .ok_or_else(|| format!("not mocked: {url}"))
    }
}

fn default_dns() -> FakeDns {
    FakeDns(HashMap::from([
        (
            "public.example".to_owned(),
            vec!["93.184.216.34".parse().unwrap()],
        ),
        (
            "mixed-loopback.example".to_owned(),
            vec![
                "93.184.216.34".parse().unwrap(),
                "127.0.0.1".parse().unwrap(),
            ],
        ),
        (
            "mixed-metadata.example".to_owned(),
            vec![
                "93.184.216.34".parse().unwrap(),
                "169.254.169.254".parse().unwrap(),
            ],
        ),
        (
            "mixed-nat64.example".to_owned(),
            vec![
                "93.184.216.34".parse().unwrap(),
                "64:ff9b::127.0.0.1".parse().unwrap(),
            ],
        ),
    ]))
}

#[tokio::test]
async fn rejects_backslash_url_bypasses() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let backslash_urls = [
        "https://public.example\\@127.0.0.1/",
        "https://127.0.0.1\\@public.example/",
        "https://127.0.0.1\\foo",
    ];
    for url in backslash_urls {
        let parsed = parse_http_url(url);
        assert!(
            parsed.is_err(),
            "expected parse_http_url to reject backslash URL {url}, got {parsed:?}"
        );
        let validated = guard.validate_url(url, &dns).await;
        assert!(
            validated.is_err(),
            "expected validate_url to reject backslash URL {url}, got {validated:?}"
        );
    }
}

#[tokio::test]
async fn rejects_userinfo_confusion_urls() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let userinfo_urls = [
        "https://public.example@127.0.0.1/",
        "https://127.0.0.1@public.example/",
        "https://user:pass@public.example/",
    ];
    for url in userinfo_urls {
        let parsed = parse_http_url(url);
        assert!(
            parsed.is_err(),
            "expected parse_http_url to reject userinfo URL {url}, got {parsed:?}"
        );
        let validated = guard.validate_url(url, &dns).await;
        assert!(
            validated.is_err(),
            "expected validate_url to reject userinfo URL {url}, got {validated:?}"
        );
    }
}

#[tokio::test]
async fn rejects_non_canonical_ipv4_literals() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let obfuscated_ipv4_urls = [
        "http://0177.0.0.1/",
        "http://017700000001/",
        "http://127.1/",
        "http://127.0.1/",
        "http://0x7f.0.0.1/",
        "http://0x7f000001/",
        "http://2130706433/",
    ];
    for url in obfuscated_ipv4_urls {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            res.is_err(),
            "expected SSRF block for non-canonical IPv4 URL {url}, got {res:?}"
        );
    }
}

#[tokio::test]
async fn rejects_ipv6_special_embedded_and_zone_id_addresses() {
    let blocked_ipv6 = [
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::127.0.0.1",
        "64:ff9b::169.254.169.254",
        "2002:7f00:0001::1",
        "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
    ];
    for raw_ip in blocked_ipv6 {
        let ip: IpAddr = raw_ip.parse().unwrap();
        assert!(
            is_blocked_ip(ip),
            "expected is_blocked_ip({raw_ip}) to return true"
        );
    }

    let guard = SsrfGuard::default();
    let dns = default_dns();
    let blocked_urls = [
        "http://[::1%25eth0]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:169.254.169.254]/",
        "http://[64:ff9b::127.0.0.1]/",
        "http://[64:ff9b::169.254.169.254]/",
        "http://[2002:7f00:0001::1]/",
        "http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/",
    ];
    for url in blocked_urls {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            res.is_err(),
            "expected SSRF block for IPv6 URL {url}, got {res:?}"
        );
    }
}

#[tokio::test]
async fn rejects_uppercase_and_trailing_dot_localhost() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let local_aliases = [
        "http://LOCALHOST./",
        "http://LocalHost/",
        "http://sub.LOCALHOST./",
        "http://METADATA.GOOGLE.INTERNAL./",
    ];
    for url in local_aliases {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            matches!(res, Err(SsrfError::BlockedHost(_))),
            "expected BlockedHost for {url}, got {res:?}"
        );
    }
}

#[tokio::test]
async fn rejects_mixed_dns_resolution_results() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let mixed_hosts = [
        "http://mixed-loopback.example/",
        "http://mixed-metadata.example/",
        "http://mixed-nat64.example/",
    ];
    for url in mixed_hosts {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            matches!(res, Err(SsrfError::BlockedIp(_))),
            "expected BlockedIp for mixed DNS host {url}, got {res:?}"
        );
    }
}

#[tokio::test]
async fn resolves_relative_redirects_and_revalidates_every_hop() {
    let guard = SsrfGuard::default();
    let dns = default_dns();
    let http = FakeHttp(HashMap::from([
        (
            "https://public.example/start".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("/final".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/final".to_owned(),
            HttpHopResponse {
                status: 200,
                location: None,
                body: "reached".to_owned(),
            },
        ),
        (
            "https://public.example/proto-rel".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("//127.0.0.1/secret".to_owned()),
                body: String::new(),
            },
        ),
    ]));

    let body = guard
        .safe_fetch("https://public.example/start", &dns, &http)
        .await;
    assert_eq!(
        body,
        Ok("reached".to_owned()),
        "expected relative redirect /final to resolve against base URL"
    );

    let blocked = guard
        .safe_fetch("https://public.example/proto-rel", &dns, &http)
        .await;
    assert!(
        matches!(blocked, Err(SsrfError::BlockedIp(_))),
        "expected protocol-relative redirect //127.0.0.1/secret to be blocked as BlockedIp, got {blocked:?}"
    );
}

#[tokio::test]
async fn enforces_redirect_loop_limit_with_relative_and_absolute_hops() {
    let guard = SsrfGuard::new(2, 1024);
    let dns = default_dns();
    let http = FakeHttp(HashMap::from([
        (
            "https://public.example/a".to_owned(),
            HttpHopResponse {
                status: 301,
                location: Some("https://public.example/b".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/b".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("https://public.example/c".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/c".to_owned(),
            HttpHopResponse {
                status: 307,
                location: Some("https://public.example/a".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/loop".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("/loop".to_owned()),
                body: String::new(),
            },
        ),
    ]));

    let abs_loop = guard
        .safe_fetch("https://public.example/a", &dns, &http)
        .await;
    assert_eq!(
        abs_loop,
        Err(SsrfError::TooManyRedirects(2)),
        "expected absolute redirect loop to hit TooManyRedirects(2)"
    );

    let rel_loop = guard
        .safe_fetch("https://public.example/loop", &dns, &http)
        .await;
    assert_eq!(
        rel_loop,
        Err(SsrfError::TooManyRedirects(2)),
        "expected relative redirect loop to resolve and hit TooManyRedirects(2)"
    );
}

#[tokio::test]
async fn truncates_oversized_response_body_on_utf8_boundary() {
    let guard = SsrfGuard::new(2, 5);
    let dns = default_dns();
    let http = FakeHttp(HashMap::from([(
        "https://public.example/arabic".to_owned(),
        HttpHopResponse {
            status: 200,
            location: None,
            body: "مرحبا بالعالم".to_owned(),
        },
    )]));

    let body = guard
        .safe_fetch("https://public.example/arabic", &dns, &http)
        .await
        .unwrap();
    assert!(body.len() <= 5);
    assert_eq!(body, "مر");
}

#[tokio::test]
async fn rejects_ipv4_translated_and_special_reserved_ip_ranges() {
    let blocked_ips = [
        "::ffff:0:127.0.0.1",
        "::ffff:0:169.254.169.254",
        "fec0::1",
        "2001:2::1",
        "2001:10::1",
        "2001:20::1",
        "3fff::1",
        "3fff:0fff::1",
        "192.0.0.1",
    ];
    for raw_ip in blocked_ips {
        let ip: IpAddr = raw_ip.parse().unwrap();
        assert!(
            is_blocked_ip(ip),
            "expected is_blocked_ip({raw_ip}) to return true"
        );
    }

    let guard = SsrfGuard::default();
    let dns = default_dns();
    let blocked_urls = [
        "http://[::ffff:0:127.0.0.1]/",
        "http://[::ffff:0:169.254.169.254]/",
        "http://[fec0::1]/",
        "http://192.0.0.1/",
        "http://127.0.0.1./",
    ];
    for url in blocked_urls {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            matches!(res, Err(SsrfError::BlockedIp(_))),
            "expected BlockedIp for {url}, got {res:?}"
        );
    }
}

#[tokio::test]
async fn rejects_unicode_control_whitespace_and_homoglyph_hosts() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let bad_urls = [
        "http://127\u{FF0E}0\u{FF0E}0\u{FF0E}1/",
        "http://\u{FF11}\u{FF12}\u{FF17}.0.0.1/",
        "http://local\u{200B}host/",
        "http://public.example/\u{0085}foo",
        "http://public.example/\r\n",
    ];
    for url in bad_urls {
        let res = guard.validate_url(url, &dns).await;
        assert!(
            res.is_err(),
            "expected SSRF guard to reject {url:?}, got {res:?}"
        );
    }

    // Non-ASCII UTF-8 paths remain allowed when scheme and authority are ASCII.
    let arabic_path = "https://public.example/بحث?q=مرحبا";
    let parsed = parse_http_url(arabic_path);
    assert!(
        parsed.is_ok(),
        "expected valid ASCII host with Arabic UTF-8 path to be allowed, got {parsed:?}"
    );
}

#[tokio::test]
async fn rejects_port_zero() {
    let res = parse_http_url("http://public.example:0/");
    assert_eq!(
        res,
        Err(SsrfError::InvalidUrl("port 0 is not allowed".to_owned()))
    );
}

#[tokio::test]
async fn validates_trailing_dot_public_ipv4_literal_without_dns() {
    let guard = SsrfGuard::default();
    let dns = default_dns();

    let (_, ips) = guard
        .validate_url_with_ips("http://93.184.216.34./", &dns)
        .await
        .expect("public IPv4 with trailing dot should validate without DNS");
    assert_eq!(ips, vec!["93.184.216.34".parse::<IpAddr>().unwrap()]);
}

#[tokio::test]
async fn rejects_unsafe_redirect_locations_and_https_downgrade() {
    let guard = SsrfGuard::default();
    let dns = default_dns();
    let http = FakeHttp(HashMap::from([
        (
            "https://public.example/nel".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("/foo\u{0085}bar".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/crlf".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("/foo\r\n".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/a".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("http://public.example/b".to_owned()),
                body: String::new(),
            },
        ),
    ]));

    let nel = guard
        .safe_fetch("https://public.example/nel", &dns, &http)
        .await;
    assert!(
        matches!(nel, Err(SsrfError::InvalidUrl(_))),
        "expected InvalidUrl for NEL in Location, got {nel:?}"
    );

    let crlf = guard
        .safe_fetch("https://public.example/crlf", &dns, &http)
        .await;
    assert!(
        matches!(crlf, Err(SsrfError::InvalidUrl(_))),
        "expected InvalidUrl for CRLF in Location, got {crlf:?}"
    );

    let downgrade = guard
        .safe_fetch("https://public.example/a", &dns, &http)
        .await;
    assert_eq!(
        downgrade,
        Err(SsrfError::InvalidUrl(
            "https to http redirect downgrade blocked".to_owned()
        ))
    );
}
