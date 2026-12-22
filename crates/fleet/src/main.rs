#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! All-in-one binary running all Bot Fleet services in one process (PRD section 5.3).

use anyhow::{bail, Context};
use auth_perms::{AuthConfig, AuthPermsService};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::{Parser, Subcommand};
use core_types::{ProfileMode, Scope, ServiceHealth, ServiceState};
use dashboard_api::{build_api_router, static_ui, ApiState, BotFleetController};
use discord_adapter::{BotSupervisor, DiscordPort, InMemoryDiscordFake};
use llm_router::LlmRouter;
use logs_audit::LogsAuditService;
use memory::{
    ArchiveStore, BackupCipher, GoogleDriveArchiveStore, InMemoryDriveFake, MemoryService,
    BACKUP_KEY_ENV,
};
use persona::PersonaRegistry;
use serde::Serialize;
use service_api::{
    HealthBackend, InProcessServiceClient, InProcessSettingsClient, ServiceClient, SettingsClient,
};
use settings::{SettingValue, SettingsRegistry, SettingsService};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use storage::{SecretCipher, SqliteStorage, StoragePort, MASTER_KEY_ENV};
use tokio::net::TcpListener;
use tokio::sync::watch;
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
    let bots_ctrl = Arc::new(BotFleetController::new(
        BotSupervisor::new(),
        PersonaRegistry::new(),
        LlmRouter::with_system_clock(),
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
        Arc::clone(&state.logs).spawn_retention_job(Duration::from_secs(3600), shutdown_rx);

    let app = build_router(state);
    let listener = TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("failed to bind HTTP listener on {}", cli.listen))?;

    info!(
        profile = %cli.profile,
        listen = %cli.listen,
        services = service_count,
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
