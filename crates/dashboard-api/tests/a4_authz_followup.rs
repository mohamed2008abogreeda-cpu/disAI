//! A4 — Security audit follow-up regression tests.
//!
//! Covers the findings raised during the security audit of PR #20:
//! 1. `POST /api/v1/bots/{bot_id}/send-as-bot` rejects path-injection IDs.
//! 2. `AuthPermsService::create_password_reset` rejects non-owners targeting
//!    peers holding `accounts.invite` or targeting themselves.
//! 3. `GET /api/v1/settings/ui` rejects zero-grant users (`403`) and cross-scope
//!    queries (`403`), and filters returned definitions to authorized settings.
//! 4. `PUT /api/v1/settings/{key}` and `POST /api/v1/settings/{key}/revert`
//!    enforce setting permissions before returning `404` on unknown keys or
//!    missing history IDs.

use async_trait::async_trait;
use auth_perms::{
    totp, AuthConfig, AuthPermsService, PERM_ACCOUNTS_INVITE, PERM_BOT_VIEW, PERM_SEND_AS_BOT,
    PERM_SERVER_RETENTION_EDIT,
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

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/bootstrap-owner",
        None,
        Some(json!({ "username": "owner", "password": "owner-pass-value-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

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
async fn send_as_bot_rejects_path_injection_channel_id() {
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

    for bad_channel in ["../other", "123/messages?x=1", "123\n456"] {
        let (st, _) = send_json(
            &h.app,
            Method::POST,
            "/api/v1/bots/bot-1/send-as-bot",
            helper_tok,
            Some(json!({
                "guild_id": "guild-a",
                "channel_id": bad_channel,
                "content": "محاولة حقن مسار"
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "expected 400 Bad Request for malicious channel_id {bad_channel:?}"
        );
    }

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        helper_tok,
        Some(json!({
            "guild_id": "../other",
            "channel_id": "chan-a",
            "content": "محاولة حقن سيرفر"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(h.discord.sent_messages().unwrap().len(), 0);

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        helper_tok,
        Some(json!({
            "guild_id": "guild-a",
            "channel_id": "chan-a",
            "content": "رسالة سليمة"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(h.discord.sent_messages().unwrap().len(), 1);
}

#[tokio::test]
async fn create_password_reset_rejects_non_owner_targeting_peer_or_self() {
    let h = setup_harness().await;

    let (inviter_a_id, inviter_a_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "inviter-a", "inviter-pass-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &inviter_a_id,
        PERM_ACCOUNTS_INVITE,
        Scope::Global,
    )
    .await;
    let inviter_a_tok = Some(inviter_a_tok_owned.as_str());

    let (inviter_b_id, _inviter_b_tok) =
        create_account_and_login(&h.app, &h.owner_token, "inviter-b", "inviter-pass-456").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &inviter_b_id,
        PERM_ACCOUNTS_INVITE,
        Scope::Global,
    )
    .await;

    let (member_id, _member_tok) =
        create_account_and_login(&h.app, &h.owner_token, "member", "member-password-123").await;

    // Peer holding accounts.invite must be rejected with 403 Forbidden.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        inviter_a_tok,
        Some(json!({ "account_id": inviter_b_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Self-reset via admin endpoint must be rejected with 403 Forbidden for non-owners.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        inviter_a_tok,
        Some(json!({ "account_id": inviter_a_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Lower-privilege member account remains allowed for authorized inviter.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/password-reset",
        inviter_a_tok,
        Some(json!({ "account_id": member_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
}

#[tokio::test]
async fn settings_ui_rejects_zero_grant_user_and_filters_authorized_items() {
    let h = setup_harness().await;
    let owner_tok = Some(h.owner_token.as_str());

    let (_guest_id, guest_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "guest", "guest-password-123").await;
    let guest_tok = Some(guest_tok_owned.as_str());

    let (st, _) = send_json(&h.app, Method::GET, "/api/v1/settings/ui", guest_tok, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Helper with non-setting grant receives empty list on unscoped query and 403 on cross-scope query.
    let (viewer_id, viewer_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "viewer", "viewer-password-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &viewer_id,
        PERM_BOT_VIEW,
        Scope::Bot("bot-1".to_owned()),
    )
    .await;
    let viewer_tok = Some(viewer_tok_owned.as_str());

    let (st, viewer_items) =
        send_json(&h.app, Method::GET, "/api/v1/settings/ui", viewer_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(viewer_items.as_array().unwrap().len(), 0);

    let (st, _) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/settings/ui?server_id=guild-2",
        viewer_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Server-scoped retention editor sees only retention setting for their guild.
    let (editor_id, editor_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "editor", "editor-password-123").await;
    grant_permission(
        &h.app,
        &h.owner_token,
        &editor_id,
        PERM_SERVER_RETENTION_EDIT,
        Scope::Server("guild-1".to_owned()),
    )
    .await;
    let editor_tok = Some(editor_tok_owned.as_str());

    let (st, editor_items) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/settings/ui?server_id=guild-1",
        editor_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let keys: Vec<&str> = editor_items
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["definition"]["key"].as_str())
        .collect();
    assert!(keys.contains(&"logs.retention_days"));
    assert!(!keys.contains(&"ops.profile"));

    let (st, owner_items) =
        send_json(&h.app, Method::GET, "/api/v1/settings/ui", owner_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let owner_arr = owner_items.as_array().unwrap();
    assert!(!owner_arr.is_empty());
    assert!(owner_arr.iter().all(|item| item["can_edit"] == true));
}

#[tokio::test]
async fn settings_put_and_revert_reject_zero_grant_user_before_404() {
    let h = setup_harness().await;
    let owner_tok = Some(h.owner_token.as_str());

    let (_guest_id, guest_tok_owned) =
        create_account_and_login(&h.app, &h.owner_token, "guest", "guest-password-123").await;
    let guest_tok = Some(guest_tok_owned.as_str());

    let (st, _) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/settings/nonexistent",
        guest_tok,
        Some(json!({ "scope": { "type": "global" }, "value": true })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/settings/nonexistent/revert",
        guest_tok,
        Some(json!({ "history_id": "missing" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/settings/logs.retention_days/revert",
        guest_tok,
        Some(json!({ "history_id": "missing" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner still receives 404 for unknown keys.
    let (st, _) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/settings/nonexistent",
        owner_tok,
        Some(json!({ "scope": { "type": "global" }, "value": true })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/settings/nonexistent/revert",
        owner_tok,
        Some(json!({ "history_id": "missing" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
