//! YouTube analysis tool (heavy module, ships **disabled by default**, PRD section 7.6 & Phase 8).

use serde::{Deserialize, Serialize};

/// Configuration for the optional `analyze_youtube` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YouTubeToolConfig {
    pub enabled: bool,
    pub max_duration_secs: u32,
}

impl Default for YouTubeToolConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_duration_secs: 600,
        }
    }
}

/// Errors returned by [`validate_youtube_url`] / [`analyze_youtube`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YouTubeError {
    Disabled,
    InvalidUrl,
    UnsupportedHost,
}

/// Validates that `url` is an HTTPS YouTube URL (no arbitrary hosts or SSRF vectors).
pub fn validate_youtube_url(url: &str) -> Result<String, YouTubeError> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or(YouTubeError::InvalidUrl)?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..host_end].to_ascii_lowercase();
    let allowed = matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "youtu.be"
    );
    if !allowed {
        return Err(YouTubeError::UnsupportedHost);
    }
    Ok(trimmed.to_owned())
}

/// Entry point for the `analyze_youtube` tool (refuses to run when disabled).
pub fn analyze_youtube(cfg: &YouTubeToolConfig, url: &str) -> Result<String, YouTubeError> {
    if !cfg.enabled {
        return Err(YouTubeError::Disabled);
    }
    let clean = validate_youtube_url(url)?;
    Ok(format!("youtube analysis queued for {clean}"))
}
