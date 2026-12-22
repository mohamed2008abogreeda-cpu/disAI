#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Shared domain identifiers, scopes, health types, and secret-redaction helpers.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Errors returned by core domain type parsing and validation.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Provided profile string is not `lite` or `full`.
    #[error("invalid profile mode '{0}', expected 'lite' or 'full'")]
    InvalidProfile(String),

    /// Provided scope kind string is invalid.
    #[error("invalid scope kind '{0}'")]
    InvalidScopeKind(String),
}

/// Resource deployment profile (PRD section 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileMode {
    /// Free hosting tier profile (256 MB RAM budget, SQLite, voice disabled by default).
    #[default]
    Lite,
    /// Paid hosting tier profile (all features enabled).
    Full,
}

impl ProfileMode {
    /// Returns the canonical lowercase string for this profile.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for ProfileMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProfileMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lite" => Ok(Self::Lite),
            "full" => Ok(Self::Full),
            other => Err(CoreError::InvalidProfile(other.to_owned())),
        }
    }
}

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Creates a new identifier from any string-like value.
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// Returns the underlying string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

define_id!(
    /// Identifier of a configured Discord bot instance.
    BotId
);
define_id!(
    /// Identifier of a Discord guild (server).
    GuildId
);
define_id!(
    /// Identifier of a Discord user.
    UserId
);
define_id!(
    /// Identifier of a dashboard account.
    AccountId
);
define_id!(
    /// Identifier of a persona definition.
    PersonaId
);

/// Scope kind without an attached target identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Global,
    Bot,
    Server,
    User,
}

impl ScopeKind {
    /// Returns the canonical lowercase name of this scope kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Bot => "bot",
            Self::Server => "server",
            Self::User => "user",
        }
    }
}

impl fmt::Display for ScopeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScopeKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" => Ok(Self::Global),
            "bot" => Ok(Self::Bot),
            "server" => Ok(Self::Server),
            "user" => Ok(Self::User),
            other => Err(CoreError::InvalidScopeKind(other.to_owned())),
        }
    }
}

/// Resolution and permission scope (PRD section 7.13).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum Scope {
    Global,
    Bot(String),
    Server(String),
    User(String),
}

impl Scope {
    /// Returns the kind of this scope.
    #[must_use]
    pub const fn kind(&self) -> ScopeKind {
        match self {
            Self::Global => ScopeKind::Global,
            Self::Bot(_) => ScopeKind::Bot,
            Self::Server(_) => ScopeKind::Server,
            Self::User(_) => ScopeKind::User,
        }
    }

    /// Returns the optional target identifier for non-global scopes.
    #[must_use]
    pub fn target_id(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Bot(id) | Self::Server(id) | Self::User(id) => Some(id.as_str()),
        }
    }
}

/// Risk level used by settings, tools, and audit logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Normal,
    Sensitive,
    Dangerous,
}

impl RiskLevel {
    /// Returns the canonical lowercase string for this risk level.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Sensitive => "sensitive",
            Self::Dangerous => "dangerous",
        }
    }
}

/// Operational state reported by a service health check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Healthy,
    Degraded,
    Unhealthy,
}

/// Health status snapshot returned by a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceHealth {
    pub service_name: String,
    pub state: ServiceState,
    pub message: String,
    pub version: String,
}

/// Static declaration metadata exported by each service module (PRD section 5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceDescriptor {
    pub name: &'static str,
    pub summary: &'static str,
    pub settings_group: &'static str,
}

/// Secret string wrapper that redacts its contents in `Debug` and `Display` (invariant I-5).
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedString(String);

impl RedactedString {
    /// Wraps a secret string.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Exposes the inner secret string only at explicit use sites.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Replaces any known secret substrings in `input` with `[REDACTED]` (invariant I-5).
#[must_use]
pub fn redact_secrets(input: &str, secrets: &[&str]) -> String {
    let mut output = input.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            output = output.replace(secret, "[REDACTED]");
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_parses_case_insensitively() {
        assert_eq!("lite".parse::<ProfileMode>().unwrap(), ProfileMode::Lite);
        assert_eq!("FULL".parse::<ProfileMode>().unwrap(), ProfileMode::Full);
        assert!("unknown".parse::<ProfileMode>().is_err());
    }

    #[test]
    fn redacted_string_hides_value_in_debug_and_display() {
        let secret = RedactedString::new("super-secret-token");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(secret.expose(), "super-secret-token");
    }

    #[test]
    fn redact_secrets_scrubs_multiple_values() {
        let raw = "failed connecting with key abc123 and token xyz789";
        let scrubbed = redact_secrets(raw, &["abc123", "xyz789", ""]);
        assert_eq!(
            scrubbed,
            "failed connecting with key [REDACTED] and token [REDACTED]"
        );
    }
}
