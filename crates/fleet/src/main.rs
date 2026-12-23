#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! All-in-one binary running all Bot Fleet services in one process (PRD section 5.3).

use anyhow::{bail, Context};
use arabic_text::keyword_matches;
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
    handle_message_deleted, run_gateway_loop, BotSupervisor, DiscordPort, DiscordRestClient,
    InMemoryDiscordFake, InboundEvent, LiveDiscordConfig, LiveInboundEnvelope,
    DEFAULT_API_BASE_URL,
};
use llm_router::{
    ChainTarget, ChatMessage, ChatRole, LlmRequest, LlmRouter, ModelSlot, OpenAiCompatProvider,
    ProviderQuota, RequestPriority,
};
use logs_audit::{LogsAuditService, NewConversationEntry, NewErrorEntry};
use memory::{
    ArchiveStore, BackupCipher, GoogleDriveArchiveStore, InMemoryDriveFake, MemoryService,
    BACKUP_KEY_ENV,
};
use persona::{PersonaConfig, PersonaRegistry, ToneProfile};
use serde::Serialize;
use service_api::{
    HealthBackend, InProcessServiceClient, InProcessSettingsClient, ServiceClient, SettingsClient,
};
use settings::{SettingValue, SettingsRegistry, SettingsService};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use storage::{SecretCipher, SqliteStorage, StoragePort, MASTER_KEY_ENV};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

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

    /// Enables development mode (allows starting without FLEET_MASTER_KEY and non-Secure cookies).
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
}

#[derive(Clone)]
struct LiveBotSpec {
    config: LiveDiscordConfig,
    system_prompt: String,
    trigger_words: Vec<String>,
    rest: DiscordRestClient,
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

fn matches_trigger_word(content: &str, trigger_words: &[String]) -> bool {
    trigger_words
        .iter()
        .any(|kw| !kw.trim().is_empty() && keyword_matches(content, kw))
}

fn configure_live_llm_router() -> anyhow::Result<LlmRouter> {
    let router = LlmRouter::with_system_clock();
    let mut chain = Vec::new();

    if let Ok(key) = std::env::var("GROQ_API_KEY") {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let base = std::env::var("GROQ_BASE_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "https://api.groq.com/openai/v1".to_owned());
            let model = std::env::var("GROQ_MODEL")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "llama-3.3-70b-versatile".to_owned());
            let provider = Arc::new(
                OpenAiCompatProvider::new("groq", base, trimmed)
                    .context("failed to initialize Groq provider")?,
            );
            let quota = ProviderQuota {
                rpm_limit: std::env::var("GROQ_RPM_LIMIT")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(30),
                rpd_limit: std::env::var("GROQ_RPD_LIMIT")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1_000),
                tpm_limit: std::env::var("GROQ_TPM_LIMIT")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(12_000),
            };
            router
                .register_provider(provider, quota)
                .context("failed to register Groq provider")?;
            chain.push(ChainTarget {
                provider_id: "groq".to_owned(),
                model: model.clone(),
            });
            info!(provider = "groq", model = %model, "registered live Groq LLM provider");
        }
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
            rest,
        });
    }
    Ok(specs)
}

fn spawn_live_discord_runtime(
    specs: Vec<LiveBotSpec>,
    llm_router: LlmRouter,
    logs: Arc<LogsAuditService>,
    memory: Arc<MemoryService>,
    shutdown_rx: watch::Receiver<bool>,
) -> Vec<tokio::task::JoinHandle<()>> {
    if specs.is_empty() {
        return Vec::new();
    }

    let (events_tx, mut events_rx) = mpsc::channel::<LiveInboundEnvelope>(256);
    let mut rest_map: HashMap<BotId, LiveBotSpec> = HashMap::new();
    let mut handles = Vec::new();

    for spec in specs {
        let bot_id = spec.config.bot_id.clone();
        let name = spec.config.display_name.clone();
        let cfg = spec.config.clone();
        let tx = events_tx.clone();
        let stop = shutdown_rx.clone();
        rest_map.insert(bot_id.clone(), spec);
        info!(bot = %bot_id, name = %name, "spawning live Discord gateway worker");
        handles.push(tokio::spawn(async move {
            run_gateway_loop(cfg, tx, stop).await;
        }));
    }
    drop(events_tx);

    let mut stop_dispatch = shutdown_rx;
    let dispatch_handle = tokio::spawn(async move {
        let mut histories: HashMap<(BotId, String), VecDeque<ChatMessage>> = HashMap::new();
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
                        InboundEvent::Message(msg) => {
                            if msg.author_is_bot {
                                continue;
                            }
                            let Some(spec) = rest_map.get(&env.bot_id) else {
                                continue;
                            };
                            let triggered = msg.is_dm
                                || msg.mentions_bot
                                || msg.is_reply_to_bot
                                || matches_trigger_word(&msg.content, &spec.trigger_words);
                            if !triggered {
                                continue;
                            }
                            let cleaned = if env.bot_user_id.is_empty() {
                                msg.content.trim().to_owned()
                            } else {
                                msg.content
                                    .replace(&format!("<@{}>", env.bot_user_id), "")
                                    .replace(&format!("<@!{}>", env.bot_user_id), "")
                                    .trim()
                                    .to_owned()
                            };
                            if cleaned.is_empty() {
                                continue;
                            }

                            if let Err(err) = logs
                                .record_conversation_entry(
                                    NewConversationEntry {
                                        bot_id: env.bot_id.as_str().to_owned(),
                                        source_guild_id: msg.guild_id.as_str().to_owned(),
                                        channel_id: msg.channel_id.clone(),
                                        message_id: msg.message_id.clone(),
                                        source_user_id: msg.author_id.as_str().to_owned(),
                                        direction: "in".to_owned(),
                                        content: cleaned.clone(),
                                        is_dm: msg.is_dm,
                                        created_at_unix: None,
                                    },
                                    &[],
                                )
                                .await
                            {
                                warn!(error = %err, "failed to record inbound conversation log");
                            }

                            let mut system_content = spec.system_prompt.clone();
                            match memory
                                .build_prompt_context(
                                    env.bot_id.as_str(),
                                    msg.guild_id.as_str(),
                                    msg.author_id.as_str(),
                                    &cleaned,
                                )
                                .await
                            {
                                Ok(ctx) => {
                                    if let Some(profile_snippet) = ctx.speaker_profile_snippet {
                                        system_content.push_str("\n\n[Speaker Profile]\n");
                                        system_content.push_str(&profile_snippet);
                                    }
                                    if !ctx.relevant_memories.is_empty() {
                                        system_content.push_str("\n\n[Relevant Memories]\n");
                                        for mem in &ctx.relevant_memories {
                                            system_content.push_str("- ");
                                            system_content.push_str(mem);
                                            system_content.push('\n');
                                        }
                                    }
                                }
                                Err(err) => {
                                    warn!(
                                        bot = %env.bot_id,
                                        error = %err,
                                        "failed to build memory prompt context"
                                    );
                                }
                            }

                            spec.rest.send_typing(&msg.channel_id).await;
                            let hist_key = (env.bot_id.clone(), msg.channel_id.clone());
                            let history = histories.entry(hist_key).or_default();
                            let mut messages = Vec::with_capacity(history.len() + 2);
                            messages.push(ChatMessage {
                                role: ChatRole::System,
                                content: system_content,
                            });
                            messages.extend(history.iter().cloned());
                            messages.push(ChatMessage {
                                role: ChatRole::User,
                                content: cleaned.clone(),
                            });

                            let req = LlmRequest {
                                bot_id: env.bot_id.clone(),
                                guild_id: (!msg.is_dm).then_some(msg.guild_id.clone()),
                                slot: ModelSlot::Chat,
                                priority: RequestPriority::Interactive,
                                messages,
                                max_tokens: 700,
                                temperature: 0.7,
                                estimated_prompt_tokens: (cleaned.len() / 3).max(64) as u64,
                            };

                            match llm_router.route(&req).await {
                                Ok(resp) => {
                                    let reply = resp.content.trim().to_owned();
                                    if !reply.is_empty() {
                                        if let Err(err) = spec
                                            .rest
                                            .send_message(
                                                &msg.channel_id,
                                                &reply,
                                                Some(&msg.message_id),
                                            )
                                            .await
                                        {
                                            error!(
                                                bot = %env.bot_id,
                                                channel = %msg.channel_id,
                                                error = %err,
                                                "failed to send Discord reply"
                                            );
                                            let _ = logs
                                                .record_error(
                                                    NewErrorEntry {
                                                        service: "discord-adapter".to_owned(),
                                                        error_code: "send_failed".to_owned(),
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
                                        } else {
                                            let _ = logs
                                                .record_conversation_entry(
                                                    NewConversationEntry {
                                                        bot_id: env.bot_id.as_str().to_owned(),
                                                        source_guild_id: msg
                                                            .guild_id
                                                            .as_str()
                                                            .to_owned(),
                                                        channel_id: msg.channel_id.clone(),
                                                        message_id: format!(
                                                            "reply-{}",
                                                            msg.message_id
                                                        ),
                                                        source_user_id: env.bot_user_id.clone(),
                                                        direction: "out".to_owned(),
                                                        content: reply.clone(),
                                                        is_dm: msg.is_dm,
                                                        created_at_unix: None,
                                                    },
                                                    &[],
                                                )
                                                .await;
                                            history.push_back(ChatMessage {
                                                role: ChatRole::User,
                                                content: cleaned,
                                            });
                                            history.push_back(ChatMessage {
                                                role: ChatRole::Assistant,
                                                content: reply,
                                            });
                                            while history.len() > 16 {
                                                history.pop_front();
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    warn!(
                                        bot = %env.bot_id,
                                        error = %err,
                                        "LLM routing failed for Discord message"
                                    );
                                    let _ = logs
                                        .record_error(
                                            NewErrorEntry {
                                                service: "llm-router".to_owned(),
                                                error_code: "route_failed".to_owned(),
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

fn load_backup_cipher() -> anyhow::Result<BackupCipher> {
    match std::env::var(BACKUP_KEY_ENV) {
        Ok(val) if !val.trim().is_empty() => {
            BackupCipher::from_base64(&val).context("invalid FLEET_BACKUP_KEY")
        }
        _ => {
            warn!(
                "{BACKUP_KEY_ENV} not set; using ephemeral backup encryption key until configured"
            );
            Ok(BackupCipher::generate_ephemeral())
        }
    }
}

fn load_archive_store() -> anyhow::Result<Arc<dyn ArchiveStore>> {
    if let Ok(token) = std::env::var("FLEET_GDRIVE_ACCESS_TOKEN") {
        if !token.trim().is_empty() {
            let folder = std::env::var("FLEET_GDRIVE_FOLDER_ID")
                .ok()
                .filter(|v| !v.trim().is_empty());
            let drive = GoogleDriveArchiveStore::new(token, folder)
                .context("failed to initialize Google Drive archive store")?;
            return Ok(Arc::new(drive));
        }
    }
    Ok(Arc::new(InMemoryDriveFake::new()))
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
    let archive_store = load_archive_store()?;
    let backup_cipher = load_backup_cipher()?;
    let memory_backend = Arc::new(MemoryService::new(
        Arc::clone(&storage),
        Arc::clone(&logs_backend),
        Arc::clone(&registry),
        archive_store,
        backup_cipher,
    ));
    let discord_port: Arc<dyn DiscordPort> = Arc::new(InMemoryDiscordFake::new());
    let llm_router = configure_live_llm_router()?;
    let bots_ctrl = Arc::new(BotFleetController::new(
        BotSupervisor::new(),
        PersonaRegistry::new(),
        llm_router.clone(),
        discord_port,
        Arc::clone(&logs_backend),
    ));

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
    let live_handles = spawn_live_discord_runtime(
        live_bots,
        state.llm_router.clone(),
        Arc::clone(&state.logs),
        Arc::clone(&state.api.memory),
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
