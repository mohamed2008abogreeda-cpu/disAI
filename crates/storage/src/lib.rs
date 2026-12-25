#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Storage port trait, domain records, AES-256-GCM secret encryption, and SQLite implementation.
//!
//! No crate outside `storage` depends on `sqlx` or SQLite specifics (PRD section 5.4).

pub mod secrets;
pub mod sqlite;

pub use secrets::{EncryptedBlob, SecretCipher, MASTER_KEY_ENV, MASTER_KEY_LEN, NONCE_LEN};
pub use sqlite::SqliteStorage;

use async_trait::async_trait;
use core_types::Scope;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by storage and cryptographic operations.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("record not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("missing master key environment variable '{0}'")]
    MissingMasterKey(String),

    #[error("invalid master key: {0}")]
    InvalidMasterKey(String),

    #[error("cryptographic failure: {0}")]
    Crypto(String),

    #[error("database error: {0}")]
    Database(String),
}

/// Persisted dashboard account record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub discord_link: Option<String>,
    pub totp_secret_ciphertext: Option<Vec<u8>>,
    pub totp_secret_nonce: Option<Vec<u8>>,
    pub totp_enabled: bool,
    pub is_owner: bool,
    pub status: String,
    pub failed_login_count: i64,
    pub locked_until_unix: Option<i64>,
    pub created_at_unix: i64,
}

/// Persisted authenticated session record (raw token is never stored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub account_id: String,
    pub token_hash: String,
    pub csrf_token: String,
    pub device_label: String,
    pub totp_verified: bool,
    pub created_at_unix: i64,
    pub last_seen_at_unix: i64,
    pub expires_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
}

/// Persisted single-use invite record (raw token is never stored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRecord {
    pub id: String,
    pub token_hash: String,
    pub preset_permissions_json: String,
    pub created_by: String,
    pub expires_at_unix: i64,
    pub used_at_unix: Option<i64>,
    pub used_by_account_id: Option<String>,
    pub created_at_unix: i64,
}

/// Persisted single-use password-reset record (raw token is never stored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordResetRecord {
    pub id: String,
    pub account_id: String,
    pub token_hash: String,
    pub created_by: String,
    pub expires_at_unix: i64,
    pub used_at_unix: Option<i64>,
    pub created_at_unix: i64,
}

/// Persisted scoped permission grant record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionGrantRecord {
    pub id: String,
    pub account_id: String,
    pub permission: String,
    pub scope: Scope,
    pub granted_by: String,
    pub created_at_unix: i64,
}

/// Persisted encrypted secret record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRecord {
    pub id: String,
    pub name: String,
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
    pub created_by: String,
    pub updated_at_unix: i64,
}

/// Metadata-only secret descriptor (never includes ciphertext or plaintext).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMetadata {
    pub id: String,
    pub name: String,
    pub created_by: String,
    pub updated_at_unix: i64,
}

/// Persisted scoped setting value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingValueRecord {
    pub key: String,
    pub scope: Scope,
    pub value_json: String,
    pub updated_by: String,
    pub updated_at_unix: i64,
}

/// Persisted setting mutation history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingHistoryRecord {
    pub id: String,
    pub key: String,
    pub scope: Scope,
    pub previous_value_json: Option<String>,
    pub new_value_json: Option<String>,
    pub updated_by: String,
    pub updated_at_unix: i64,
}

/// Append-only audit log entry (invariant I-7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEventRecord {
    pub id: String,
    pub actor_id: String,
    pub action: String,
    pub target: String,
    pub detail_json: String,
    pub created_at_unix: i64,
}

/// Query filters for listing audit log entries.
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub target: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

/// Structured event log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLogRecord {
    pub id: String,
    pub service: String,
    pub level: String,
    pub message: String,
    pub detail_json: String,
    pub source_guild_id: Option<String>,
    pub source_user_id: Option<String>,
    pub created_at_unix: i64,
}

/// Structured error log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorLogRecord {
    pub id: String,
    pub service: String,
    pub error_code: String,
    pub message: String,
    pub detail_json: String,
    pub source_guild_id: Option<String>,
    pub source_user_id: Option<String>,
    pub created_at_unix: i64,
}

/// Bot-directed conversation log entry (invariant I-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationLogRecord {
    pub id: String,
    pub bot_id: String,
    pub source_guild_id: String,
    pub channel_id: String,
    pub message_id: String,
    pub source_user_id: String,
    pub direction: String,
    pub content: String,
    pub is_dm: bool,
    pub deleted: bool,
    pub created_at_unix: i64,
}

/// Content-free usage aggregate counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageCounterRecord {
    pub bucket_date: String,
    pub source_guild_id: String,
    pub bot_id: String,
    pub metric: String,
    pub count: i64,
}

/// Tombstone recorded when a Discord message is deleted (invariant I-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TombstoneRecord {
    pub id: String,
    pub source_guild_id: String,
    pub channel_id: String,
    pub message_id: String,
    pub created_at_unix: i64,
}

/// Per-guild log retention configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildRetentionRecord {
    pub guild_id: String,
    pub retention_days: i64,
    pub updated_by: String,
    pub updated_at_unix: i64,
}

/// Per-guild shared/isolated memory policy (PRD section 7.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildMemoryPolicyRecord {
    pub guild_id: String,
    pub shared_memory_enabled: bool,
    pub updated_by: String,
    pub updated_at_unix: i64,
}

/// Persisted user profile card (PRD section 6 & 7.4).
///
/// Stores only the text description of the current avatar, never avatar history,
/// and never stores person-to-person messages (invariant I-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCardRecord {
    pub user_id: String,
    pub names_json: String,
    pub nicknames_json: String,
    pub address_as: Option<String>,
    pub dialect: Option<String>,
    pub style_notes_json: String,
    pub interests_json: String,
    pub relationship_notes: Option<String>,
    pub avatar_description: Option<String>,
    pub timezone: Option<String>,
    pub updated_at_unix: i64,
}

/// Persisted memory entry with strict provenance (`source_guild_id`, `source_user_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntryRecord {
    pub id: String,
    /// `"shared"` or `"guild_local"`.
    pub scope: String,
    pub bot_id: String,
    pub kind: String,
    pub text: String,
    pub normalized_text: String,
    pub search_tokens: String,
    pub pinned: bool,
    pub source_guild_id: String,
    pub source_user_id: String,
    /// `"pending"`, `"approved"`, or `"rejected"`.
    pub review_status: String,
    pub last_recalled_at_unix: Option<i64>,
    pub created_at_unix: i64,
}

/// Queued user deletion awaiting the next encrypted backup rotation (I-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPurgeQueueRecord {
    pub id: String,
    pub user_id: String,
    pub requested_at_unix: i64,
    pub processed_at_unix: Option<i64>,
}

/// Metadata for a single encrypted offsite backup run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRunRecord {
    pub id: String,
    pub remote_id: Option<String>,
    pub status: String,
    pub item_count: i64,
    pub purged_users_json: String,
    pub error_message: Option<String>,
    pub created_at_unix: i64,
}

/// Engine-agnostic persistence contract for Phase 1 services.
///
/// Notice that `audit_log` intentionally has no update or delete methods (invariant I-7).
#[async_trait]
pub trait StoragePort: Send + Sync {
    // --- Accounts ---
    async fn insert_account(&self, account: &AccountRecord) -> Result<(), StorageError>;
    async fn get_account_by_id(&self, id: &str) -> Result<Option<AccountRecord>, StorageError>;
    async fn get_account_by_username(
        &self,
        username: &str,
    ) -> Result<Option<AccountRecord>, StorageError>;
    async fn list_accounts(&self) -> Result<Vec<AccountRecord>, StorageError>;
    async fn has_owner_account(&self) -> Result<bool, StorageError>;
    async fn update_account_login_state(
        &self,
        account_id: &str,
        failed_login_count: i64,
        locked_until_unix: Option<i64>,
    ) -> Result<(), StorageError>;
    async fn update_account_password(
        &self,
        account_id: &str,
        password_hash: &str,
    ) -> Result<(), StorageError>;
    async fn update_account_totp(
        &self,
        account_id: &str,
        secret_ciphertext: &[u8],
        secret_nonce: &[u8],
        enabled: bool,
    ) -> Result<(), StorageError>;
    async fn update_account_discord_link(
        &self,
        account_id: &str,
        discord_user_id: Option<&str>,
    ) -> Result<(), StorageError>;
    async fn update_account_status(
        &self,
        account_id: &str,
        status: &str,
    ) -> Result<(), StorageError>;
    async fn delete_account(&self, account_id: &str) -> Result<bool, StorageError>;

    // --- Sessions ---
    async fn insert_session(&self, session: &SessionRecord) -> Result<(), StorageError>;
    async fn get_session_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<SessionRecord>, StorageError>;
    async fn list_sessions_for_account(
        &self,
        account_id: &str,
    ) -> Result<Vec<SessionRecord>, StorageError>;
    async fn touch_session(
        &self,
        session_id: &str,
        last_seen_at_unix: i64,
    ) -> Result<(), StorageError>;
    async fn revoke_session(
        &self,
        account_id: &str,
        session_id: &str,
        revoked_at_unix: i64,
    ) -> Result<bool, StorageError>;
    async fn revoke_all_sessions(
        &self,
        account_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64, StorageError>;

    // --- Invites ---
    async fn insert_invite(&self, invite: &InviteRecord) -> Result<(), StorageError>;
    async fn get_invite_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<InviteRecord>, StorageError>;
    async fn consume_invite(
        &self,
        invite_id: &str,
        used_at_unix: i64,
        used_by_account_id: &str,
    ) -> Result<bool, StorageError>;
    async fn delete_expired_invites(&self, now_unix: i64) -> Result<u64, StorageError>;

    // --- Password resets ---
    async fn insert_password_reset(&self, reset: &PasswordResetRecord) -> Result<(), StorageError>;
    async fn get_password_reset_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<PasswordResetRecord>, StorageError>;
    async fn consume_password_reset(
        &self,
        reset_id: &str,
        used_at_unix: i64,
    ) -> Result<bool, StorageError>;

    // --- Permission grants ---
    async fn insert_permission_grant(
        &self,
        grant: &PermissionGrantRecord,
    ) -> Result<(), StorageError>;
    async fn get_permission_grant(
        &self,
        grant_id: &str,
    ) -> Result<Option<PermissionGrantRecord>, StorageError>;
    async fn list_permission_grants_for_account(
        &self,
        account_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, StorageError>;
    async fn list_permission_grants_by_grantor(
        &self,
        grantor_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, StorageError>;
    async fn list_all_permission_grants(&self) -> Result<Vec<PermissionGrantRecord>, StorageError>;
    async fn delete_permission_grant(&self, grant_id: &str) -> Result<bool, StorageError>;
    async fn delete_permission_grants_by_grantor(
        &self,
        grantor_id: &str,
    ) -> Result<u64, StorageError>;

    // --- Secrets ---
    async fn upsert_secret(&self, secret: &SecretRecord) -> Result<(), StorageError>;
    async fn get_secret_by_name(&self, name: &str) -> Result<Option<SecretRecord>, StorageError>;
    async fn list_secret_metadata(&self) -> Result<Vec<SecretMetadata>, StorageError>;
    async fn delete_secret_by_name(&self, name: &str) -> Result<bool, StorageError>;

    // --- Settings ---
    async fn upsert_setting_value(&self, value: &SettingValueRecord) -> Result<(), StorageError>;
    async fn delete_setting_value(&self, key: &str, scope: &Scope) -> Result<bool, StorageError>;
    async fn list_setting_values(&self) -> Result<Vec<SettingValueRecord>, StorageError>;
    async fn insert_setting_history(
        &self,
        history: &SettingHistoryRecord,
    ) -> Result<(), StorageError>;
    async fn list_setting_history(
        &self,
        key_filter: Option<&str>,
    ) -> Result<Vec<SettingHistoryRecord>, StorageError>;

    // --- Append-only audit log ---
    async fn append_audit_event(&self, event: &AuditEventRecord) -> Result<(), StorageError>;
    async fn list_audit_events(
        &self,
        query: &AuditQuery,
    ) -> Result<Vec<AuditEventRecord>, StorageError>;

    // --- Logs, counters, tombstones, retention ---
    async fn insert_event_log(&self, entry: &EventLogRecord) -> Result<(), StorageError>;
    async fn list_event_logs(&self, limit: i64) -> Result<Vec<EventLogRecord>, StorageError>;
    async fn insert_error_log(&self, entry: &ErrorLogRecord) -> Result<(), StorageError>;
    async fn list_error_logs(&self, limit: i64) -> Result<Vec<ErrorLogRecord>, StorageError>;
    async fn insert_conversation_log(
        &self,
        entry: &ConversationLogRecord,
    ) -> Result<(), StorageError>;
    async fn list_conversation_logs(
        &self,
        guild_id: Option<&str>,
        channel_id: Option<&str>,
        include_dm_content: bool,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, StorageError>;
    async fn purge_conversation_message(
        &self,
        guild_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<u64, StorageError>;
    async fn purge_conversations_before(
        &self,
        guild_id: &str,
        cutoff_unix: i64,
    ) -> Result<u64, StorageError>;
    async fn list_distinct_conversation_guilds(&self) -> Result<Vec<String>, StorageError>;
    async fn increment_usage_counter(
        &self,
        bucket_date: &str,
        source_guild_id: &str,
        bot_id: &str,
        metric: &str,
        delta: i64,
    ) -> Result<(), StorageError>;
    async fn list_usage_counters(
        &self,
        guild_id: Option<&str>,
    ) -> Result<Vec<UsageCounterRecord>, StorageError>;
    async fn insert_tombstone(&self, tombstone: &TombstoneRecord) -> Result<(), StorageError>;
    async fn list_tombstones(
        &self,
        guild_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TombstoneRecord>, StorageError>;
    async fn upsert_guild_retention(
        &self,
        record: &GuildRetentionRecord,
    ) -> Result<(), StorageError>;
    async fn get_guild_retention(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildRetentionRecord>, StorageError>;
    async fn list_guild_retentions(&self) -> Result<Vec<GuildRetentionRecord>, StorageError>;
    async fn purge_user_conversations(&self, user_id: &str) -> Result<u64, StorageError>;
    async fn list_user_conversations(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, StorageError>;

    // --- Memory, profiles, isolation, and backups (Phase 4) ---
    async fn upsert_guild_memory_policy(
        &self,
        policy: &GuildMemoryPolicyRecord,
    ) -> Result<(), StorageError>;
    async fn get_guild_memory_policy(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildMemoryPolicyRecord>, StorageError>;
    async fn list_guild_memory_policies(
        &self,
    ) -> Result<Vec<GuildMemoryPolicyRecord>, StorageError>;

    async fn upsert_profile_card(&self, profile: &ProfileCardRecord) -> Result<(), StorageError>;
    async fn get_profile_card(
        &self,
        user_id: &str,
    ) -> Result<Option<ProfileCardRecord>, StorageError>;
    async fn list_profile_cards(&self, limit: i64) -> Result<Vec<ProfileCardRecord>, StorageError>;
    async fn delete_profile_card(&self, user_id: &str) -> Result<bool, StorageError>;

    async fn upsert_memory_entry(&self, entry: &MemoryEntryRecord) -> Result<(), StorageError>;
    async fn get_memory_entry(&self, id: &str) -> Result<Option<MemoryEntryRecord>, StorageError>;
    async fn list_memory_entries(
        &self,
        review_status: Option<&str>,
        scope: Option<&str>,
        guild_id: Option<&str>,
        user_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MemoryEntryRecord>, StorageError>;
    async fn update_memory_review_status(
        &self,
        id: &str,
        review_status: &str,
    ) -> Result<bool, StorageError>;
    async fn update_memory_pinned(&self, id: &str, pinned: bool) -> Result<bool, StorageError>;
    async fn touch_memory_recalled(
        &self,
        id: &str,
        recalled_at_unix: i64,
    ) -> Result<(), StorageError>;
    async fn delete_memory_entry(&self, id: &str) -> Result<bool, StorageError>;
    async fn delete_memories_for_user(&self, user_id: &str) -> Result<u64, StorageError>;
    async fn isolate_guild_memories(
        &self,
        guild_id: &str,
        keep_local: bool,
    ) -> Result<u64, StorageError>;

    async fn enqueue_backup_purge(&self, item: &BackupPurgeQueueRecord)
        -> Result<(), StorageError>;
    async fn list_pending_backup_purges(&self)
        -> Result<Vec<BackupPurgeQueueRecord>, StorageError>;
    async fn mark_backup_purges_processed(
        &self,
        ids: &[String],
        processed_at_unix: i64,
    ) -> Result<u64, StorageError>;
    /// Lists all user IDs with a persistent `/forget-me` tombstone, ordered oldest first.
    ///
    /// Used by backup creation and restore to enforce invariant I-14 so forgotten users
    /// are never re-exported or resurrected even after purge rotation completes.
    async fn list_forgotten_user_ids(&self) -> Result<Vec<String>, StorageError>;
    async fn insert_backup_run(&self, run: &BackupRunRecord) -> Result<(), StorageError>;
    async fn list_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRecord>, StorageError>;

    async fn save_persona_version(&self, record: &PersonaVersionRecord)
        -> Result<(), StorageError>;
    async fn list_persona_versions(
        &self,
        bot_id: &str,
    ) -> Result<Vec<PersonaVersionRecord>, StorageError>;
}

/// Persisted versioned snapshot of a bot's fixed persona configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaVersionRecord {
    pub bot_id: String,
    pub version: i64,
    pub updated_by: String,
    pub config_json: String,
    pub created_at_unix: i64,
}

/// Converts a [`Scope`] into `(scope_type, scope_id)` strings for persistence.
#[must_use]
pub fn scope_to_parts(scope: &Scope) -> (&'static str, String) {
    match scope {
        Scope::Global => ("global", String::new()),
        Scope::Bot(id) => ("bot", id.clone()),
        Scope::Server(id) => ("server", id.clone()),
        Scope::User(id) => ("user", id.clone()),
    }
}

/// Reconstructs a [`Scope`] from stored `(scope_type, scope_id)` strings.
pub fn scope_from_parts(scope_type: &str, scope_id: &str) -> Result<Scope, StorageError> {
    match scope_type {
        "global" => Ok(Scope::Global),
        "bot" => Ok(Scope::Bot(scope_id.to_owned())),
        "server" => Ok(Scope::Server(scope_id.to_owned())),
        "user" => Ok(Scope::User(scope_id.to_owned())),
        other => Err(StorageError::Database(format!(
            "unknown scope_type '{other}' in database"
        ))),
    }
}
