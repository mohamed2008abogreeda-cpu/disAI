//! G PR 2 — Dashboard negative & abuse test suite.
//!
//! Covers:
//! 1. Complete OpenAPI auth classification matrix (`7` public + `72` protected = `79` operations).
//! 2. Unauthenticated route sweep asserting `401 Unauthorized` (`missing_session`) on every
//!    protected dashboard route, plus malformed/forged bearer & cookie rejection.
//! 3. Bearer vs. cookie precedence and fail-closed token parsing.
//! 4. CSRF & cookie-auth negative tests across POST, PUT, and DELETE mutations (missing, empty,
//!    mismatched, truncated, cross-session CSRF tokens, and cross-origin `Origin` header with
//!    missing/mismatched CSRF), verifying rejected mutations leave state unchanged.
//! 5. Owner cookie session without TOTP (mandatory TOTP removed in `59094ae`) and CSRF checks.
//! 6. `Secure` cookie attribute behavior under `secure_cookies: true` and `x-forwarded-proto`.

use auth_perms::{totp, AuthConfig, AuthPermsService};
use axum::body::{to_bytes, Body};
use axum::http::header::{AUTHORIZATION, COOKIE, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use dashboard_api::openapi::openapi_document;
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
use std::collections::BTreeSet;
use std::sync::Arc;
use storage::{SecretCipher, SqliteStorage};
use tower::ServiceExt;

const PUBLIC_OPERATIONS: &[(&str, &str)] = &[
    ("GET", "/api/v1/openapi.json"),
    ("GET", "/api/v1/auth/status"),
    ("POST", "/api/v1/auth/bootstrap-owner"),
    ("POST", "/api/v1/auth/login"),
    ("POST", "/api/v1/auth/invites/accept"),
    ("POST", "/api/v1/auth/password-reset/accept"),
    ("GET", "/api/v1/permissions/catalogue"),
];

struct ProtectedRoute {
    method: Method,
    openapi_path: &'static str,
    uri: &'static str,
    body_fn: Option<fn() -> Value>,
}

type RequestTarget = (Method, &'static str, Option<fn() -> Value>);

fn empty_obj() -> Value {
    json!({})
}

fn totp_confirm_body() -> Value {
    json!({ "code": "000000" })
}

fn password_reset_body() -> Value {
    json!({ "account_id": "acc-1" })
}

fn create_grant_body() -> Value {
    json!({
        "account_id": "acc-1",
        "permission": "bot.view",
        "scope": { "type": "global" },
    })
}

fn copy_permissions_body() -> Value {
    json!({
        "from_account_id": "acc-1",
        "to_account_id": "acc-2",
    })
}

fn secret_body() -> Value {
    json!({ "value": "dummy-secret-value" })
}

fn persona_body() -> Value {
    json!({
        "id": "p-1",
        "name": "فارس",
        "description": "وصف أولي للشخصية",
        "description_enabled": true,
        "personality": "ودود",
        "personality_enabled": true,
        "speech_style": "مختصر",
        "speech_style_enabled": true,
        "pinned_dialect": "egyptian",
        "tone_profile": "neutral",
        "profanity_level": 0,
        "greeting_message": "أهلاً",
        "trigger_words": ["فارس"],
        "lore_enabled": true,
        "lore": [],
    })
}

fn bot_body() -> Value {
    json!({
        "bot_id": "bot-1",
        "display_name": "فارس",
        "auto_start": false,
        "persona": persona_body(),
    })
}

fn chain_body() -> Value {
    json!({ "chain": [] })
}

fn restore_persona_body() -> Value {
    json!({ "version": 1 })
}

fn send_as_bot_body() -> Value {
    json!({
        "guild_id": "1234567890",
        "channel_id": "9876543210",
        "content": "رسالة اختبار",
    })
}

fn setting_body() -> Value {
    json!({
        "scope": { "type": "global" },
        "value": 14,
    })
}

fn revert_setting_body() -> Value {
    json!({ "history_id": "hist-1" })
}

fn event_body() -> Value {
    json!({
        "service": "dashboard-api",
        "level": "info",
        "message": "abuse suite event",
    })
}

fn error_body() -> Value {
    json!({
        "service": "dashboard-api",
        "error_code": "E_TEST",
        "message": "abuse suite error",
    })
}

fn conversation_body() -> Value {
    json!({
        "bot_id": "bot-1",
        "source_guild_id": "g1",
        "channel_id": "c1",
        "message_id": "m1",
        "source_user_id": "u1",
        "direction": "inbound",
        "content": "مرحبا",
    })
}

fn tombstone_body() -> Value {
    json!({
        "guild_id": "g1",
        "channel_id": "c1",
        "message_id": "m1",
    })
}

fn retention_body() -> Value {
    json!({ "retention_days": 30 })
}

fn remember_body() -> Value {
    json!({
        "bot_id": "bot-1",
        "guild_id": "g1",
        "user_id": "u1",
        "text": "تفضيل مستخدم",
    })
}

fn profile_body() -> Value {
    json!({
        "user_id": "u1",
        "names": ["منى"],
        "nicknames": [],
        "address_as": "منى",
        "dialect": "egyptian",
        "style_notes": [],
        "interests": ["القراءة"],
        "relationship_notes": null,
        "avatar_description": "شعار أزرق",
        "timezone": "Africa/Cairo",
        "updated_at_unix": 0,
    })
}

fn memory_mode_body() -> Value {
    json!({ "isolated": true })
}

fn protected_routes() -> Vec<ProtectedRoute> {
    vec![
        // Auth & sessions
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/logout",
            uri: "/api/v1/auth/logout",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/logout-all",
            uri: "/api/v1/auth/logout-all",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/auth/me",
            uri: "/api/v1/auth/me",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/auth/sessions",
            uri: "/api/v1/auth/sessions",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/auth/sessions/{session_id}",
            uri: "/api/v1/auth/sessions/s-1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/totp/enroll",
            uri: "/api/v1/auth/totp/enroll",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/totp/confirm",
            uri: "/api/v1/auth/totp/confirm",
            body_fn: Some(totp_confirm_body),
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/invites",
            uri: "/api/v1/auth/invites",
            body_fn: Some(empty_obj),
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/auth/password-reset",
            uri: "/api/v1/auth/password-reset",
            body_fn: Some(password_reset_body),
        },
        // Accounts & permissions
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/accounts",
            uri: "/api/v1/accounts",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/accounts/{account_id}",
            uri: "/api/v1/accounts/acc-1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/accounts/{account_id}/demote",
            uri: "/api/v1/accounts/acc-1/demote",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/permissions/grants",
            uri: "/api/v1/permissions/grants",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/permissions/grants",
            uri: "/api/v1/permissions/grants",
            body_fn: Some(create_grant_body),
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/permissions/grants/{grant_id}",
            uri: "/api/v1/permissions/grants/g-1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/permissions/copy",
            uri: "/api/v1/permissions/copy",
            body_fn: Some(copy_permissions_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/permissions/granted-by/{grantor_id}",
            uri: "/api/v1/permissions/granted-by/acc-1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/permissions/granted-by/{grantor_id}/revoke-all",
            uri: "/api/v1/permissions/granted-by/acc-1/revoke-all",
            body_fn: None,
        },
        // Secrets
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/secrets",
            uri: "/api/v1/secrets",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/secrets/{name}",
            uri: "/api/v1/secrets/demo_secret",
            body_fn: Some(secret_body),
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/secrets/{name}",
            uri: "/api/v1/secrets/demo_secret",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/secrets/{name}/reveal",
            uri: "/api/v1/secrets/demo_secret/reveal",
            body_fn: None,
        },
        // Bots, model chains, providers, persona & send-as-bot
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/bots",
            uri: "/api/v1/bots",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots",
            uri: "/api/v1/bots",
            body_fn: Some(bot_body),
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots/{bot_id}/start",
            uri: "/api/v1/bots/bot-1/start",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots/{bot_id}/stop",
            uri: "/api/v1/bots/bot-1/stop",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots/{bot_id}/restart",
            uri: "/api/v1/bots/bot-1/restart",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/bots/{bot_id}/chains",
            uri: "/api/v1/bots/bot-1/chains",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/bots/{bot_id}/chains/{slot}",
            uri: "/api/v1/bots/bot-1/chains/chat",
            body_fn: Some(chain_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/providers",
            uri: "/api/v1/providers",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/bots/{bot_id}/persona",
            uri: "/api/v1/bots/bot-1/persona",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/bots/{bot_id}/persona",
            uri: "/api/v1/bots/bot-1/persona",
            body_fn: Some(persona_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/bots/{bot_id}/persona/versions",
            uri: "/api/v1/bots/bot-1/persona/versions",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/bots/{bot_id}/persona/diff",
            uri: "/api/v1/bots/bot-1/persona/diff?from=1&to=2",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots/{bot_id}/persona/restore",
            uri: "/api/v1/bots/bot-1/persona/restore",
            body_fn: Some(restore_persona_body),
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/bots/{bot_id}/send-as-bot",
            uri: "/api/v1/bots/bot-1/send-as-bot",
            body_fn: Some(send_as_bot_body),
        },
        // Settings
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/settings",
            uri: "/api/v1/settings",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/settings/ui",
            uri: "/api/v1/settings/ui",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/settings/{key}",
            uri: "/api/v1/settings/logs.retention_days",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/settings/{key}",
            uri: "/api/v1/settings/logs.retention_days",
            body_fn: Some(setting_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/settings/{key}/history",
            uri: "/api/v1/settings/logs.retention_days/history",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/settings/{key}/revert",
            uri: "/api/v1/settings/logs.retention_days/revert",
            body_fn: Some(revert_setting_body),
        },
        // Audit, logs, tombstones, retention
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/audit",
            uri: "/api/v1/audit",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/logs/events",
            uri: "/api/v1/logs/events",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/logs/events",
            uri: "/api/v1/logs/events",
            body_fn: Some(event_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/logs/errors",
            uri: "/api/v1/logs/errors",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/logs/errors",
            uri: "/api/v1/logs/errors",
            body_fn: Some(error_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/logs/usage",
            uri: "/api/v1/logs/usage",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/logs/conversations",
            uri: "/api/v1/logs/conversations",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/logs/conversations",
            uri: "/api/v1/logs/conversations",
            body_fn: Some(conversation_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/logs/tombstones",
            uri: "/api/v1/logs/tombstones",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/logs/tombstones",
            uri: "/api/v1/logs/tombstones",
            body_fn: Some(tombstone_body),
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/servers/{guild_id}/retention",
            uri: "/api/v1/servers/g1/retention",
            body_fn: Some(retention_body),
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/logs/retention/run",
            uri: "/api/v1/logs/retention/run",
            body_fn: None,
        },
        // Memory & backups
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/memory/review",
            uri: "/api/v1/memory/review",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/memory/review/{id}/approve",
            uri: "/api/v1/memory/review/mem-1/approve",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/memory/review/{id}/reject",
            uri: "/api/v1/memory/review/mem-1/reject",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/memory/search",
            uri: "/api/v1/memory/search?guild_id=g1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/memory/remember",
            uri: "/api/v1/memory/remember",
            body_fn: Some(remember_body),
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/memory/{id}",
            uri: "/api/v1/memory/mem-1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/profiles",
            uri: "/api/v1/profiles",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/profiles/{user_id}",
            uri: "/api/v1/profiles/u1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/profiles/{user_id}",
            uri: "/api/v1/profiles/u1",
            body_fn: Some(profile_body),
        },
        ProtectedRoute {
            method: Method::DELETE,
            openapi_path: "/api/v1/profiles/{user_id}",
            uri: "/api/v1/profiles/u1",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/profiles/{user_id}/export",
            uri: "/api/v1/profiles/u1/export",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/profiles/{user_id}/forget-me",
            uri: "/api/v1/profiles/u1/forget-me",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/servers/memory-policies",
            uri: "/api/v1/servers/memory-policies",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/servers/{guild_id}/memory-mode",
            uri: "/api/v1/servers/g1/memory-mode",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::PUT,
            openapi_path: "/api/v1/servers/{guild_id}/memory-mode",
            uri: "/api/v1/servers/g1/memory-mode",
            body_fn: Some(memory_mode_body),
        },
        ProtectedRoute {
            method: Method::GET,
            openapi_path: "/api/v1/memory/backups",
            uri: "/api/v1/memory/backups",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/memory/backups/run",
            uri: "/api/v1/memory/backups/run",
            body_fn: None,
        },
        ProtectedRoute {
            method: Method::POST,
            openapi_path: "/api/v1/memory/backups/{remote_id}/restore",
            uri: "/api/v1/memory/backups/rem-1/restore",
            body_fn: None,
        },
    ]
}

async fn setup_app(secure_cookies: bool) -> axum::Router {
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
        secure_cookies,
    })
}

async fn send_raw(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    for (name, val) in headers {
        builder = builder.header(*name, *val);
    }
    let req_body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let req = builder.body(req_body).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, resp_headers, json)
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

async fn bootstrap_owner(app: &axum::Router) {
    let (status, _hdrs, _owner) = send_raw(
        app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        &[],
        Some(json!({
            "username": "owner",
            "password": "owner-strong-password-123",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

async fn login_owner_without_totp(app: &axum::Router) -> (String, String) {
    let (status, headers, login) = send_raw(
        app,
        Method::POST,
        "/api/v1/auth/login",
        &[],
        Some(json!({
            "username": "owner",
            "password": "owner-strong-password-123",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    assert_eq!(login["totp_enrollment_required"], false);
    let (_raw, token) = extract_session_cookie(&headers);
    let csrf = login["csrf_token"]
        .as_str()
        .expect("login JSON must include csrf_token")
        .to_owned();
    (format!("{SESSION_COOKIE_NAME}={token}"), csrf)
}

async fn setup_full_owner_session(app: &axum::Router) -> (String, String) {
    bootstrap_owner(app).await;
    let (temp_cookie, temp_csrf) = login_owner_without_totp(app).await;

    let (status, _hdrs, enroll) = send_raw(
        app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        &[
            (COOKIE.as_str(), &temp_cookie),
            (CSRF_HEADER_NAME, &temp_csrf),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let secret = enroll["secret_base32"]
        .as_str()
        .expect("totp enroll missing secret_base32");
    let now = u64::try_from(jiff::Timestamp::now().as_second().max(0))
        .expect("timestamp must be non-negative");
    let code = totp::generate_code(secret, now).unwrap();

    let (status, _hdrs, _confirmed) = send_raw(
        app,
        Method::POST,
        "/api/v1/auth/totp/confirm",
        &[
            (COOKIE.as_str(), &temp_cookie),
            (CSRF_HEADER_NAME, &temp_csrf),
        ],
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, headers, login) = send_raw(
        app,
        Method::POST,
        "/api/v1/auth/login",
        &[],
        Some(json!({
            "username": "owner",
            "password": "owner-strong-password-123",
            "totp_code": code,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    let (_raw, token) = extract_session_cookie(&headers);
    let csrf = login["csrf_token"]
        .as_str()
        .expect("login JSON must include csrf_token")
        .to_owned();
    (format!("{SESSION_COOKIE_NAME}={token}"), csrf)
}

#[test]
fn openapi_operations_match_classified_auth_matrix() {
    let doc = openapi_document();
    let paths = doc["paths"]
        .as_object()
        .expect("OpenAPI document missing paths object");

    let mut openapi_ops = BTreeSet::new();
    for (path, methods_val) in paths {
        let methods = methods_val
            .as_object()
            .expect("OpenAPI path item must be an object");
        for method in methods.keys() {
            openapi_ops.insert((method.to_ascii_uppercase(), path.clone()));
        }
    }

    let mut classified = BTreeSet::new();
    for &(method, path) in PUBLIC_OPERATIONS {
        assert!(
            classified.insert((method.to_owned(), path.to_owned())),
            "duplicate public op {method} {path}"
        );
    }

    let protected = protected_routes();
    for route in &protected {
        assert!(
            classified.insert((
                route.method.as_str().to_owned(),
                route.openapi_path.to_owned()
            )),
            "duplicate or overlapping op {} {}",
            route.method,
            route.openapi_path
        );
    }

    let missing: Vec<_> = openapi_ops.difference(&classified).collect();
    let stale: Vec<_> = classified.difference(&openapi_ops).collect();
    assert!(
        missing.is_empty(),
        "OpenAPI operations missing from auth matrix: {missing:?}"
    );
    assert!(
        stale.is_empty(),
        "classified operations absent from OpenAPI: {stale:?}"
    );
    assert_eq!(PUBLIC_OPERATIONS.len(), 7);
    assert_eq!(protected.len(), 72);
    assert_eq!(openapi_ops.len(), 79);
}

#[tokio::test]
async fn unauthenticated_sweep_rejects_every_protected_route_with_401() {
    let app = setup_app(false).await;
    let routes = protected_routes();

    for route in &routes {
        let body = route.body_fn.map(|f| f());
        let (status, _headers, json) =
            send_raw(&app, route.method.clone(), route.uri, &[], body).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "expected 401 Unauthorized for unauthenticated {} {}",
            route.method,
            route.uri
        );
        assert_eq!(
            json["error"], "missing_session",
            "expected missing_session error for unauthenticated {} {}, got: {json}",
            route.method, route.uri
        );
    }
}

#[tokio::test]
async fn invalid_credentials_and_malformed_auth_headers_return_401() {
    let app = setup_app(false).await;

    let cases: &[(&str, &str, &str)] = &[
        (
            AUTHORIZATION.as_str(),
            "Bearer forged-token",
            "invalid_session",
        ),
        (AUTHORIZATION.as_str(), "Bearer    ", "missing_session"),
        (
            AUTHORIZATION.as_str(),
            "Basic dXNlcjpwYXNz",
            "missing_session",
        ),
        (
            COOKIE.as_str(),
            "fleet_session=forged-cookie-token",
            "invalid_session",
        ),
        (COOKIE.as_str(), "fleet_session=", "missing_session"),
        (COOKIE.as_str(), "unrelated=abc", "missing_session"),
    ];

    let targets: &[RequestTarget] = &[
        (Method::GET, "/api/v1/auth/me", None),
        (Method::GET, "/api/v1/secrets", None),
        (
            Method::PUT,
            "/api/v1/settings/logs.retention_days",
            Some(setting_body),
        ),
        (Method::POST, "/api/v1/memory/backups/run", None),
    ];

    for (method, uri, body_fn) in targets {
        for &(hdr_name, hdr_val, expected_err) in cases {
            let body = body_fn.map(|f| f());
            let (status, _headers, json) =
                send_raw(&app, method.clone(), uri, &[(hdr_name, hdr_val)], body).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "expected 401 for {method} {uri} with {hdr_name}: {hdr_val:?}"
            );
            assert_eq!(
                json["error"], expected_err,
                "unexpected error for {method} {uri} with {hdr_name}: {hdr_val:?}, got: {json}"
            );
        }
    }
}

#[tokio::test]
async fn bearer_header_takes_precedence_over_cookie_and_fails_closed() {
    let app = setup_app(false).await;
    let (cookie, _csrf) = setup_full_owner_session(&app).await;

    // Invalid Bearer must fail closed (401) even when a valid session cookie is present.
    let (status, _headers, json) = send_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[
            (AUTHORIZATION.as_str(), "Bearer forged-token"),
            (COOKIE.as_str(), &cookie),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json["error"], "invalid_session");

    // Empty Bearer falls through to the cookie, so CSRF must still be enforced on mutations.
    let (status, _headers, json) = send_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        &[
            (AUTHORIZATION.as_str(), "Bearer   "),
            (COOKIE.as_str(), &cookie),
        ],
        Some(setting_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json["error"], "invalid_csrf_token");

    // Multiple sibling cookies must not bypass CSRF extraction for fleet_session.
    let multi_cookie = format!("theme=dark; {cookie}; lang=ar");
    let (status, _headers, json) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/invites",
        &[(COOKIE.as_str(), &multi_cookie)],
        Some(empty_obj()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json["error"], "invalid_csrf_token");
}

#[tokio::test]
async fn cookie_csrf_negative_tests_reject_mutations_and_preserve_state() {
    let app = setup_app(false).await;
    let (owner_cookie, owner_csrf) = setup_full_owner_session(&app).await;

    // Create a second account/session to obtain a distinct valid CSRF token from another session.
    let (status, _hdrs, invite) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/invites",
        &[
            (COOKIE.as_str(), &owner_cookie),
            (CSRF_HEADER_NAME, &owner_csrf),
        ],
        Some(empty_obj()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let invite_token = invite["token"].as_str().expect("missing invite token");

    let (status, _hdrs, _acc) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        &[],
        Some(json!({
            "token": invite_token,
            "username": "other-user",
            "password": "other-user-password-123",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _hdrs, other_login) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[],
        Some(json!({
            "username": "other-user",
            "password": "other-user-password-123",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let other_csrf = other_login["csrf_token"]
        .as_str()
        .expect("other login missing csrf_token")
        .to_owned();
    assert_ne!(other_csrf, owner_csrf);

    let truncated_csrf = owner_csrf[..owner_csrf.len().saturating_sub(1)].to_owned();

    // Capture baseline setting value before rejected mutations.
    let (status, _hdrs, initial_setting) = send_raw(
        &app,
        Method::GET,
        "/api/v1/settings/logs.retention_days",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let initial_retention = initial_setting["value"].clone();

    let mutations: &[RequestTarget] = &[
        (Method::POST, "/api/v1/auth/invites", Some(empty_obj)),
        (Method::POST, "/api/v1/bots", Some(bot_body)),
        (Method::POST, "/api/v1/logs/events", Some(event_body)),
        (Method::POST, "/api/v1/memory/backups/run", None),
        (
            Method::PUT,
            "/api/v1/settings/logs.retention_days",
            Some(setting_body),
        ),
        (
            Method::PUT,
            "/api/v1/secrets/csrf_test_secret",
            Some(secret_body),
        ),
        (
            Method::DELETE,
            "/api/v1/auth/sessions/nonexistent-session",
            None,
        ),
        (Method::POST, "/api/v1/auth/logout-all", None),
        (Method::POST, "/api/v1/auth/logout", None),
    ];

    for (method, uri, body_fn) in mutations {
        // Missing CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[(COOKIE.as_str(), &owner_cookie)],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "missing CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Empty CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[(COOKIE.as_str(), &owner_cookie), (CSRF_HEADER_NAME, "")],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "empty CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Mismatched CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[
                (COOKIE.as_str(), &owner_cookie),
                (CSRF_HEADER_NAME, "wrong-csrf-token"),
            ],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "wrong CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Truncated (near-miss) CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[
                (COOKIE.as_str(), &owner_cookie),
                (CSRF_HEADER_NAME, &truncated_csrf),
            ],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "truncated CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Valid CSRF token belonging to a different session.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[
                (COOKIE.as_str(), &owner_cookie),
                (CSRF_HEADER_NAME, &other_csrf),
            ],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "cross-session CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Cross-origin Origin header with missing CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[
                (COOKIE.as_str(), &owner_cookie),
                (ORIGIN.as_str(), "https://evil.example"),
            ],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "cross-origin without CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");

        // Cross-origin Origin header with mismatched CSRF header.
        let (status, _hdrs, err) = send_raw(
            &app,
            method.clone(),
            uri,
            &[
                (COOKIE.as_str(), &owner_cookie),
                (ORIGIN.as_str(), "https://evil.example"),
                (CSRF_HEADER_NAME, "forged-cross-origin-csrf"),
            ],
            body_fn.map(|f| f()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "cross-origin with wrong CSRF must fail on {method} {uri}"
        );
        assert_eq!(err["error"], "invalid_csrf_token");
    }

    // Verify rejected mutations did not alter server state or invalidate the session.
    let (status, _hdrs, me) = send_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["account"]["username"], "owner");

    let (status, _hdrs, secrets) = send_raw(
        &app,
        Method::GET,
        "/api/v1/secrets",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(secrets.as_array().unwrap().len(), 0);

    let (status, _hdrs, bots) = send_raw(
        &app,
        Method::GET,
        "/api/v1/bots",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bots.as_array().unwrap().len(), 0);

    let (status, _hdrs, after_setting) = send_raw(
        &app,
        Method::GET,
        "/api/v1/settings/logs.retention_days",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_setting["value"], initial_retention);

    // Positive PUT + negative DELETE + positive DELETE on secrets.
    let (status, _hdrs, _put) = send_raw(
        &app,
        Method::PUT,
        "/api/v1/secrets/csrf_test_secret",
        &[
            (COOKIE.as_str(), &owner_cookie),
            (CSRF_HEADER_NAME, &owner_csrf),
        ],
        Some(secret_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _hdrs, err) = send_raw(
        &app,
        Method::DELETE,
        "/api/v1/secrets/csrf_test_secret",
        &[
            (COOKIE.as_str(), &owner_cookie),
            (CSRF_HEADER_NAME, &other_csrf),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    let (status, _hdrs, secrets_after) = send_raw(
        &app,
        Method::GET,
        "/api/v1/secrets",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(secrets_after
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == "csrf_test_secret"));

    let (status, _hdrs, _del) = send_raw(
        &app,
        Method::DELETE,
        "/api/v1/secrets/csrf_test_secret",
        &[
            (COOKIE.as_str(), &owner_cookie),
            (CSRF_HEADER_NAME, &owner_csrf),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Positive logout revokes session; replaying cookie must yield 401.
    let (status, _hdrs, _out) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        &[
            (COOKIE.as_str(), &owner_cookie),
            (CSRF_HEADER_NAME, &owner_csrf),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _hdrs, err) = send_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[(COOKIE.as_str(), &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["error"], "invalid_session");
}

#[tokio::test]
async fn owner_cookie_session_without_totp_has_access_and_enforces_csrf() {
    let app = setup_app(false).await;
    bootstrap_owner(&app).await;
    let (session_cookie, csrf_token) = login_owner_without_totp(&app).await;

    // GET /auth/me reports totp_enrollment_required == false and needs no CSRF header.
    let (status, _hdrs, me) = send_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[(COOKIE.as_str(), &session_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["totp_enrollment_required"], false);

    // Mandatory TOTP was removed in commit 59094ae (owner decision #1), so owner sessions
    // without TOTP are fully authenticated and can access protected GET routes.
    let (status, _hdrs, _secrets) = send_raw(
        &app,
        Method::GET,
        "/api/v1/secrets",
        &[(COOKIE.as_str(), &session_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Mutations on non-TOTP cookie sessions still enforce CSRF protection.
    let (status, _hdrs, err) = send_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        &[(COOKIE.as_str(), &session_cookie)],
        Some(setting_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    let (status, _hdrs, _updated) = send_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        &[
            (COOKIE.as_str(), &session_cookie),
            (CSRF_HEADER_NAME, &csrf_token),
        ],
        Some(setting_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Optional TOTP and logout mutations still require a matching CSRF token.
    let (status, _hdrs, err) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        &[(COOKIE.as_str(), &session_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    let (status, _hdrs, err) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/totp/confirm",
        &[
            (COOKIE.as_str(), &session_cookie),
            (CSRF_HEADER_NAME, "wrong-csrf"),
        ],
        Some(totp_confirm_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    let (status, _hdrs, err) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        &[(COOKIE.as_str(), &session_cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error"], "invalid_csrf_token");

    let (status, _hdrs, _out) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/logout",
        &[
            (COOKIE.as_str(), &session_cookie),
            (CSRF_HEADER_NAME, &csrf_token),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn secure_cookie_flag_tracks_forwarded_https_when_enabled() {
    let app = setup_app(true).await;
    bootstrap_owner(&app).await;

    let creds = json!({
        "username": "owner",
        "password": "owner-strong-password-123",
    });

    // Without x-forwarded-proto, Secure must not be set.
    let (status, headers, login) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[],
        Some(creds.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    let (set_cookie, _tok) = extract_session_cookie(&headers);
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(!set_cookie.contains("; Secure"));

    // With x-forwarded-proto: http, Secure must not be set.
    let (status, headers, login) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("x-forwarded-proto", "http")],
        Some(creds.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    let (set_cookie, _tok) = extract_session_cookie(&headers);
    assert!(!set_cookie.contains("; Secure"));

    // With x-forwarded-proto: https, http, Secure must be set.
    let (status, headers, login) = send_raw(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("x-forwarded-proto", "https, http")],
        Some(creds),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    let (set_cookie, _tok) = extract_session_cookie(&headers);
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("; Secure"));
}
