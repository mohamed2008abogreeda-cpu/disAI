use arabic_text::normalize_for_matching;
use tools::youtube::{analyze_youtube, validate_youtube_url, YouTubeError, YouTubeToolConfig};

#[test]
fn youtube_tool_is_disabled_by_default_and_blocks_non_youtube_hosts() {
    let cfg = YouTubeToolConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(
        analyze_youtube(&cfg, "https://www.youtube.com/watch?v=abc"),
        Err(YouTubeError::Disabled)
    );

    let enabled = YouTubeToolConfig {
        enabled: true,
        ..YouTubeToolConfig::default()
    };
    assert!(analyze_youtube(&enabled, "https://youtu.be/abc123").is_ok());
    assert_eq!(
        validate_youtube_url("http://127.0.0.1/watch?v=1"),
        Err(YouTubeError::InvalidUrl)
    );
    assert_eq!(
        validate_youtube_url("https://evil.example/watch?v=1"),
        Err(YouTubeError::UnsupportedHost)
    );
}

#[test]
fn parser_hardening_handles_malformed_and_oversized_inputs_without_panic() {
    let big = "أَ".repeat(20_000);
    let expected_big = "ا".repeat(20_000);
    let weird_cases = [
        ("", "", Err(YouTubeError::InvalidUrl)),
        ("\0\0\u{202E}\u{200F}", "", Err(YouTubeError::InvalidUrl)),
        (
            "https://user:pass@[::1]:8080/../../etc/passwd",
            "https user pass 1 8080 etc passwd",
            Err(YouTubeError::UnsupportedHost),
        ),
        ("😂😂😂🔥🔥", "", Err(YouTubeError::InvalidUrl)),
        (
            big.as_str(),
            expected_big.as_str(),
            Err(YouTubeError::InvalidUrl),
        ),
    ];
    for (sample, expected_norm, expected_url) in weird_cases {
        let len = sample.len();
        let normalized = normalize_for_matching(sample);
        assert_eq!(
            normalized, expected_norm,
            "unexpected normalized output for sample len {len}"
        );
        assert_eq!(
            normalize_for_matching(&normalized),
            normalized,
            "normalize_for_matching must be idempotent for sample len {len}"
        );
        assert_eq!(
            validate_youtube_url(sample),
            expected_url,
            "unexpected YouTube URL validation result for sample len {len}"
        );
    }
}
