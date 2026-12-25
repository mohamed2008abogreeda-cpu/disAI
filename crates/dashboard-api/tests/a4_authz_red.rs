//! A4 — Authorization gaps (Red regression tests).
//!
//! Encodes three AuthZ defects discovered in `dashboard-api` and `auth-perms`:
//! 1. `GET /api/v1/settings`, `GET /api/v1/settings/{key}`, and
//!    `GET /api/v1/settings/{key}/history` only call `authenticate()` without
//!    enforcing any permission check.
//! 2. `POST /api/v1/bots/{bot_id}/send-as-bot` checks `PERM_SEND_AS_BOT` only at
//!    `Scope::Bot(bot_id)` and does not enforce `Scope::Server(body.guild_id)`.
//! 3. `AuthPermsService::create_password_reset` checks `target.is_owner` but does
//!    not reject targeting a non-owner account with higher privileges than the actor.

use async_trait::async_trait;
use auth_perms::{
    totp, AuthConfig, AuthPermsService, PERM_ACCOUNTS_INVITE, PERM_PERMISSIONS_GRANT,
    PERM_SEND_AS_BOT,
};
use axum::body::{to_bytes, Body};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use core_types::Scope;
use dashboard_api::{build_api_router, ApiState, BotFleetController, SESSION_COOKIE_NAME};
use discord_adapter::{BotSupervisor, DiscordPort, InMemoryDiscordFake};
use llm_router::{LlmError, LlmProvider, LlmRequest, LlmResponse, LlmRouter, ProviderQuota};
use logs_audit::LogsAuditService;
use memory::{ArchiveStore, BackupCipher, InMemoryDriveFake, MemoryService};
use serde_json::{json, Value};
use settings::SettingsRegistry;
use std::sync::Arc;
use storage::{SecretCipher, SqliteStorage};
use tower::ServiceExt;

struct StubProvider;

#[async_trait]
impl LlmProvider for StubProvider {
    fn id(&self) -> &str {
        "stub-llm"
    }

    async fn chat(&self, model: &str, _req: &LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            provider_id: "stub-llm".to_owned(),
            model: model.to_owned(),
            content: "ok".to_owned(),
            prompt_tokens: 1,
            completion_tokens: 1,
            latency_ms: 1,
        })
    }
}

struct TestHarness {
    app: axum::Router,
    discord: Arc<InMemoryDiscordFake>,
    owner_token: String,
    owner_id: String,
}

async fn send_json_with_headers(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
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
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _headers, json) = send_json_with_headers(app, method, uri, bearer, body).await;
    (status, json)
}

fn extract_session_cookie(headers: &HeaderMap) -> String {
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
    token.to_owned()
}

async fn setup_harness() -> TestHarness {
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
    let discord = Arc::new(InMemoryDiscordFake::new());
    let router = LlmRouter::with_system_clock();
    router
        .register_provider(
            Arc::new(StubProvider),
            ProviderQuota {
                rpm_limit: 100,
                rpd_limit: 1_000,
                tpm_limit: 100_000,
            },
        )
        .unwrap();

    let bots = Arc::new(BotFleetController::new(
        BotSupervisor::new(),
        persona::PersonaRegistry::new(),
        router,
        discord.clone() as Arc<dyn DiscordPort>,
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

    let app = build_api_router(ApiState {
        storage,
        cipher,
        auth,
        logs,
        settings,
        bots,
        memory,
        secure_cookies: false,
    });

    let (st, owner) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        Some(json!({ "username": "owner", "password": "owner-pass-value-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let owner_id = owner["id"].as_str().unwrap().to_owned();

    let (st, login1_headers, login1) = send_json_with_headers(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "owner", "password": "owner-pass-value-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(login1.get("session_token").is_none());
    let temp = extract_session_cookie(&login1_headers);

    let (st, enroll) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        Some(&temp),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sec = enroll["secret_base32"].as_str().unwrap();
    let now = jiff::Timestamp::now().as_second().max(0) as u64;
    let code = totp::generate_code(sec, now).unwrap();

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/confirm",
        Some(&temp),
        Some(json!({ "code": code })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, login2_headers, login2) = send_json_with_headers(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({
            "username": "owner",
            "password": "owner-pass-value-1",
            "totp_code": code,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(login2.get("session_token").is_none());
    let owner_token = extract_session_cookie(&login2_headers);

    TestHarness {
        app,
        discord,
        owner_token,
        owner_id,
    }
}

async fn create_account_and_login(
    app: &axum::Router,
    owner_token: &str,
    username: &str,
    password: &str,
) -> (String, String) {
    let (st, invite) = send_json(
        app,
        Method::POST,
        "/api/v1/auth/invites",
        Some(owner_token),
        Some(json!({ "preset_permissions": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let invite_token = invite["token"].as_str().unwrap();

    let (st, account) = send_json(
        app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        None,
        Some(json!({
            "token": invite_token,
            "username": username,
            "password": password,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let account_id = account["id"].as_str().unwrap().to_owned();

    let (st, login_headers, login) = send_json_with_headers(
        app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": username, "password": password })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(login.get("session_token").is_none());
    let session_token = extract_session_cookie(&login_headers);

    (account_id, session_token)
}

async fn grant_permission(
    app: &axum::Router,
    owner_token: &str,
    account_id: &str,
    permission: &str,
    scope: Scope,
) {
    let (st, _) = send_json(
        app,
        Method::POST,
        "/api/v1/permissions/grants",
        Some(owner_token),
        Some(json!({
            "account_id": account_id,
            "permission": permission,
            "scope": scope,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
}

fn bot_payload(bot_id: &str, persona_id: &str, name: &str) -> Value {
    json!({
        "bot_id": bot_id,
        "display_name": name,
        "auto_start": true,
        "persona": {
            "id": persona_id,
            "name": name,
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
            "trigger_words": [name],
            "lore_enabled": true,
            "lore": []
        }
    })
}

#[tokio::test]
async fn settings_read_endpoints_reject_zero_grant_user_and_allow_owner() {
    let h = setup_harness().await;
    let owner_tok = Some(h.owner_token.as_str());

    // Record a setting change so history is non-empty.
    let (st, _) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        owner_tok,
        Some(json!({ "scope": { "type": "global" }, "value": 14 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Owner succeeds on all three settings read endpoints.
    for path in [
        "/api/v1/settings",
        "/api/v1/settings/logs.retention_days",
        "/api/v1/settings/logs.retention_days/history",
    ] {
        let (st, _) = send_json(&h.app, Method::GET, path, owner_tok, None).await;
        assert_eq!(st, StatusCode::OK, "owner must be allowed to GET {path}");
    }

    // Logged-in zero-grant guest must be rejected with 403 Forbidden on all three.
    let (_guest_id, guest_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "guest", "guest-password-123").await;
    let guest_tok = Some(guest_tok_owned.as_str());

    for path in [
        "/api/v1/settings",
        "/api/v1/settings/logs.retention_days",
        "/api/v1/settings/logs.retention_days/history",
    ] {
        let (st, _) = send_json(&h.app, Method::GET, path, guest_tok, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "zero-grant user must receive 403 Forbidden on GET {path}"
        );
    }
}

#[tokio::test]
async fn send_as_bot_rejects_cross_guild_scope_escalation() {
    let h = setup_harness().await;
    let owner_tok = Some(h.owner_token.as_str());

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots",
        owner_tok,
        Some(bot_payload("bot-1", "p-1", "فارس")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Helper is granted send_as_bot on bot-1 and guild-a ONLY (not guild-b or global).
    let (helper_id, helper_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "helper", "helper-password-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &helper_id,
        PERM_SEND_AS_BOT,
        Scope::Bot("bot-1".to_owned()),
    )
    .await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &helper_id,
        PERM_SEND_AS_BOT,
        Scope::Server("guild-a".to_owned()),
    )
    .await;
    let helper_tok = Some(helper_tok_owned.as_str());

    // Positive case: helper succeeds on their authorized guild-a.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        helper_tok,
        Some(json!({
            "guild_id": "guild-a",
            "channel_id": "chan-a",
            "content": "رسالة مسموحة في السيرفر أ"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(h.discord.sent_messages().unwrap().len(), 1);

    // Negative case: helper must NOT escalate to guild-b.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        helper_tok,
        Some(json!({
            "guild_id": "guild-b",
            "channel_id": "chan-b",
            "content": "محاولة تصعيد صلاحية للسيرفر ب"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "send_as_bot scoped to guild-a must be rejected on guild-b"
    );
    assert_eq!(
        h.discord.sent_messages().unwrap().len(),
        1,
        "rejected send_as_bot request must not emit a Discord message"
    );

    // Positive case: owner can send to guild-b.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        owner_tok,
        Some(json!({
            "guild_id": "guild-b",
            "channel_id": "chan-b",
            "content": "رسالة من المالك في السيرفر ب"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(h.discord.sent_messages().unwrap().len(), 2);
}

#[tokio::test]
async fn create_password_reset_rejects_targeting_owner_or_higher_privilege_account() {
    let h = setup_harness().await;
    let owner_tok = Some(h.owner_token.as_str());

    // Actor holds accounts.invite globally (no owner-only permissions).
    let (helper_id, helper_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "inviter", "inviter-password-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &helper_id,
        PERM_ACCOUNTS_INVITE,
        Scope::Global,
    )
    .await;
    let helper_tok = Some(helper_tok_owned.as_str());

    // Target holds owner-only permission permissions.grant (strictly higher than actor).
    let (senior_id, _senior_tok) =
        create_account_and_login(&h.app, &h.owner_token, "senior", "senior-password-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &senior_id,
        PERM_PERMISSIONS_GRANT,
        Scope::Global,
    )
    .await;

    // Non-owner helper targeting the owner must be rejected with 403 Forbidden.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        helper_tok,
        Some(json!({ "account_id": h.owner_id })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "non-owner must not create a password-reset link for the owner"
    );

    // Non-owner helper targeting a higher-privilege account must be rejected with 403 Forbidden.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        helper_tok,
        Some(json!({ "account_id": senior_id })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "actor must not create a password-reset link for an account with higher privileges"
    );

    // Positive case: owner can create a password-reset link for a non-owner helper.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        owner_tok,
        Some(json!({ "account_id": helper_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
}
