#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Append-only audit trail, structured event/error logs, conversation viewer
//! support, tombstones, and retention enforcement (PRD section 7.11).

use async_trait::async_trait;
use core_types::{redact_secrets, ServiceDescriptor, ServiceHealth, ServiceState};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use service_api::{HealthBackend, ServiceError, StaticHealthBackend};
use std::sync::Arc;
use storage::{
    AuditEventRecord, AuditQuery, ConversationLogRecord, ErrorLogRecord, EventLogRecord,
    GuildRetentionRecord, StorageError, StoragePort, TombstoneRecord, UsageCounterRecord,
};
use thiserror::Error;
use tokio::sync::watch;
use uuid::Uuid;

/// Default per-server conversation log retention in days (PRD section 7.11).
pub const DEFAULT_RETENTION_DAYS: i64 = 30;

/// Maximum permitted per-server conversation log retention in days (PRD section 7.11).
pub const MAX_RETENTION_DAYS: i64 = 90;

/// Number of seconds in one day.
pub const SECONDS_PER_DAY: i64 = 86_400;

/// Static module descriptor for `logs-audit`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "logs-audit",
    summary: "Append-only audit trail, structured logs, tombstones, and retention enforcement",
    settings_group: "logs",
};

/// Returns a static health stub backend (kept for Phase 0 compatibility).
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Errors returned by `logs-audit`.
#[derive(Debug, Error)]
pub enum LogsError {
    #[error("invalid retention days '{0}': must be between 1 and {MAX_RETENTION_DAYS}")]
    InvalidRetentionDays(i64),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}

/// Outcome of a single retention purge run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub guilds_scanned: usize,
    pub messages_purged: u64,
    pub run_at_unix: i64,
}

/// Input payload for recording a structured event log entry.
#[derive(Debug, Clone)]
pub struct NewEventEntry {
    pub service: String,
    pub level: String,
    pub message: String,
    pub detail_json: String,
    pub source_guild_id: Option<String>,
    pub source_user_id: Option<String>,
}

/// Input payload for recording a structured error log entry.
#[derive(Debug, Clone)]
pub struct NewErrorEntry {
    pub service: String,
    pub error_code: String,
    pub message: String,
    pub detail_json: String,
    pub source_guild_id: Option<String>,
    pub source_user_id: Option<String>,
}

/// Input payload for recording a bot-directed conversation log entry (invariant I-12).
#[derive(Debug, Clone)]
pub struct NewConversationEntry {
    pub bot_id: String,
    pub source_guild_id: String,
    pub channel_id: String,
    pub message_id: String,
    pub source_user_id: String,
    pub direction: String,
    pub content: String,
    pub is_dm: bool,
    pub created_at_unix: Option<i64>,
}

/// Service implementing append-only audit logs, structured logs, tombstones, and retention.
#[derive(Clone)]
pub struct LogsAuditService {
    storage: Arc<dyn StoragePort>,
    default_retention_days: i64,
}

impl LogsAuditService {
    /// Creates a new `logs-audit` service with the default 30-day retention cap.
    #[must_use]
    pub fn new(storage: Arc<dyn StoragePort>) -> Self {
        Self {
            storage,
            default_retention_days: DEFAULT_RETENTION_DAYS,
        }
    }

    /// Creates a new service with a validated default retention window (`1..=90` days).
    pub fn with_default_retention(
        storage: Arc<dyn StoragePort>,
        days: i64,
    ) -> Result<Self, LogsError> {
        validate_retention_days(days)?;
        Ok(Self {
            storage,
            default_retention_days: days,
        })
    }

    /// Appends an immutable entry to the audit log, scrubbing any known secrets (I-5, I-7).
    pub async fn append_audit(
        &self,
        actor_id: &str,
        action: &str,
        target: &str,
        detail_json: &str,
        secrets_to_redact: &[&str],
    ) -> Result<AuditEventRecord, LogsError> {
        let scrubbed_detail = redact_secrets(detail_json, secrets_to_redact);
        let scrubbed_target = redact_secrets(target, secrets_to_redact);
        let event = AuditEventRecord {
            id: Uuid::new_v4().to_string(),
            actor_id: actor_id.to_owned(),
            action: action.to_owned(),
            target: scrubbed_target,
            detail_json: scrubbed_detail,
            created_at_unix: now_unix(),
        };
        self.storage.append_audit_event(&event).await?;
        Ok(event)
    }

    /// Lists entries from the append-only audit log matching `query`.
    pub async fn list_audit(&self, query: &AuditQuery) -> Result<Vec<AuditEventRecord>, LogsError> {
        Ok(self.storage.list_audit_events(query).await?)
    }

    /// Records a structured event log entry with secret redaction (invariant I-5).
    pub async fn record_event(
        &self,
        input: NewEventEntry,
        secrets_to_redact: &[&str],
    ) -> Result<EventLogRecord, LogsError> {
        let entry = EventLogRecord {
            id: Uuid::new_v4().to_string(),
            service: input.service,
            level: input.level,
            message: redact_secrets(&input.message, secrets_to_redact),
            detail_json: redact_secrets(&input.detail_json, secrets_to_redact),
            source_guild_id: input.source_guild_id,
            source_user_id: input.source_user_id,
            created_at_unix: now_unix(),
        };
        self.storage.insert_event_log(&entry).await?;
        Ok(entry)
    }

    /// Lists recent structured event logs.
    pub async fn list_events(&self, limit: i64) -> Result<Vec<EventLogRecord>, LogsError> {
        Ok(self.storage.list_event_logs(limit).await?)
    }

    /// Records a structured error log entry with secret redaction (invariant I-5).
    pub async fn record_error(
        &self,
        input: NewErrorEntry,
        secrets_to_redact: &[&str],
    ) -> Result<ErrorLogRecord, LogsError> {
        let entry = ErrorLogRecord {
            id: Uuid::new_v4().to_string(),
            service: input.service,
            error_code: input.error_code,
            message: redact_secrets(&input.message, secrets_to_redact),
            detail_json: redact_secrets(&input.detail_json, secrets_to_redact),
            source_guild_id: input.source_guild_id,
            source_user_id: input.source_user_id,
            created_at_unix: now_unix(),
        };
        self.storage.insert_error_log(&entry).await?;
        Ok(entry)
    }

    /// Lists recent structured error logs.
    pub async fn list_errors(&self, limit: i64) -> Result<Vec<ErrorLogRecord>, LogsError> {
        Ok(self.storage.list_error_logs(limit).await?)
    }

    /// Records a bot-directed conversation entry (invariant I-12).
    pub async fn record_conversation_entry(
        &self,
        input: NewConversationEntry,
        secrets_to_redact: &[&str],
    ) -> Result<ConversationLogRecord, LogsError> {
        let entry = ConversationLogRecord {
            id: Uuid::new_v4().to_string(),
            bot_id: input.bot_id,
            source_guild_id: input.source_guild_id,
            channel_id: input.channel_id,
            message_id: input.message_id,
            source_user_id: input.source_user_id,
            direction: input.direction,
            content: redact_secrets(&input.content, secrets_to_redact),
            is_dm: input.is_dm,
            deleted: false,
            created_at_unix: input.created_at_unix.unwrap_or_else(now_unix),
        };
        self.storage.insert_conversation_log(&entry).await?;
        Ok(entry)
    }

    /// Reads conversation logs and writes a mandatory audit record for the view (I-7, I-10).
    pub async fn view_conversations(
        &self,
        viewer_id: &str,
        guild_id: Option<&str>,
        channel_id: Option<&str>,
        include_dm_content: bool,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, LogsError> {
        let entries = self
            .storage
            .list_conversation_logs(guild_id, channel_id, include_dm_content, limit)
            .await?;

        let detail = serde_json::json!({
            "guild_id": guild_id,
            "channel_id": channel_id,
            "returned_count": entries.len(),
        })
        .to_string();
        let target = guild_id.unwrap_or("all");
        self.append_audit(viewer_id, "logs.conversations.view", target, &detail, &[])
            .await?;

        Ok(entries)
    }

    /// Increments a content-free aggregate usage counter.
    pub async fn increment_usage_counter(
        &self,
        bucket_date: &str,
        source_guild_id: &str,
        bot_id: &str,
        metric: &str,
        delta: i64,
    ) -> Result<(), LogsError> {
        self.storage
            .increment_usage_counter(bucket_date, source_guild_id, bot_id, metric, delta)
            .await?;
        Ok(())
    }

    /// Lists content-free usage counters, optionally filtered by guild.
    pub async fn list_usage_counters(
        &self,
        guild_id: Option<&str>,
    ) -> Result<Vec<UsageCounterRecord>, LogsError> {
        Ok(self.storage.list_usage_counters(guild_id).await?)
    }

    /// Purges stored content for a deleted Discord message and records a tombstone (I-2).
    pub async fn record_tombstone(
        &self,
        guild_id: &str,
        channel_id: &str,
        message_id: &str,
        actor_id: &str,
    ) -> Result<(TombstoneRecord, u64), LogsError> {
        let purged_rows = self
            .storage
            .purge_conversation_message(guild_id, channel_id, message_id)
            .await?;

        let tombstone = TombstoneRecord {
            id: Uuid::new_v4().to_string(),
            source_guild_id: guild_id.to_owned(),
            channel_id: channel_id.to_owned(),
            message_id: message_id.to_owned(),
            created_at_unix: now_unix(),
        };
        self.storage.insert_tombstone(&tombstone).await?;

        let detail = serde_json::json!({
            "channel_id": channel_id,
            "message_id": message_id,
            "purged_rows": purged_rows,
        })
        .to_string();
        self.append_audit(actor_id, "logs.tombstone.record", guild_id, &detail, &[])
            .await?;

        Ok((tombstone, purged_rows))
    }

    /// Purges all conversation log content belonging to `user_id` (invariant I-2 `/forget-me`).
    pub async fn purge_user_conversations(
        &self,
        user_id: &str,
        actor_id: &str,
    ) -> Result<u64, LogsError> {
        let purged_rows = self.storage.purge_user_conversations(user_id).await?;
        let detail = serde_json::json!({
            "purged_rows": purged_rows,
        })
        .to_string();
        self.append_audit(actor_id, "logs.user.purge", user_id, &detail, &[])
            .await?;
        Ok(purged_rows)
    }

    /// Exports non-deleted bot-directed conversation log entries for `user_id` (`/profile export`).
    pub async fn export_user_conversations(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, LogsError> {
        Ok(self.storage.list_user_conversations(user_id, limit).await?)
    }

    /// Lists tombstones, optionally filtered by guild.
    pub async fn list_tombstones(
        &self,
        guild_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TombstoneRecord>, LogsError> {
        Ok(self.storage.list_tombstones(guild_id, limit).await?)
    }

    /// Sets per-server conversation retention days (`1..=90`) and writes an audit record.
    pub async fn set_guild_retention(
        &self,
        guild_id: &str,
        retention_days: i64,
        updated_by: &str,
    ) -> Result<GuildRetentionRecord, LogsError> {
        validate_retention_days(retention_days)?;
        let record = GuildRetentionRecord {
            guild_id: guild_id.to_owned(),
            retention_days,
            updated_by: updated_by.to_owned(),
            updated_at_unix: now_unix(),
        };
        self.storage.upsert_guild_retention(&record).await?;

        let detail = serde_json::json!({
            "retention_days": retention_days,
        })
        .to_string();
        self.append_audit(
            updated_by,
            "server.retention.update",
            guild_id,
            &detail,
            &[],
        )
        .await?;

        Ok(record)
    }

    /// Returns the effective retention window in days for `guild_id`.
    pub async fn get_guild_retention(&self, guild_id: &str) -> Result<i64, LogsError> {
        let configured = self.storage.get_guild_retention(guild_id).await?;
        let days = configured
            .map(|r| r.retention_days)
            .unwrap_or(self.default_retention_days)
            .clamp(1, MAX_RETENTION_DAYS);
        Ok(days)
    }

    /// Purges expired conversation content past each server's retention limit while keeping
    /// content-free usage counters intact (PRD section 7.11).
    pub async fn run_retention_purge(&self, now_unix: i64) -> Result<RetentionReport, LogsError> {
        let guilds = self.storage.list_distinct_conversation_guilds().await?;
        let mut total_purged = 0u64;

        for guild_id in &guilds {
            let days = self.get_guild_retention(guild_id).await?;
            let cutoff = now_unix.saturating_sub(days.saturating_mul(SECONDS_PER_DAY));
            total_purged += self
                .storage
                .purge_conversations_before(guild_id, cutoff)
                .await?;
        }

        if total_purged > 0 {
            let detail = serde_json::json!({
                "guilds_scanned": guilds.len(),
                "messages_purged": total_purged,
            })
            .to_string();
            self.append_audit("system", "logs.retention.purge", "all", &detail, &[])
                .await?;
        }

        Ok(RetentionReport {
            guilds_scanned: guilds.len(),
            messages_purged: total_purged,
            run_at_unix: now_unix,
        })
    }

    /// Spawns a periodic background retention job until `shutdown_rx` receives `true`.
    #[must_use]
    pub fn spawn_retention_job(
        self: Arc<Self>,
        interval: std::time::Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let _ = self.run_retention_purge(now_unix()).await;
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        })
    }
}

#[async_trait]
impl HealthBackend for LogsAuditService {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: DESCRIPTOR.name.to_owned(),
            state: ServiceState::Healthy,
            message: "logs-audit storage active".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

fn validate_retention_days(days: i64) -> Result<(), LogsError> {
    if !(1..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(LogsError::InvalidRetentionDays(days));
    }
    Ok(())
}

fn now_unix() -> i64 {
    Timestamp::now().as_second()
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::SqliteStorage;

    #[tokio::test]
    async fn retention_purges_expired_content_and_keeps_counters() {
        let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
        let svc = LogsAuditService::new(storage);

        let now = 100 * SECONDS_PER_DAY;
        svc.set_guild_retention("g1", 10, "owner").await.unwrap();
        assert!(svc.set_guild_retention("g1", 91, "owner").await.is_err());

        // Old message (15 days old) -> purged
        svc.record_conversation_entry(
            NewConversationEntry {
                bot_id: "b1".to_owned(),
                source_guild_id: "g1".to_owned(),
                channel_id: "c1".to_owned(),
                message_id: "m-old".to_owned(),
                source_user_id: "u1".to_owned(),
                direction: "inbound".to_owned(),
                content: "old text".to_owned(),
                is_dm: false,
                created_at_unix: Some(now - 15 * SECONDS_PER_DAY),
            },
            &[],
        )
        .await
        .unwrap();

        // Recent message (2 days old) -> kept
        svc.record_conversation_entry(
            NewConversationEntry {
                bot_id: "b1".to_owned(),
                source_guild_id: "g1".to_owned(),
                channel_id: "c1".to_owned(),
                message_id: "m-new".to_owned(),
                source_user_id: "u1".to_owned(),
                direction: "inbound".to_owned(),
                content: "new text".to_owned(),
                is_dm: false,
                created_at_unix: Some(now - 2 * SECONDS_PER_DAY),
            },
            &[],
        )
        .await
        .unwrap();

        // Default guild g2 (30 days): 20 days old -> kept
        svc.record_conversation_entry(
            NewConversationEntry {
                bot_id: "b1".to_owned(),
                source_guild_id: "g2".to_owned(),
                channel_id: "c2".to_owned(),
                message_id: "m-default-ok".to_owned(),
                source_user_id: "u2".to_owned(),
                direction: "inbound".to_owned(),
                content: "still fresh".to_owned(),
                is_dm: false,
                created_at_unix: Some(now - 20 * SECONDS_PER_DAY),
            },
            &[],
        )
        .await
        .unwrap();

        svc.increment_usage_counter("2026-12-01", "g1", "b1", "messages", 42)
            .await
            .unwrap();

        let report = svc.run_retention_purge(now).await.unwrap();
        assert_eq!(report.messages_purged, 1);

        let g1_logs = svc
            .view_conversations("owner", Some("g1"), None, false, 50)
            .await
            .unwrap();
        assert_eq!(g1_logs.len(), 1);
        assert_eq!(g1_logs[0].message_id, "m-new");

        let counters = svc.list_usage_counters(Some("g1")).await.unwrap();
        assert_eq!(counters.len(), 1);
        assert_eq!(counters[0].count, 42);

        // Viewing conversations must have created an audit record.
        let audit = svc
            .list_audit(&AuditQuery {
                action: Some("logs.conversations.view".to_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(audit.len(), 1);
    }

    #[tokio::test]
    async fn tombstone_purges_message_content_and_events_redact_secrets() {
        let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
        let svc = LogsAuditService::new(storage);

        svc.record_conversation_entry(
            NewConversationEntry {
                bot_id: "b1".to_owned(),
                source_guild_id: "g1".to_owned(),
                channel_id: "c1".to_owned(),
                message_id: "m-del".to_owned(),
                source_user_id: "u1".to_owned(),
                direction: "inbound".to_owned(),
                content: "secret user msg".to_owned(),
                is_dm: false,
                created_at_unix: None,
            },
            &[],
        )
        .await
        .unwrap();

        let (tomb, purged) = svc
            .record_tombstone("g1", "c1", "m-del", "system")
            .await
            .unwrap();
        assert_eq!(purged, 1);
        assert_eq!(tomb.message_id, "m-del");

        let rows = svc
            .view_conversations("owner", Some("g1"), Some("c1"), false, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].deleted);
        assert!(rows[0].content.is_empty());

        let err = svc
            .record_error(
                NewErrorEntry {
                    service: "llm-router".to_owned(),
                    error_code: "E_AUTH".to_owned(),
                    message: "failed with key fake-key-xyz".to_owned(),
                    detail_json: "{\"token\":\"fake-key-xyz\"}".to_owned(),
                    source_guild_id: None,
                    source_user_id: None,
                },
                &["fake-key-xyz"],
            )
            .await
            .unwrap();
        assert!(!err.message.contains("fake-key-xyz"));
        assert!(!err.detail_json.contains("fake-key-xyz"));
        assert!(err.message.contains("[REDACTED]"));
    }
}
