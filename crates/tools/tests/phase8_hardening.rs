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
    let weird_inputs = [
        "",
        "\0\0\u{202E}\u{200F}",
        "https://user:pass@[::1]:8080/../../etc/passwd",
        "😂😂😂🔥🔥",
        big.as_str(),
    ];
    for sample in weird_inputs {
        let _ = normalize_for_matching(sample);
        let _ = validate_youtube_url(sample);
    }
}
