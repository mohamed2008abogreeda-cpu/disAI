#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Memory, user profile cards, per-server isolation, Arabic-normalized recall,
//! `/forget-me` deletion, and client-side encrypted Google Drive backups (PRD section 7.4).

pub mod backup;
pub mod search;
pub mod secret_filter;

pub use backup::{
    ArchiveStore, BackupCipher, BackupRemoteMeta, BackupSnapshot, GoogleDriveArchiveStore,
    InMemoryDriveFake, BACKUP_KEY_ENV,
};
pub use search::{build_search_tokens, score_memory_match};
pub use secret_filter::detect_sensitive_secret;

use arabic_text::normalize_for_matching;
use async_trait::async_trait;
use core_types::{Scope, ServiceDescriptor, ServiceHealth, ServiceState};
use jiff::Timestamp;
use llm_router::{ChatMessage, ChatRole, LlmRequest, LlmRouter, ModelSlot, RequestPriority};
use logs_audit::{LogsAuditService, LogsError, NewErrorEntry};
use serde::{Deserialize, Serialize};
use service_api::{
    ForgetMeRes, GuildIsolationRes, HealthBackend, MemoryBackend, MemoryDto, ProfileDto, RecallReq,
    RememberReq, ServiceError, StaticHealthBackend,
};
use settings::{SettingLookup, SettingValue, SettingsError, SettingsRegistry};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, RwLock};
use storage::{
    BackupPurgeQueueRecord, BackupRunRecord, ConversationLogRecord, GuildMemoryPolicyRecord,
    MemoryEntryRecord, ProfileCardRecord, StorageError, StoragePort,
};
use thiserror::Error;
use uuid::Uuid;

/// Static module descriptor for `memory`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "memory",
    summary: "Shared/isolated memory archive, user profile cards, and encrypted backups",
    settings_group: "memory",
};

/// Returns a Phase 0 compatibility health stub backend for `memory`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Errors returned by [`MemoryService`].
#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("sensitive secret rejected ({0}): never stored in memory or profiles")]
    SecretRejected(&'static str),

    #[error("provenance mismatch: {0}")]
    ProvenanceMismatch(String),

    #[error("backup error: {0}")]
    Backup(String),

    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("logs error: {0}")]
    Logs(#[from] LogsError),

    #[error("settings error: {0}")]
    Settings(#[from] SettingsError),

    #[error("internal lock poisoned")]
    LockPoisoned,
}

impl From<MemoryError> for ServiceError {
    fn from(err: MemoryError) -> Self {
        match err {
            MemoryError::NotFound(msg) => Self::NotFound(msg),
            MemoryError::InvalidArgument(msg) | MemoryError::ProvenanceMismatch(msg) => {
                Self::InvalidArgument(msg)
            }
            MemoryError::SecretRejected(cat) => {
                Self::InvalidArgument(format!("sensitive secret rejected: {cat}"))
            }
            MemoryError::Backup(msg) => Self::Internal(msg),
            MemoryError::Storage(e) => Self::Internal(e.to_string()),
            MemoryError::Logs(e) => Self::Internal(e.to_string()),
            MemoryError::Settings(e) => Self::Internal(e.to_string()),
            MemoryError::LockPoisoned => Self::Internal("memory lock poisoned".to_owned()),
        }
    }
}

/// Scope of a stored memory record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Shared,
    GuildLocal,
}

impl MemoryScope {
    /// Returns the canonical database string for this scope.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::GuildLocal => "guild_local",
        }
    }

    /// Parses a scope string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shared" => Some(Self::Shared),
            "guild_local" => Some(Self::GuildLocal),
            _ => None,
        }
    }
}

/// Domain category of a memory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Fact,
    Preference,
    Event,
    GuildLocal,
    Note,
}

impl MemoryKind {
    /// Returns the canonical lowercase kind string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Preference => "preference",
            Self::Event => "event",
            Self::GuildLocal => "guild_local",
            Self::Note => "note",
        }
    }

    /// Parses a memory kind string, defaulting to `None` when unknown.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fact" => Some(Self::Fact),
            "preference" => Some(Self::Preference),
            "event" => Some(Self::Event),
            "guild_local" => Some(Self::GuildLocal),
            "note" => Some(Self::Note),
            _ => None,
        }
    }
}

/// Review status of an extracted or manual memory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Approved,
    Rejected,
}

impl ReviewStatus {
    /// Returns the canonical lowercase status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

/// Input payload for storing a manual memory (`remember`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberInput {
    pub bot_id: String,
    pub source_guild_id: String,
    pub source_user_id: String,
    pub kind: MemoryKind,
    pub text: String,
    pub pinned: bool,
    pub guild_local_only: bool,
    pub actor_id: String,
}

/// Input payload for automatic memory extraction from a bot-directed turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractTurnInput {
    pub bot_id: String,
    pub source_guild_id: String,
    pub source_user_id: String,
    pub user_message: String,
    pub assistant_reply: String,
}

/// Query payload for Arabic-normalized memory recall.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallQuery {
    pub guild_id: String,
    pub user_id: Option<String>,
    pub bot_id: Option<String>,
    pub query: String,
    pub limit: usize,
}

/// Structured user profile card (PRD section 6 & 7.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCard {
    pub user_id: String,
    pub names: Vec<String>,
    pub nicknames: Vec<String>,
    pub address_as: Option<String>,
    pub dialect: Option<String>,
    pub style_notes: Vec<String>,
    pub interests: Vec<String>,
    pub relationship_notes: Option<String>,
    pub avatar_description: Option<String>,
    pub timezone: Option<String>,
    pub updated_at_unix: i64,
}

impl ProfileCard {
    /// Creates an empty profile card for `user_id`.
    #[must_use]
    pub fn empty(user_id: impl Into<String>) -> Self {
        Self {
            user_id: user_id.into(),
            names: Vec::new(),
            nicknames: Vec::new(),
            address_as: None,
            dialect: None,
            style_notes: Vec::new(),
            interests: Vec::new(),
            relationship_notes: None,
            avatar_description: None,
            timezone: None,
            updated_at_unix: now_unix(),
        }
    }

    /// Formats a concise prompt snippet for the speaker.
    #[must_use]
    pub fn to_prompt_snippet(&self) -> String {
        let mut parts = Vec::new();
        if let Some(addr) = &self.address_as {
            parts.push(format!("Address as: {addr}"));
        } else if let Some(first_name) = self.names.first() {
            parts.push(format!("Name: {first_name}"));
        }
        if !self.nicknames.is_empty() {
            parts.push(format!("Nicknames: {}", self.nicknames.join(", ")));
        }
        if let Some(dialect) = &self.dialect {
            parts.push(format!("Preferred dialect: {dialect}"));
        }
        if !self.interests.is_empty() {
            parts.push(format!("Interests: {}", self.interests.join(", ")));
        }
        if let Some(tz) = &self.timezone {
            parts.push(format!("Timezone: {tz}"));
        }
        if let Some(rel) = &self.relationship_notes {
            parts.push(format!("Relationship: {rel}"));
        }
        parts.join(" | ")
    }
}

/// Result of `/profile export` (PRD section 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDataExport {
    pub user_id: String,
    pub exported_at_unix: i64,
    pub profile: Option<ProfileCard>,
    pub memories: Vec<MemoryEntryRecord>,
    pub conversations: Vec<ConversationLogRecord>,
}

/// Prompt context bundle retrieved by the orchestrator for a single turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnMemoryContext {
    pub speaker_profile_snippet: Option<String>,
    pub style_notes: Vec<String>,
    pub relevant_memories: Vec<String>,
}

/// Outcome of creating an encrypted offsite backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupCreateOutcome {
    pub run: BackupRunRecord,
    pub rotated_remote_ids: Vec<String>,
}

/// Outcome of restoring an encrypted offsite backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRestoreOutcome {
    pub remote_id: String,
    pub restored_memories: usize,
    pub restored_profiles: usize,
    pub restored_guild_policies: usize,
    pub skipped_purged_users: usize,
}

/// Core `memory` service managing shared/isolated memories, review queue,
/// provenance-safe consolidation, profile cards, `/forget-me`, and encrypted backups.
#[derive(Clone)]
pub struct MemoryService {
    storage: Arc<dyn StoragePort>,
    logs: Arc<LogsAuditService>,
    settings: Arc<SettingsRegistry>,
    archive_store: Arc<dyn ArchiveStore>,
    backup_cipher: BackupCipher,
    router: Option<LlmRouter>,
    secrets_to_redact: Arc<RwLock<Vec<String>>>,
}

impl MemoryService {
    /// Creates a new [`MemoryService`] backed by the provided ports.
    #[must_use]
    pub fn new(
        storage: Arc<dyn StoragePort>,
        logs: Arc<LogsAuditService>,
        settings: Arc<SettingsRegistry>,
        archive_store: Arc<dyn ArchiveStore>,
        backup_cipher: BackupCipher,
    ) -> Self {
        Self {
            storage,
            logs,
            settings,
            archive_store,
            backup_cipher,
            router: None,
            secrets_to_redact: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Attaches an [`LlmRouter`] for model-assisted memory extraction (`ModelSlot::MemoryExtraction`).
    #[must_use]
    pub fn with_llm_router(mut self, router: LlmRouter) -> Self {
        self.router = Some(router);
        self
    }

    /// Configures extra runtime secrets that must never be extracted or stored (I-5).
    pub fn set_secrets_to_redact(&self, secrets: Vec<String>) -> Result<(), MemoryError> {
        let mut guard = self
            .secrets_to_redact
            .write()
            .map_err(|_| MemoryError::LockPoisoned)?;
        *guard = secrets;
        Ok(())
    }

    fn secret_refs(&self) -> Result<Vec<String>, MemoryError> {
        let guard = self
            .secrets_to_redact
            .read()
            .map_err(|_| MemoryError::LockPoisoned)?;
        Ok(guard.clone())
    }

    fn check_text_safe(&self, text: &str) -> Result<(), MemoryError> {
        let extra = self.secret_refs()?;
        let refs: Vec<&str> = extra.iter().map(String::as_str).collect();
        if let Some(cat) = detect_sensitive_secret(text, &refs) {
            return Err(MemoryError::SecretRejected(cat));
        }
        Ok(())
    }

    /// Returns `true` when `guild_id` participates in shared cross-server memory.
    pub async fn is_guild_shared(&self, guild_id: &str) -> Result<bool, MemoryError> {
        if let Some(policy) = self.storage.get_guild_memory_policy(guild_id).await? {
            return Ok(policy.shared_memory_enabled);
        }
        let lookup = SettingLookup {
            user_id: None,
            server_id: Some(guild_id.to_owned()),
            bot_id: None,
        };
        let resolved = self.settings.resolve("memory.shared_enabled", &lookup)?;
        Ok(matches!(resolved.value, SettingValue::Bool(true)))
    }

    /// Switches `guild_id` between shared and isolated memory modes (PRD section 7.4).
    ///
    /// When switching to isolated mode (`isolated = true`), all earlier `shared` entries
    /// originating from `guild_id` are deleted from shared memory (or converted to
    /// `guild_local` if `keep_local` is `true`).
    pub async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, MemoryError> {
        let trimmed_guild = guild_id.trim();
        if trimmed_guild.is_empty() {
            return Err(MemoryError::InvalidArgument(
                "guild_id must not be empty".to_owned(),
            ));
        }
        let shared_enabled = !isolated;
        let affected_entries = if isolated {
            self.storage
                .isolate_guild_memories(trimmed_guild, keep_local)
                .await?
        } else {
            0
        };

        let policy = GuildMemoryPolicyRecord {
            guild_id: trimmed_guild.to_owned(),
            shared_memory_enabled: shared_enabled,
            updated_by: actor_id.to_owned(),
            updated_at_unix: now_unix(),
        };
        self.storage.upsert_guild_memory_policy(&policy).await?;
        self.settings
            .set_persisted(
                self.storage.as_ref(),
                "memory.shared_enabled",
                Scope::Server(trimmed_guild.to_owned()),
                SettingValue::Bool(shared_enabled),
                actor_id.to_owned(),
            )
            .await?;

        let detail = serde_json::json!({
            "isolated": isolated,
            "keep_local": keep_local,
            "affected_entries": affected_entries,
        })
        .to_string();
        let action = if isolated {
            "memory.guild.isolate"
        } else {
            "memory.guild.share"
        };
        self.logs
            .append_audit(actor_id, action, trimmed_guild, &detail, &[])
            .await?;

        Ok(GuildIsolationRes {
            guild_id: trimmed_guild.to_owned(),
            shared_memory_enabled: shared_enabled,
            affected_entries,
        })
    }

    /// Lists all persisted guild isolation policies.
    pub async fn list_guild_policies(&self) -> Result<Vec<GuildMemoryPolicyRecord>, MemoryError> {
        Ok(self.storage.list_guild_memory_policies().await?)
    }

    /// Manually stores an approved memory entry with strict provenance and secret checks.
    pub async fn remember(&self, input: RememberInput) -> Result<MemoryEntryRecord, MemoryError> {
        let text = input.text.trim();
        if text.is_empty() {
            return Err(MemoryError::InvalidArgument(
                "memory text must not be empty".to_owned(),
            ));
        }
        if input.source_guild_id.trim().is_empty() || input.source_user_id.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "memory provenance requires source_guild_id and source_user_id".to_owned(),
            ));
        }
        self.check_text_safe(text)?;

        let shared_allowed = self.is_guild_shared(&input.source_guild_id).await?;
        let scope =
            if !shared_allowed || input.guild_local_only || input.kind == MemoryKind::GuildLocal {
                MemoryScope::GuildLocal
            } else {
                MemoryScope::Shared
            };

        let entry = MemoryEntryRecord {
            id: Uuid::new_v4().to_string(),
            scope: scope.as_str().to_owned(),
            bot_id: input.bot_id,
            kind: input.kind.as_str().to_owned(),
            text: text.to_owned(),
            normalized_text: normalize_for_matching(text),
            search_tokens: build_search_tokens(text),
            pinned: input.pinned,
            source_guild_id: input.source_guild_id.clone(),
            source_user_id: input.source_user_id.clone(),
            review_status: ReviewStatus::Approved.as_str().to_owned(),
            last_recalled_at_unix: None,
            created_at_unix: now_unix(),
        };
        self.storage.upsert_memory_entry(&entry).await?;

        let detail = serde_json::json!({
            "memory_id": entry.id,
            "scope": entry.scope,
            "kind": entry.kind,
            "source_guild_id": entry.source_guild_id,
            "source_user_id": entry.source_user_id,
        })
        .to_string();
        self.logs
            .append_audit(&input.actor_id, "memory.remember", &entry.id, &detail, &[])
            .await?;

        Ok(entry)
    }

    /// Runs automatic extraction on a bot-directed turn, sending safe candidates to the
    /// review queue (or auto-approving if `memory.auto_extract_review` is `false`).
    ///
    /// Any input or extracted candidate containing secrets, card numbers, or IDs is skipped.
    pub async fn extract_from_turn(
        &self,
        input: ExtractTurnInput,
    ) -> Result<Vec<MemoryEntryRecord>, MemoryError> {
        let lookup = SettingLookup {
            user_id: Some(input.source_user_id.clone()),
            server_id: Some(input.source_guild_id.clone()),
            bot_id: Some(input.bot_id.clone()),
        };
        let enabled = matches!(
            self.settings
                .resolve("memory.auto_extract_enabled", &lookup)?
                .value,
            SettingValue::Bool(true)
        );
        if !enabled {
            return Ok(Vec::new());
        }

        // Never run extraction on raw messages containing secrets/IDs/cards.
        if self.check_text_safe(&input.user_message).is_err() {
            return Ok(Vec::new());
        }

        let review_required = matches!(
            self.settings
                .resolve("memory.auto_extract_review", &lookup)?
                .value,
            SettingValue::Bool(true)
        );
        let review_status = if review_required {
            ReviewStatus::Pending
        } else {
            ReviewStatus::Approved
        };

        let candidates = self.extract_candidates(&input).await;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let shared_allowed = self.is_guild_shared(&input.source_guild_id).await?;
        let now = now_unix();
        let mut created = Vec::new();

        for (kind, raw_fact) in candidates {
            let fact = raw_fact.trim();
            if fact.is_empty() || self.check_text_safe(fact).is_err() {
                continue;
            }
            let scope = if !shared_allowed || kind == MemoryKind::GuildLocal {
                MemoryScope::GuildLocal
            } else {
                MemoryScope::Shared
            };
            let entry = MemoryEntryRecord {
                id: Uuid::new_v4().to_string(),
                scope: scope.as_str().to_owned(),
                bot_id: input.bot_id.clone(),
                kind: kind.as_str().to_owned(),
                text: fact.to_owned(),
                normalized_text: normalize_for_matching(fact),
                search_tokens: build_search_tokens(fact),
                pinned: false,
                source_guild_id: input.source_guild_id.clone(),
                source_user_id: input.source_user_id.clone(),
                review_status: review_status.as_str().to_owned(),
                last_recalled_at_unix: None,
                created_at_unix: now,
            };
            self.storage.upsert_memory_entry(&entry).await?;
            created.push(entry);
        }

        Ok(created)
    }

    async fn extract_candidates(&self, input: &ExtractTurnInput) -> Vec<(MemoryKind, String)> {
        if let Some(router) = &self.router {
            if router
                .get_effective_chain(
                    &core_types::BotId::new(&input.bot_id),
                    ModelSlot::MemoryExtraction,
                )
                .is_ok_and(|c| !c.is_empty())
            {
                let req = LlmRequest {
                    bot_id: core_types::BotId::new(&input.bot_id),
                    guild_id: Some(core_types::GuildId::new(&input.source_guild_id)),
                    slot: ModelSlot::MemoryExtraction,
                    priority: RequestPriority::Background,
                    messages: vec![
                        ChatMessage {
                            role: ChatRole::System,
                            content: "Extract non-sensitive user facts/preferences as JSON array of {\"kind\":\"fact|preference|event|guild_local\",\"text\":\"...\"}. Never extract passwords, tokens, card numbers, or IDs. Return [] if none.".to_owned(),
                        },
                        ChatMessage {
                            role: ChatRole::User,
                            content: input.user_message.clone(),
                        },
                    ],
                    max_tokens: 256,
                    temperature: 0.0,
                    estimated_prompt_tokens: 120,
                };
                if let Ok(resp) = router.route(&req).await {
                    if let Some(parsed) = parse_llm_extraction(&resp.content) {
                        return parsed;
                    }
                }
            }
        }
        extract_heuristic_candidates(&input.user_message)
    }

    /// Lists memory items awaiting review (`review_status = 'pending'`).
    pub async fn list_review_queue(
        &self,
        guild_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MemoryEntryRecord>, MemoryError> {
        Ok(self
            .storage
            .list_memory_entries(
                Some(ReviewStatus::Pending.as_str()),
                None,
                guild_id,
                None,
                limit,
            )
            .await?)
    }

    /// Approves or rejects a pending memory item and writes an audit event.
    pub async fn review_memory(
        &self,
        id: &str,
        approve: bool,
        actor_id: &str,
    ) -> Result<MemoryEntryRecord, MemoryError> {
        let existing = self
            .storage
            .get_memory_entry(id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))?;
        if approve {
            self.check_text_safe(&existing.text)?;
        }
        let next_status = if approve {
            ReviewStatus::Approved
        } else {
            ReviewStatus::Rejected
        };
        self.storage
            .update_memory_review_status(id, next_status.as_str())
            .await?;

        let action = if approve {
            "memory.review.approve"
        } else {
            "memory.review.reject"
        };
        let detail = serde_json::json!({
            "memory_id": id,
            "source_guild_id": existing.source_guild_id,
            "source_user_id": existing.source_user_id,
        })
        .to_string();
        self.logs
            .append_audit(actor_id, action, id, &detail, &[])
            .await?;

        self.storage
            .get_memory_entry(id)
            .await?
            .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))
    }

    /// Deletes a specific memory entry by ID (audited).
    pub async fn delete_memory(&self, id: &str, actor_id: &str) -> Result<bool, MemoryError> {
        let deleted = self.storage.delete_memory_entry(id).await?;
        if deleted {
            self.logs
                .append_audit(actor_id, "memory.delete", id, "{}", &[])
                .await?;
        }
        Ok(deleted)
    }

    /// Merges multiple memory records into one consolidated record **only** when every
    /// record shares the exact same `(scope, source_guild_id, source_user_id)` provenance.
    pub async fn consolidate_memories(
        &self,
        entry_ids: &[String],
        consolidated_text: &str,
        actor_id: &str,
    ) -> Result<MemoryEntryRecord, MemoryError> {
        if entry_ids.len() < 2 {
            return Err(MemoryError::InvalidArgument(
                "consolidation requires at least two memory entries".to_owned(),
            ));
        }
        let trimmed = consolidated_text.trim();
        if trimmed.is_empty() {
            return Err(MemoryError::InvalidArgument(
                "consolidated text must not be empty".to_owned(),
            ));
        }
        self.check_text_safe(trimmed)?;

        let mut records = Vec::with_capacity(entry_ids.len());
        for id in entry_ids {
            let rec = self
                .storage
                .get_memory_entry(id)
                .await?
                .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))?;
            records.push(rec);
        }

        let first = &records[0];
        for other in &records[1..] {
            if other.scope != first.scope
                || other.source_guild_id != first.source_guild_id
                || other.source_user_id != first.source_user_id
            {
                return Err(MemoryError::ProvenanceMismatch(
                    "cannot merge memories with different scope, source_guild_id, or source_user_id"
                        .to_owned(),
                ));
            }
        }

        let merged = MemoryEntryRecord {
            id: Uuid::new_v4().to_string(),
            scope: first.scope.clone(),
            bot_id: first.bot_id.clone(),
            kind: first.kind.clone(),
            text: trimmed.to_owned(),
            normalized_text: normalize_for_matching(trimmed),
            search_tokens: build_search_tokens(trimmed),
            pinned: records.iter().any(|r| r.pinned),
            source_guild_id: first.source_guild_id.clone(),
            source_user_id: first.source_user_id.clone(),
            review_status: ReviewStatus::Approved.as_str().to_owned(),
            last_recalled_at_unix: None,
            created_at_unix: now_unix(),
        };

        for old in &records {
            self.storage.delete_memory_entry(&old.id).await?;
        }
        self.storage.upsert_memory_entry(&merged).await?;

        let detail = serde_json::json!({
            "merged_ids": entry_ids,
            "new_id": merged.id,
            "source_guild_id": merged.source_guild_id,
            "source_user_id": merged.source_user_id,
        })
        .to_string();
        self.logs
            .append_audit(actor_id, "memory.consolidate", &merged.id, &detail, &[])
            .await?;

        Ok(merged)
    }

    /// Deduplicates identical normalized approved entries strictly within the same
    /// `(scope, source_guild_id, source_user_id)` group so different sources never merge.
    pub async fn deduplicate_preserving_provenance(
        &self,
        actor_id: &str,
    ) -> Result<usize, MemoryError> {
        let entries = self
            .storage
            .list_memory_entries(
                Some(ReviewStatus::Approved.as_str()),
                None,
                None,
                None,
                5_000,
            )
            .await?;

        type ProvenanceKey = (String, String, String, String);
        let mut seen: BTreeMap<ProvenanceKey, String> = BTreeMap::new();
        let mut removed = 0usize;

        for entry in entries {
            let key = (
                entry.scope.clone(),
                entry.source_guild_id.clone(),
                entry.source_user_id.clone(),
                entry.normalized_text.clone(),
            );
            if let std::collections::btree_map::Entry::Vacant(e) = seen.entry(key) {
                e.insert(entry.id);
            } else if self.storage.delete_memory_entry(&entry.id).await? {
                removed += 1;
            }
        }

        if removed > 0 {
            let detail = serde_json::json!({ "removed_duplicates": removed }).to_string();
            self.logs
                .append_audit(actor_id, "memory.deduplicate", "all", &detail, &[])
                .await?;
        }
        Ok(removed)
    }

    /// Searches approved memories accessible to `guild_id` using Arabic normalization.
    ///
    /// Isolated guilds only read `guild_local` memories belonging to `guild_id` and
    /// never read `shared` memories.
    pub async fn recall(&self, query: RecallQuery) -> Result<Vec<MemoryEntryRecord>, MemoryError> {
        if query.guild_id.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "guild_id must not be empty".to_owned(),
            ));
        }
        let shared_allowed = self.is_guild_shared(&query.guild_id).await?;
        let mut candidates = Vec::new();

        if shared_allowed {
            let shared = self
                .storage
                .list_memory_entries(
                    Some(ReviewStatus::Approved.as_str()),
                    Some(MemoryScope::Shared.as_str()),
                    None,
                    query.user_id.as_deref(),
                    1_000,
                )
                .await?;
            candidates.extend(shared);
        }

        let local = self
            .storage
            .list_memory_entries(
                Some(ReviewStatus::Approved.as_str()),
                Some(MemoryScope::GuildLocal.as_str()),
                Some(&query.guild_id),
                query.user_id.as_deref(),
                1_000,
            )
            .await?;
        candidates.extend(local);

        if let Some(bot_id) = &query.bot_id {
            candidates.retain(|e| e.bot_id == *bot_id || e.bot_id.is_empty());
        }

        let mut scored: Vec<(usize, MemoryEntryRecord)> = candidates
            .into_iter()
            .filter_map(|entry| {
                score_memory_match(
                    &entry.text,
                    &entry.normalized_text,
                    &entry.search_tokens,
                    &query.query,
                    entry.pinned,
                )
                .map(|score| (score, entry))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.pinned.cmp(&a.1.pinned))
                .then_with(|| b.1.created_at_unix.cmp(&a.1.created_at_unix))
        });

        let limit = if query.limit == 0 { 5 } else { query.limit };
        let now = now_unix();
        let mut results = Vec::with_capacity(limit.min(scored.len()));
        for (_, mut item) in scored.into_iter().take(limit) {
            self.storage.touch_memory_recalled(&item.id, now).await?;
            item.last_recalled_at_unix = Some(now);
            results.push(item);
        }
        Ok(results)
    }

    /// Builds the tiered prompt context (speaker profile + core/recalled memories) for `TurnEngine`.
    pub async fn build_prompt_context(
        &self,
        bot_id: &str,
        guild_id: &str,
        user_id: &str,
        user_message: &str,
    ) -> Result<TurnMemoryContext, MemoryError> {
        let lookup = SettingLookup {
            user_id: Some(user_id.to_owned()),
            server_id: Some(guild_id.to_owned()),
            bot_id: Some(bot_id.to_owned()),
        };
        let core_limit = match self.settings.resolve("memory.core_limit", &lookup)?.value {
            SettingValue::Int(v) if v > 0 => usize::try_from(v).unwrap_or(5),
            _ => 5,
        };
        let recall_limit = match self.settings.resolve("memory.recall_limit", &lookup)?.value {
            SettingValue::Int(v) if v > 0 => usize::try_from(v).unwrap_or(5),
            _ => 5,
        };

        let profile = self.get_profile(user_id).await?;
        let (speaker_profile_snippet, style_notes) = match profile {
            Some(card) => {
                let snippet = card.to_prompt_snippet();
                let snippet_opt = (!snippet.is_empty()).then_some(snippet);
                (snippet_opt, card.style_notes)
            }
            None => (None, Vec::new()),
        };

        let mut seen_ids = HashSet::new();
        let mut relevant_memories = Vec::new();

        // 1. Speaker's core (pinned/recent) memories within allowed scopes.
        let speaker_core = self
            .recall(RecallQuery {
                guild_id: guild_id.to_owned(),
                user_id: Some(user_id.to_owned()),
                bot_id: None,
                query: String::new(),
                limit: core_limit,
            })
            .await?;
        for mem in speaker_core {
            if seen_ids.insert(mem.id.clone()) {
                relevant_memories.push(mem.text);
            }
        }

        // 2. Query-recalled archive memories matching the user message.
        if !user_message.trim().is_empty() {
            let recalled = self
                .recall(RecallQuery {
                    guild_id: guild_id.to_owned(),
                    user_id: None,
                    bot_id: None,
                    query: user_message.to_owned(),
                    limit: recall_limit,
                })
                .await?;
            for mem in recalled {
                if seen_ids.insert(mem.id.clone()) {
                    relevant_memories.push(mem.text);
                }
            }
        }

        Ok(TurnMemoryContext {
            speaker_profile_snippet,
            style_notes,
            relevant_memories,
        })
    }

    /// Retrieves a user's profile card, if present.
    pub async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileCard>, MemoryError> {
        let rec = self.storage.get_profile_card(user_id).await?;
        rec.map(record_to_profile).transpose()
    }

    /// Lists stored profile cards.
    pub async fn list_profiles(&self, limit: i64) -> Result<Vec<ProfileCard>, MemoryError> {
        let rows = self.storage.list_profile_cards(limit).await?;
        rows.into_iter().map(record_to_profile).collect()
    }

    /// Creates or updates a user's profile card after validating against secrets.
    pub async fn upsert_profile(
        &self,
        mut card: ProfileCard,
        actor_id: &str,
    ) -> Result<ProfileCard, MemoryError> {
        if card.user_id.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "profile user_id must not be empty".to_owned(),
            ));
        }
        validate_profile_safe(self, &card)?;
        card.updated_at_unix = now_unix();

        let rec = profile_to_record(&card)?;
        self.storage.upsert_profile_card(&rec).await?;
        self.logs
            .append_audit(actor_id, "memory.profile.upsert", &card.user_id, "{}", &[])
            .await?;
        Ok(card)
    }

    /// Deletes a user's profile card (`/profile delete`).
    pub async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, MemoryError> {
        let deleted = self.storage.delete_profile_card(user_id).await?;
        if deleted {
            self.logs
                .append_audit(actor_id, "memory.profile.delete", user_id, "{}", &[])
                .await?;
        }
        Ok(deleted)
    }

    /// Exports all data held for `user_id` (`/profile export`, PRD section 9).
    pub async fn export_user_data(
        &self,
        user_id: &str,
        actor_id: &str,
    ) -> Result<UserDataExport, MemoryError> {
        let profile = self.get_profile(user_id).await?;
        let memories = self
            .storage
            .list_memory_entries(None, None, None, Some(user_id), 5_000)
            .await?;
        let conversations = self.logs.export_user_conversations(user_id, 1_000).await?;
        self.logs
            .append_audit(actor_id, "memory.profile.export", user_id, "{}", &[])
            .await?;
        Ok(UserDataExport {
            user_id: user_id.to_owned(),
            exported_at_unix: now_unix(),
            profile,
            memories,
            conversations,
        })
    }

    /// Executes `/forget-me` across shared/local memories, profile card, conversation logs,
    /// and queues a backup purge for the next rotation (invariant I-2).
    pub async fn forget_me(
        &self,
        user_id: &str,
        actor_id: &str,
    ) -> Result<ForgetMeRes, MemoryError> {
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return Err(MemoryError::InvalidArgument(
                "user_id must not be empty".to_owned(),
            ));
        }
        let deleted_memories = self.storage.delete_memories_for_user(user_id).await?;
        let deleted_profile = self.storage.delete_profile_card(user_id).await?;
        let purged_conversation_rows = self
            .logs
            .purge_user_conversations(user_id, actor_id)
            .await?;

        self.storage
            .enqueue_backup_purge(&BackupPurgeQueueRecord {
                id: Uuid::new_v4().to_string(),
                user_id: user_id.to_owned(),
                requested_at_unix: now_unix(),
                processed_at_unix: None,
            })
            .await?;

        let detail = serde_json::json!({
            "deleted_memories": deleted_memories,
            "deleted_profile": deleted_profile,
            "purged_conversation_rows": purged_conversation_rows,
            "backup_purge_queued": true,
        })
        .to_string();
        self.logs
            .append_audit(actor_id, "memory.forget_me", user_id, &detail, &[])
            .await?;

        Ok(ForgetMeRes {
            deleted_memories,
            deleted_profile,
            purged_conversation_rows,
            backup_purge_queued: true,
        })
    }

    /// Creates a client-side encrypted backup in [`ArchiveStore`], processes pending
    /// `/forget-me` backup purges by rotating older snapshots, and records backup run metadata.
    pub async fn create_backup(&self, actor_id: &str) -> Result<BackupCreateOutcome, MemoryError> {
        let now = now_unix();
        let pending_purges = self.storage.list_pending_backup_purges().await?;
        let purged_users: Vec<String> = pending_purges
            .iter()
            .map(|p| p.user_id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut excluded_users: HashSet<String> = purged_users.iter().cloned().collect();
        for user_id in self.storage.list_forgotten_user_ids().await? {
            let trimmed = user_id.trim();
            if !trimmed.is_empty() {
                excluded_users.insert(trimmed.to_owned());
            }
        }

        let mut memories = self
            .storage
            .list_memory_entries(None, None, None, None, 5_000)
            .await?;
        let mut profiles = self.storage.list_profile_cards(1_000).await?;
        let guild_policies = self.storage.list_guild_memory_policies().await?;

        if !excluded_users.is_empty() {
            memories.retain(|m| !excluded_users.contains(m.source_user_id.trim()));
            profiles.retain(|p| !excluded_users.contains(p.user_id.trim()));
        }

        let item_count = i64::try_from(memories.len() + profiles.len()).unwrap_or(i64::MAX);
        let snapshot = BackupSnapshot {
            schema_version: 1,
            created_at_unix: now,
            memories,
            profiles,
            guild_policies,
        };
        let plaintext = serde_json::to_vec(&snapshot)
            .map_err(|e| MemoryError::Backup(format!("failed to serialize backup: {e}")))?;
        let encrypted = self.backup_cipher.encrypt_bytes(&plaintext)?;
        let filename = format!("fleet-backup-{now}.enc");

        let meta = match self
            .archive_store
            .upload_backup(&filename, encrypted, now)
            .await
        {
            Ok(meta) => meta,
            Err(err) => {
                let run = BackupRunRecord {
                    id: Uuid::new_v4().to_string(),
                    remote_id: None,
                    status: "failed".to_owned(),
                    item_count,
                    purged_users_json: serde_json::to_string(&purged_users)
                        .unwrap_or_else(|_| "[]".to_owned()),
                    error_message: Some(err.to_string()),
                    created_at_unix: now,
                };
                self.storage.insert_backup_run(&run).await?;
                let _ = self
                    .logs
                    .record_error(
                        NewErrorEntry {
                            service: DESCRIPTOR.name.to_owned(),
                            error_code: "backup_failed".to_owned(),
                            message: err.to_string(),
                            detail_json: "{}".to_owned(),
                            source_guild_id: None,
                            source_user_id: None,
                        },
                        &[],
                    )
                    .await;
                return Err(err);
            }
        };

        // Purge rotation: delete older remote backups when pending user deletions exist.
        // Invariant I-14: never mark purges processed unless remote listing and every
        // targeted deletion succeed, so the next backup run retries.
        let mut rotated_remote_ids = Vec::new();
        let mut rotation_errors: Vec<String> = Vec::new();
        if !pending_purges.is_empty() {
            match self.archive_store.list_backups().await {
                Ok(existing_remotes) => {
                    for remote in existing_remotes {
                        if remote.remote_id == meta.remote_id {
                            continue;
                        }
                        match self.archive_store.delete_backup(&remote.remote_id).await {
                            Ok(()) => rotated_remote_ids.push(remote.remote_id),
                            Err(err) => rotation_errors
                                .push(format!("delete '{}' failed: {err}", remote.remote_id)),
                        }
                    }
                }
                Err(err) => {
                    rotation_errors.push(format!("list backups failed: {err}"));
                }
            }

            if rotation_errors.is_empty() {
                let purge_ids: Vec<String> = pending_purges.iter().map(|p| p.id.clone()).collect();
                self.storage
                    .mark_backup_purges_processed(&purge_ids, now)
                    .await?;
            }
        }

        let rotation_error_msg = if rotation_errors.is_empty() {
            None
        } else {
            Some(rotation_errors.join("; "))
        };
        let status = if rotation_error_msg.is_some() {
            "partial"
        } else {
            "succeeded"
        };

        let run = BackupRunRecord {
            id: Uuid::new_v4().to_string(),
            remote_id: Some(meta.remote_id.clone()),
            status: status.to_owned(),
            item_count,
            purged_users_json: serde_json::to_string(&purged_users)
                .unwrap_or_else(|_| "[]".to_owned()),
            error_message: rotation_error_msg.clone(),
            created_at_unix: now,
        };
        self.storage.insert_backup_run(&run).await?;

        let detail = serde_json::json!({
            "remote_id": meta.remote_id,
            "item_count": item_count,
            "rotated_remote_ids": rotated_remote_ids,
            "rotation_errors": rotation_errors,
        })
        .to_string();
        self.logs
            .append_audit(
                actor_id,
                "memory.backup.create",
                &meta.remote_id,
                &detail,
                &[],
            )
            .await?;

        if let Some(err_msg) = rotation_error_msg {
            let log_err_suffix = match self
                .logs
                .record_error(
                    NewErrorEntry {
                        service: DESCRIPTOR.name.to_owned(),
                        error_code: "backup_purge_rotation_incomplete".to_owned(),
                        message: err_msg.clone(),
                        detail_json: detail,
                        source_guild_id: None,
                        source_user_id: None,
                    },
                    &[],
                )
                .await
            {
                Ok(_) => String::new(),
                Err(log_err) => format!("; additionally failed to record error log: {log_err}"),
            };
            return Err(MemoryError::Backup(format!(
                "backup uploaded, but purge rotation incomplete (purges kept pending): {err_msg}{log_err_suffix}"
            )));
        }

        Ok(BackupCreateOutcome {
            run,
            rotated_remote_ids,
        })
    }

    /// Downloads and decrypts a backup from [`ArchiveStore`] and restores its records locally.
    pub async fn restore_backup(
        &self,
        remote_id: &str,
        actor_id: &str,
    ) -> Result<BackupRestoreOutcome, MemoryError> {
        let encrypted = self.archive_store.download_backup(remote_id).await?;
        let plaintext = self.backup_cipher.decrypt_bytes(&encrypted)?;
        let snapshot: BackupSnapshot = serde_json::from_slice(&plaintext)
            .map_err(|e| MemoryError::Backup(format!("invalid backup payload JSON: {e}")))?;

        let mut forgotten_users: HashSet<String> = self
            .storage
            .list_pending_backup_purges()
            .await?
            .into_iter()
            .map(|p| p.user_id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        for user_id in self.storage.list_forgotten_user_ids().await? {
            let trimmed = user_id.trim();
            if !trimmed.is_empty() {
                forgotten_users.insert(trimmed.to_owned());
            }
        }

        let mut restored_guild_policies = 0usize;
        for policy in snapshot.guild_policies {
            self.storage.upsert_guild_memory_policy(&policy).await?;
            restored_guild_policies += 1;
        }

        let mut skipped_user_ids = HashSet::new();
        let mut restored_profiles = 0usize;
        for profile in snapshot.profiles {
            let trimmed_user_id = profile.user_id.trim();
            if forgotten_users.contains(trimmed_user_id) {
                skipped_user_ids.insert(trimmed_user_id.to_owned());
                continue;
            }
            self.storage.upsert_profile_card(&profile).await?;
            restored_profiles += 1;
        }

        let mut restored_memories = 0usize;
        for mem in snapshot.memories {
            let trimmed_user_id = mem.source_user_id.trim();
            if forgotten_users.contains(trimmed_user_id) {
                skipped_user_ids.insert(trimmed_user_id.to_owned());
                continue;
            }
            self.storage.upsert_memory_entry(&mem).await?;
            restored_memories += 1;
        }

        let skipped_purged_users = skipped_user_ids.len();

        let detail = serde_json::json!({
            "restored_memories": restored_memories,
            "restored_profiles": restored_profiles,
            "restored_guild_policies": restored_guild_policies,
            "skipped_purged_users": skipped_purged_users,
        })
        .to_string();
        self.logs
            .append_audit(actor_id, "memory.backup.restore", remote_id, &detail, &[])
            .await?;

        Ok(BackupRestoreOutcome {
            remote_id: remote_id.to_owned(),
            restored_memories,
            restored_profiles,
            restored_guild_policies,
            skipped_purged_users,
        })
    }

    /// Lists recorded backup runs and remote objects alongside pending `/forget-me` purges.
    pub async fn list_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRecord>, MemoryError> {
        Ok(self.storage.list_backup_runs(limit).await?)
    }

    /// Lists remote backup objects currently visible in [`ArchiveStore`].
    pub async fn list_remote_backups(&self) -> Result<Vec<BackupRemoteMeta>, MemoryError> {
        self.archive_store.list_backups().await
    }

    /// Lists pending `/forget-me` purges awaiting next backup rotation.
    pub async fn list_pending_backup_purges(
        &self,
    ) -> Result<Vec<BackupPurgeQueueRecord>, MemoryError> {
        Ok(self.storage.list_pending_backup_purges().await?)
    }

    /// Builds the `/privacy` disclosure text for `guild_id` (PRD section 9).
    pub async fn privacy_disclosure(
        &self,
        guild_id: &str,
        active_providers: &[String],
    ) -> Result<String, MemoryError> {
        let shared = self.is_guild_shared(guild_id).await?;
        let retention = self.logs.get_guild_retention(guild_id).await?;
        let providers_text = if active_providers.is_empty() {
            "configured LLM providers".to_owned()
        } else {
            active_providers.join(", ")
        };
        let mode_ar = if shared {
            "مفعّلة (الذاكرة مشتركة عبر السيرفرات)"
        } else {
            "معزولة (محلية لهذا السيرفر فقط)"
        };
        let mode_en = if shared {
            "shared across servers"
        } else {
            "isolated to this server"
        };
        Ok(format!(
            "إشعار الخصوصية / Privacy Notice:\n\
             - المزودون النشطون (Providers receiving bot-directed text): {providers_text}\n\
             - التخزين: تُخزَّن الرسائل الموجّهة للبوت فقط (I-12) لمدة {retention} يومًا في هذا السيرفر.\n\
             - حالة الذاكرة للسيرفر ({guild_id}): {mode_ar} ({mode_en}).\n\
             - عرض المحادثات في اللوحة يتطلب صلاحية `logs.conversations` من المالك وكل عرض يُسجَّل في سجل التدقيق.\n\
             - أوامر التحكم والخصوصية: `/profile` (عرض/تعديل/تصدير/حذف بطاقتك)، `/forget-me` (حذف كامل بياناتك من الذاكرة والملف والسجلات والنسخ الاحتياطية)، `/deaf-me` (تجاهل الصوت)."
        ))
    }
}

#[async_trait]
impl HealthBackend for MemoryService {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: DESCRIPTOR.name.to_owned(),
            state: ServiceState::Healthy,
            message: "memory, profiles, and encrypted backup store active".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

#[async_trait]
impl MemoryBackend for MemoryService {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError> {
        let kind = MemoryKind::parse(&req.kind).unwrap_or(MemoryKind::Fact);
        let rec = self
            .remember(RememberInput {
                bot_id: req.bot_id,
                source_guild_id: req.guild_id,
                source_user_id: req.user_id.clone(),
                kind,
                text: req.text,
                pinned: req.pinned,
                guild_local_only: false,
                actor_id: req.user_id,
            })
            .await
            .map_err(ServiceError::from)?;
        Ok(record_to_dto(rec))
    }

    async fn recall(&self, req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError> {
        let rows = self
            .recall(RecallQuery {
                guild_id: req.guild_id,
                user_id: req.user_id,
                bot_id: req.bot_id,
                query: req.query,
                limit: usize::try_from(req.limit).unwrap_or(5),
            })
            .await
            .map_err(ServiceError::from)?;
        Ok(rows.into_iter().map(record_to_dto).collect())
    }

    async fn get_profile(&self, user_id: &str) -> Result<Option<ProfileDto>, ServiceError> {
        let card = self
            .get_profile(user_id)
            .await
            .map_err(ServiceError::from)?;
        Ok(card.map(profile_to_dto))
    }

    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        let saved = self
            .upsert_profile(dto_to_profile(profile), actor_id)
            .await
            .map_err(ServiceError::from)?;
        Ok(profile_to_dto(saved))
    }

    async fn delete_profile(&self, user_id: &str, actor_id: &str) -> Result<bool, ServiceError> {
        self.delete_profile(user_id, actor_id)
            .await
            .map_err(ServiceError::from)
    }

    async fn forget_me(&self, user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError> {
        self.forget_me(user_id, actor_id)
            .await
            .map_err(ServiceError::from)
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        self.set_guild_isolation(guild_id, isolated, keep_local, actor_id)
            .await
            .map_err(ServiceError::from)
    }

    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError> {
        let shared = self
            .is_guild_shared(guild_id)
            .await
            .map_err(ServiceError::from)?;
        Ok(GuildIsolationRes {
            guild_id: guild_id.to_owned(),
            shared_memory_enabled: shared,
            affected_entries: 0,
        })
    }
}

fn validate_profile_safe(svc: &MemoryService, card: &ProfileCard) -> Result<(), MemoryError> {
    for val in card
        .names
        .iter()
        .chain(card.nicknames.iter())
        .chain(card.style_notes.iter())
        .chain(card.interests.iter())
    {
        svc.check_text_safe(val)?;
    }
    for opt in [
        &card.address_as,
        &card.dialect,
        &card.relationship_notes,
        &card.avatar_description,
        &card.timezone,
    ]
    .into_iter()
    .flatten()
    {
        svc.check_text_safe(opt)?;
    }
    Ok(())
}

fn parse_llm_extraction(raw: &str) -> Option<Vec<(MemoryKind, String)>> {
    #[derive(Deserialize)]
    struct Item {
        kind: String,
        text: String,
    }
    let trimmed = raw.trim();
    let start = trimmed.find('[')?;
    let end = trimmed.rfind(']')?;
    if end < start {
        return None;
    }
    let slice = &trimmed[start..=end];
    let items: Vec<Item> = serde_json::from_str(slice).ok()?;
    Some(
        items
            .into_iter()
            .filter_map(|i| {
                let text = i.text.trim().to_owned();
                if text.is_empty() {
                    return None;
                }
                let kind = MemoryKind::parse(&i.kind).unwrap_or(MemoryKind::Fact);
                Some((kind, text))
            })
            .collect(),
    )
}

fn extract_heuristic_candidates(message: &str) -> Vec<(MemoryKind, String)> {
    const PREFIXES: &[(&str, MemoryKind)] = &[
        ("اسمي ", MemoryKind::Fact),
        ("أنا من ", MemoryKind::Fact),
        ("انا من ", MemoryKind::Fact),
        ("أعيش في ", MemoryKind::Fact),
        ("ساكن في ", MemoryKind::Fact),
        ("أحب ", MemoryKind::Preference),
        ("احب ", MemoryKind::Preference),
        ("بحب ", MemoryKind::Preference),
        ("أفضل ", MemoryKind::Preference),
        ("افضل ", MemoryKind::Preference),
        ("تخصصي ", MemoryKind::Fact),
        ("أعمل ", MemoryKind::Fact),
        ("بشتغل ", MemoryKind::Fact),
        ("my name is ", MemoryKind::Fact),
        ("i live in ", MemoryKind::Fact),
        ("i am from ", MemoryKind::Fact),
        ("i prefer ", MemoryKind::Preference),
        ("i like ", MemoryKind::Preference),
        ("remember that ", MemoryKind::Note),
    ];

    let mut out = Vec::new();
    for segment in message.split(['\n', '.', '،', ';']) {
        let trimmed = segment.trim();
        if trimmed.chars().count() < 6 {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if PREFIXES
            .iter()
            .any(|(p, _)| trimmed.starts_with(p) || lower.starts_with(p))
        {
            let kind = PREFIXES
                .iter()
                .find(|(p, _)| trimmed.starts_with(p) || lower.starts_with(p))
                .map_or(MemoryKind::Fact, |(_, k)| *k);
            out.push((kind, trimmed.to_owned()));
        }
    }
    out
}

fn record_to_memory_fields(raw: &str) -> Result<Vec<String>, MemoryError> {
    serde_json::from_str::<Vec<String>>(raw)
        .map_err(|e| MemoryError::Storage(StorageError::Database(e.to_string())))
}

fn record_to_profile(rec: ProfileCardRecord) -> Result<ProfileCard, MemoryError> {
    Ok(ProfileCard {
        user_id: rec.user_id,
        names: record_to_memory_fields(&rec.names_json)?,
        nicknames: record_to_memory_fields(&rec.nicknames_json)?,
        address_as: rec.address_as,
        dialect: rec.dialect,
        style_notes: record_to_memory_fields(&rec.style_notes_json)?,
        interests: record_to_memory_fields(&rec.interests_json)?,
        relationship_notes: rec.relationship_notes,
        avatar_description: rec.avatar_description,
        timezone: rec.timezone,
        updated_at_unix: rec.updated_at_unix,
    })
}

fn profile_to_record(card: &ProfileCard) -> Result<ProfileCardRecord, MemoryError> {
    let to_json = |v: &Vec<String>| {
        serde_json::to_string(v)
            .map_err(|e| MemoryError::InvalidArgument(format!("json encode failed: {e}")))
    };
    Ok(ProfileCardRecord {
        user_id: card.user_id.clone(),
        names_json: to_json(&card.names)?,
        nicknames_json: to_json(&card.nicknames)?,
        address_as: card.address_as.clone(),
        dialect: card.dialect.clone(),
        style_notes_json: to_json(&card.style_notes)?,
        interests_json: to_json(&card.interests)?,
        relationship_notes: card.relationship_notes.clone(),
        avatar_description: card.avatar_description.clone(),
        timezone: card.timezone.clone(),
        updated_at_unix: card.updated_at_unix,
    })
}

fn record_to_dto(rec: MemoryEntryRecord) -> MemoryDto {
    MemoryDto {
        id: rec.id,
        scope: rec.scope,
        bot_id: rec.bot_id,
        kind: rec.kind,
        text: rec.text,
        pinned: rec.pinned,
        source_guild_id: rec.source_guild_id,
        source_user_id: rec.source_user_id,
        review_status: rec.review_status,
        created_at_unix: rec.created_at_unix,
        last_recalled_at_unix: rec.last_recalled_at_unix,
    }
}

fn profile_to_dto(card: ProfileCard) -> ProfileDto {
    ProfileDto {
        user_id: card.user_id,
        names: card.names,
        nicknames: card.nicknames,
        address_as: card.address_as,
        dialect: card.dialect,
        style_notes: card.style_notes,
        interests: card.interests,
        relationship_notes: card.relationship_notes,
        avatar_description: card.avatar_description,
        timezone: card.timezone,
        updated_at_unix: card.updated_at_unix,
    }
}

fn dto_to_profile(dto: ProfileDto) -> ProfileCard {
    ProfileCard {
        user_id: dto.user_id,
        names: dto.names,
        nicknames: dto.nicknames,
        address_as: dto.address_as,
        dialect: dto.dialect,
        style_notes: dto.style_notes,
        interests: dto.interests,
        relationship_notes: dto.relationship_notes,
        avatar_description: dto.avatar_description,
        timezone: dto.timezone,
        updated_at_unix: dto.updated_at_unix,
    }
}

fn now_unix() -> i64 {
    Timestamp::now().as_second()
}
