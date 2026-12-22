//! Optional Discord OAuth login linking interface (stubbed in Phase 1).

use async_trait::async_trait;
use thiserror::Error;

/// Errors returned by a Discord OAuth provider adapter.
#[derive(Debug, Error)]
pub enum DiscordOAuthError {
    #[error("Discord OAuth linking is not configured")]
    NotConfigured,

    #[error("invalid OAuth authorization code")]
    InvalidCode,
}

/// Verified Discord identity returned after completing an OAuth exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedDiscordProfile {
    pub discord_user_id: String,
    pub username: String,
}

/// Port trait for optional Discord account linking (PRD section 7.10).
#[async_trait]
pub trait DiscordOAuthPort: Send + Sync {
    /// Builds the authorization URL to start linking a Discord account.
    fn authorization_url(&self, state: &str) -> Result<String, DiscordOAuthError>;

    /// Exchanges an authorization code for a verified Discord user identity.
    async fn exchange_code(&self, code: &str) -> Result<LinkedDiscordProfile, DiscordOAuthError>;
}

/// Default stub implementation used until Discord OAuth credentials are configured.
#[derive(Debug, Default, Clone)]
pub struct StubDiscordOAuth;

#[async_trait]
impl DiscordOAuthPort for StubDiscordOAuth {
    fn authorization_url(&self, _state: &str) -> Result<String, DiscordOAuthError> {
        Err(DiscordOAuthError::NotConfigured)
    }

    async fn exchange_code(&self, _code: &str) -> Result<LinkedDiscordProfile, DiscordOAuthError> {
        Err(DiscordOAuthError::NotConfigured)
    }
}
