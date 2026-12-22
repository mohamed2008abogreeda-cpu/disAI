use auth_perms::{totp, AuthConfig, AuthPermsService};
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use dashboard_api::{build_api_router, ApiState, BotFleetController};
use discord_adapter::{BotSupervisor, DiscordPort, InMemoryDiscordFake};
use llm_router::LlmRouter;
use logs_audit::LogsAuditService;
use memory::{ArchiveStore, BackupCipher, InMemoryDriveFake, MemoryService};
use persona::PersonaRegistry;
use serde_json::{json, Value};
use settings::SettingsRegistry;
use std::sync::Arc;
use storage::{SecretCipher, SqliteStorage};
use tower::ServiceExt;

async fn setup_app() -> axum::Router {
    let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
    let cipher = SecretCipher::generate_ephemeral();
    let auth = Arc::new(AuthPermsService::new(
        storage.clone(),
        cipher.clone(),
        AuthConfig {
            fast_hash_for_tests: true,
            ..AuthConfig::default()
        },
    ));
    let logs = Arc::new(LogsAuditService::new(storage.clone()));
    let settings = Arc::new(SettingsRegistry::with_core_defaults().unwrap());
    let discord: Arc<dyn DiscordPort> = Arc::new(InMemoryDiscordFake::new());
    let bots = Arc::new(BotFleetController::new(
        BotSupervisor::new(),
        PersonaRegistry::new(),
        LlmRouter::with_system_clock(),
        discord,
        logs.clone(),
    ));
    let archive: Arc<dyn ArchiveStore> = Arc::new(InMemoryDriveFake::new());
    let memory = Arc::new(MemoryService::new(
        storage.clone(),
        logs.clone(),
        settings.clone(),
        archive,
        BackupCipher::generate_ephemeral(),
    ));
    build_api_router(ApiState {
        storage,
        cipher,
        auth,
        logs,
        settings,
        bots,
        memory,
        secure_cookies: false,
    })
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let req = builder.body(req_body).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn end_to_end_phase1_http_api_and_audit_trail() {
    let app = setup_app().await;

    // 1. OpenAPI document served.
    let (status, spec) = send_json(&app, Method::GET, "/api/v1/openapi.json", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(spec["openapi"], "3.1.0");

    // 2. Bootstrap owner & log in (restricted until TOTP enrolled).
    let (status, _owner) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        Some(json!({ "username": "foggy", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, login1) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "foggy", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(login1["totp_enrollment_required"], true);
    let temp_tok = login1["session_token"].as_str().unwrap();

    // Protected route must be blocked until owner enables mandatory TOTP.
    let (status, _) = send_json(&app, Method::GET, "/api/v1/secrets", Some(temp_tok), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Enroll + confirm TOTP.
    let (status, enroll) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        Some(temp_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let secret_b32 = enroll["secret_base32"].as_str().unwrap();
    let now_secs = jiff::Timestamp::now().as_second().max(0) as u64;
    let code = totp::generate_code(secret_b32, now_secs).unwrap();

    let (status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/confirm",
        Some(temp_tok),
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Full login with TOTP.
    let (status, login2) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({
            "username": "foggy",
            "password": "owner-password-123",
            "totp_code": code,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let token = login2["session_token"].as_str().unwrap();

    // 3. Secrets store round-trip; list never leaks value; audit logs access without leaking.
    let (status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/secrets/groq_api_key",
        Some(token),
        Some(json!({ "value": "fake-secret-value-999" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, list_val) =
        send_json(&app, Method::GET, "/api/v1/secrets", Some(token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!list_val.to_string().contains("fake-secret-value-999"));

    let (status, reveal) = send_json(
        &app,
        Method::GET,
        "/api/v1/secrets/groq_api_key/reveal",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reveal["value"], "fake-secret-value-999");

    // 4. Setting change persists and creates history + audit entry.
    let (status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        Some(token),
        Some(json!({ "scope": { "type": "server", "id": "g1" }, "value": 14 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, resolved) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/logs.retention_days?server_id=g1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resolved["value"], 14);

    // 5. Invite + non-privileged user denied on secrets & conversations.
    let (status, inv) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/invites",
        Some(token),
        Some(json!({ "preset_permissions": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let invite_tok = inv["token"].as_str().unwrap();

    let (status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        None,
        Some(json!({ "token": invite_tok, "username": "guest", "password": "guest-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, guest_login) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "guest", "password": "guest-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let guest_tok = guest_login["session_token"].as_str().unwrap();

    let (status, _) = send_json(&app, Method::GET, "/api/v1/secrets", Some(guest_tok), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/logs/conversations",
        Some(guest_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 6. Audit log contains secret, setting, invite, and login events — and no plaintext secret!
    let (status, audit_rows) = send_json(
        &app,
        Method::GET,
        "/api/v1/audit?limit=50",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit_str = audit_rows.to_string();
    assert!(audit_str.contains("secret.write"));
    assert!(audit_str.contains("secret.read"));
    assert!(audit_str.contains("settings.update"));
    assert!(audit_str.contains("auth.invite.create"));
    assert!(audit_str.contains("auth.login.success"));
    assert!(!audit_str.contains("fake-secret-value-999"));
}
