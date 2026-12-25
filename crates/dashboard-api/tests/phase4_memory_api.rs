use auth_perms::{totp, AuthConfig, AuthPermsService};
use axum::body::{to_bytes, Body};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use core_types::Scope;
use dashboard_api::{build_api_router, ApiState, BotFleetController, SESSION_COOKIE_NAME};
use discord_adapter::{BotSupervisor, DiscordPort, InMemoryDiscordFake};
use llm_router::LlmRouter;
use logs_audit::LogsAuditService;
use memory::{ArchiveStore, BackupCipher, ExtractTurnInput, InMemoryDriveFake, MemoryService};
use serde_json::{json, Value};
use settings::SettingsRegistry;
use std::sync::Arc;
use storage::{SecretCipher, SqliteStorage, StoragePort};
use tower::ServiceExt;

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

#[tokio::test]
async fn phase4_memory_profiles_isolation_and_backup_http_flow() {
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
        persona::PersonaRegistry::new(),
        LlmRouter::with_system_clock(),
        discord,
        logs.clone(),
    ));
    let drive = Arc::new(InMemoryDriveFake::new());
    let memory = Arc::new(MemoryService::new(
        storage.clone(),
        logs.clone(),
        settings.clone(),
        drive.clone() as Arc<dyn ArchiveStore>,
        BackupCipher::generate_ephemeral(),
    ));

    let app = build_api_router(ApiState {
        storage: storage.clone(),
        cipher,
        auth: auth.clone(),
        logs: logs.clone(),
        settings,
        bots,
        memory: memory.clone(),
        secure_cookies: false,
    });

    // Bootstrap owner + complete 2FA.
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

    let (_, login1_headers, login1) = send_json_with_headers(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "owner", "password": "owner-pass-value-1" })),
    )
    .await;
    assert!(login1.get("session_token").is_none());
    let tok1_owned = extract_session_cookie(&login1_headers);
    let tok1 = tok1_owned.as_str();
    let (_, enroll) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/enroll",
        Some(tok1),
        None,
    )
    .await;
    let now = jiff::Timestamp::now().as_second() as u64;
    let live_code = totp::generate_code(enroll["secret_base32"].as_str().unwrap(), now).unwrap();
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/totp/confirm",
        Some(tok1),
        Some(json!({ "code": live_code })),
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
            "totp_code": live_code,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(login2.get("session_token").is_none());
    let tok1_owned = extract_session_cookie(&login2_headers);
    let tok1 = tok1_owned.as_str();

    // Create reviewer user with memory.review ONLY (missing logs.conversations -> denied by I-10).
    let (st, inv) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/invites",
        Some(tok1),
        Some(json!({
            "preset_permissions": [{ "permission": "memory.review", "scope": { "type": "global" } }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/invites/accept",
        None,
        Some(json!({
            "token": inv["token"].as_str().unwrap(),
            "username": "reviewer",
            "password": "reviewer-pass-value-1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (_, rev_headers, rev_login) = send_json_with_headers(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "reviewer", "password": "reviewer-pass-value-1" })),
    )
    .await;
    assert!(rev_login.get("session_token").is_none());
    let rev_tok_owned = extract_session_cookie(&rev_headers);
    let rev_tok = rev_tok_owned.as_str();

    // Seed pending item via auto-extraction.
    let extracted = memory
        .extract_from_turn(ExtractTurnInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-1".to_owned(),
            user_message: "اسمي منى وبحب الجامعة".to_owned(),
            assistant_reply: "أهلاً منى".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(extracted.len(), 1);

    // Reviewer without logs.conversations is blocked from review queue (I-10).
    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/memory/review",
        Some(rev_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Grant logs.conversations -> reviewer can view & approve.
    let rev_acct_id = storage
        .get_account_by_username("reviewer")
        .await
        .unwrap()
        .unwrap()
        .id;
    auth.grant_permission(&owner_id, &rev_acct_id, "logs.conversations", Scope::Global)
        .await
        .unwrap();

    let (st, queue) = send_json(
        &app,
        Method::GET,
        "/api/v1/memory/review",
        Some(rev_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(queue.as_array().unwrap().len(), 1);

    let item_id = queue[0]["id"].as_str().unwrap();
    let (st, approved) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/memory/review/{item_id}/approve"),
        Some(rev_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(approved["review_status"], "approved");

    // Arabic-normalized search matches بالجامعه.
    let (st, hits) = send_json(
        &app,
        Method::GET,
        "/api/v1/memory/search?guild_id=guild-1&q=%D8%A8%D8%A7%D9%84%D8%AC%D8%A7%D9%85%D8%B9%D9%87",
        Some(rev_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hits.as_array().unwrap().len(), 1);

    // Manual remember rejects card number.
    let (st, bad) = send_json(
        &app,
        Method::POST,
        "/api/v1/memory/remember",
        Some(tok1),
        Some(json!({
            "bot_id": "bot-1",
            "guild_id": "guild-1",
            "user_id": "user-1",
            "text": "card 4532-1234-5678-9010"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"], "secret_rejected");

    // Profile upsert, export, backup run, forget-me, and restore.
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/profiles/user-1",
        Some(tok1),
        Some(json!({
            "user_id": "user-1",
            "names": ["منى"],
            "nicknames": [],
            "address_as": "منى",
            "dialect": "egyptian",
            "style_notes": [],
            "interests": ["القراءة"],
            "relationship_notes": null,
            "avatar_description": "شعار أزرق",
            "timezone": "Africa/Cairo",
            "updated_at_unix": 0
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, backup_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/memory/backups/run",
        Some(tok1),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let remote_id = backup_res["run"]["remote_id"].as_str().unwrap().to_owned();

    // Reviewer lacks memory.archive.restore.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/memory/backups/run",
        Some(rev_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Isolation endpoint switches guild-1 to isolated mode and removes shared entries.
    let (st, iso) = send_json(
        &app,
        Method::PUT,
        "/api/v1/servers/guild-1/memory-mode",
        Some(tok1),
        Some(json!({ "isolated": true, "keep_local": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(iso["shared_memory_enabled"], false);
    assert_eq!(iso["affected_entries"], 1);

    // Restore brings backup back (skipping any pending forget-me).
    let (st, restored) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/memory/backups/{remote_id}/restore"),
        Some(tok1),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored["restored_memories"], 1);

    // /forget-me via API removes profile & memory and queues backup purge.
    let (st, forget) = send_json(
        &app,
        Method::POST,
        "/api/v1/profiles/user-1/forget-me",
        Some(tok1),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(forget["deleted_profile"], true);
    assert_eq!(forget["backup_purge_queued"], true);
}
