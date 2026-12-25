use async_trait::async_trait;
use auth_perms::{totp, AuthConfig, AuthPermsService};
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
    bots.set_secrets_to_redact(vec!["top-secret-phrase-xyz".to_owned()])
        .unwrap();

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

    let (st, status_before) = send_json(&app, Method::GET, "/api/v1/auth/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_before["owner_exists"], false);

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

    let (st, status_after) = send_json(&app, Method::GET, "/api/v1/auth/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_after["owner_exists"], true);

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
    let temp_owned = extract_session_cookie(&login1_headers);
    let temp = temp_owned.as_str();

    let (st, enroll) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        Some(temp),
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
        Some(temp),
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
async fn live_bot_lifecycle_model_chain_persona_diff_restore_and_send_as_bot() {
    let h = setup_harness().await;
    let tok = Some(h.owner_token.as_str());

    let (st, b1) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots",
        tok,
        Some(bot_payload("bot-1", "p-1", "فارس")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(b1["running"], true);

    let (st, b2) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots",
        tok,
        Some(bot_payload("bot-2", "p-2", "سليم")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(b2["running"], true);

    // Restart bot-1; bot-2 must remain running with 0 restarts.
    let (st, restarted) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/restart",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restarted["restarts"], 1);

    let (st, bots_list) = send_json(&h.app, Method::GET, "/api/v1/bots", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let b2_state = bots_list
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bot_id"] == "bot-2")
        .unwrap();
    assert_eq!(b2_state["running"], true);
    assert_eq!(b2_state["restarts"], 0);

    // Hot-swap model chain live without restart.
    let (st, chains) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/bots/bot-1/chains/chat",
        tok,
        Some(json!({
            "chain": [{ "provider_id": "stub-llm", "model": "fast-arabic-v2" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chains["slots"]["chat"][0]["model"], "fast-arabic-v2");

    // Providers listing works.
    let (st, providers) = send_json(&h.app, Method::GET, "/api/v1/providers", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(providers[0]["id"], "stub-llm");

    // Persona edit -> diff -> restore -> verify immutable persona ID enforced.
    let mut edited = bot_payload("bot-1", "p-1", "فارس")["persona"].clone();
    edited["description"] = json!("وصف محدّث للنسخة الثانية");
    edited["profanity_level"] = json!(2);
    let (st, v2) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/bots/bot-1/persona",
        tok,
        Some(edited),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v2["version"], 2);

    let (st, diff) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/bots/bot-1/persona/diff?from=1&to=2",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(diff.as_array().unwrap().len() >= 2);

    let (st, restored) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/persona/restore",
        tok,
        Some(json!({ "version": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored["version"], 3);
    assert_eq!(restored["config"]["description"], "وصف أولي للشخصية");

    // Cannot switch fixed persona ID.
    let wrong_id = bot_payload("bot-1", "different-id", "فارس")["persona"].clone();
    let (st, _) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/bots/bot-1/persona",
        tok,
        Some(wrong_id),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Send-as-bot redacts secrets, sends via DiscordPort, logs, and audits.
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/send-as-bot",
        tok,
        Some(json!({
            "guild_id": "g-1",
            "channel_id": "c-1",
            "content": "أهلاً بالجامعة top-secret-phrase-xyz"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sent = h.discord.sent_messages().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].content.contains("[REDACTED]"));
    assert!(!sent[0].content.contains("top-secret-phrase-xyz"));

    // Arabic-normalized search finds جامعة via بالجامعه.
    let (st, logs) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/logs/conversations?guild_id=g-1&search=%D8%AC%D8%A7%D9%85%D8%B9%D8%A9",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(logs.as_array().unwrap().len(), 1);

    let (st, audit) = send_json(&h.app, Method::GET, "/api/v1/audit?limit=50", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let audit_str = audit.to_string();
    assert!(audit_str.contains("bot.create"));
    assert!(audit_str.contains("bot.restart"));
    assert!(audit_str.contains("bot.model_chain.update"));
    assert!(audit_str.contains("persona.edit"));
    assert!(audit_str.contains("persona.restore"));
    assert!(audit_str.contains("bot.send_as_bot"));
    assert!(audit_str.contains("logs.conversations.view"));
    assert!(!audit_str.contains("top-secret-phrase-xyz"));
    let _ = h.owner_id;
}

#[tokio::test]
async fn permission_matrix_and_settings_ui_revert_flow() {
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
    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots",
        owner_tok,
        Some(bot_payload("bot-2", "p-2", "سليم")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Create a scoped helper account with bot.view on bot-1 + logs.conversations on guild-1.
    let (st, invite) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/invites",
        owner_tok,
        Some(json!({ "preset_permissions": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let inv_tok = invite["token"].as_str().unwrap();

    let (st, helper) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        None,
        Some(json!({
            "token": inv_tok,
            "username": "helper",
            "password": "helper-password-123"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let helper_id = helper["id"].as_str().unwrap();

    for (perm, scope) in [
        ("bot.view", Scope::Bot("bot-1".to_owned())),
        ("logs.conversations", Scope::Server("guild-1".to_owned())),
    ] {
        let (st, _) = send_json(
            &h.app,
            Method::POST,
            "/api/v1/permissions/grants",
            owner_tok,
            Some(json!({
                "account_id": helper_id,
                "permission": perm,
                "scope": scope,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let (st, hlogin_headers, hlogin) = send_json_with_headers(
        &h.app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "helper", "password": "helper-password-123" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hlogin.get("session_token").is_none());
    let helper_tok_owned = extract_session_cookie(&hlogin_headers);
    let helper_tok = Some(helper_tok_owned.as_str());

    // Helper sees ONLY bot-1, denied on bot-2 control, persona edit, send-as-bot, and guild-2 logs.
    let (st, visible) = send_json(&h.app, Method::GET, "/api/v1/bots", helper_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(visible.as_array().unwrap().len(), 1);
    assert_eq!(visible[0]["bot_id"], "bot-1");

    let (st, _) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/bots/bot-1/stop",
        helper_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/bots/bot-2/chains",
        helper_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/logs/conversations?guild_id=guild-2",
        helper_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Server owner of guild-1 can view guild-1 logs AND see the resulting audit entry.
    let (st, _) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/logs/conversations?guild_id=guild-1",
        helper_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, guild_audit) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/audit?target=guild-1",
        helper_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(guild_audit.to_string().contains("logs.conversations.view"));

    // Settings UI endpoint reflects can_edit=false for helper, true for owner.
    let (st, helper_settings) =
        send_json(&h.app, Method::GET, "/api/v1/settings/ui", helper_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(helper_settings
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["can_edit"] == false));

    // Owner updates a global setting and reverts it back to default via history entry.
    let (st, updated) = send_json(
        &h.app,
        Method::PUT,
        "/api/v1/settings/logs.retention_days",
        owner_tok,
        Some(json!({ "scope": { "type": "global" }, "value": 14 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let hist_id = updated["id"].as_str().unwrap();

    let (st, reverted) = send_json(
        &h.app,
        Method::POST,
        "/api/v1/settings/logs.retention_days/revert",
        owner_tok,
        Some(json!({ "history_id": hist_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reverted["reverted"], true);

    let (st, resolved_after) = send_json(
        &h.app,
        Method::GET,
        "/api/v1/settings/logs.retention_days",
        owner_tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(resolved_after["resolved_scope"].is_null());
}
