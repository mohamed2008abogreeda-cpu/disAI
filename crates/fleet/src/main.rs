#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! All-in-one binary running all Bot Fleet services in one process (PRD section 5.3).

use anyhow::Context;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use core_types::{ProfileMode, Scope, ServiceHealth, ServiceState};
use serde::Serialize;
use service_api::{InProcessServiceClient, InProcessSettingsClient, ServiceClient, SettingsClient};
use settings::{SettingValue, SettingsRegistry, SettingsService};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing::{info, warn};

/// CLI and environment configuration for the `fleet` all-in-one binary.
#[derive(Debug, Parser)]
#[command(name = "fleet", version, about = "Bot Fleet all-in-one host")]
struct Cli {
    /// Resource profile (`lite` for Free tier, `full` for paid tier).
    #[arg(long, env = "FLEET_PROFILE", default_value = "lite")]
    profile: ProfileMode,

    /// Socket address for the HTTP `/healthz` and `/metrics` endpoints.
    #[arg(long, env = "FLEET_LISTEN_ADDR", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
}

#[derive(Clone)]
struct AppState {
    profile: ProfileMode,
    settings_client: Arc<dyn SettingsClient>,
    services: Vec<Arc<dyn ServiceClient>>,
}

#[derive(Debug, Serialize)]
struct HealthzPayload {
    status: &'static str,
    profile: ProfileMode,
    services: Vec<ServiceHealth>,
}

async fn init_state(profile: ProfileMode) -> anyhow::Result<AppState> {
    let registry = Arc::new(
        SettingsRegistry::with_core_defaults().context("failed to initialize settings registry")?,
    );
    registry
        .set(
            "ops.profile",
            Scope::Global,
            SettingValue::String(profile.as_str().to_owned()),
            "fleet-bootstrap",
        )
        .context("failed to apply initial ops.profile setting")?;

    let settings_backend = Arc::new(SettingsService::new(Arc::clone(&registry)));
    let settings_client: Arc<dyn SettingsClient> =
        Arc::new(InProcessSettingsClient::new(settings_backend.clone()));

    let mut services: Vec<Arc<dyn ServiceClient>> = vec![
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
            Arc::new(memory::stub_backend()),
        )),
        Arc::new(InProcessServiceClient::new(Arc::new(
            persona::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(tools::stub_backend()))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            scheduler::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(media::stub_backend()))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            auth_perms::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            logs_audit::stub_backend(),
        ))),
        Arc::new(InProcessServiceClient::new(Arc::new(
            dashboard_api::stub_backend(),
        ))),
    ];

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
    services.push(Arc::new(InProcessServiceClient::new(Arc::new(
        voice::stub_backend(),
    ))));

    Ok(AppState {
        profile,
        settings_client,
        services,
    })
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(state)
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
    init_tracing();
    let cli = Cli::parse();

    let state = init_state(cli.profile).await?;
    let service_count = state.services.len();
    let app = build_router(state);

    let listener = TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("failed to bind HTTP listener on {}", cli.listen))?;

    info!(
        profile = %cli.profile,
        listen = %cli.listen,
        services = service_count,
        "fleet all-in-one host started"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server exited with error")?;

    info!("fleet host shut down cleanly");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use service_api::GetSettingReq;

    #[tokio::test]
    async fn lite_and_full_profiles_configure_voice_default() {
        let lite = init_state(ProfileMode::Lite).await.unwrap();
        assert_eq!(lite.services.len(), 13);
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

        let full = init_state(ProfileMode::Full).await.unwrap();
        assert_eq!(full.services.len(), 13);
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
    async fn healthz_and_metrics_endpoints_serve_all_services() {
        let state = init_state(ProfileMode::Lite).await.unwrap();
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

        // Connect using raw tokio TcpStream to avoid extra HTTP client dependencies in Phase 0.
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
        assert!(buf.contains("discord-adapter"));
        assert!(buf.contains("settings"));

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
        assert!(metrics_buf.contains("fleet_services_healthy{profile=\"lite\"} 13"));

        let _ = tx.send(());
        server.await.unwrap();
    }
}
