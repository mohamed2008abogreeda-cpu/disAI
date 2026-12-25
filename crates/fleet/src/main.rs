#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! All-in-one binary running all Bot Fleet services in one process (PRD section 5.3).

use anyhow::{bail, Context};
use arabic_text::keyword_matches;
use async_trait::async_trait;
use auth_perms::{AuthConfig, AuthPermsService};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::{Parser, Subcommand};
use core_types::{
    BotId, PersonaId, ProfileMode, RedactedString, Scope, ServiceHealth, ServiceState,
};
use dashboard_api::{build_api_router, static_ui, ApiState, BotFleetController, RegisterBotInput};
use discord_adapter::{
    handle_message_deleted, is_valid_discord_id, run_gateway_loop, BotSupervisor, DiscordError,
    DiscordPort, DiscordRestClient, InboundEvent, LiveDiscordConfig, LiveDiscordError,
    LiveInboundEnvelope, OutboundMessage, DEFAULT_API_BASE_URL,
};
use llm_router::{
    parse_api_keys, ChainTarget, Clock, LlmProvider, LlmRouter, ModelSlot, OpenAiCompatProvider,
    PooledOpenAiCompatProvider, ProviderQuota,
};
use logs_audit::{LogsAuditService, NewErrorEntry};
use memory::{
    ArchiveStore, BackupCipher, GoogleDriveArchiveStore, InMemoryDriveFake, MemoryService,
    BACKUP_KEY_ENV,
};
use orchestrator::{TriggerFilter, TurnEngine};
use persona::{PersonaConfig, PersonaRegistry, ToneProfile};
use serde::Serialize;
use service_api::{
    HealthBackend, InProcessServiceClient, InProcessSettingsClient, ServiceClient, SettingsClient,
};
use settings::{SettingValue, SettingsRegistry, SettingsService};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use storage::{SecretCipher, SqliteStorage, StoragePort, MASTER_KEY_ENV};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

/// CLI and environment configuration for the `fleet` all-in-one binary.
#[derive(Debug, Parser)]
#[command(name = "fleet", version, about = "Bot Fleet all-in-one host")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Resource profile (`lite` for Free tier, `full` for paid tier).
    #[arg(long, env = "FLEET_PROFILE", default_value = "lite")]
    profile: ProfileMode,

    /// Socket address for the HTTP `/healthz`, `/metrics`, and `/api/v1` endpoints.
    #[arg(long, env = "FLEET_LISTEN_ADDR", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,

    /// SQLite database URL (WAL mode enabled automatically).
    #[arg(
        long,
        env = "FLEET_DATABASE_URL",
        default_value = "sqlite://fleet.db?mode=rwc"
    )]
    database_url: String,

    /// Enables development mode (allows ephemeral master/backup keys, in-memory archive fake, and non-Secure cookies).
    #[arg(long, env = "FLEET_DEV_MODE", default_value_t = false)]
    dev: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generates a new FLEET_MASTER_KEY and prints it once with a recovery warning.
    Init,
}

#[derive(Clone)]
struct AppState {
    profile: ProfileMode,
    settings_client: Arc<dyn SettingsClient>,
    services: Vec<Arc<dyn ServiceClient>>,
    api: ApiState,
    logs: Arc<LogsAuditService>,
    llm_router: LlmRouter,
    live_discord: LiveDiscordPort,
}

#[derive(Clone, Default)]
struct LiveDiscordPort {
    clients: Arc<RwLock<HashMap<BotId, DiscordRestClient>>>,
}

impl LiveDiscordPort {
    fn new() -> Self {
        Self::default()
    }

    fn register_client(&self, bot_id: BotId, client: DiscordRestClient) {
        if let Ok(mut guard) = self.clients.write() {
            guard.insert(bot_id, client);
        }
    }

    async fn send_typing(&self, bot_id: &BotId, channel_id: &str) {
        let client = self
            .clients
            .read()
            .ok()
            .and_then(|guard| guard.get(bot_id).cloned());
        if let Some(rest) = client {
            rest.send_typing(channel_id).await;
        }
    }
}

fn map_live_discord_error(err: LiveDiscordError) -> DiscordError {
    match err {
        LiveDiscordError::InvalidId(id) => DiscordError::InvalidId(id),
        LiveDiscordError::ChannelGuildMismatch {
            channel_id,
            expected_guild_id,
        } => DiscordError::ChannelGuildMismatch {
            channel_id,
            expected_guild_id,
        },
        other => DiscordError::Tombstone(format!("discord REST send failed: {other}")),
    }
}

#[async_trait]
impl DiscordPort for LiveDiscordPort {
    async fn send_message(&self, msg: OutboundMessage) -> Result<(), DiscordError> {
        if !is_valid_discord_id(&msg.channel_id) {
            return Err(DiscordError::InvalidId(msg.channel_id));
        }
        let client = self
            .clients
            .read()
            .map_err(|_| DiscordError::LockPoisoned)?
            .get(&msg.bot_id)
            .cloned()
            .ok_or_else(|| DiscordError::BotNotFound(msg.bot_id.to_string()))?;
        if !msg.is_dm {
            let guild_id = msg.guild_id.as_str();
            if !is_valid_discord_id(guild_id) {
                return Err(DiscordError::InvalidId(guild_id.to_owned()));
            }
            client
                .send_message_in_guild(
                    guild_id,
                    &msg.channel_id,
                    &msg.content,
                    msg.reply_to_message_id.as_deref(),
                )
                .await
                .map_err(map_live_discord_error)
        } else {
            client
                .send_message(
                    &msg.channel_id,
                    &msg.content,
                    msg.reply_to_message_id.as_deref(),
                )
                .await
                .map_err(map_live_discord_error)
        }
    }

    async fn next_event(&self, _bot_id: &BotId) -> Result<Option<InboundEvent>, DiscordError> {
        Ok(None)
    }
}

#[derive(Clone, Copy)]
struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

#[derive(Clone)]
struct LiveBotSpec {
    config: LiveDiscordConfig,
    system_prompt: String,
    trigger_words: Vec<String>,
    raw_token: String,
    rest: DiscordRestClient,
}

fn load_groq_api_keys() -> Vec<String> {
    let mut raw_chunks = Vec::new();
    if let Ok(path) = std::env::var("GROQ_API_KEY_FILE") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            match std::fs::read_to_string(trimmed) {
                Ok(contents) => raw_chunks.push(contents),
                Err(err) => {
                    warn!(path = %trimmed, error = %err, "failed to read GROQ_API_KEY_FILE");
                }
            }
        }
    }
    if let Ok(keys) = std::env::var("GROQ_API_KEYS") {
        if !keys.trim().is_empty() {
            raw_chunks.push(keys);
        }
    }
    if let Ok(key) = std::env::var("GROQ_API_KEY") {
        if !key.trim().is_empty() {
            raw_chunks.push(key);
        }
    }
    parse_api_keys(&raw_chunks.join("\n"))
}

fn collect_secrets_to_redact(specs: &[LiveBotSpec]) -> Vec<String> {
    let mut secrets = load_groq_api_keys();
    for var in ["GROQ_API_KEY", "FALLBACK_LLM_API_KEY"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !secrets.iter().any(|s| s == trimmed) {
                secrets.push(trimmed.to_owned());
            }
        }
    }
    for spec in specs {
        let trimmed = spec.raw_token.trim();
        if !trimmed.is_empty() {
            secrets.push(trimmed.to_owned());
        }
    }
    secrets
}

fn default_trigger_words_for_bot(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        words.push(trimmed.to_owned());
    }
    if keyword_matches(trimmed, "نورا") {
        for alias in ["نورا", "nora", "فحمة"] {
            if !words.iter().any(|w| w.eq_ignore_ascii_case(alias)) {
                words.push(alias.to_owned());
            }
        }
    } else if keyword_matches(trimmed, "ارثر") || trimmed.to_ascii_lowercase().contains("arthur")
    {
        for alias in ["ارثر", "آرثر", "arthur"] {
            if !words.iter().any(|w| w.eq_ignore_ascii_case(alias)) {
                words.push(alias.to_owned());
            }
        }
    }
    words
}

fn configure_live_llm_router() -> anyhow::Result<LlmRouter> {
    let router = LlmRouter::with_system_clock();
    let mut chain = Vec::new();

    let groq_keys = load_groq_api_keys();
    if !groq_keys.is_empty() {
        let base = std::env::var("GROQ_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://api.groq.com/openai/v1".to_owned());
        let model = std::env::var("GROQ_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "llama-3.3-70b-versatile".to_owned());
        let key_count = groq_keys.len();
        let key_count_u64 = u64::try_from(key_count).unwrap_or(1).max(1);

        let provider: Arc<dyn LlmProvider> = if key_count == 1 {
            let single = groq_keys.first().map(String::as_str).unwrap_or_default();
            Arc::new(
                OpenAiCompatProvider::new("groq", base, single)
                    .context("failed to initialize Groq provider")?,
            )
        } else {
            Arc::new(
                PooledOpenAiCompatProvider::new("groq", base, groq_keys)
                    .context("failed to initialize pooled Groq provider")?,
            )
        };

        let quota = ProviderQuota {
            rpm_limit: std::env::var("GROQ_RPM_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| 30_u64.saturating_mul(key_count_u64)),
            rpd_limit: std::env::var("GROQ_RPD_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| 1_000_u64.saturating_mul(key_count_u64)),
            tpm_limit: std::env::var("GROQ_TPM_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| 12_000_u64.saturating_mul(key_count_u64)),
        };
        router
            .register_provider(provider, quota)
            .context("failed to register Groq provider")?;
        chain.push(ChainTarget {
            provider_id: "groq".to_owned(),
            model: model.clone(),
        });
        info!(
            provider = "groq",
            model = %model,
            key_count,
            "registered live Groq LLM provider"
        );
    }

    if let (Ok(key), Ok(base), Ok(model)) = (
        std::env::var("FALLBACK_LLM_API_KEY"),
        std::env::var("FALLBACK_LLM_BASE_URL"),
        std::env::var("FALLBACK_LLM_MODEL"),
    ) {
        if !key.trim().is_empty() && !base.trim().is_empty() && !model.trim().is_empty() {
            let provider = Arc::new(
                OpenAiCompatProvider::new("fallback", base.trim(), key.trim())
                    .context("failed to initialize fallback LLM provider")?,
            );
            router
                .register_provider(provider, ProviderQuota::default())
                .context("failed to register fallback LLM provider")?;
            chain.push(ChainTarget {
                provider_id: "fallback".to_owned(),
                model: model.trim().to_owned(),
            });
            info!(provider = "fallback", model = %model.trim(), "registered fallback LLM provider");
        }
    }

    if !chain.is_empty() {
        router
            .set_default_chain(ModelSlot::Chat, chain)
            .context("failed to set default chat fallback chain")?;
    }

    Ok(router)
}

fn load_live_bots_from_env() -> anyhow::Result<Vec<LiveBotSpec>> {
    let mut specs = Vec::new();
    for idx in 1..=10 {
        let token_var = format!("DISCORD_BOT_{idx}_TOKEN");
        let Ok(token) = std::env::var(&token_var) else {
            continue;
        };
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let name = std::env::var(format!("DISCORD_BOT_{idx}_NAME"))
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| format!("bot-{idx}"));
        let prompt = std::env::var(format!("DISCORD_BOT_{idx}_PROMPT"))
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "أنت {name}، مساعد ذكي وودود في ديسكورد. أجب بنفس لغة المستخدم وبأسلوب طبيعي ومختصر."
                )
            });
        let trigger_words = match std::env::var(format!("DISCORD_BOT_{idx}_TRIGGERS")) {
            Ok(raw) if !raw.trim().is_empty() => raw
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            _ => default_trigger_words_for_bot(&name),
        };
        let bot_id = BotId::new(format!("bot-{idx}"));
        let redacted = RedactedString::new(token.to_owned());
        let rest = DiscordRestClient::new(DEFAULT_API_BASE_URL, redacted.clone())
            .with_context(|| format!("failed to build REST client for {name}"))?;
        let config = LiveDiscordConfig::new(bot_id, name, token.to_owned());
        specs.push(LiveBotSpec {
            config,
            system_prompt: prompt,
            trigger_words,
            raw_token: token.to_owned(),
            rest,
        });
    }
    Ok(specs)
}

fn spawn_live_discord_runtime(
    specs: Vec<LiveBotSpec>,
    live_discord: LiveDiscordPort,
    turn_engine: Arc<TurnEngine>,
    logs: Arc<LogsAuditService>,
    shutdown_rx: watch::Receiver<bool>,
) -> Vec<tokio::task::JoinHandle<()>> {
    if specs.is_empty() {
        return Vec::new();
    }

    let (events_tx, mut events_rx) = mpsc::channel::<LiveInboundEnvelope>(256);
    let mut handles = Vec::new();

    for spec in specs {
        let bot_id = spec.config.bot_id.clone();
        let name = spec.config.display_name.clone();
        live_discord.register_client(bot_id.clone(), spec.rest);
        let cfg = spec.config;
        let tx = events_tx.clone();
        let stop = shutdown_rx.clone();
        info!(bot = %bot_id, name = %name, "spawning live Discord gateway worker");
        handles.push(tokio::spawn(async move {
            run_gateway_loop(cfg, tx, stop).await;
        }));
    }
    drop(events_tx);

    let mut stop_dispatch = shutdown_rx;
    let dispatch_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_dispatch.changed() => {
                    if *stop_dispatch.borrow() {
                        break;
                    }
                }
                maybe_env = events_rx.recv() => {
                    let Some(env) = maybe_env else {
                        break;
                    };
                    match env.event {
                        InboundEvent::MessageDeleted(del) => {
                            if let Err(err) = handle_message_deleted(&logs, &del).await {
                                warn!(error = %err, "failed to record message-delete tombstone");
                            }
                        }
                        InboundEvent::Message(mut msg) => {
                            if msg.author_is_bot {
                                continue;
                            }
                            if !env.bot_user_id.is_empty() {
                                msg.content = msg
                                    .content
                                    .replace(&format!("<@{}>", env.bot_user_id), "")
                                    .replace(&format!("<@!{}>", env.bot_user_id), "")
                                    .trim()
                                    .to_owned();
                            }
                            if msg.content.trim().is_empty() {
                                continue;
                            }
                            if msg.is_dm || msg.mentions_bot || msg.is_reply_to_bot {
                                live_discord.send_typing(&env.bot_id, &msg.channel_id).await;
                            }
                            if let Err(err) = turn_engine.handle_message(&env.bot_id, &msg).await {
                                warn!(
                                    bot = %env.bot_id,
                                    channel = %msg.channel_id,
                                    error = %err,
                                    "TurnEngine failed handling Discord message"
                                );
                                let _ = logs
                                    .record_error(
                                        NewErrorEntry {
                                            service: "orchestrator".to_owned(),
                                            error_code: "turn_failed".to_owned(),
                                            message: err.to_string(),
                                            detail_json: "{}".to_owned(),
                                            source_guild_id: Some(
                                                msg.guild_id.as_str().to_owned(),
                                            ),
                                            source_user_id: Some(
                                                msg.author_id.as_str().to_owned(),
                                            ),
                                        },
                                        &[],
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        }
    });
    handles.push(dispatch_handle);
    handles
}

#[derive(Debug, Serialize)]
struct HealthzPayload {
    status: &'static str,
    profile: ProfileMode,
    services: Vec<ServiceHealth>,
}

const GDRIVE_ACCESS_TOKEN_ENV: &str = "FLEET_GDRIVE_ACCESS_TOKEN";
const GDRIVE_FOLDER_ID_ENV: &str = "FLEET_GDRIVE_FOLDER_ID";

fn resolve_backup_cipher(
    raw_key: Result<String, std::env::VarError>,
    dev_mode: bool,
) -> anyhow::Result<BackupCipher> {
    match raw_key {
        Ok(val) if !val.trim().is_empty() => {
            BackupCipher::from_base64(&val).context("invalid FLEET_BACKUP_KEY")
        }
        Ok(_) if dev_mode => {
            warn!(
                "{BACKUP_KEY_ENV} is blank in development mode; using ephemeral backup encryption key"
            );
            Ok(BackupCipher::generate_ephemeral())
        }
        Ok(_) => {
            bail!("refusing to start in non-development mode with blank {BACKUP_KEY_ENV}")
        }
        Err(std::env::VarError::NotPresent) if dev_mode => {
            warn!(
                "{BACKUP_KEY_ENV} not set in development mode; using ephemeral backup encryption key"
            );
            Ok(BackupCipher::generate_ephemeral())
        }
        Err(std::env::VarError::NotPresent) => {
            bail!("refusing to start in non-development mode without {BACKUP_KEY_ENV}")
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{BACKUP_KEY_ENV} is not valid UTF-8")
        }
    }
}

fn load_backup_cipher(dev_mode: bool) -> anyhow::Result<BackupCipher> {
    resolve_backup_cipher(std::env::var(BACKUP_KEY_ENV), dev_mode)
}

fn resolve_archive_store(
    raw_token: Result<String, std::env::VarError>,
    raw_folder: Result<String, std::env::VarError>,
    dev_mode: bool,
) -> anyhow::Result<Arc<dyn ArchiveStore>> {
    let token = match raw_token {
        Ok(val) => {
            let trimmed = val.trim().to_owned();
            if trimmed.is_empty() {
                if dev_mode {
                    warn!(
                        "{GDRIVE_ACCESS_TOKEN_ENV} is blank in development mode; using in-memory backup archive fake"
                    );
                    return Ok(Arc::new(InMemoryDriveFake::new()));
                }
                bail!(
                    "refusing to start in non-development mode with blank {GDRIVE_ACCESS_TOKEN_ENV}"
                );
            }
            trimmed
        }
        Err(std::env::VarError::NotPresent) if dev_mode => {
            warn!(
                "{GDRIVE_ACCESS_TOKEN_ENV} not set in development mode; using in-memory backup archive fake"
            );
            return Ok(Arc::new(InMemoryDriveFake::new()));
        }
        Err(std::env::VarError::NotPresent) => {
            bail!("refusing to start in non-development mode without {GDRIVE_ACCESS_TOKEN_ENV}");
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{GDRIVE_ACCESS_TOKEN_ENV} is not valid UTF-8")
        }
    };

    let folder = match raw_folder {
        Ok(val) => {
            let trimmed = val.trim().to_owned();
            if trimmed.is_empty() {
                if dev_mode {
                    warn!(
                        "{GDRIVE_FOLDER_ID_ENV} is blank in development mode; using unscoped Google Drive archive store"
                    );
                    None
                } else {
                    bail!(
                        "refusing to start in non-development mode with blank {GDRIVE_FOLDER_ID_ENV}"
                    );
                }
            } else {
                Some(trimmed)
            }
        }
        Err(std::env::VarError::NotPresent) if dev_mode => {
            warn!(
                "{GDRIVE_FOLDER_ID_ENV} not set in development mode; using unscoped Google Drive archive store"
            );
            None
        }
        Err(std::env::VarError::NotPresent) => {
            bail!("refusing to start in non-development mode without {GDRIVE_FOLDER_ID_ENV}");
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{GDRIVE_FOLDER_ID_ENV} is not valid UTF-8")
        }
    };

    let drive = GoogleDriveArchiveStore::new(token, folder)
        .context("failed to initialize Google Drive archive store")?;
    Ok(Arc::new(drive))
}

fn load_archive_store(dev_mode: bool) -> anyhow::Result<Arc<dyn ArchiveStore>> {
    resolve_archive_store(
        std::env::var(GDRIVE_ACCESS_TOKEN_ENV),
        std::env::var(GDRIVE_FOLDER_ID_ENV),
        dev_mode,
    )
}

fn load_master_cipher(dev_mode: bool) -> anyhow::Result<SecretCipher> {
    match SecretCipher::from_env() {
        Ok(cipher) => Ok(cipher),
        Err(err) if dev_mode => {
            warn!(
                reason = %err,
                "FLEET_MASTER_KEY unavailable in development mode; using ephemeral in-memory key"
            );
            Ok(SecretCipher::generate_ephemeral())
        }
        Err(err) => bail!(
            "refusing to start in non-development mode without a valid {MASTER_KEY_ENV}: {err}. \
             Run `fleet init` to generate one."
        ),
    }
}

fn run_init() {
    let key = SecretCipher::generate_key_base64();
    println!("================================================================");
    println!("Bot Fleet — First-Run Master Key Setup");
    println!("================================================================");
    println!();
    println!("Set the following environment variable in your host panel:");
    println!();
    println!("    {MASTER_KEY_ENV}={}", key.as_str());
    println!();
    println!("WARNING: This key is displayed ONCE and is NOT written to disk");
    println!("or logs. Store it in a password manager. Losing it makes all");
    println!("stored secrets and TOTP configurations unrecoverable.");
    println!("================================================================");
}

async fn init_state(
    profile: ProfileMode,
    database_url: &str,
    cipher: SecretCipher,
    dev_mode: bool,
) -> anyhow::Result<AppState> {
    let sqlite = SqliteStorage::connect(database_url)
        .await
        .context("failed to initialize SQLite storage and run migrations")?;
    let storage: Arc<dyn StoragePort> = Arc::new(sqlite);

    let registry = Arc::new(
        SettingsRegistry::with_core_defaults().context("failed to initialize settings registry")?,
    );
    registry
        .hydrate_from_storage(storage.as_ref())
        .await
        .context("failed to hydrate settings from storage")?;
    registry
        .set(
            "ops.profile",
            Scope::Global,
            SettingValue::String(profile.as_str().to_owned()),
            "fleet-bootstrap",
        )
        .context("failed to apply initial ops.profile setting")?;

    // Voice runs only in `full` by default, though its stub descriptor stays inspectable.
    if profile == ProfileMode::Full {
        registry
            .set(
                "voice.enabled",
                Scope::Global,
                SettingValue::Bool(true),
                "fleet-bootstrap",
            )
            .context("failed to enable voice for full profile")?;
    }

    let settings_backend = Arc::new(SettingsService::new(Arc::clone(&registry)));
    let settings_client: Arc<dyn SettingsClient> =
        Arc::new(InProcessSettingsClient::new(settings_backend.clone()));

    let auth_backend = Arc::new(AuthPermsService::new(
        Arc::clone(&storage),
        cipher.clone(),
        AuthConfig::default(),
    ));
    let logs_backend = Arc::new(LogsAuditService::new(Arc::clone(&storage)));
    let archive_store = load_archive_store(dev_mode)?;
    let backup_cipher = load_backup_cipher(dev_mode)?;
    let memory_backend = Arc::new(MemoryService::new(
        Arc::clone(&storage),
        Arc::clone(&logs_backend),
        Arc::clone(&registry),
        archive_store,
        backup_cipher,
    ));
    let live_discord = LiveDiscordPort::new();
    let discord_port: Arc<dyn DiscordPort> = Arc::new(live_discord.clone());
    let llm_router = configure_live_llm_router()?;
    let bots_ctrl = Arc::new(
        BotFleetController::new(
            BotSupervisor::new(),
            PersonaRegistry::new(),
            llm_router.clone(),
            discord_port,
            Arc::clone(&logs_backend),
        )
        .with_storage(Arc::clone(&storage)),
    );

    let services: Vec<Arc<dyn ServiceClient>> = vec![
        Arc::new(InProcessServiceClient::new(settings_backend)),
        Arc::new(InProcessServiceClient::new(Arc::new(
            discord_adapter::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            orchestrator::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            llm_router::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(
            Arc::clone(&memory_backend) as Arc<dyn HealthBackend>
        )),
        Arc::new(InProcessServiceClient::new(Arc::new(
            persona::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            learning::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(tools::stub_backend()))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            scheduler::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(media::stub_backend()))),
        Arc::new(InProcessServiceClient::new(
            Arc::clone(&auth_backend) as Arc<dyn HealthBackend>
        )),
        Arc::new(InProcessServiceClient::new(
            Arc::clone(&logs_backend) as Arc<dyn HealthBackend>
        )),
        Arc::new(InProcessServiceClient::new(Arc::new(
            dashboard_api::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(voice::stub_backend()))),
    ];

    let api = ApiState {
        storage,
        cipher,
        auth: auth_backend,
        logs: Arc::clone(&logs_backend),
        settings: registry,
        bots: bots_ctrl,
        memory: memory_backend,
        secure_cookies: !dev_mode,
    };

    Ok(AppState {
        profile,
        settings_client,
        services,
        api,
        logs: logs_backend,
        llm_router,
        live_discord,
    })
}

fn build_router(state: AppState) -> Router {
    let api_router = build_api_router(state.api.clone());
    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(state)
        .merge(api_router)
        .fallback(static_ui::fallback_handler)
}

async fn healthz_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mut results = Vec::with_capacity(state.services.len());
    let mut all_healthy = true;

    for svc in &state.services {
        match svc.health_check("fleet-healthz").await {
            Ok(health) => {
                if health.state != ServiceState::Healthy {
                    all_healthy = false;
                }
                results.push(health);
            }
            Err(err) => {
                all_healthy = false;
                results.push(ServiceHealth {
                    service_name: "unknown".to_owned(),
                    state: ServiceState::Unhealthy,
                    message: err.to_string(),
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                });
            }
        }
    }

    let code = if all_healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let payload = HealthzPayload {
        status: if all_healthy { "ok" } else { "degraded" },
        profile: state.profile,
        services: results,
    };

    (code, Json(payload))
}

async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mut healthy_count: usize = 0;
    for svc in &state.services {
        if let Ok(h) = svc.health_check("fleet-metrics").await {
            if h.state == ServiceState::Healthy {
                healthy_count += 1;
            }
        }
    }

    let setting_count = state
        .settings_client
        .list_settings("")
        .await
        .map_or(0, |items| items.len());

    let body = format!(
        "# HELP fleet_services_total Total registered in-process services\n\
         # TYPE fleet_services_total gauge\n\
         fleet_services_total{{profile=\"{}\"}} {}\n\
         # HELP fleet_services_healthy Healthy registered in-process services\n\
         # TYPE fleet_services_healthy gauge\n\
         fleet_services_healthy{{profile=\"{}\"}} {}\n\
         # HELP fleet_settings_registered Number of registered settings\n\
         # TYPE fleet_settings_registered gauge\n\
         fleet_settings_registered {}\n",
        state.profile,
        state.services.len(),
        state.profile,
        healthy_count,
        setting_count,
    );

    (
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "failed to install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(err) => {
                warn!(error = %err, "failed to install SIGTERM handler");
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

fn init_tracing() {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .json()
        .init();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if matches!(cli.command, Some(Command::Init)) {
        run_init();
        return Ok(());
    }

    init_tracing();
    let cipher = load_master_cipher(cli.dev)?;
    let state = init_state(cli.profile, &cli.database_url, cipher, cli.dev).await?;
    let service_count = state.services.len();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let retention_task =
        Arc::clone(&state.logs).spawn_retention_job(Duration::from_secs(3600), shutdown_rx.clone());
    let live_bots = load_live_bots_from_env()?;
    let secrets_to_redact = collect_secrets_to_redact(&live_bots);
    if let Err(err) = state
        .api
        .bots
        .set_secrets_to_redact(secrets_to_redact.clone())
    {
        warn!(error = %err, "failed to configure secret redaction on dashboard controller");
    }
    for spec in &live_bots {
        let bot_id_str = spec.config.bot_id.as_str().to_owned();
        let display_name = spec.config.display_name.clone();
        let persona = PersonaConfig {
            id: PersonaId::new(format!("persona-{bot_id_str}")),
            name: display_name.clone(),
            description: spec.system_prompt.clone(),
            description_enabled: true,
            personality: String::new(),
            personality_enabled: true,
            speech_style: String::new(),
            speech_style_enabled: true,
            pinned_dialect: None,
            tone_profile: ToneProfile::Neutral,
            profanity_level: 0,
            greeting_message: String::new(),
            trigger_words: spec.trigger_words.clone(),
            lore_enabled: true,
            lore: Vec::new(),
        };
        if let Err(err) = state
            .api
            .bots
            .register_bot(
                RegisterBotInput {
                    bot_id: bot_id_str.clone(),
                    display_name: display_name.clone(),
                    persona,
                    auto_start: true,
                },
                "fleet-bootstrap",
            )
            .await
        {
            warn!(bot = %bot_id_str, error = %err, "failed to register live bot in dashboard controller");
        }
    }
    let turn_engine = Arc::new(
        TurnEngine::new(
            TriggerFilter::new(Arc::new(SystemClock)),
            state.api.bots.personas(),
            state.llm_router.clone(),
            Arc::new(state.live_discord.clone()),
            Arc::clone(&state.logs),
            Arc::clone(&state.api.settings),
        )
        .with_memory(Arc::clone(&state.api.memory))
        .with_secrets_to_redact(secrets_to_redact),
    );
    let live_handles = spawn_live_discord_runtime(
        live_bots,
        state.live_discord.clone(),
        turn_engine,
        Arc::clone(&state.logs),
        shutdown_rx,
    );

    let app = build_router(state);
    let listener = TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("failed to bind HTTP listener on {}", cli.listen))?;

    info!(
        profile = %cli.profile,
        listen = %cli.listen,
        services = service_count,
        live_discord_tasks = live_handles.len(),
        dev_mode = cli.dev,
        "fleet all-in-one host started"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .context("HTTP server exited with error")?;

    for handle in live_handles {
        let _ = handle.await;
    }
    let _ = retention_task.await;
    info!("fleet host shut down cleanly");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use service_api::GetSettingReq;

    #[test]
    fn non_dev_mode_refuses_missing_master_key() {
        // Ensure env var is unset for this test case.
        std::env::remove_var(MASTER_KEY_ENV);
        assert!(load_master_cipher(false).is_err());
        assert!(load_master_cipher(true).is_ok());
    }

    #[test]
    fn resolve_backup_cipher_enforces_non_dev_fail_closed() {
        let valid_key = SecretCipher::generate_key_base64().as_str().to_owned();

        assert!(resolve_backup_cipher(Ok(valid_key.clone()), false).is_ok());
        assert!(resolve_backup_cipher(Ok(valid_key), true).is_ok());

        let missing_err = resolve_backup_cipher(Err(std::env::VarError::NotPresent), false)
            .unwrap_err()
            .to_string();
        assert!(missing_err.contains(BACKUP_KEY_ENV));
        assert!(resolve_backup_cipher(Err(std::env::VarError::NotPresent), true).is_ok());

        let blank_err = resolve_backup_cipher(Ok("   ".to_owned()), false)
            .unwrap_err()
            .to_string();
        assert!(blank_err.contains(BACKUP_KEY_ENV));
        assert!(resolve_backup_cipher(Ok("   ".to_owned()), true).is_ok());

        let invalid_non_dev = resolve_backup_cipher(Ok("not-valid-base64!!!".to_owned()), false)
            .unwrap_err()
            .to_string();
        assert!(invalid_non_dev.contains(BACKUP_KEY_ENV));
        assert!(resolve_backup_cipher(Ok("not-valid-base64!!!".to_owned()), true).is_err());
    }

    #[test]
    fn resolve_archive_store_enforces_non_dev_fail_closed() {
        let missing_token = resolve_archive_store(
            Err(std::env::VarError::NotPresent),
            Ok("folder-id".to_owned()),
            false,
        )
        .err()
        .unwrap()
        .to_string();
        assert!(missing_token.contains(GDRIVE_ACCESS_TOKEN_ENV));
        assert!(resolve_archive_store(
            Err(std::env::VarError::NotPresent),
            Err(std::env::VarError::NotPresent),
            true,
        )
        .is_ok());

        let blank_token =
            resolve_archive_store(Ok("  ".to_owned()), Ok("folder-id".to_owned()), false)
                .err()
                .unwrap()
                .to_string();
        assert!(blank_token.contains(GDRIVE_ACCESS_TOKEN_ENV));
        assert!(resolve_archive_store(
            Ok("  ".to_owned()),
            Err(std::env::VarError::NotPresent),
            true
        )
        .is_ok());

        let missing_folder = resolve_archive_store(
            Ok("token".to_owned()),
            Err(std::env::VarError::NotPresent),
            false,
        )
        .err()
        .unwrap()
        .to_string();
        assert!(missing_folder.contains(GDRIVE_FOLDER_ID_ENV));
        assert!(resolve_archive_store(
            Ok("token".to_owned()),
            Err(std::env::VarError::NotPresent),
            true,
        )
        .is_ok());

        let blank_folder = resolve_archive_store(Ok("token".to_owned()), Ok(" ".to_owned()), false)
            .err()
            .unwrap()
            .to_string();
        assert!(blank_folder.contains(GDRIVE_FOLDER_ID_ENV));
        assert!(resolve_archive_store(Ok("token".to_owned()), Ok(" ".to_owned()), true).is_ok());

        assert!(
            resolve_archive_store(Ok("token".to_owned()), Ok("folder-id".to_owned()), false)
                .is_ok()
        );
    }

    #[test]
    fn resolve_backup_cipher_does_not_echo_non_unicode_secret() {
        let canary = "canary-secret-value";
        for dev_mode in [false, true] {
            let Err(err) = resolve_backup_cipher(
                Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
                    canary,
                ))),
                dev_mode,
            ) else {
                panic!("non-UTF-8 backup key must return Err");
            };
            let msg = err.to_string();
            assert!(msg.contains(BACKUP_KEY_ENV));
            assert!(!msg.contains(canary), "error leaked raw env value: {msg}");
        }
    }

    #[test]
    fn resolve_archive_store_does_not_echo_non_unicode_secrets() {
        let canary = "canary-secret-value";
        for dev_mode in [false, true] {
            let Err(token_err) = resolve_archive_store(
                Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
                    canary,
                ))),
                Ok("folder-id".to_owned()),
                dev_mode,
            ) else {
                panic!("non-UTF-8 Drive access token must return Err");
            };
            let token_msg = token_err.to_string();
            assert!(token_msg.contains(GDRIVE_ACCESS_TOKEN_ENV));
            assert!(
                !token_msg.contains(canary),
                "error leaked raw env value: {token_msg}"
            );

            let Err(folder_err) = resolve_archive_store(
                Ok("token".to_owned()),
                Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
                    canary,
                ))),
                dev_mode,
            ) else {
                panic!("non-UTF-8 Drive folder ID must return Err");
            };
            let folder_msg = folder_err.to_string();
            assert!(folder_msg.contains(GDRIVE_FOLDER_ID_ENV));
            assert!(
                !folder_msg.contains(canary),
                "error leaked raw env value: {folder_msg}"
            );
        }
    }

    #[tokio::test]
    async fn lite_and_full_profiles_configure_voice_default() {
        let lite = init_state(
            ProfileMode::Lite,
            "sqlite::memory:",
            SecretCipher::generate_ephemeral(),
            true,
        )
        .await
        .unwrap();
        assert_eq!(lite.services.len(), 14);
        let lite_voice = lite
            .settings_client
            .get_setting(GetSettingReq {
                key: "voice.enabled".to_owned(),
                user_id: None,
                server_id: None,
                bot_id: None,
            })
            .await
            .unwrap();
        assert_eq!(lite_voice.value_json, "false");

        let full = init_state(
            ProfileMode::Full,
            "sqlite::memory:",
            SecretCipher::generate_ephemeral(),
            true,
        )
        .await
        .unwrap();
        assert_eq!(full.services.len(), 14);
        let full_voice = full
            .settings_client
            .get_setting(GetSettingReq {
                key: "voice.enabled".to_owned(),
                user_id: None,
                server_id: None,
                bot_id: None,
            })
            .await
            .unwrap();
        assert_eq!(full_voice.value_json, "true");
    }

    #[tokio::test]
    async fn healthz_metrics_and_openapi_endpoints_serve() {
        let state = init_state(
            ProfileMode::Lite,
            "sqlite::memory:",
            SecretCipher::generate_ephemeral(),
            true,
        )
        .await
        .unwrap();
        let app = build_router(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).await.unwrap();
        assert!(buf.starts_with("HTTP/1.1 200 OK"));
        assert!(buf.contains("\"status\":\"ok\""));
        assert!(buf.contains("auth-perms"));
        assert!(buf.contains("logs-audit"));

        let mut metrics_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        metrics_stream
            .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut metrics_buf = String::new();
        metrics_stream
            .read_to_string(&mut metrics_buf)
            .await
            .unwrap();
        assert!(metrics_buf.starts_with("HTTP/1.1 200 OK"));
        assert!(metrics_buf.contains("fleet_services_healthy{profile=\"lite\"} 14"));

        let mut api_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        api_stream
            .write_all(
                b"GET /api/v1/openapi.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut api_buf = String::new();
        api_stream.read_to_string(&mut api_buf).await.unwrap();
        assert!(api_buf.starts_with("HTTP/1.1 200 OK"));
        assert!(api_buf.contains("\"openapi\":\"3.1.0\""));

        let _ = tx.send(());
        server.await.unwrap();
    }
}
