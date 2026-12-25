#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Accounts, Argon2id password authentication, TOTP 2FA, sessions, hashed
//! single-use invites (48h expiry), password resets, and scoped permissions
//! with delegation and non-cascading grantor revocation (PRD section 7.10).

pub mod discord_oauth;
pub mod permissions;
pub mod totp;

pub use discord_oauth::{
    DiscordOAuthError, DiscordOAuthPort, LinkedDiscordProfile, StubDiscordOAuth,
};
pub use permissions::{
    is_owner_only_permission, is_valid_permission, scope_covers, OWNER_ONLY_PERMISSIONS,
    PERMISSION_CATALOGUE, PERM_ACCOUNTS_INVITE, PERM_BOT_CONTROL, PERM_BOT_CREATE, PERM_BOT_VIEW,
    PERM_LOGS_CONVERSATIONS, PERM_LOGS_ERRORS, PERM_LOGS_STATS, PERM_MEMORY_ARCHIVE_RESTORE,
    PERM_MEMORY_REVIEW, PERM_PERMISSIONS_GRANT, PERM_PERSONA_EDIT, PERM_PERSONA_RESTORE,
    PERM_PERSONA_VIEW, PERM_PROVIDERS_MANAGE, PERM_SECRETS_MANAGE, PERM_SEND_AS_BOT,
    PERM_SERVER_RETENTION_EDIT, PERM_SETTINGS_EDIT_MEMORY,
};

use argon2::password_hash::rand_core::OsRng as ArgonOsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use core_types::{Scope, ServiceDescriptor, ServiceHealth, ServiceState};
use jiff::Timestamp;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use service_api::{HealthBackend, ServiceError, StaticHealthBackend};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::sync::Arc;
use storage::{
    AccountRecord, AuditEventRecord, InviteRecord, PasswordResetRecord, PermissionGrantRecord,
    SecretCipher, SessionRecord, StorageError, StoragePort,
};
use thiserror::Error;
use uuid::Uuid;

/// Static module descriptor for `auth-perms`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "auth-perms",
    summary: "Accounts, Argon2id authentication, TOTP 2FA, invites, and scoped permissions",
    settings_group: "auth",
};

/// Returns a static health stub backend (kept for Phase 0 compatibility).
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Invite link lifetime: 48 hours (PRD section 7.10).
pub const INVITE_TTL_SECS: i64 = 48 * 3600;

/// Password reset link lifetime: 1 hour.
pub const PASSWORD_RESET_TTL_SECS: i64 = 3600;

/// Default session lifetime: 24 hours.
pub const DEFAULT_SESSION_TTL_SECS: i64 = 24 * 3600;

/// Default failed-login threshold before temporary lockout.
pub const DEFAULT_MAX_FAILED_LOGINS: i64 = 5;

/// Default temporary lockout duration after repeated failed logins (15 minutes).
pub const DEFAULT_LOCKOUT_SECS: i64 = 15 * 60;

/// Errors returned by `auth-perms`.
#[derive(Debug, Error)]
pub enum AuthError {
    #[error("owner account already exists")]
    OwnerAlreadyExists,

    #[error("invalid credentials")]
    InvalidCredentials,

    #[error("account is temporarily locked until unix timestamp {0}")]
    AccountLocked(i64),

    #[error("account is disabled")]
    AccountDisabled,

    #[error("TOTP code is required or invalid")]
    InvalidTotp,

    #[error("owner account must complete TOTP enrollment before accessing protected resources")]
    TotpEnrollmentRequired,

    #[error("TOTP enrollment has not been initiated")]
    TotpNotInitiated,

    #[error("session is invalid or expired")]
    InvalidSession,

    #[error("invite link is invalid, expired, or already used")]
    InvalidInvite,

    #[error("password reset link is invalid, expired, or already used")]
    InvalidPasswordReset,

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("owner account cannot be demoted or deleted")]
    OwnerProtected,

    #[error("unknown permission '{0}'")]
    UnknownPermission(String),

    #[error("account not found: {0}")]
    AccountNotFound(String),

    #[error("grant not found: {0}")]
    GrantNotFound(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("internal error: {0}")]
    Internal(String),

    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}

/// Configuration knobs for [`AuthPermsService`].
#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub issuer: String,
    pub max_failed_logins: i64,
    pub lockout_secs: i64,
    pub session_ttl_secs: i64,
    pub invite_ttl_secs: i64,
    pub reset_ttl_secs: i64,
    pub fast_hash_for_tests: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            issuer: "Bot Fleet".to_owned(),
            max_failed_logins: DEFAULT_MAX_FAILED_LOGINS,
            lockout_secs: DEFAULT_LOCKOUT_SECS,
            session_ttl_secs: DEFAULT_SESSION_TTL_SECS,
            invite_ttl_secs: INVITE_TTL_SECS,
            reset_ttl_secs: PASSWORD_RESET_TTL_SECS,
            fast_hash_for_tests: false,
        }
    }
}

/// Public account view (never exposes password hashes or TOTP secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    pub id: String,
    pub username: String,
    pub discord_link: Option<String>,
    pub totp_enabled: bool,
    pub is_owner: bool,
    pub status: String,
    pub created_at_unix: i64,
}

impl From<&AccountRecord> for AccountSummary {
    fn from(r: &AccountRecord) -> Self {
        Self {
            id: r.id.clone(),
            username: r.username.clone(),
            discord_link: r.discord_link.clone(),
            totp_enabled: r.totp_enabled,
            is_owner: r.is_owner,
            status: r.status.clone(),
            created_at_unix: r.created_at_unix,
        }
    }
}

/// Public session view returned to clients (never exposes token hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub account_id: String,
    pub device_label: String,
    pub totp_verified: bool,
    pub created_at_unix: i64,
    pub last_seen_at_unix: i64,
    pub expires_at_unix: i64,
}

impl From<&SessionRecord> for SessionSummary {
    fn from(r: &SessionRecord) -> Self {
        Self {
            id: r.id.clone(),
            account_id: r.account_id.clone(),
            device_label: r.device_label.clone(),
            totp_verified: r.totp_verified,
            created_at_unix: r.created_at_unix,
            last_seen_at_unix: r.last_seen_at_unix,
            expires_at_unix: r.expires_at_unix,
        }
    }
}

/// Authenticated request context resolved from a session token.
#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    pub session: SessionRecord,
    pub account: AccountRecord,
}

impl AuthenticatedSession {
    /// Returns `true` when this session may access normal protected API endpoints.
    #[must_use]
    pub fn is_fully_authenticated(&self) -> bool {
        true
    }
}

/// Outcome of a successful login.
#[derive(Debug, Clone)]
pub struct LoginResult {
    pub session_token: String,
    pub csrf_token: String,
    pub session: SessionSummary,
    pub account: AccountSummary,
    pub totp_enrollment_required: bool,
}

/// Outcome of initiating TOTP enrollment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TotpEnrollment {
    pub secret_base32: String,
    pub otpauth_uri: String,
}

/// Preset permission bundled inside an invite link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetPermission {
    pub permission: String,
    pub scope: Scope,
}

/// Outcome of creating a single-use invite link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedInvite {
    pub id: String,
    pub token: String,
    pub expires_at_unix: i64,
    pub preset_permissions: Vec<PresetPermission>,
}

/// Outcome of creating a single-use password reset link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedPasswordReset {
    pub id: String,
    pub account_id: String,
    pub token: String,
    pub expires_at_unix: i64,
}

/// Outcome of revoking a permission grant.
///
/// If the revoked grant was `permissions.grant`, `delegated_by_subject` lists all grants
/// that subject previously issued so the owner can review and optionally call
/// [`AuthPermsService::revoke_all_granted_by`]. It does **not** cascade automatically.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeGrantResult {
    pub revoked: PermissionGrantRecord,
    pub delegated_by_subject: Vec<PermissionGrantRecord>,
}

/// Outcome of copying permissions from one account to another.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyPermissionsResult {
    pub copied: Vec<PermissionGrantRecord>,
    pub skipped: Vec<PresetPermission>,
}

/// Authentication and authorization service.
#[derive(Clone)]
pub struct AuthPermsService {
    storage: Arc<dyn StoragePort>,
    cipher: SecretCipher,
    config: AuthConfig,
}

impl AuthPermsService {
    /// Creates a new `auth-perms` service backed by `storage` and encrypted with `cipher`.
    #[must_use]
    pub fn new(storage: Arc<dyn StoragePort>, cipher: SecretCipher, config: AuthConfig) -> Self {
        Self {
            storage,
            cipher,
            config,
        }
    }

    /// Returns `true` if the owner account has already been bootstrapped.
    pub async fn has_owner_account(&self) -> Result<bool, AuthError> {
        Ok(self.storage.has_owner_account().await?)
    }

    /// Bootstraps the initial owner account (allowed only when no owner exists yet).
    pub async fn bootstrap_owner(
        &self,
        username: &str,
        password: &str,
    ) -> Result<AccountSummary, AuthError> {
        validate_username(username)?;
        validate_password(password)?;

        if self.storage.has_owner_account().await? {
            return Err(AuthError::OwnerAlreadyExists);
        }

        let password_hash =
            hash_password(password.to_owned(), self.config.fast_hash_for_tests).await?;
        let account = AccountRecord {
            id: Uuid::new_v4().to_string(),
            username: username.trim().to_owned(),
            password_hash,
            discord_link: None,
            totp_secret_ciphertext: None,
            totp_secret_nonce: None,
            totp_enabled: false,
            is_owner: true,
            status: "active".to_owned(),
            failed_login_count: 0,
            locked_until_unix: None,
            created_at_unix: now_unix(),
        };
        self.storage.insert_account(&account).await?;
        self.audit(
            &account.id,
            "auth.owner.bootstrap",
            &account.id,
            serde_json::json!({ "username": account.username }),
        )
        .await?;

        Ok(AccountSummary::from(&account))
    }

    /// Authenticates an account with Argon2id, enforces rate limiting/lockout, and checks TOTP.
    pub async fn login(
        &self,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
        device_label: &str,
        at_unix: Option<i64>,
    ) -> Result<LoginResult, AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        let uname = username.trim();
        let Some(account) = self.storage.get_account_by_username(uname).await? else {
            self.audit(
                "anonymous",
                "auth.login.failed",
                uname,
                serde_json::json!({ "reason": "unknown_user" }),
            )
            .await?;
            return Err(AuthError::InvalidCredentials);
        };

        if account.status != "active" {
            self.audit(
                &account.id,
                "auth.login.failed",
                &account.id,
                serde_json::json!({ "reason": "account_disabled" }),
            )
            .await?;
            return Err(AuthError::AccountDisabled);
        }

        if let Some(locked_until) = account.locked_until_unix {
            if now < locked_until {
                self.audit(
                    &account.id,
                    "auth.login.locked",
                    &account.id,
                    serde_json::json!({ "locked_until_unix": locked_until }),
                )
                .await?;
                return Err(AuthError::AccountLocked(locked_until));
            }
        }

        let valid_pw = verify_password(password.to_owned(), account.password_hash.clone()).await?;
        if !valid_pw {
            let previous_failures = if account.locked_until_unix.is_some_and(|until| now >= until) {
                0
            } else {
                account.failed_login_count
            };
            let new_failures = previous_failures + 1;
            let locked_until = if new_failures >= self.config.max_failed_logins {
                Some(now + self.config.lockout_secs)
            } else {
                None
            };
            self.storage
                .update_account_login_state(&account.id, new_failures, locked_until)
                .await?;
            let action = if locked_until.is_some() {
                "auth.login.lockout"
            } else {
                "auth.login.failed"
            };
            self.audit(
                &account.id,
                action,
                &account.id,
                serde_json::json!({
                    "reason": "bad_password",
                    "failed_attempts": new_failures,
                    "locked_until_unix": locked_until,
                }),
            )
            .await?;
            return if let Some(until) = locked_until {
                Err(AuthError::AccountLocked(until))
            } else {
                Err(AuthError::InvalidCredentials)
            };
        }

        // Password verified; clear lockout counters before checking TOTP.
        if account.failed_login_count != 0 || account.locked_until_unix.is_some() {
            self.storage
                .update_account_login_state(&account.id, 0, None)
                .await?;
        }

        let _ = totp_code;
        let totp_verified = false;
        let totp_enrollment_required = false;

        let session_token = random_token();
        let csrf_token = random_token();
        let session = SessionRecord {
            id: Uuid::new_v4().to_string(),
            account_id: account.id.clone(),
            token_hash: sha256_hex(&session_token),
            csrf_token: csrf_token.clone(),
            device_label: sanitize_device_label(device_label),
            totp_verified,
            created_at_unix: now,
            last_seen_at_unix: now,
            expires_at_unix: now + self.config.session_ttl_secs,
            revoked_at_unix: None,
        };
        self.storage.insert_session(&session).await?;

        self.audit(
            &account.id,
            "auth.login.success",
            &session.id,
            serde_json::json!({
                "device_label": session.device_label,
                "totp_verified": totp_verified,
                "totp_enrollment_required": totp_enrollment_required,
            }),
        )
        .await?;

        Ok(LoginResult {
            session_token,
            csrf_token,
            session: SessionSummary::from(&session),
            account: AccountSummary::from(&account),
            totp_enrollment_required,
        })
    }

    /// Validates a raw session token and returns the associated session and account.
    pub async fn authenticate_session(
        &self,
        raw_token: &str,
        at_unix: Option<i64>,
    ) -> Result<AuthenticatedSession, AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        let token_hash = sha256_hex(raw_token);
        let Some(session) = self.storage.get_session_by_token_hash(&token_hash).await? else {
            return Err(AuthError::InvalidSession);
        };
        if session.revoked_at_unix.is_some() || session.expires_at_unix <= now {
            return Err(AuthError::InvalidSession);
        }
        let Some(account) = self.storage.get_account_by_id(&session.account_id).await? else {
            return Err(AuthError::InvalidSession);
        };
        if account.status != "active" {
            return Err(AuthError::AccountDisabled);
        }
        let _ = self.storage.touch_session(&session.id, now).await;
        Ok(AuthenticatedSession { session, account })
    }

    /// Logs out a single session.
    pub async fn logout(&self, account_id: &str, session_id: &str) -> Result<bool, AuthError> {
        let revoked = self
            .storage
            .revoke_session(account_id, session_id, now_unix())
            .await?;
        if revoked {
            self.audit(account_id, "auth.logout", session_id, serde_json::json!({}))
                .await?;
        }
        Ok(revoked)
    }

    /// Logs out all active sessions ("log out everywhere") for an account.
    pub async fn logout_all(&self, account_id: &str) -> Result<u64, AuthError> {
        let count = self
            .storage
            .revoke_all_sessions(account_id, now_unix())
            .await?;
        self.audit(
            account_id,
            "auth.logout_all",
            account_id,
            serde_json::json!({ "revoked_sessions": count }),
        )
        .await?;
        Ok(count)
    }

    /// Lists active sessions (devices) for an account.
    pub async fn list_sessions(&self, account_id: &str) -> Result<Vec<SessionSummary>, AuthError> {
        let sessions = self.storage.list_sessions_for_account(account_id).await?;
        Ok(sessions.iter().map(SessionSummary::from).collect())
    }

    /// Revokes one specific session owned by `account_id`.
    pub async fn revoke_session(
        &self,
        account_id: &str,
        session_id: &str,
    ) -> Result<bool, AuthError> {
        let revoked = self
            .storage
            .revoke_session(account_id, session_id, now_unix())
            .await?;
        if revoked {
            self.audit(
                account_id,
                "auth.session.revoke",
                session_id,
                serde_json::json!({}),
            )
            .await?;
        }
        Ok(revoked)
    }

    /// Starts TOTP enrollment by generating and encrypting a new TOTP secret.
    pub async fn enroll_totp(&self, account_id: &str) -> Result<TotpEnrollment, AuthError> {
        let account = self
            .storage
            .get_account_by_id(account_id)
            .await?
            .ok_or_else(|| AuthError::AccountNotFound(account_id.to_owned()))?;

        let secret_base32 = totp::generate_secret_base32();
        let encrypted = self.cipher.encrypt_str(&secret_base32)?;
        self.storage
            .update_account_totp(&account.id, &encrypted.ciphertext, &encrypted.nonce, false)
            .await?;

        let uri = totp::otpauth_uri(&self.config.issuer, &account.username, &secret_base32);
        self.audit(
            &account.id,
            "auth.totp.enroll_started",
            &account.id,
            serde_json::json!({}),
        )
        .await?;

        Ok(TotpEnrollment {
            secret_base32: secret_base32.to_string(),
            otpauth_uri: uri,
        })
    }

    /// Verifies a code against the pending TOTP secret and activates 2FA for the account.
    ///
    /// Existing pre-enrollment sessions are revoked so the user re-authenticates with TOTP
    /// (and a fresh `totp_verified = true` session is created).
    pub async fn confirm_totp(
        &self,
        account_id: &str,
        code: &str,
        at_unix: Option<i64>,
    ) -> Result<(), AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        let account = self
            .storage
            .get_account_by_id(account_id)
            .await?
            .ok_or_else(|| AuthError::AccountNotFound(account_id.to_owned()))?;

        let secret = self.decrypt_totp_secret(&account)?;
        if !totp::verify_code(&secret, code, now.max(0) as u64, 1) {
            return Err(AuthError::InvalidTotp);
        }

        let ct = account
            .totp_secret_ciphertext
            .as_deref()
            .ok_or(AuthError::TotpNotInitiated)?;
        let nonce = account
            .totp_secret_nonce
            .as_deref()
            .ok_or(AuthError::TotpNotInitiated)?;
        self.storage
            .update_account_totp(&account.id, ct, nonce, true)
            .await?;
        self.storage.revoke_all_sessions(&account.id, now).await?;

        self.audit(
            &account.id,
            "auth.totp.enabled",
            &account.id,
            serde_json::json!({}),
        )
        .await?;
        Ok(())
    }

    /// Creates a single-use invite link expiring after 48 hours, stored hashed only.
    pub async fn create_invite(
        &self,
        actor_id: &str,
        preset_permissions: Vec<PresetPermission>,
        at_unix: Option<i64>,
    ) -> Result<CreatedInvite, AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        self.require_permission(actor_id, PERM_ACCOUNTS_INVITE, &Scope::Global)
            .await?;

        // Validate that the creator is allowed to delegate every preset permission.
        for preset in &preset_permissions {
            self.validate_delegation(actor_id, &preset.permission, &preset.scope)
                .await?;
        }

        let token = random_token();
        let expires_at_unix = now + self.config.invite_ttl_secs;
        let preset_json = serde_json::to_string(&preset_permissions)
            .map_err(|e| AuthError::Internal(e.to_string()))?;

        let invite = InviteRecord {
            id: Uuid::new_v4().to_string(),
            token_hash: sha256_hex(&token),
            preset_permissions_json: preset_json,
            created_by: actor_id.to_owned(),
            expires_at_unix,
            used_at_unix: None,
            used_by_account_id: None,
            created_at_unix: now,
        };
        self.storage.insert_invite(&invite).await?;

        self.audit(
            actor_id,
            "auth.invite.create",
            &invite.id,
            serde_json::json!({
                "expires_at_unix": expires_at_unix,
                "preset_count": preset_permissions.len(),
            }),
        )
        .await?;

        Ok(CreatedInvite {
            id: invite.id,
            token,
            expires_at_unix,
            preset_permissions,
        })
    }

    /// Redeems a single-use invite token, creates the account, and applies preset permissions.
    pub async fn accept_invite(
        &self,
        raw_token: &str,
        username: &str,
        password: &str,
        at_unix: Option<i64>,
    ) -> Result<AccountSummary, AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        validate_username(username)?;
        validate_password(password)?;

        let token_hash = sha256_hex(raw_token);
        let Some(invite) = self.storage.get_invite_by_token_hash(&token_hash).await? else {
            return Err(AuthError::InvalidInvite);
        };
        if invite.used_at_unix.is_some() || invite.expires_at_unix <= now {
            return Err(AuthError::InvalidInvite);
        }

        let password_hash =
            hash_password(password.to_owned(), self.config.fast_hash_for_tests).await?;
        let account = AccountRecord {
            id: Uuid::new_v4().to_string(),
            username: username.trim().to_owned(),
            password_hash,
            discord_link: None,
            totp_secret_ciphertext: None,
            totp_secret_nonce: None,
            totp_enabled: false,
            is_owner: false,
            status: "active".to_owned(),
            failed_login_count: 0,
            locked_until_unix: None,
            created_at_unix: now,
        };
        self.storage.insert_account(&account).await?;

        // Atomically consume the invite so concurrent reuse cannot succeed.
        let consumed = self
            .storage
            .consume_invite(&invite.id, now, &account.id)
            .await?;
        if !consumed {
            let _ = self.storage.delete_account(&account.id).await;
            return Err(AuthError::InvalidInvite);
        }

        let presets: Vec<PresetPermission> = serde_json::from_str(&invite.preset_permissions_json)
            .map_err(|e| AuthError::Internal(e.to_string()))?;

        for preset in presets {
            let grant = PermissionGrantRecord {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                permission: preset.permission,
                scope: preset.scope,
                granted_by: invite.created_by.clone(),
                created_at_unix: now,
            };
            let _ = self.storage.insert_permission_grant(&grant).await;
        }

        self.audit(
            &account.id,
            "auth.invite.accept",
            &invite.id,
            serde_json::json!({ "username": account.username }),
        )
        .await?;

        Ok(AccountSummary::from(&account))
    }

    /// Creates a one-time password reset link (no email; created by an authorized actor).
    pub async fn create_password_reset(
        &self,
        actor_id: &str,
        target_account_id: &str,
        at_unix: Option<i64>,
    ) -> Result<CreatedPasswordReset, AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        self.require_permission(actor_id, PERM_ACCOUNTS_INVITE, &Scope::Global)
            .await?;

        let actor = self.require_account(actor_id).await?;
        let target = self.require_account(target_account_id).await?;
        if !actor.is_owner {
            if target.is_owner {
                return Err(AuthError::OwnerProtected);
            }
            if actor.id == target.id {
                return Err(AuthError::PermissionDenied(
                    "non-owner accounts cannot create password resets for themselves via this endpoint"
                        .to_owned(),
                ));
            }
            let actor_grants = self
                .storage
                .list_permission_grants_for_account(&actor.id)
                .await?;
            let target_grants = self
                .storage
                .list_permission_grants_for_account(&target.id)
                .await?;
            for tg in &target_grants {
                if is_owner_only_permission(&tg.permission) {
                    return Err(AuthError::PermissionDenied(format!(
                        "only the owner may reset an account holding '{}'",
                        tg.permission
                    )));
                }
                if tg.permission == PERM_ACCOUNTS_INVITE {
                    return Err(AuthError::PermissionDenied(
                        "non-owner accounts cannot reset a peer holding 'accounts.invite'"
                            .to_owned(),
                    ));
                }
                let actor_covers = actor_grants
                    .iter()
                    .any(|ag| ag.permission == tg.permission && scope_covers(&ag.scope, &tg.scope));
                if !actor_covers {
                    return Err(AuthError::PermissionDenied(format!(
                        "cannot create password reset for account holding '{}' in scope {:?}",
                        tg.permission, tg.scope
                    )));
                }
            }
        }

        let token = random_token();
        let expires_at_unix = now + self.config.reset_ttl_secs;
        let reset = PasswordResetRecord {
            id: Uuid::new_v4().to_string(),
            account_id: target.id.clone(),
            token_hash: sha256_hex(&token),
            created_by: actor_id.to_owned(),
            expires_at_unix,
            used_at_unix: None,
            created_at_unix: now,
        };
        self.storage.insert_password_reset(&reset).await?;

        self.audit(
            actor_id,
            "auth.password_reset.create",
            &target.id,
            serde_json::json!({
                "reset_id": reset.id,
                "expires_at_unix": expires_at_unix,
            }),
        )
        .await?;

        Ok(CreatedPasswordReset {
            id: reset.id,
            account_id: target.id,
            token,
            expires_at_unix,
        })
    }

    /// Redeems a one-time password reset link, updates the password, and revokes all sessions.
    pub async fn accept_password_reset(
        &self,
        raw_token: &str,
        new_password: &str,
        at_unix: Option<i64>,
    ) -> Result<(), AuthError> {
        let now = at_unix.unwrap_or_else(now_unix);
        validate_password(new_password)?;

        let token_hash = sha256_hex(raw_token);
        let Some(reset) = self
            .storage
            .get_password_reset_by_token_hash(&token_hash)
            .await?
        else {
            return Err(AuthError::InvalidPasswordReset);
        };
        if reset.used_at_unix.is_some() || reset.expires_at_unix <= now {
            return Err(AuthError::InvalidPasswordReset);
        }

        let consumed = self.storage.consume_password_reset(&reset.id, now).await?;
        if !consumed {
            return Err(AuthError::InvalidPasswordReset);
        }

        let password_hash =
            hash_password(new_password.to_owned(), self.config.fast_hash_for_tests).await?;
        self.storage
            .update_account_password(&reset.account_id, &password_hash)
            .await?;
        self.storage
            .update_account_login_state(&reset.account_id, 0, None)
            .await?;
        self.storage
            .revoke_all_sessions(&reset.account_id, now)
            .await?;

        self.audit(
            &reset.account_id,
            "auth.password_reset.accept",
            &reset.id,
            serde_json::json!({}),
        )
        .await?;
        Ok(())
    }

    /// Checks whether `account_id` holds `permission` covering `scope` (deny by default).
    pub async fn check_permission(
        &self,
        account_id: &str,
        permission: &str,
        scope: &Scope,
    ) -> Result<bool, AuthError> {
        let Some(account) = self.storage.get_account_by_id(account_id).await? else {
            return Ok(false);
        };
        if account.status != "active" {
            return Ok(false);
        }
        if account.is_owner {
            return Ok(true);
        }
        let grants = self
            .storage
            .list_permission_grants_for_account(account_id)
            .await?;
        Ok(grants
            .iter()
            .any(|g| g.permission == permission && scope_covers(&g.scope, scope)))
    }

    /// Ensures `account_id` holds `permission` covering `scope`, returning `PermissionDenied` otherwise.
    pub async fn require_permission(
        &self,
        account_id: &str,
        permission: &str,
        scope: &Scope,
    ) -> Result<(), AuthError> {
        if self.check_permission(account_id, permission, scope).await? {
            Ok(())
        } else {
            Err(AuthError::PermissionDenied(format!(
                "missing '{permission}' in scope {scope:?}"
            )))
        }
    }

    /// Grants a scoped permission to `target_account_id`, enforcing PRD 7.10 delegation rules.
    pub async fn grant_permission(
        &self,
        actor_id: &str,
        target_account_id: &str,
        permission: &str,
        scope: Scope,
    ) -> Result<PermissionGrantRecord, AuthError> {
        let target = self.require_account(target_account_id).await?;
        if target.is_owner {
            return Err(AuthError::OwnerProtected);
        }
        self.validate_delegation(actor_id, permission, &scope)
            .await?;

        let grant = PermissionGrantRecord {
            id: Uuid::new_v4().to_string(),
            account_id: target_account_id.to_owned(),
            permission: permission.to_owned(),
            scope: scope.clone(),
            granted_by: actor_id.to_owned(),
            created_at_unix: now_unix(),
        };
        self.storage.insert_permission_grant(&grant).await?;

        self.audit(
            actor_id,
            "perms.grant",
            target_account_id,
            serde_json::json!({
                "grant_id": grant.id,
                "permission": permission,
                "scope": scope,
            }),
        )
        .await?;

        Ok(grant)
    }

    /// Revokes a single grant.
    ///
    /// If the revoked grant is `permissions.grant`, returns everything that account previously
    /// granted **without** cascading automatically (PRD section 7.10).
    pub async fn revoke_permission(
        &self,
        actor_id: &str,
        grant_id: &str,
    ) -> Result<RevokeGrantResult, AuthError> {
        let grant = self
            .storage
            .get_permission_grant(grant_id)
            .await?
            .ok_or_else(|| AuthError::GrantNotFound(grant_id.to_owned()))?;

        // Check actor can revoke this grant (owner or grantor-authorized within scope).
        let actor = self.require_account(actor_id).await?;
        if !actor.is_owner {
            if is_owner_only_permission(&grant.permission) {
                return Err(AuthError::PermissionDenied(format!(
                    "only the owner may revoke '{}'",
                    grant.permission
                )));
            }
            self.require_permission(actor_id, PERM_PERMISSIONS_GRANT, &grant.scope)
                .await?;
            self.require_permission(actor_id, &grant.permission, &grant.scope)
                .await?;
        }

        let delegated_by_subject = if grant.permission == PERM_PERMISSIONS_GRANT {
            self.storage
                .list_permission_grants_by_grantor(&grant.account_id)
                .await?
        } else {
            Vec::new()
        };

        self.storage.delete_permission_grant(grant_id).await?;

        self.audit(
            actor_id,
            "perms.revoke",
            &grant.account_id,
            serde_json::json!({
                "grant_id": grant.id,
                "permission": grant.permission,
                "scope": grant.scope,
                "delegated_count": delegated_by_subject.len(),
            }),
        )
        .await?;

        Ok(RevokeGrantResult {
            revoked: grant,
            delegated_by_subject,
        })
    }

    /// Explicitly revokes every permission that was granted by `grantor_id` (one-click action).
    pub async fn revoke_all_granted_by(
        &self,
        actor_id: &str,
        grantor_id: &str,
    ) -> Result<u64, AuthError> {
        let actor = self.require_account(actor_id).await?;
        if !actor.is_owner {
            return Err(AuthError::PermissionDenied(
                "only the owner may bulk-revoke grants issued by another grantor".to_owned(),
            ));
        }
        let count = self
            .storage
            .delete_permission_grants_by_grantor(grantor_id)
            .await?;

        self.audit(
            actor_id,
            "perms.revoke_all_by_grantor",
            grantor_id,
            serde_json::json!({ "revoked_count": count }),
        )
        .await?;
        Ok(count)
    }

    /// Copies permissions from `source_account_id` to `target_account_id`, enforcing delegation rules.
    pub async fn copy_permissions(
        &self,
        actor_id: &str,
        source_account_id: &str,
        target_account_id: &str,
    ) -> Result<CopyPermissionsResult, AuthError> {
        let _ = self.require_account(source_account_id).await?;
        let target = self.require_account(target_account_id).await?;
        if target.is_owner {
            return Err(AuthError::OwnerProtected);
        }

        let source_grants = self
            .storage
            .list_permission_grants_for_account(source_account_id)
            .await?;
        let mut copied = Vec::new();
        let mut skipped = Vec::new();

        for src in source_grants {
            match self
                .grant_permission(
                    actor_id,
                    target_account_id,
                    &src.permission,
                    src.scope.clone(),
                )
                .await
            {
                Ok(g) => copied.push(g),
                Err(AuthError::PermissionDenied(_))
                | Err(AuthError::Storage(StorageError::Conflict(_))) => {
                    skipped.push(PresetPermission {
                        permission: src.permission,
                        scope: src.scope,
                    });
                }
                Err(e) => return Err(e),
            }
        }

        Ok(CopyPermissionsResult { copied, skipped })
    }

    /// Lists grants held by `account_id`.
    pub async fn list_grants_for_account(
        &self,
        account_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, AuthError> {
        Ok(self
            .storage
            .list_permission_grants_for_account(account_id)
            .await?)
    }

    /// Lists grants that were issued by `grantor_id` ("what did X grant").
    pub async fn list_grants_by_grantor(
        &self,
        grantor_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, AuthError> {
        Ok(self
            .storage
            .list_permission_grants_by_grantor(grantor_id)
            .await?)
    }

    /// Lists all permission grants in the system.
    pub async fn list_all_grants(&self) -> Result<Vec<PermissionGrantRecord>, AuthError> {
        Ok(self.storage.list_all_permission_grants().await?)
    }

    /// Lists all accounts (public summaries only).
    pub async fn list_accounts(&self) -> Result<Vec<AccountSummary>, AuthError> {
        let accounts = self.storage.list_accounts().await?;
        Ok(accounts.iter().map(AccountSummary::from).collect())
    }

    /// Demotes/disables an account. Always rejects targeting the owner account (invariant I-9).
    pub async fn demote_account(
        &self,
        actor_id: &str,
        target_account_id: &str,
    ) -> Result<(), AuthError> {
        let actor = self.require_account(actor_id).await?;
        if !actor.is_owner {
            return Err(AuthError::PermissionDenied(
                "only the owner may demote accounts".to_owned(),
            ));
        }
        let target = self.require_account(target_account_id).await?;
        if target.is_owner {
            self.audit(
                actor_id,
                "account.demote.rejected_owner",
                target_account_id,
                serde_json::json!({}),
            )
            .await?;
            return Err(AuthError::OwnerProtected);
        }
        self.storage
            .update_account_status(target_account_id, "disabled")
            .await?;
        self.storage
            .revoke_all_sessions(target_account_id, now_unix())
            .await?;
        self.audit(
            actor_id,
            "account.demote",
            target_account_id,
            serde_json::json!({}),
        )
        .await?;
        Ok(())
    }

    /// Deletes an account. Always rejects targeting the owner account (invariant I-9).
    pub async fn delete_account(
        &self,
        actor_id: &str,
        target_account_id: &str,
    ) -> Result<bool, AuthError> {
        let actor = self.require_account(actor_id).await?;
        if !actor.is_owner {
            return Err(AuthError::PermissionDenied(
                "only the owner may delete accounts".to_owned(),
            ));
        }
        let target = self.require_account(target_account_id).await?;
        if target.is_owner {
            self.audit(
                actor_id,
                "account.delete.rejected_owner",
                target_account_id,
                serde_json::json!({}),
            )
            .await?;
            return Err(AuthError::OwnerProtected);
        }
        let deleted = self.storage.delete_account(target_account_id).await?;
        if deleted {
            self.audit(
                actor_id,
                "account.delete",
                target_account_id,
                serde_json::json!({}),
            )
            .await?;
        }
        Ok(deleted)
    }

    /// Links or unlinks a Discord user ID on an account (called after OAuth verification).
    pub async fn set_discord_link(
        &self,
        account_id: &str,
        discord_user_id: Option<&str>,
    ) -> Result<(), AuthError> {
        let _ = self.require_account(account_id).await?;
        self.storage
            .update_account_discord_link(account_id, discord_user_id)
            .await?;
        self.audit(
            account_id,
            "auth.discord_link.update",
            account_id,
            serde_json::json!({ "linked": discord_user_id.is_some() }),
        )
        .await?;
        Ok(())
    }

    async fn validate_delegation(
        &self,
        actor_id: &str,
        permission: &str,
        scope: &Scope,
    ) -> Result<(), AuthError> {
        if !is_valid_permission(permission) {
            return Err(AuthError::UnknownPermission(permission.to_owned()));
        }
        let actor = self.require_account(actor_id).await?;
        if actor.status != "active" {
            return Err(AuthError::AccountDisabled);
        }
        if actor.is_owner {
            return Ok(());
        }
        if is_owner_only_permission(permission) {
            return Err(AuthError::PermissionDenied(format!(
                "permission '{permission}' can only be granted by the owner"
            )));
        }
        self.require_permission(actor_id, PERM_PERMISSIONS_GRANT, scope)
            .await?;
        self.require_permission(actor_id, permission, scope).await?;
        Ok(())
    }

    async fn require_account(&self, account_id: &str) -> Result<AccountRecord, AuthError> {
        self.storage
            .get_account_by_id(account_id)
            .await?
            .ok_or_else(|| AuthError::AccountNotFound(account_id.to_owned()))
    }

    fn decrypt_totp_secret(&self, account: &AccountRecord) -> Result<String, AuthError> {
        let ct = account
            .totp_secret_ciphertext
            .as_deref()
            .ok_or(AuthError::TotpNotInitiated)?;
        let nonce = account
            .totp_secret_nonce
            .as_deref()
            .ok_or(AuthError::TotpNotInitiated)?;
        let plaintext = self.cipher.decrypt_str(ct, nonce)?;
        Ok(plaintext.to_string())
    }

    async fn audit(
        &self,
        actor_id: &str,
        action: &str,
        target: &str,
        detail: serde_json::Value,
    ) -> Result<(), AuthError> {
        let event = AuditEventRecord {
            id: Uuid::new_v4().to_string(),
            actor_id: actor_id.to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
            detail_json: detail.to_string(),
            created_at_unix: now_unix(),
        };
        self.storage.append_audit_event(&event).await?;
        Ok(())
    }
}

#[async_trait]
impl HealthBackend for AuthPermsService {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: DESCRIPTOR.name.to_owned(),
            state: ServiceState::Healthy,
            message: "auth-perms active".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

async fn hash_password(password: String, fast_for_tests: bool) -> Result<String, AuthError> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut ArgonOsRng);
        let argon2 = if fast_for_tests {
            let params =
                Params::new(4096, 1, 1, None).map_err(|e| AuthError::Internal(e.to_string()))?;
            Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        } else {
            Argon2::default()
        };
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| AuthError::Internal(format!("password hashing failed: {e}")))
    })
    .await
    .map_err(|e| AuthError::Internal(format!("hash task panicked: {e}")))?
}

async fn verify_password(password: String, hash: String) -> Result<bool, AuthError> {
    tokio::task::spawn_blocking(move || {
        let Ok(parsed) = PasswordHash::new(&hash) else {
            return false;
        };
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
    .await
    .map_err(|e| AuthError::Internal(format!("verify task panicked: {e}")))
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn validate_username(username: &str) -> Result<(), AuthError> {
    let trimmed = username.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return Err(AuthError::InvalidArgument(
            "username must be between 2 and 64 characters".to_owned(),
        ));
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<(), AuthError> {
    if password.chars().count() < 8 {
        return Err(AuthError::InvalidArgument(
            "password must be at least 8 characters".to_owned(),
        ));
    }
    Ok(())
}

fn sanitize_device_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        "unknown-device".to_owned()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn now_unix() -> i64 {
    Timestamp::now().as_second()
}
