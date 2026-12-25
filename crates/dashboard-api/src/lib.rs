#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Phase 1–3 HTTP/JSON API surface (`axum`) with OpenAPI 3.1 description
//! and embedded React/Vite dashboard static serving.

pub mod fleet_ctrl;
pub(crate) mod memory_routes;
pub mod openapi;
pub mod static_ui;

pub use fleet_ctrl::{
    BotChainsView, BotFleetController, BotSummary, FleetCtrlError, RegisterBotInput,
};

use auth_perms::{
    AuthError, AuthPermsService, AuthenticatedSession, PresetPermission, OWNER_ONLY_PERMISSIONS,
    PERMISSION_CATALOGUE, PERM_BOT_CONTROL, PERM_BOT_CREATE, PERM_BOT_VIEW,
    PERM_LOGS_CONVERSATIONS, PERM_LOGS_ERRORS, PERM_LOGS_STATS, PERM_PERMISSIONS_GRANT,
    PERM_PERSONA_EDIT, PERM_PERSONA_RESTORE, PERM_PERSONA_VIEW, PERM_PROVIDERS_MANAGE,
    PERM_SECRETS_MANAGE, PERM_SEND_AS_BOT, PERM_SERVER_RETENTION_EDIT,
};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use core_types::{BotId, Scope, ScopeKind, ServiceDescriptor};
use jiff::Timestamp;
use llm_router::{ChainTarget, ModelSlot};
use logs_audit::{LogsAuditService, LogsError, NewConversationEntry, NewErrorEntry, NewEventEntry};
use memory::MemoryService;
use persona::PersonaConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use service_api::StaticHealthBackend;
use settings::{SettingDef, SettingLookup, SettingValue, SettingsError, SettingsRegistry};
use std::sync::Arc;
use storage::{AuditQuery, SecretCipher, SecretRecord, StorageError, StoragePort};
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// Cookie name used for session authentication.
pub const SESSION_COOKIE_NAME: &str = "fleet_session";

/// Header checked for CSRF protection on cookie-authenticated mutations.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";

/// Static module descriptor for `dashboard-api`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "dashboard-api",
    summary: "HTTP/JSON API surface for the embedded React dashboard",
    settings_group: "dashboard",
};

/// Returns the Phase 0 static health stub backend.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Shared state injected into the HTTP API router.
#[derive(Clone)]
pub struct ApiState {
    pub storage: Arc<dyn StoragePort>,
    pub cipher: SecretCipher,
    pub auth: Arc<AuthPermsService>,
    pub logs: Arc<LogsAuditService>,
    pub settings: Arc<SettingsRegistry>,
    pub bots: Arc<BotFleetController>,
    pub memory: Arc<MemoryService>,
    pub secure_cookies: bool,
}

/// Builds the `/api/v1` router with security headers and body size limits.
pub fn build_api_router(state: ApiState) -> Router {
    Router::new()
        .route("/api/v1/openapi.json", get(openapi_handler))
        // Auth & sessions
        .route("/api/v1/auth/status", get(auth_status_handler))
        .route(
            "/api/v1/auth/bootstrap-owner",
            post(bootstrap_owner_handler),
        )
        .route("/api/v1/auth/login", post(login_handler))
        .route("/api/v1/auth/logout", post(logout_handler))
        .route("/api/v1/auth/logout-all", post(logout_all_handler))
        .route("/api/v1/auth/me", get(me_handler))
        .route("/api/v1/auth/sessions", get(list_sessions_handler))
        .route(
            "/api/v1/auth/sessions/{session_id}",
            delete(revoke_session_handler),
        )
        .route("/api/v1/auth/totp/enroll", post(totp_enroll_handler))
        .route("/api/v1/auth/totp/confirm", post(totp_confirm_handler))
        .route("/api/v1/auth/invites", post(create_invite_handler))
        .route("/api/v1/auth/invites/accept", post(accept_invite_handler))
        .route(
            "/api/v1/auth/password-reset",
            post(create_password_reset_handler),
        )
        .route(
            "/api/v1/auth/password-reset/accept",
            post(accept_password_reset_handler),
        )
        // Accounts & permissions
        .route("/api/v1/accounts", get(list_accounts_handler))
        .route(
            "/api/v1/accounts/{account_id}",
            delete(delete_account_handler),
        )
        .route(
            "/api/v1/accounts/{account_id}/demote",
            post(demote_account_handler),
        )
        .route(
            "/api/v1/permissions/catalogue",
            get(permission_catalogue_handler),
        )
        .route(
            "/api/v1/permissions/grants",
            get(list_grants_handler).post(create_grant_handler),
        )
        .route(
            "/api/v1/permissions/grants/{grant_id}",
            delete(revoke_grant_handler),
        )
        .route("/api/v1/permissions/copy", post(copy_permissions_handler))
        .route(
            "/api/v1/permissions/granted-by/{grantor_id}",
            get(list_granted_by_handler),
        )
        .route(
            "/api/v1/permissions/granted-by/{grantor_id}/revoke-all",
            post(revoke_all_granted_by_handler),
        )
        // Secrets
        .route("/api/v1/secrets", get(list_secrets_handler))
        .route(
            "/api/v1/secrets/{name}",
            put(put_secret_handler).delete(delete_secret_handler),
        )
        .route("/api/v1/secrets/{name}/reveal", get(reveal_secret_handler))
        // Bots, model chains, providers, persona & send-as-bot (Phase 3)
        .route(
            "/api/v1/bots",
            get(list_bots_handler).post(create_bot_handler),
        )
        .route("/api/v1/bots/{bot_id}/start", post(start_bot_handler))
        .route("/api/v1/bots/{bot_id}/stop", post(stop_bot_handler))
        .route("/api/v1/bots/{bot_id}/restart", post(restart_bot_handler))
        .route("/api/v1/bots/{bot_id}/chains", get(get_bot_chains_handler))
        .route(
            "/api/v1/bots/{bot_id}/chains/{slot}",
            put(put_bot_chain_handler),
        )
        .route("/api/v1/providers", get(list_providers_handler))
        .route(
            "/api/v1/bots/{bot_id}/persona",
            get(get_persona_handler).put(put_persona_handler),
        )
        .route(
            "/api/v1/bots/{bot_id}/persona/versions",
            get(list_persona_versions_handler),
        )
        .route(
            "/api/v1/bots/{bot_id}/persona/diff",
            get(diff_persona_versions_handler),
        )
        .route(
            "/api/v1/bots/{bot_id}/persona/restore",
            post(restore_persona_handler),
        )
        .route(
            "/api/v1/bots/{bot_id}/send-as-bot",
            post(send_as_bot_handler),
        )
        // Settings
        .route("/api/v1/settings", get(list_settings_handler))
        .route("/api/v1/settings/ui", get(list_settings_ui_handler))
        .route(
            "/api/v1/settings/{key}",
            get(get_setting_handler).put(put_setting_handler),
        )
        .route(
            "/api/v1/settings/{key}/history",
            get(setting_history_handler),
        )
        .route(
            "/api/v1/settings/{key}/revert",
            post(revert_setting_handler),
        )
        // Audit, logs, tombstones, retention
        .route("/api/v1/audit", get(list_audit_handler))
        .route(
            "/api/v1/logs/events",
            get(list_events_handler).post(record_event_handler),
        )
        .route(
            "/api/v1/logs/errors",
            get(list_errors_handler).post(record_error_handler),
        )
        .route("/api/v1/logs/usage", get(list_usage_handler))
        .route(
            "/api/v1/logs/conversations",
            get(view_conversations_handler).post(record_conversation_handler),
        )
        .route(
            "/api/v1/logs/tombstones",
            get(list_tombstones_handler).post(record_tombstone_handler),
        )
        .route(
            "/api/v1/servers/{guild_id}/retention",
            put(set_retention_handler),
        )
        .route("/api/v1/logs/retention/run", post(run_retention_handler))
        .merge(memory_routes::memory_routes())
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    resp
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({
                "error": self.code,
                "message": self.message,
            })),
        )
            .into_response()
    }
}

impl From<AuthError> for ApiError {
    fn from(err: AuthError) -> Self {
        let (status, code) = match err {
            AuthError::OwnerAlreadyExists => (StatusCode::CONFLICT, "owner_already_exists"),
            AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
            AuthError::AccountLocked(_) => (StatusCode::LOCKED, "account_locked"),
            AuthError::AccountDisabled => (StatusCode::FORBIDDEN, "account_disabled"),
            AuthError::InvalidTotp => (StatusCode::UNAUTHORIZED, "invalid_totp"),
            AuthError::TotpEnrollmentRequired => {
                (StatusCode::FORBIDDEN, "totp_enrollment_required")
            }
            AuthError::TotpNotInitiated => (StatusCode::BAD_REQUEST, "totp_not_initiated"),
            AuthError::InvalidSession => (StatusCode::UNAUTHORIZED, "invalid_session"),
            AuthError::InvalidInvite => (StatusCode::BAD_REQUEST, "invalid_invite"),
            AuthError::InvalidPasswordReset => (StatusCode::BAD_REQUEST, "invalid_password_reset"),
            AuthError::PermissionDenied(_) => (StatusCode::FORBIDDEN, "permission_denied"),
            AuthError::OwnerProtected => (StatusCode::FORBIDDEN, "owner_protected"),
            AuthError::UnknownPermission(_) => (StatusCode::BAD_REQUEST, "unknown_permission"),
            AuthError::AccountNotFound(_) => (StatusCode::NOT_FOUND, "account_not_found"),
            AuthError::GrantNotFound(_) => (StatusCode::NOT_FOUND, "grant_not_found"),
            AuthError::InvalidArgument(_) => (StatusCode::BAD_REQUEST, "invalid_argument"),
            AuthError::Internal(_) | AuthError::Storage(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        Self::new(status, code, err.to_string())
    }
}

impl From<LogsError> for ApiError {
    fn from(err: LogsError) -> Self {
        match err {
            LogsError::InvalidRetentionDays(_) => Self::new(
                StatusCode::BAD_REQUEST,
                "invalid_retention_days",
                err.to_string(),
            ),
            LogsError::InvalidArgument(_) => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_argument", err.to_string())
            }
            LogsError::Storage(_) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                err.to_string(),
            ),
        }
    }
}

impl From<SettingsError> for ApiError {
    fn from(err: SettingsError) -> Self {
        match err {
            SettingsError::UnknownKey(_) => {
                Self::new(StatusCode::NOT_FOUND, "unknown_setting", err.to_string())
            }
            SettingsError::DuplicateKey(_)
            | SettingsError::DisallowedScope { .. }
            | SettingsError::Validation { .. }
            | SettingsError::InvalidDefault { .. } => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_setting", err.to_string())
            }
            SettingsError::LockPoisoned | SettingsError::Storage(_) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                err.to_string(),
            ),
        }
    }
}

impl From<StorageError> for ApiError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::NotFound(_) => {
                Self::new(StatusCode::NOT_FOUND, "not_found", err.to_string())
            }
            StorageError::Conflict(_) => {
                Self::new(StatusCode::CONFLICT, "conflict", err.to_string())
            }
            StorageError::InvalidArgument(_) => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_argument", err.to_string())
            }
            _ => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                err.to_string(),
            ),
        }
    }
}

impl From<FleetCtrlError> for ApiError {
    fn from(err: FleetCtrlError) -> Self {
        match err {
            FleetCtrlError::BotNotFound(_) => {
                Self::new(StatusCode::NOT_FOUND, "bot_not_found", err.to_string())
            }
            FleetCtrlError::BotAlreadyExists(_) => {
                Self::new(StatusCode::CONFLICT, "bot_already_exists", err.to_string())
            }
            FleetCtrlError::InvalidArgument(_)
            | FleetCtrlError::Persona(persona::PersonaError::InvalidProfanityLevel(_))
            | FleetCtrlError::Persona(persona::PersonaError::CannotSwitchPersona { .. })
            | FleetCtrlError::Persona(persona::PersonaError::FixedPersonaAlreadyBound { .. }) => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_argument", err.to_string())
            }
            FleetCtrlError::Persona(persona::PersonaError::NotFound(_))
            | FleetCtrlError::Persona(persona::PersonaError::VersionNotFound { .. }) => {
                Self::new(StatusCode::NOT_FOUND, "not_found", err.to_string())
            }
            FleetCtrlError::Discord(discord_adapter::DiscordError::BotNotFound(_)) => {
                Self::new(StatusCode::NOT_FOUND, "bot_not_found", err.to_string())
            }
            FleetCtrlError::Discord(discord_adapter::DiscordError::BotAlreadyRegistered(_)) => {
                Self::new(StatusCode::CONFLICT, "conflict", err.to_string())
            }
            FleetCtrlError::Discord(discord_adapter::DiscordError::InvalidId(_)) => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_argument", err.to_string())
            }
            FleetCtrlError::Discord(discord_adapter::DiscordError::ChannelGuildMismatch {
                ..
            }) => Self::new(
                StatusCode::FORBIDDEN,
                "channel_guild_mismatch",
                err.to_string(),
            ),
            _ => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "fleet_error",
                err.to_string(),
            ),
        }
    }
}

pub(crate) async fn authenticate(
    state: &ApiState,
    headers: &HeaderMap,
    method: &Method,
    allow_pending_totp: bool,
) -> Result<AuthenticatedSession, ApiError> {
    let (token, from_cookie) = extract_token(headers).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing_session",
            "authentication required",
        )
    })?;

    let ctx = state.auth.authenticate_session(&token, None).await?;

    // Cookie-authenticated mutations require a matching CSRF token header.
    let is_mutation = matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if from_cookie && is_mutation {
        let provided = headers
            .get(CSRF_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let matches = bool::from(provided.as_bytes().ct_eq(ctx.session.csrf_token.as_bytes()));
        if !matches {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "invalid_csrf_token",
                "missing or invalid X-CSRF-Token header",
            ));
        }
    }

    if !allow_pending_totp && !ctx.is_fully_authenticated() {
        return Err(ApiError::from(AuthError::TotpEnrollmentRequired));
    }

    Ok(ctx)
}

fn extract_token(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(auth_val) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(bearer) = auth_val.strip_prefix("Bearer ") {
            let trimmed = bearer.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_owned(), false));
            }
        }
    }
    if let Some(cookie_hdr) = headers.get(COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let part = part.trim();
            if let Some(val) = part.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                if !val.is_empty() {
                    return Some((val.to_owned(), true));
                }
            }
        }
    }
    None
}

fn should_set_secure_cookie(secure_cookies: bool, headers: &HeaderMap) -> bool {
    if !secure_cookies {
        return false;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|proto| {
            proto
                .split(',')
                .next()
                .is_some_and(|first| first.trim().eq_ignore_ascii_case("https"))
        })
}

fn session_cookie_header(token: &str, secure: bool, max_age_secs: i64) -> String {
    let secure_attr = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{secure_attr}"
    )
}

async fn openapi_handler() -> Json<Value> {
    Json(openapi::openapi_document())
}

async fn auth_status_handler(State(state): State<ApiState>) -> Result<impl IntoResponse, ApiError> {
    let owner_exists = state.auth.has_owner_account().await?;
    Ok(Json(json!({ "owner_exists": owner_exists })))
}

#[derive(Deserialize)]
struct BootstrapOwnerBody {
    username: String,
    password: String,
}

async fn bootstrap_owner_handler(
    State(state): State<ApiState>,
    Json(body): Json<BootstrapOwnerBody>,
) -> Result<impl IntoResponse, ApiError> {
    let account = state
        .auth
        .bootstrap_owner(&body.username, &body.password)
        .await?;
    Ok((StatusCode::CREATED, Json(account)))
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
    totp_code: Option<String>,
    device_label: Option<String>,
}

async fn login_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Result<Response, ApiError> {
    let device = body.device_label.as_deref().unwrap_or_else(|| {
        headers
            .get(USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("api-client")
    });
    let res = state
        .auth
        .login(
            &body.username,
            &body.password,
            body.totp_code.as_deref(),
            device,
            None,
        )
        .await?;

    let secure = should_set_secure_cookie(state.secure_cookies, &headers);
    let cookie = session_cookie_header(&res.session_token, secure, 24 * 3600);
    let mut response = (
        StatusCode::OK,
        Json(json!({
            "csrf_token": res.csrf_token,
            "session": res.session,
            "account": res.account,
            "totp_enrollment_required": res.totp_enrollment_required,
        })),
    )
        .into_response();
    if let Ok(hdr) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, hdr);
    }
    Ok(response)
}

async fn logout_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, true).await?;
    let _ = state.auth.logout(&ctx.account.id, &ctx.session.id).await?;
    let secure = should_set_secure_cookie(state.secure_cookies, &headers);
    let clear = session_cookie_header("", secure, 0);
    let mut response = (StatusCode::OK, Json(json!({ "logged_out": true }))).into_response();
    if let Ok(hdr) = HeaderValue::from_str(&clear) {
        response.headers_mut().insert(SET_COOKIE, hdr);
    }
    Ok(response)
}

async fn logout_all_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, true).await?;
    let revoked = state.auth.logout_all(&ctx.account.id).await?;
    Ok(Json(json!({ "revoked_sessions": revoked })))
}

async fn me_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, true).await?;
    let grants = state.auth.list_grants_for_account(&ctx.account.id).await?;
    Ok(Json(json!({
        "account": auth_perms::AccountSummary::from(&ctx.account),
        "session": auth_perms::SessionSummary::from(&ctx.session),
        "csrf_token": ctx.session.csrf_token,
        "totp_enrollment_required": false,
        "grants": grants,
    })))
}

async fn list_sessions_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let sessions = state.auth.list_sessions(&ctx.account.id).await?;
    Ok(Json(sessions))
}

async fn revoke_session_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    let revoked = state
        .auth
        .revoke_session(&ctx.account.id, &session_id)
        .await?;
    Ok(Json(json!({ "revoked": revoked })))
}

async fn totp_enroll_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, true).await?;
    let enrollment = state.auth.enroll_totp(&ctx.account.id).await?;
    Ok(Json(enrollment))
}

#[derive(Deserialize)]
struct TotpConfirmBody {
    code: String,
}

async fn totp_confirm_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<TotpConfirmBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, true).await?;
    state
        .auth
        .confirm_totp(&ctx.account.id, &body.code, None)
        .await?;
    Ok(Json(json!({ "totp_enabled": true })))
}

#[derive(Deserialize)]
struct CreateInviteBody {
    #[serde(default)]
    preset_permissions: Vec<PresetPermission>,
}

async fn create_invite_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CreateInviteBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let invite = state
        .auth
        .create_invite(&ctx.account.id, body.preset_permissions, None)
        .await?;
    Ok((StatusCode::CREATED, Json(invite)))
}

#[derive(Deserialize)]
struct AcceptInviteBody {
    token: String,
    username: String,
    password: String,
}

async fn accept_invite_handler(
    State(state): State<ApiState>,
    Json(body): Json<AcceptInviteBody>,
) -> Result<impl IntoResponse, ApiError> {
    let account = state
        .auth
        .accept_invite(&body.token, &body.username, &body.password, None)
        .await?;
    Ok((StatusCode::CREATED, Json(account)))
}

#[derive(Deserialize)]
struct CreatePasswordResetBody {
    account_id: String,
}

async fn create_password_reset_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CreatePasswordResetBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let reset = state
        .auth
        .create_password_reset(&ctx.account.id, &body.account_id, None)
        .await?;
    Ok((StatusCode::CREATED, Json(reset)))
}

#[derive(Deserialize)]
struct AcceptPasswordResetBody {
    token: String,
    new_password: String,
}

async fn accept_password_reset_handler(
    State(state): State<ApiState>,
    Json(body): Json<AcceptPasswordResetBody>,
) -> Result<impl IntoResponse, ApiError> {
    state
        .auth
        .accept_password_reset(&body.token, &body.new_password, None)
        .await?;
    Ok(Json(json!({ "reset": true })))
}

async fn list_accounts_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_PERMISSIONS_GRANT, &Scope::Global)
        .await?;
    let accounts = state.auth.list_accounts().await?;
    Ok(Json(accounts))
}

async fn delete_account_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    let deleted = state
        .auth
        .delete_account(&ctx.account.id, &account_id)
        .await?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn demote_account_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .demote_account(&ctx.account.id, &account_id)
        .await?;
    Ok(Json(json!({ "demoted": true })))
}

async fn permission_catalogue_handler() -> Json<Value> {
    Json(json!({
        "permissions": PERMISSION_CATALOGUE,
        "owner_only": OWNER_ONLY_PERMISSIONS,
    }))
}

#[derive(Deserialize, Default)]
struct ListGrantsQuery {
    account_id: Option<String>,
    granted_by: Option<String>,
}

async fn list_grants_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<ListGrantsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_PERMISSIONS_GRANT, &Scope::Global)
        .await?;
    let grants = if let Some(account_id) = query.account_id.as_deref() {
        state.auth.list_grants_for_account(account_id).await?
    } else if let Some(grantor_id) = query.granted_by.as_deref() {
        state.auth.list_grants_by_grantor(grantor_id).await?
    } else {
        state.auth.list_all_grants().await?
    };
    Ok(Json(grants))
}

#[derive(Deserialize)]
struct CreateGrantBody {
    account_id: String,
    permission: String,
    scope: Scope,
}

async fn create_grant_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CreateGrantBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let grant = state
        .auth
        .grant_permission(
            &ctx.account.id,
            &body.account_id,
            &body.permission,
            body.scope,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(grant)))
}

async fn revoke_grant_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(grant_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    let res = state
        .auth
        .revoke_permission(&ctx.account.id, &grant_id)
        .await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct CopyPermissionsBody {
    from_account_id: String,
    to_account_id: String,
}

async fn copy_permissions_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<CopyPermissionsBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let res = state
        .auth
        .copy_permissions(&ctx.account.id, &body.from_account_id, &body.to_account_id)
        .await?;
    Ok(Json(res))
}

async fn list_granted_by_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(grantor_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_PERMISSIONS_GRANT, &Scope::Global)
        .await?;
    let grants = state.auth.list_grants_by_grantor(&grantor_id).await?;
    Ok(Json(grants))
}

async fn revoke_all_granted_by_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(grantor_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let count = state
        .auth
        .revoke_all_granted_by(&ctx.account.id, &grantor_id)
        .await?;
    Ok(Json(json!({ "revoked_count": count })))
}

async fn list_secrets_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_SECRETS_MANAGE, &Scope::Global)
        .await?;
    let items = state.storage.list_secret_metadata().await?;
    Ok(Json(items))
}

#[derive(Deserialize)]
struct PutSecretBody {
    value: String,
}

async fn put_secret_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<PutSecretBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_SECRETS_MANAGE, &Scope::Global)
        .await?;
    let encrypted = state.cipher.encrypt_str(&body.value)?;
    let record = SecretRecord {
        id: Uuid::new_v4().to_string(),
        name: name.clone(),
        ciphertext: encrypted.ciphertext,
        nonce: encrypted.nonce,
        created_by: ctx.account.id.clone(),
        updated_at_unix: Timestamp::now().as_second(),
    };
    state.storage.upsert_secret(&record).await?;
    state
        .logs
        .append_audit(
            &ctx.account.id,
            "secret.write",
            &name,
            "{}",
            &[body.value.as_str()],
        )
        .await?;
    Ok(Json(json!({ "stored": true, "name": name })))
}

async fn reveal_secret_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_SECRETS_MANAGE, &Scope::Global)
        .await?;
    let record = state
        .storage
        .get_secret_by_name(&name)
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "secret_not_found",
                "secret not found",
            )
        })?;
    let plaintext = state
        .cipher
        .decrypt_str(&record.ciphertext, &record.nonce)?;
    state
        .logs
        .append_audit(
            &ctx.account.id,
            "secret.read",
            &name,
            "{}",
            &[plaintext.as_str()],
        )
        .await?;
    Ok(Json(json!({ "name": name, "value": plaintext.as_str() })))
}

async fn delete_secret_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_SECRETS_MANAGE, &Scope::Global)
        .await?;
    let deleted = state.storage.delete_secret_by_name(&name).await?;
    if deleted {
        state
            .logs
            .append_audit(&ctx.account.id, "secret.delete", &name, "{}", &[])
            .await?;
    }
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize, Default)]
struct SettingsListQuery {
    prefix: Option<String>,
}

async fn require_any_setting_permission(
    state: &ApiState,
    ctx: &AuthenticatedSession,
) -> Result<(), ApiError> {
    if ctx.account.is_owner {
        return Ok(());
    }
    let defs = state.settings.list_definitions("")?;
    for def in defs {
        if state
            .auth
            .check_permission(&ctx.account.id, &def.permission, &Scope::Global)
            .await?
        {
            return Ok(());
        }
    }
    Err(ApiError::from(AuthError::PermissionDenied(
        "requires at least one global settings permission".to_owned(),
    )))
}

async fn require_setting_permission_any_scope(
    state: &ApiState,
    ctx: &AuthenticatedSession,
    permission: &str,
) -> Result<(), ApiError> {
    if ctx.account.is_owner {
        return Ok(());
    }
    let grants = state.auth.list_grants_for_account(&ctx.account.id).await?;
    if grants.iter().any(|g| g.permission == permission) {
        return Ok(());
    }
    Err(ApiError::from(AuthError::PermissionDenied(format!(
        "missing '{permission}'"
    ))))
}

fn setting_checked_scopes(def: &SettingDef, query: &SettingLookupQuery) -> Vec<Scope> {
    let mut checked_scopes = Vec::new();
    if let Some(user_id) = query.user_id.as_deref() {
        if def.scopes.contains(&ScopeKind::User) {
            checked_scopes.push(Scope::User(user_id.to_owned()));
        }
    }
    if let Some(server_id) = query.server_id.as_deref() {
        if def.scopes.contains(&ScopeKind::Server) {
            checked_scopes.push(Scope::Server(server_id.to_owned()));
        }
    }
    if let Some(bot_id) = query.bot_id.as_deref() {
        if def.scopes.contains(&ScopeKind::Bot) {
            checked_scopes.push(Scope::Bot(bot_id.to_owned()));
        }
    }
    if checked_scopes.is_empty() {
        checked_scopes.push(Scope::Global);
    }
    checked_scopes
}

async fn list_settings_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<SettingsListQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let defs = state
        .settings
        .list_definitions(query.prefix.as_deref().unwrap_or(""))?;
    let mut visible = Vec::new();
    for def in defs {
        if state
            .auth
            .check_permission(&ctx.account.id, &def.permission, &Scope::Global)
            .await?
        {
            visible.push(def);
        }
    }
    if visible.is_empty() && !ctx.account.is_owner {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires permission for at least one matching setting".to_owned(),
        )));
    }
    Ok(Json(visible))
}

#[derive(Deserialize, Default)]
struct SettingLookupQuery {
    user_id: Option<String>,
    server_id: Option<String>,
    bot_id: Option<String>,
}

async fn get_setting_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Query(query): Query<SettingLookupQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let Some(def) = state.settings.get_definition(&key)? else {
        require_any_setting_permission(&state, &ctx).await?;
        return Err(ApiError::from(SettingsError::UnknownKey(key)));
    };
    let checked_scopes = setting_checked_scopes(&def, &query);
    for scope in &checked_scopes {
        state
            .auth
            .require_permission(&ctx.account.id, &def.permission, scope)
            .await?;
    }
    let resolved = state.settings.resolve(
        &key,
        &SettingLookup {
            user_id: query.user_id,
            server_id: query.server_id,
            bot_id: query.bot_id,
        },
    )?;
    Ok(Json(json!({
        "key": resolved.key,
        "value": resolved.value,
        "resolved_scope": resolved.resolved_scope,
    })))
}

#[derive(Deserialize)]
struct PutSettingBody {
    scope: Scope,
    value: Value,
}

async fn put_setting_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(body): Json<PutSettingBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    let Some(def) = state.settings.get_definition(&key)? else {
        require_any_setting_permission(&state, &ctx).await?;
        return Err(ApiError::from(SettingsError::UnknownKey(key)));
    };

    state
        .auth
        .require_permission(&ctx.account.id, &def.permission, &body.scope)
        .await?;

    let raw_json = body.value.to_string();
    let typed = SettingValue::from_json_for_type(&raw_json, &def.value_type).map_err(|reason| {
        SettingsError::Validation {
            key: key.clone(),
            reason,
        }
    })?;
    let record = state
        .settings
        .set_persisted(
            state.storage.as_ref(),
            &key,
            body.scope,
            typed,
            ctx.account.id,
        )
        .await?;
    Ok(Json(record))
}

async fn setting_history_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let Some(def) = state.settings.get_definition(&key)? else {
        require_any_setting_permission(&state, &ctx).await?;
        return Err(ApiError::from(SettingsError::UnknownKey(key)));
    };
    state
        .auth
        .require_permission(&ctx.account.id, &def.permission, &Scope::Global)
        .await?;
    let history = state.storage.list_setting_history(Some(&key)).await?;
    Ok(Json(history))
}

#[derive(Deserialize, Default)]
struct AuditQueryParams {
    actor_id: Option<String>,
    action: Option<String>,
    target: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_audit_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<AuditQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let global_allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_LOGS_STATS, &Scope::Global)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_ERRORS, &Scope::Global)
            .await?;
    let server_owner_allowed = if let Some(target_guild) = query.target.as_deref() {
        let scope = Scope::Server(target_guild.to_owned());
        state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_STATS, &scope)
            .await?
            || state
                .auth
                .check_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &scope)
                .await?
    } else {
        false
    };
    if !global_allowed && !server_owner_allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires logs.stats, logs.errors, or server-scoped logs.conversations".to_owned(),
        )));
    }
    let rows = state
        .logs
        .list_audit(&AuditQuery {
            actor_id: query.actor_id,
            action: query.action,
            target: query.target,
            limit: query.limit.unwrap_or(100),
            offset: query.offset.unwrap_or(0),
        })
        .await?;
    Ok(Json(rows))
}

#[derive(Deserialize, Default)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn list_events_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<LimitQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_ERRORS, &Scope::Global)
        .await?;
    Ok(Json(
        state.logs.list_events(query.limit.unwrap_or(100)).await?,
    ))
}

#[derive(Deserialize)]
struct RecordEventBody {
    service: String,
    level: String,
    message: String,
    #[serde(default)]
    detail: Value,
    source_guild_id: Option<String>,
    source_user_id: Option<String>,
}

async fn record_event_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RecordEventBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_ERRORS, &Scope::Global)
        .await?;
    let entry = state
        .logs
        .record_event(
            NewEventEntry {
                service: body.service,
                level: body.level,
                message: body.message,
                detail_json: body.detail.to_string(),
                source_guild_id: body.source_guild_id,
                source_user_id: body.source_user_id,
            },
            &[],
        )
        .await?;
    Ok((StatusCode::CREATED, Json(entry)))
}

async fn list_errors_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<LimitQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_ERRORS, &Scope::Global)
        .await?;
    Ok(Json(
        state.logs.list_errors(query.limit.unwrap_or(100)).await?,
    ))
}

#[derive(Deserialize)]
struct RecordErrorBody {
    service: String,
    error_code: String,
    message: String,
    #[serde(default)]
    detail: Value,
    source_guild_id: Option<String>,
    source_user_id: Option<String>,
}

async fn record_error_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RecordErrorBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_ERRORS, &Scope::Global)
        .await?;
    let entry = state
        .logs
        .record_error(
            NewErrorEntry {
                service: body.service,
                error_code: body.error_code,
                message: body.message,
                detail_json: body.detail.to_string(),
                source_guild_id: body.source_guild_id,
                source_user_id: body.source_user_id,
            },
            &[],
        )
        .await?;
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize, Default)]
struct GuildFilterQuery {
    guild_id: Option<String>,
    channel_id: Option<String>,
    bot_id: Option<String>,
    direction: Option<String>,
    search: Option<String>,
    include_dm: Option<bool>,
    limit: Option<i64>,
}

async fn list_usage_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<GuildFilterQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = query.guild_id.clone().map_or(Scope::Global, Scope::Server);
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_STATS, &scope)
        .await?;
    Ok(Json(
        state
            .logs
            .list_usage_counters(query.guild_id.as_deref())
            .await?,
    ))
}

async fn view_conversations_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<GuildFilterQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = query.guild_id.clone().map_or(Scope::Global, Scope::Server);
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &scope)
        .await?;
    let entries = state
        .logs
        .view_conversations(
            &ctx.account.id,
            query.guild_id.as_deref(),
            query.channel_id.as_deref(),
            query.include_dm.unwrap_or(false),
            query.limit.unwrap_or(100),
        )
        .await?;
    let bot_filter = query
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let dir_filter = query
        .direction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let search_norm = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(arabic_text::normalize_for_matching);

    let filtered: Vec<_> = entries
        .into_iter()
        .filter(|e| bot_filter.is_none_or(|b| e.bot_id == b))
        .filter(|e| dir_filter.is_none_or(|d| e.direction == d))
        .filter(|e| {
            search_norm
                .as_deref()
                .is_none_or(|q| arabic_text::normalize_for_matching(&e.content).contains(q))
        })
        .collect();
    Ok(Json(filtered))
}

#[derive(Deserialize)]
struct RecordConversationBody {
    bot_id: String,
    source_guild_id: String,
    channel_id: String,
    message_id: String,
    source_user_id: String,
    direction: String,
    content: String,
    #[serde(default)]
    is_dm: bool,
    created_at_unix: Option<i64>,
}

async fn record_conversation_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RecordConversationBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_LOGS_CONVERSATIONS,
            &Scope::Server(body.source_guild_id.clone()),
        )
        .await?;
    let entry = state
        .logs
        .record_conversation_entry(
            NewConversationEntry {
                bot_id: body.bot_id,
                source_guild_id: body.source_guild_id,
                channel_id: body.channel_id,
                message_id: body.message_id,
                source_user_id: body.source_user_id,
                direction: body.direction,
                content: body.content,
                is_dm: body.is_dm,
                created_at_unix: body.created_at_unix,
            },
            &[],
        )
        .await?;
    Ok((StatusCode::CREATED, Json(entry)))
}

async fn list_tombstones_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<GuildFilterQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = query.guild_id.clone().map_or(Scope::Global, Scope::Server);
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_LOGS_ERRORS, &scope)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &scope)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires logs.errors or logs.conversations".to_owned(),
        )));
    }
    Ok(Json(
        state
            .logs
            .list_tombstones(query.guild_id.as_deref(), query.limit.unwrap_or(100))
            .await?,
    ))
}

#[derive(Deserialize)]
struct RecordTombstoneBody {
    guild_id: String,
    channel_id: String,
    message_id: String,
}

async fn record_tombstone_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RecordTombstoneBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let scope = Scope::Server(body.guild_id.clone());
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_LOGS_ERRORS, &scope)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &scope)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires logs.errors or logs.conversations".to_owned(),
        )));
    }
    let (tombstone, purged_rows) = state
        .logs
        .record_tombstone(
            &body.guild_id,
            &body.channel_id,
            &body.message_id,
            &ctx.account.id,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "tombstone": tombstone, "purged_rows": purged_rows })),
    ))
}

#[derive(Deserialize, Serialize)]
struct SetRetentionBody {
    retention_days: i64,
}

async fn set_retention_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(guild_id): Path<String>,
    Json(body): Json<SetRetentionBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_SERVER_RETENTION_EDIT,
            &Scope::Server(guild_id.clone()),
        )
        .await?;
    let record = state
        .logs
        .set_guild_retention(&guild_id, body.retention_days, &ctx.account.id)
        .await?;
    Ok(Json(record))
}

async fn run_retention_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_SERVER_RETENTION_EDIT, &Scope::Global)
        .await?;
    let report = state
        .logs
        .run_retention_purge(Timestamp::now().as_second())
        .await?;
    Ok(Json(report))
}

// --- Phase 3: Bots, model chains, providers, persona, send-as-bot, settings UI ---

async fn list_bots_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let has_global = state
        .auth
        .check_permission(&ctx.account.id, PERM_BOT_VIEW, &Scope::Global)
        .await?;
    let bots = state.bots.list_bots().await?;
    if has_global {
        return Ok(Json(bots));
    }
    let mut visible = Vec::new();
    for bot in bots {
        if state
            .auth
            .check_permission(
                &ctx.account.id,
                PERM_BOT_VIEW,
                &Scope::Bot(bot.bot_id.clone()),
            )
            .await?
        {
            visible.push(bot);
        }
    }
    if visible.is_empty() {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires bot.view".to_owned(),
        )));
    }
    Ok(Json(visible))
}

async fn create_bot_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RegisterBotInput>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_BOT_CREATE, &Scope::Global)
        .await?;
    let summary = state.bots.register_bot(body, &ctx.account.id).await?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn start_bot_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_BOT_CONTROL,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let summary = state
        .bots
        .start_bot(&BotId::new(bot_id), &ctx.account.id)
        .await?;
    Ok(Json(summary))
}

async fn stop_bot_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_BOT_CONTROL,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let summary = state
        .bots
        .stop_bot(&BotId::new(bot_id), &ctx.account.id)
        .await?;
    Ok(Json(summary))
}

async fn restart_bot_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_BOT_CONTROL,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let summary = state
        .bots
        .restart_bot(&BotId::new(bot_id), &ctx.account.id)
        .await?;
    Ok(Json(summary))
}

async fn get_bot_chains_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_BOT_VIEW, &Scope::Bot(bot_id.clone()))
        .await?;
    Ok(Json(state.bots.get_chains(&BotId::new(bot_id))?))
}

#[derive(Deserialize)]
struct SetChainBody {
    chain: Vec<ChainTarget>,
}

async fn put_bot_chain_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path((bot_id, slot_str)): Path<(String, String)>,
    Json(body): Json<SetChainBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_BOT_CONTROL,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let slot = ModelSlot::parse(&slot_str).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_model_slot",
            format!("unknown model slot '{slot_str}'"),
        )
    })?;
    let view = state
        .bots
        .set_chain(&BotId::new(bot_id), slot, body.chain, &ctx.account.id)
        .await?;
    Ok(Json(view))
}

async fn list_providers_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_BOT_VIEW, &Scope::Global)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_PROVIDERS_MANAGE, &Scope::Global)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires bot.view or providers.manage".to_owned(),
        )));
    }
    Ok(Json(state.bots.list_providers()?))
}

async fn get_persona_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_PERSONA_VIEW,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    Ok(Json(state.bots.get_persona(&BotId::new(bot_id))?))
}

async fn put_persona_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
    Json(config): Json<PersonaConfig>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_PERSONA_EDIT,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let ver = state
        .bots
        .update_persona(&BotId::new(bot_id), config, &ctx.account.id)
        .await?;
    Ok(Json(ver))
}

async fn list_persona_versions_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_PERSONA_VIEW,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    Ok(Json(state.bots.list_persona_versions(&BotId::new(bot_id))?))
}

#[derive(Deserialize)]
struct PersonaDiffQuery {
    from: u64,
    to: u64,
}

async fn diff_persona_versions_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
    Query(query): Query<PersonaDiffQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_PERSONA_VIEW,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    Ok(Json(state.bots.diff_persona_versions(
        &BotId::new(bot_id),
        query.from,
        query.to,
    )?))
}

#[derive(Deserialize)]
struct RestorePersonaBody {
    version: u64,
}

async fn restore_persona_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
    Json(body): Json<RestorePersonaBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_PERSONA_RESTORE,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let ver = state
        .bots
        .restore_persona(&BotId::new(bot_id), body.version, &ctx.account.id)
        .await?;
    Ok(Json(ver))
}

#[derive(Deserialize)]
struct SendAsBotBody {
    guild_id: String,
    channel_id: String,
    content: String,
}

async fn send_as_bot_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
    Json(body): Json<SendAsBotBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_SEND_AS_BOT,
            &Scope::Bot(bot_id.clone()),
        )
        .await?;
    let guild_id = body.guild_id.as_str();
    if !discord_adapter::is_valid_discord_id(guild_id) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            "guild_id is empty or contains invalid characters",
        ));
    }
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_SEND_AS_BOT,
            &Scope::Server(guild_id.to_owned()),
        )
        .await?;
    let channel_id = body.channel_id.as_str();
    if !discord_adapter::is_valid_discord_id(channel_id) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            "channel_id is empty or contains invalid characters",
        ));
    }
    let message_id = state
        .bots
        .send_as_bot(
            &BotId::new(bot_id),
            guild_id,
            channel_id,
            &body.content,
            &ctx.account.id,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "message_id": message_id })),
    ))
}

async fn list_settings_ui_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<SettingLookupQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    if !ctx.account.is_owner {
        let grants = state.auth.list_grants_for_account(&ctx.account.id).await?;
        if grants.is_empty() {
            return Err(ApiError::from(AuthError::PermissionDenied(
                "requires at least one grant to read settings UI".to_owned(),
            )));
        }
        let mut requested_scopes = Vec::new();
        if let Some(user_id) = query.user_id.as_deref() {
            requested_scopes.push(Scope::User(user_id.to_owned()));
        }
        if let Some(server_id) = query.server_id.as_deref() {
            requested_scopes.push(Scope::Server(server_id.to_owned()));
        }
        if let Some(bot_id) = query.bot_id.as_deref() {
            requested_scopes.push(Scope::Bot(bot_id.to_owned()));
        }
        for scope in &requested_scopes {
            let covers_scope = grants
                .iter()
                .any(|g| auth_perms::scope_covers(&g.scope, scope));
            if !covers_scope {
                return Err(ApiError::from(AuthError::PermissionDenied(format!(
                    "no grant covering requested scope {scope:?}"
                ))));
            }
        }
    }
    let defs = state.settings.list_definitions("")?;
    let lookup = SettingLookup {
        user_id: query.user_id.clone(),
        server_id: query.server_id.clone(),
        bot_id: query.bot_id.clone(),
    };
    let mut items = Vec::new();
    for def in defs {
        let checked_scopes = setting_checked_scopes(&def, &query);
        let mut allowed = ctx.account.is_owner;
        if !allowed {
            allowed = true;
            for scope in &checked_scopes {
                if !state
                    .auth
                    .check_permission(&ctx.account.id, &def.permission, scope)
                    .await?
                {
                    allowed = false;
                    break;
                }
            }
        }
        if !allowed {
            continue;
        }
        let resolved = state.settings.resolve(&def.key, &lookup)?;
        items.push(json!({
            "definition": def,
            "current_value": resolved.value,
            "resolved_scope": resolved.resolved_scope,
            "can_edit": true,
        }));
    }
    Ok(Json(items))
}

#[derive(Deserialize)]
struct RevertSettingBody {
    history_id: String,
}

async fn revert_setting_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(body): Json<RevertSettingBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let Some(def) = state.settings.get_definition(&key)? else {
        require_any_setting_permission(&state, &ctx).await?;
        return Err(ApiError::from(SettingsError::UnknownKey(key)));
    };
    require_setting_permission_any_scope(&state, &ctx, &def.permission).await?;
    let history = state.storage.list_setting_history(Some(&key)).await?;
    let entry = history
        .into_iter()
        .find(|h| h.id == body.history_id)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "history_not_found",
                format!("setting history entry '{}' not found", body.history_id),
            )
        })?;
    state
        .auth
        .require_permission(&ctx.account.id, &def.permission, &entry.scope)
        .await?;

    if let Some(prev_raw) = entry.previous_value_json {
        let typed =
            SettingValue::from_json_for_type(&prev_raw, &def.value_type).map_err(|reason| {
                SettingsError::Validation {
                    key: key.clone(),
                    reason,
                }
            })?;
        let record = state
            .settings
            .set_persisted(
                state.storage.as_ref(),
                &key,
                entry.scope.clone(),
                typed,
                ctx.account.id.clone(),
            )
            .await?;
        state
            .logs
            .append_audit(
                &ctx.account.id,
                "settings.revert",
                &key,
                &json!({
                    "reverted_from_history_id": body.history_id,
                    "scope": entry.scope,
                })
                .to_string(),
                &[],
            )
            .await?;
        Ok(Json(json!({ "reverted": true, "record": record })))
    } else {
        let record = state
            .settings
            .reset_persisted(state.storage.as_ref(), &key, entry.scope, ctx.account.id)
            .await?;
        Ok(Json(json!({ "reverted": true, "record": record })))
    }
}
