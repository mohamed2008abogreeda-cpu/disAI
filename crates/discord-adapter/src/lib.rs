#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Discord gateway port, normalized events, in-memory fake, and isolated
//! per-bot task supervision (PRD section 7.1, invariants I-2 & I-12).

pub mod gateway;
pub use gateway::{
    is_valid_discord_id, parse_message_create, parse_message_delete, run_gateway_loop,
    split_discord_message, DiscordRestClient, LiveDiscordConfig, LiveDiscordError,
    LiveInboundEnvelope, DEFAULT_API_BASE_URL, DEFAULT_GATEWAY_URL, DEFAULT_INTENTS,
    MAX_DISCORD_MESSAGE_LEN,
};

use async_trait::async_trait;
use core_types::{BotId, GuildId, ServiceDescriptor, UserId};
use logs_audit::LogsAuditService;
use serde::{Deserialize, Serialize};
use service_api::StaticHealthBackend;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Static module descriptor for `discord-adapter`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "discord-adapter",
    summary: "Manages Discord gateway sessions, event normalization, and REST actions",
    settings_group: "discord",
};

/// Returns the Phase 0 compatibility health stub backend for `discord-adapter`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Errors produced by [`DiscordPort`] and [`BotSupervisor`].
#[derive(Debug, Error)]
pub enum DiscordError {
    #[error("bot '{0}' is not registered")]
    BotNotFound(String),

    #[error("bot '{0}' is already registered")]
    BotAlreadyRegistered(String),

    #[error("internal adapter lock poisoned")]
    LockPoisoned,

    #[error("failed to record message-delete tombstone: {0}")]
    Tombstone(String),

    #[error("invalid Discord identifier '{0}'")]
    InvalidId(String),

    #[error("channel '{channel_id}' does not belong to guild '{expected_guild_id}'")]
    ChannelGuildMismatch {
        channel_id: String,
        expected_guild_id: String,
    },
}

/// Normalized incoming Discord message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMessage {
    pub guild_id: GuildId,
    pub channel_id: String,
    pub message_id: String,
    pub author_id: UserId,
    pub author_is_bot: bool,
    pub content: String,
    pub mentions_bot: bool,
    pub is_reply_to_bot: bool,
    pub is_dm: bool,
    pub created_at_unix: u64,
}

/// Normalized message-delete notification (invariant I-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedMessage {
    pub guild_id: GuildId,
    pub channel_id: String,
    pub message_id: String,
    pub actor_id: String,
}

/// Normalized inbound event produced by a Discord gateway adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InboundEvent {
    Message(InboundMessage),
    MessageDeleted(DeletedMessage),
}

/// Outbound message emitted by a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundMessage {
    pub bot_id: BotId,
    pub guild_id: GuildId,
    pub channel_id: String,
    pub reply_to_message_id: Option<String>,
    pub content: String,
    pub is_dm: bool,
}

/// Port trait abstracting Discord gateway/REST operations for testability.
#[async_trait]
pub trait DiscordPort: Send + Sync {
    /// Sends a message or reply as `msg.bot_id`.
    async fn send_message(&self, msg: OutboundMessage) -> Result<(), DiscordError>;

    /// Pops the next queued inbound event for `bot_id`, if any.
    async fn next_event(&self, bot_id: &BotId) -> Result<Option<InboundEvent>, DiscordError>;
}

#[derive(Default)]
struct FakeState {
    inbound: HashMap<BotId, VecDeque<InboundEvent>>,
    outbound: Vec<OutboundMessage>,
}

/// In-memory [`DiscordPort`] fake for CI and integration tests (zero network calls).
#[derive(Clone, Default)]
pub struct InMemoryDiscordFake {
    state: Arc<Mutex<FakeState>>,
}

impl InMemoryDiscordFake {
    /// Creates an empty in-memory Discord fake.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes an inbound event to a specific bot's queue.
    pub fn push_event(&self, bot_id: &BotId, event: InboundEvent) -> Result<(), DiscordError> {
        let mut guard = self.state.lock().map_err(|_| DiscordError::LockPoisoned)?;
        guard
            .inbound
            .entry(bot_id.clone())
            .or_default()
            .push_back(event);
        Ok(())
    }

    /// Returns a snapshot of all sent outbound messages.
    pub fn sent_messages(&self) -> Result<Vec<OutboundMessage>, DiscordError> {
        let guard = self.state.lock().map_err(|_| DiscordError::LockPoisoned)?;
        Ok(guard.outbound.clone())
    }

    /// Returns sent messages filtered to `bot_id`.
    pub fn sent_by_bot(&self, bot_id: &BotId) -> Result<Vec<OutboundMessage>, DiscordError> {
        let guard = self.state.lock().map_err(|_| DiscordError::LockPoisoned)?;
        Ok(guard
            .outbound
            .iter()
            .filter(|m| &m.bot_id == bot_id)
            .cloned()
            .collect())
    }
}

#[async_trait]
impl DiscordPort for InMemoryDiscordFake {
    async fn send_message(&self, msg: OutboundMessage) -> Result<(), DiscordError> {
        let mut guard = self.state.lock().map_err(|_| DiscordError::LockPoisoned)?;
        guard.outbound.push(msg);
        Ok(())
    }

    async fn next_event(&self, bot_id: &BotId) -> Result<Option<InboundEvent>, DiscordError> {
        let mut guard = self.state.lock().map_err(|_| DiscordError::LockPoisoned)?;
        Ok(guard.inbound.get_mut(bot_id).and_then(VecDeque::pop_front))
    }
}

/// Forwards a Discord message-delete event to `logs-audit`, purging stored content
/// and leaving a tombstone (invariant I-2).
pub async fn handle_message_deleted(
    logs: &LogsAuditService,
    deleted: &DeletedMessage,
) -> Result<u64, DiscordError> {
    let (_tombstone, purged) = logs
        .record_tombstone(
            deleted.guild_id.as_str(),
            &deleted.channel_id,
            &deleted.message_id,
            &deleted.actor_id,
        )
        .await
        .map_err(|e| DiscordError::Tombstone(e.to_string()))?;
    Ok(purged)
}

/// Snapshot of one supervised bot's lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotStatus {
    pub bot_id: BotId,
    pub running: bool,
    pub restarts: u64,
}

struct ManagedBot {
    stop_tx: Option<watch::Sender<bool>>,
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    restarts: Arc<AtomicU64>,
}

/// Supervises multiple bots in one process so stopping or restarting one
/// never interrupts any other bot (PRD section 7.1 & Phase 2 acceptance criteria).
#[derive(Default)]
pub struct BotSupervisor {
    bots: HashMap<BotId, ManagedBot>,
}

impl BotSupervisor {
    /// Creates an empty bot supervisor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts an isolated worker task for `bot_id`.
    ///
    /// `worker_fn` receives a `watch::Receiver<bool>` that becomes `true` when
    /// this bot alone is asked to stop or restart.
    pub fn start_bot<F, Fut>(&mut self, bot_id: BotId, worker_fn: F) -> Result<(), DiscordError>
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.bots.contains_key(&bot_id) {
            return Err(DiscordError::BotAlreadyRegistered(bot_id.to_string()));
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let running = Arc::new(AtomicBool::new(true));
        let running_flag = Arc::clone(&running);
        let restarts = Arc::new(AtomicU64::new(0));

        let handle = tokio::spawn(async move {
            worker_fn(stop_rx).await;
            running_flag.store(false, Ordering::SeqCst);
        });

        self.bots.insert(
            bot_id,
            ManagedBot {
                stop_tx: Some(stop_tx),
                handle: Some(handle),
                running,
                restarts,
            },
        );
        Ok(())
    }

    /// Stops only `bot_id` without affecting any sibling bot.
    pub async fn stop_bot(&mut self, bot_id: &BotId) -> Result<(), DiscordError> {
        let managed = self
            .bots
            .get_mut(bot_id)
            .ok_or_else(|| DiscordError::BotNotFound(bot_id.to_string()))?;

        if let Some(tx) = managed.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = managed.handle.take() {
            let _ = handle.await;
        }
        managed.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Restarts only `bot_id` with a fresh task and increments its restart counter.
    pub async fn restart_bot<F, Fut>(
        &mut self,
        bot_id: &BotId,
        worker_fn: F,
    ) -> Result<(), DiscordError>
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.stop_bot(bot_id).await?;
        let managed = self
            .bots
            .get_mut(bot_id)
            .ok_or_else(|| DiscordError::BotNotFound(bot_id.to_string()))?;

        let (stop_tx, stop_rx) = watch::channel(false);
        managed.running.store(true, Ordering::SeqCst);
        managed.restarts.fetch_add(1, Ordering::SeqCst);
        let running_flag = Arc::clone(&managed.running);

        let handle = tokio::spawn(async move {
            worker_fn(stop_rx).await;
            running_flag.store(false, Ordering::SeqCst);
        });
        managed.stop_tx = Some(stop_tx);
        managed.handle = Some(handle);
        Ok(())
    }

    /// Returns the lifecycle status for `bot_id`.
    #[must_use]
    pub fn status(&self, bot_id: &BotId) -> Option<BotStatus> {
        self.bots.get(bot_id).map(|m| BotStatus {
            bot_id: bot_id.clone(),
            running: m.running.load(Ordering::SeqCst),
            restarts: m.restarts.load(Ordering::SeqCst),
        })
    }

    /// Returns lifecycle statuses for all registered bots sorted by bot ID.
    #[must_use]
    pub fn list_statuses(&self) -> Vec<BotStatus> {
        let mut items: Vec<BotStatus> = self
            .bots
            .iter()
            .map(|(bot_id, m)| BotStatus {
                bot_id: bot_id.clone(),
                running: m.running.load(Ordering::SeqCst),
                restarts: m.restarts.load(Ordering::SeqCst),
            })
            .collect();
        items.sort_by(|a, b| a.bot_id.as_str().cmp(b.bot_id.as_str()));
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logs_audit::NewConversationEntry;
    use storage::{SqliteStorage, StoragePort};

    #[tokio::test]
    async fn stub_reports_healthy() {
        use service_api::ServiceClient;
        let client = service_api::InProcessServiceClient::new(Arc::new(stub_backend()));
        let health = client.health_check("test").await.unwrap();
        assert_eq!(health.service_name, "discord-adapter");
    }

    #[tokio::test]
    async fn stopping_or_restarting_one_bot_does_not_affect_sibling() {
        let mut sup = BotSupervisor::new();
        let b1 = BotId::new("bot-1");
        let b2 = BotId::new("bot-2");
        let b2_ticks = Arc::new(AtomicU64::new(0));
        let b2_ticks_task = Arc::clone(&b2_ticks);

        sup.start_bot(b1.clone(), |mut stop| async move {
            let _ = stop.changed().await;
        })
        .unwrap();
        sup.start_bot(b2.clone(), move |mut stop| async move {
            loop {
                tokio::select! {
                    _ = stop.changed() => break,
                    _ = tokio::task::yield_now() => {
                        b2_ticks_task.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        })
        .unwrap();

        sup.restart_bot(&b1, |mut stop| async move {
            let _ = stop.changed().await;
        })
        .await
        .unwrap();
        assert_eq!(sup.status(&b1).unwrap().restarts, 1);
        assert!(sup.status(&b1).unwrap().running);
        assert!(sup.status(&b2).unwrap().running);
        assert_eq!(sup.status(&b2).unwrap().restarts, 0);

        sup.stop_bot(&b1).await.unwrap();
        assert!(!sup.status(&b1).unwrap().running);
        assert!(sup.status(&b2).unwrap().running);
        assert!(b2_ticks.load(Ordering::SeqCst) > 0);

        sup.stop_bot(&b2).await.unwrap();
    }

    #[tokio::test]
    async fn message_deleted_purges_content_and_leaves_tombstone() {
        let storage: Arc<dyn StoragePort> =
            Arc::new(SqliteStorage::connect("sqlite::memory:").await.unwrap());
        let logs = LogsAuditService::new(storage);
        logs.record_conversation_entry(
            NewConversationEntry {
                bot_id: "bot-1".to_owned(),
                source_guild_id: "g-1".to_owned(),
                channel_id: "c-1".to_owned(),
                message_id: "m-42".to_owned(),
                source_user_id: "u-1".to_owned(),
                direction: "inbound".to_owned(),
                content: "رسالة سرية".to_owned(),
                is_dm: false,
                created_at_unix: None,
            },
            &[],
        )
        .await
        .unwrap();

        let purged = handle_message_deleted(
            &logs,
            &DeletedMessage {
                guild_id: GuildId::new("g-1"),
                channel_id: "c-1".to_owned(),
                message_id: "m-42".to_owned(),
                actor_id: "discord-gateway".to_owned(),
            },
        )
        .await
        .unwrap();
        assert_eq!(purged, 1);

        let rows = logs
            .view_conversations("owner", Some("g-1"), Some("c-1"), false, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].deleted);
        assert!(!rows[0].content.contains("رسالة سرية"));

        let tombstones = logs.list_tombstones(Some("g-1"), 10).await.unwrap();
        assert_eq!(tombstones.len(), 1);
        assert_eq!(tombstones[0].message_id, "m-42");
    }
}
