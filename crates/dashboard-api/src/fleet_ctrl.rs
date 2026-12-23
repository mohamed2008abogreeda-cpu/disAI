//! Live bot fleet control, persona versioning/diff/restore, model-chain
//! hot-swap, and audited `send-as-bot` operations (PRD Phase 3).

use core_types::{redact_secrets, BotId, GuildId};
use discord_adapter::{BotSupervisor, DiscordError, DiscordPort, OutboundMessage};
use jiff::Timestamp;
use llm_router::{ChainTarget, LlmError, LlmRouter, ModelSlot, ProviderStatus};
use logs_audit::{LogsAuditService, LogsError, NewConversationEntry};
use persona::{PersonaConfig, PersonaError, PersonaFieldDiff, PersonaRegistry, PersonaVersion};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use storage::{PersonaVersionRecord, StoragePort};
use thiserror::Error;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Errors produced by [`BotFleetController`].
#[derive(Debug, Error)]
pub enum FleetCtrlError {
    #[error("bot '{0}' not found")]
    BotNotFound(String),

    #[error("bot '{0}' already exists")]
    BotAlreadyExists(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("discord error: {0}")]
    Discord(#[from] DiscordError),

    #[error("persona error: {0}")]
    Persona(#[from] PersonaError),

    #[error("llm router error: {0}")]
    Llm(#[from] LlmError),

    #[error("logs error: {0}")]
    Logs(#[from] LogsError),

    #[error("internal lock poisoned")]
    LockPoisoned,
}

/// Summary view of a single bot returned to the dashboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotSummary {
    pub bot_id: String,
    pub display_name: String,
    pub running: bool,
    pub restarts: u64,
    pub persona_id: String,
    pub persona_name: String,
    pub persona_version: u64,
    pub chat_chain: Vec<ChainTarget>,
}

/// Input payload to register a new bot with its single fixed persona.
#[derive(Debug, Clone, Deserialize)]
pub struct RegisterBotInput {
    pub bot_id: String,
    pub display_name: String,
    pub persona: PersonaConfig,
    #[serde(default)]
    pub auto_start: bool,
}

/// All model slots and their effective chains for a bot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotChainsView {
    pub bot_id: String,
    pub slots: HashMap<String, Vec<ChainTarget>>,
}

/// Controller coordinating live bot lifecycle, personas, model chains, and `send-as-bot`.
#[derive(Clone)]
pub struct BotFleetController {
    supervisor: Arc<Mutex<BotSupervisor>>,
    personas: PersonaRegistry,
    router: LlmRouter,
    discord: Arc<dyn DiscordPort>,
    logs: Arc<LogsAuditService>,
    display_names: Arc<RwLock<HashMap<BotId, String>>>,
    secrets_to_redact: Arc<RwLock<Vec<String>>>,
    storage: Option<Arc<dyn StoragePort>>,
}

const ALL_SLOTS: [ModelSlot; 7] = [
    ModelSlot::Chat,
    ModelSlot::MemoryExtraction,
    ModelSlot::Vision,
    ModelSlot::SpeechToText,
    ModelSlot::TextToSpeech,
    ModelSlot::VoiceChat,
    ModelSlot::Gating,
];

impl BotFleetController {
    /// Creates a new controller wrapping the injected ports and registries.
    #[must_use]
    pub fn new(
        supervisor: BotSupervisor,
        personas: PersonaRegistry,
        router: LlmRouter,
        discord: Arc<dyn DiscordPort>,
        logs: Arc<LogsAuditService>,
    ) -> Self {
        Self {
            supervisor: Arc::new(Mutex::new(supervisor)),
            personas,
            router,
            discord,
            logs,
            display_names: Arc::new(RwLock::new(HashMap::new())),
            secrets_to_redact: Arc::new(RwLock::new(Vec::new())),
            storage: None,
        }
    }

    /// Attaches persistent storage so persona versions survive process restarts.
    #[must_use]
    pub fn with_storage(mut self, storage: Arc<dyn StoragePort>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Returns a handle to the shared [`PersonaRegistry`] (used by the live `TurnEngine`).
    #[must_use]
    pub fn personas(&self) -> PersonaRegistry {
        self.personas.clone()
    }

    async fn persist_persona_version(&self, bot_id: &BotId, ver: &PersonaVersion) {
        let Some(storage) = &self.storage else {
            return;
        };
        let Ok(config_json) = serde_json::to_string(&ver.config) else {
            return;
        };
        let record = PersonaVersionRecord {
            bot_id: bot_id.as_str().to_owned(),
            version: i64::try_from(ver.version).unwrap_or(i64::MAX),
            updated_by: ver.updated_by.clone(),
            config_json,
            created_at_unix: Timestamp::now().as_second(),
        };
        let _ = storage.save_persona_version(&record).await;
    }

    async fn load_persisted_persona_or_bind(
        &self,
        bot_id: &BotId,
        default_config: PersonaConfig,
        actor_id: &str,
    ) -> Result<PersonaVersion, FleetCtrlError> {
        if let Some(storage) = &self.storage {
            if let Ok(records) = storage.list_persona_versions(bot_id.as_str()).await {
                let mut hydrated: Option<PersonaVersion> = None;
                for rec in records {
                    let Ok(cfg) = serde_json::from_str::<PersonaConfig>(&rec.config_json) else {
                        continue;
                    };
                    if hydrated.is_none() {
                        hydrated = self
                            .personas
                            .bind_persona(bot_id.clone(), cfg, rec.updated_by)
                            .ok();
                    } else {
                        hydrated = self
                            .personas
                            .update_persona(bot_id, cfg, rec.updated_by)
                            .ok()
                            .or(hydrated);
                    }
                }
                if let Some(ver) = hydrated {
                    return Ok(ver);
                }
            }
        }
        let ver = self
            .personas
            .bind_persona(bot_id.clone(), default_config, actor_id)?;
        self.persist_persona_version(bot_id, &ver).await;
        Ok(ver)
    }

    /// Configures secrets that must be redacted from `send-as-bot` messages and logs (I-5).
    pub fn set_secrets_to_redact(&self, secrets: Vec<String>) -> Result<(), FleetCtrlError> {
        let mut guard = self
            .secrets_to_redact
            .write()
            .map_err(|_| FleetCtrlError::LockPoisoned)?;
        *guard = secrets;
        Ok(())
    }

    /// Registers a new bot and binds its single immutable persona ID.
    pub async fn register_bot(
        &self,
        input: RegisterBotInput,
        actor_id: &str,
    ) -> Result<BotSummary, FleetCtrlError> {
        let bot_id_str = input.bot_id.trim();
        if bot_id_str.is_empty() {
            return Err(FleetCtrlError::InvalidArgument(
                "bot_id must not be empty".to_owned(),
            ));
        }
        let display_name = if input.display_name.trim().is_empty() {
            bot_id_str.to_owned()
        } else {
            input.display_name.trim().to_owned()
        };
        let bot_id = BotId::new(bot_id_str);
        {
            let guard = self
                .display_names
                .read()
                .map_err(|_| FleetCtrlError::LockPoisoned)?;
            if guard.contains_key(&bot_id) {
                return Err(FleetCtrlError::BotAlreadyExists(bot_id_str.to_owned()));
            }
        }

        let ver = self
            .load_persisted_persona_or_bind(&bot_id, input.persona, actor_id)
            .await?;
        {
            let mut guard = self
                .display_names
                .write()
                .map_err(|_| FleetCtrlError::LockPoisoned)?;
            guard.insert(bot_id.clone(), display_name);
        }

        if input.auto_start {
            self.start_bot_internal(&bot_id).await?;
        }

        self.logs
            .append_audit(
                actor_id,
                "bot.create",
                bot_id_str,
                &json!({
                    "persona_id": ver.config.id.as_str(),
                    "auto_start": input.auto_start,
                })
                .to_string(),
                &[],
            )
            .await?;

        self.build_summary(&bot_id).await
    }

    /// Lists all registered bots with their live lifecycle state and chat model chain.
    pub async fn list_bots(&self) -> Result<Vec<BotSummary>, FleetCtrlError> {
        let ids: Vec<BotId> = {
            let guard = self
                .display_names
                .read()
                .map_err(|_| FleetCtrlError::LockPoisoned)?;
            let mut list: Vec<BotId> = guard.keys().cloned().collect();
            list.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            list
        };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.build_summary(&id).await?);
        }
        Ok(out)
    }

    /// Starts a single bot task without affecting any sibling bot.
    pub async fn start_bot(
        &self,
        bot_id: &BotId,
        actor_id: &str,
    ) -> Result<BotSummary, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        self.start_bot_internal(bot_id).await?;
        self.logs
            .append_audit(actor_id, "bot.start", bot_id.as_str(), "{}", &[])
            .await?;
        self.build_summary(bot_id).await
    }

    /// Stops a single bot task without affecting any sibling bot.
    pub async fn stop_bot(
        &self,
        bot_id: &BotId,
        actor_id: &str,
    ) -> Result<BotSummary, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        let mut sup = self.supervisor.lock().await;
        if sup.status(bot_id).is_some() {
            sup.stop_bot(bot_id).await?;
        }
        drop(sup);
        self.logs
            .append_audit(actor_id, "bot.stop", bot_id.as_str(), "{}", &[])
            .await?;
        self.build_summary(bot_id).await
    }

    /// Restarts a single bot task without affecting any sibling bot.
    pub async fn restart_bot(
        &self,
        bot_id: &BotId,
        actor_id: &str,
    ) -> Result<BotSummary, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        let mut sup = self.supervisor.lock().await;
        if sup.status(bot_id).is_some() {
            sup.restart_bot(bot_id, |mut stop| async move {
                let _ = stop.changed().await;
            })
            .await?;
        } else {
            sup.start_bot(bot_id.clone(), |mut stop| async move {
                let _ = stop.changed().await;
            })?;
        }
        drop(sup);
        self.logs
            .append_audit(actor_id, "bot.restart", bot_id.as_str(), "{}", &[])
            .await?;
        self.build_summary(bot_id).await
    }

    /// Returns the effective fallback chains across all model slots for `bot_id`.
    pub fn get_chains(&self, bot_id: &BotId) -> Result<BotChainsView, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        let mut slots = HashMap::new();
        for slot in ALL_SLOTS {
            slots.insert(
                slot.as_str().to_owned(),
                self.router.get_effective_chain(bot_id, slot)?,
            );
        }
        Ok(BotChainsView {
            bot_id: bot_id.to_string(),
            slots,
        })
    }

    /// Updates a bot's model fallback chain live without restarting the host.
    pub async fn set_chain(
        &self,
        bot_id: &BotId,
        slot: ModelSlot,
        chain: Vec<ChainTarget>,
        actor_id: &str,
    ) -> Result<BotChainsView, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        self.router
            .set_bot_chain(bot_id.clone(), slot, chain.clone())?;
        self.logs
            .append_audit(
                actor_id,
                "bot.model_chain.update",
                bot_id.as_str(),
                &json!({
                    "slot": slot.as_str(),
                    "chain": chain,
                })
                .to_string(),
                &[],
            )
            .await?;
        self.get_chains(bot_id)
    }

    /// Lists all registered LLM providers with quota limits and live counters.
    pub fn list_providers(&self) -> Result<Vec<ProviderStatus>, FleetCtrlError> {
        Ok(self.router.list_providers()?)
    }

    /// Returns the active persona version for `bot_id`.
    pub fn get_persona(&self, bot_id: &BotId) -> Result<PersonaVersion, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        Ok(self.personas.get_current(bot_id)?)
    }

    /// Updates a bot's fixed persona (creating a new version) and writes an audit event.
    pub async fn update_persona(
        &self,
        bot_id: &BotId,
        config: PersonaConfig,
        actor_id: &str,
    ) -> Result<PersonaVersion, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        let ver = self.personas.update_persona(bot_id, config, actor_id)?;
        self.persist_persona_version(bot_id, &ver).await;
        self.logs
            .append_audit(
                actor_id,
                "persona.edit",
                bot_id.as_str(),
                &json!({
                    "version": ver.version,
                    "persona_id": ver.config.id.as_str(),
                })
                .to_string(),
                &[],
            )
            .await?;
        Ok(ver)
    }

    /// Lists all stored persona versions for `bot_id`.
    pub fn list_persona_versions(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<PersonaVersion>, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        Ok(self.personas.list_versions(bot_id)?)
    }

    /// Computes field-level diffs between two persona versions.
    pub fn diff_persona_versions(
        &self,
        bot_id: &BotId,
        from_version: u64,
        to_version: u64,
    ) -> Result<Vec<PersonaFieldDiff>, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        Ok(self
            .personas
            .diff_versions(bot_id, from_version, to_version)?)
    }

    /// Restores a previous persona version by appending a new version and auditing it.
    pub async fn restore_persona(
        &self,
        bot_id: &BotId,
        target_version: u64,
        actor_id: &str,
    ) -> Result<PersonaVersion, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        let restored = self
            .personas
            .restore_version(bot_id, target_version, actor_id)?;
        self.persist_persona_version(bot_id, &restored).await;
        self.logs
            .append_audit(
                actor_id,
                "persona.restore",
                bot_id.as_str(),
                &json!({
                    "restored_from": target_version,
                    "new_version": restored.version,
                })
                .to_string(),
                &[],
            )
            .await?;
        Ok(restored)
    }

    /// Sends a manual message as `bot_id`, redacts secrets (I-5), logs it, and writes an audit record.
    pub async fn send_as_bot(
        &self,
        bot_id: &BotId,
        guild_id: &str,
        channel_id: &str,
        content: &str,
        actor_id: &str,
    ) -> Result<String, FleetCtrlError> {
        self.ensure_registered(bot_id)?;
        if content.trim().is_empty() {
            return Err(FleetCtrlError::InvalidArgument(
                "message content must not be empty".to_owned(),
            ));
        }

        let secrets = self
            .secrets_to_redact
            .read()
            .map_err(|_| FleetCtrlError::LockPoisoned)?
            .clone();
        let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
        let safe_content = redact_secrets(content.trim(), &refs);

        self.discord
            .send_message(OutboundMessage {
                bot_id: bot_id.clone(),
                guild_id: GuildId::new(guild_id),
                channel_id: channel_id.to_owned(),
                reply_to_message_id: None,
                content: safe_content.clone(),
                is_dm: false,
            })
            .await?;

        let message_id = format!("manual-{}", Uuid::new_v4());
        self.logs
            .record_conversation_entry(
                NewConversationEntry {
                    bot_id: bot_id.to_string(),
                    source_guild_id: guild_id.to_owned(),
                    channel_id: channel_id.to_owned(),
                    message_id: message_id.clone(),
                    source_user_id: actor_id.to_owned(),
                    direction: "outbound_manual".to_owned(),
                    content: safe_content,
                    is_dm: false,
                    created_at_unix: Some(Timestamp::now().as_second()),
                },
                &refs,
            )
            .await?;

        self.logs
            .append_audit(
                actor_id,
                "bot.send_as_bot",
                bot_id.as_str(),
                &json!({
                    "guild_id": guild_id,
                    "channel_id": channel_id,
                    "message_id": message_id,
                })
                .to_string(),
                &refs,
            )
            .await?;

        Ok(message_id)
    }

    fn ensure_registered(&self, bot_id: &BotId) -> Result<(), FleetCtrlError> {
        let guard = self
            .display_names
            .read()
            .map_err(|_| FleetCtrlError::LockPoisoned)?;
        if !guard.contains_key(bot_id) {
            return Err(FleetCtrlError::BotNotFound(bot_id.to_string()));
        }
        Ok(())
    }

    async fn start_bot_internal(&self, bot_id: &BotId) -> Result<(), FleetCtrlError> {
        let mut sup = self.supervisor.lock().await;
        match sup.status(bot_id) {
            Some(status) if status.running => Ok(()),
            Some(_) => {
                sup.restart_bot(bot_id, |mut stop| async move {
                    let _ = stop.changed().await;
                })
                .await?;
                Ok(())
            }
            None => {
                sup.start_bot(bot_id.clone(), |mut stop| async move {
                    let _ = stop.changed().await;
                })?;
                Ok(())
            }
        }
    }

    async fn build_summary(&self, bot_id: &BotId) -> Result<BotSummary, FleetCtrlError> {
        let display_name = {
            let guard = self
                .display_names
                .read()
                .map_err(|_| FleetCtrlError::LockPoisoned)?;
            guard
                .get(bot_id)
                .cloned()
                .ok_or_else(|| FleetCtrlError::BotNotFound(bot_id.to_string()))?
        };
        let status = self.supervisor.lock().await.status(bot_id);
        let (running, restarts) = status.map_or((false, 0), |s| (s.running, s.restarts));
        let persona = self.personas.get_current(bot_id)?;
        let chat_chain = self.router.get_effective_chain(bot_id, ModelSlot::Chat)?;

        Ok(BotSummary {
            bot_id: bot_id.to_string(),
            display_name,
            running,
            restarts,
            persona_id: persona.config.id.to_string(),
            persona_name: persona.config.name,
            persona_version: persona.version,
            chat_chain,
        })
    }
}
