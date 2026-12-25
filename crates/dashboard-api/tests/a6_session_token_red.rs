use auth_perms::{AuthConfig, AuthPermsService};
use axum::body::{to_bytes, Body};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use dashboard_api::{
    build_api_router, ApiState, BotFleetController, CSRF_HEADER_NAME, SESSION_COOKIE_NAME,
};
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

async fn send_request(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    csrf_token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        builder = builder.header("cookie", c);
    }
    if let Some(csrf) = csrf_token {
        builder = builder.header(CSRF_HEADER_NAME, csrf);
    }
    let req_body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let req = builder.body(req_body).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

fn extract_session_cookie(headers: &HeaderMap) -> (String, String) {
    let prefix = format!("{SESSION_COOKIE_NAME}=");
    let raw = headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&prefix))
        .expect("expected Set-Cookie header for fleet_session");
    let first_pair = raw
        .split(';')
        .next()
        .expect("Set-Cookie missing name=value pair");
    let token = first_pair
        .strip_prefix(&prefix)
        .expect("Set-Cookie missing fleet_session= prefix");
    assert!(
        !token.is_empty(),
        "expected non-empty session token in Set-Cookie header"
    );
    (raw.to_owned(), token.to_owned())
}

fn assert_no_session_token_in_json(body: &Value, raw_token: Option<&str>, endpoint: &str) {
    assert!(
        body.get("session_token").is_none(),
        "{endpoint} must not return session_token in JSON body, got: {body}"
    );
    if let Some(tok) = raw_token {
        assert!(
            !body.to_string().contains(tok),
            "{endpoint} must not leak raw session token anywhere in JSON body"
        );
    }
}

#[tokio::test]
async fn login_sets_httponly_cookie_and_omits_session_token_from_json() {
    let app = setup_app().await;

    let (status, _headers, owner) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_session_token_in_json(&owner, None, "POST /api/v1/auth/bootstrap-owner");

    let (status, headers, login) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Session token must be delivered via HttpOnly cookie.
    let (set_cookie, cookie_token) = extract_session_cookie(&headers);
    assert!(
        set_cookie.contains("HttpOnly"),
        "session cookie must set HttpOnly, got: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Lax"),
        "session cookie must set SameSite=Lax, got: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/"),
        "session cookie must set Path=/, got: {set_cookie}"
    );

    // CSRF token is still provided to the SPA for x-csrf-token header mutations.
    let csrf = login["csrf_token"]
        .as_str()
        .expect("login JSON must include csrf_token");
    assert!(!csrf.is_empty(), "csrf_token must be non-empty");

    // Red check (A6): JSON body must NOT expose session_token or the raw cookie value.
    assert_no_session_token_in_json(&login, Some(&cookie_token), "POST /api/v1/auth/login");
}

#[tokio::test]
async fn sibling_auth_endpoints_do_not_leak_session_token() {
    let app = setup_app().await;

    let (status, _headers, owner) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_session_token_in_json(&owner, None, "POST /api/v1/auth/bootstrap-owner");

    let (status, headers, login) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_set_cookie, cookie_token) = extract_session_cookie(&headers);
    let cookie_header = format!("{SESSION_COOKIE_NAME}={cookie_token}");
    let csrf = login["csrf_token"]
        .as_str()
        .expect("login JSON must include csrf_token");

    let (status, _headers, me) = send_request(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        Some(&cookie_header),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_session_token_in_json(&me, Some(&cookie_token), "GET /api/v1/auth/me");

    let (status, _headers, sessions) = send_request(
        &app,
        Method::GET,
        "/api/v1/auth/sessions",
        Some(&cookie_header),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_session_token_in_json(&sessions, Some(&cookie_token), "GET /api/v1/auth/sessions");

    let (status, _headers, invite) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/invites",
        Some(&cookie_header),
        Some(csrf),
        Some(json!({ "preset_permissions": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_session_token_in_json(&invite, Some(&cookie_token), "POST /api/v1/auth/invites");
    let invite_token = invite["token"].as_str().expect("invite token missing");

    let (status, _headers, accepted) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        None,
        None,
        Some(json!({
            "token": invite_token,
            "username": "member",
            "password": "member-password-123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_session_token_in_json(
        &accepted,
        Some(&cookie_token),
        "POST /api/v1/auth/invites/accept",
    );
    let member_id = accepted["id"].as_str().expect("member id missing");

    let (status, _headers, reset) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/password-reset",
        Some(&cookie_header),
        Some(csrf),
        Some(json!({ "account_id": member_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_session_token_in_json(
        &reset,
        Some(&cookie_token),
        "POST /api/v1/auth/password-reset",
    );
    let reset_token = reset["token"].as_str().expect("reset token missing");

    let (status, _headers, reset_done) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/password-reset/accept",
        None,
        None,
        Some(json!({
            "token": reset_token,
            "new_password": "member-new-password-456"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_session_token_in_json(
        &reset_done,
        Some(&cookie_token),
        "POST /api/v1/auth/password-reset/accept",
    );
}

#[tokio::test]
async fn cookie_authenticated_mutation_requires_matching_csrf_token() {
    let app = setup_app().await;

    let (status, _headers, _owner) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, headers, login) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "username": "owner", "password": "owner-password-123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_set_cookie, cookie_token) = extract_session_cookie(&headers);
    let cookie_header = format!("{SESSION_COOKIE_NAME}={cookie_token}");
    let csrf = login["csrf_token"]
        .as_str()
        .expect("login JSON must include csrf_token");

    let mutation_body = json!({ "scope": { "type": "server", "id": "g1" }, "value": 14 });

    // Missing CSRF header -> rejected.
    let (status, _headers, err) = send_request(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        Some(&cookie_header),
        None,
        Some(mutation_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    // Wrong CSRF header -> rejected.
    let (status, _headers, err) = send_request(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        Some(&cookie_header),
        Some("wrong-csrf-token"),
        Some(mutation_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    // Matching CSRF header -> succeeds.
    let (status, _headers, _res) = send_request(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        Some(&cookie_header),
        Some(csrf),
        Some(mutation_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // POST logout without CSRF header -> rejected.
    let (status, _headers, _err) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        Some(&cookie_header),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // POST logout with matching CSRF header -> succeeds.
    let (status, _headers, _res) = send_request(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        Some(&cookie_header),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
