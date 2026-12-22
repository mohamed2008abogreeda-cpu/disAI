//! Phase 4 HTTP handlers for memory review queue, Arabic-normalized archive recall,
//! profile cards, `/forget-me`, per-server memory isolation, and encrypted backups.

use crate::{authenticate, ApiError, ApiState};
use auth_perms::{
    AuthError, AuthenticatedSession, PERM_LOGS_CONVERSATIONS, PERM_LOGS_STATS,
    PERM_MEMORY_ARCHIVE_RESTORE, PERM_MEMORY_REVIEW, PERM_SETTINGS_EDIT_MEMORY,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use core_types::Scope;
use memory::{MemoryError, MemoryKind, ProfileCard, RecallQuery, RememberInput};
use serde::Deserialize;
use serde_json::json;

impl From<MemoryError> for ApiError {
    fn from(err: MemoryError) -> Self {
        match err {
            MemoryError::NotFound(_) => {
                Self::new(StatusCode::NOT_FOUND, "not_found", err.to_string())
            }
            MemoryError::InvalidArgument(_) | MemoryError::ProvenanceMismatch(_) => {
                Self::new(StatusCode::BAD_REQUEST, "invalid_argument", err.to_string())
            }
            MemoryError::SecretRejected(_) => {
                Self::new(StatusCode::BAD_REQUEST, "secret_rejected", err.to_string())
            }
            MemoryError::Backup(_) => {
                Self::new(StatusCode::BAD_GATEWAY, "backup_error", err.to_string())
            }
            MemoryError::Storage(_)
            | MemoryError::Logs(_)
            | MemoryError::Settings(_)
            | MemoryError::LockPoisoned => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "memory_error",
                err.to_string(),
            ),
        }
    }
}

pub(crate) fn memory_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/memory/review", get(list_review_queue_handler))
        .route(
            "/api/v1/memory/review/{id}/approve",
            post(approve_review_handler),
        )
        .route(
            "/api/v1/memory/review/{id}/reject",
            post(reject_review_handler),
        )
        .route("/api/v1/memory/search", get(search_memory_handler))
        .route("/api/v1/memory/remember", post(remember_handler))
        .route("/api/v1/memory/{id}", delete(delete_memory_handler))
        .route("/api/v1/profiles", get(list_profiles_handler))
        .route(
            "/api/v1/profiles/{user_id}",
            get(get_profile_handler)
                .put(upsert_profile_handler)
                .delete(delete_profile_handler),
        )
        .route(
            "/api/v1/profiles/{user_id}/export",
            get(export_profile_handler),
        )
        .route(
            "/api/v1/profiles/{user_id}/forget-me",
            post(forget_me_handler),
        )
        .route(
            "/api/v1/servers/memory-policies",
            get(list_guild_policies_handler),
        )
        .route(
            "/api/v1/servers/{guild_id}/memory-mode",
            get(get_guild_memory_mode_handler).put(set_guild_memory_mode_handler),
        )
        .route("/api/v1/memory/backups", get(list_backups_handler))
        .route("/api/v1/memory/backups/run", post(run_backup_handler))
        .route(
            "/api/v1/memory/backups/{remote_id}/restore",
            post(restore_backup_handler),
        )
}

async fn require_review_and_conversations(
    state: &ApiState,
    ctx: &AuthenticatedSession,
    scope: &Scope,
) -> Result<(), ApiError> {
    state
        .auth
        .require_permission(&ctx.account.id, PERM_MEMORY_REVIEW, scope)
        .await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, scope)
        .await?;
    Ok(())
}

fn is_self_discord_user(ctx: &AuthenticatedSession, user_id: &str) -> bool {
    ctx.account.discord_link.as_deref() == Some(user_id)
}

#[derive(Deserialize)]
struct ReviewQueueQuery {
    guild_id: Option<String>,
    limit: Option<i64>,
}

async fn list_review_queue_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<ReviewQueueQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = query
        .guild_id
        .as_ref()
        .map_or(Scope::Global, |g| Scope::Server(g.clone()));
    require_review_and_conversations(&state, &ctx, &scope).await?;

    let items = state
        .memory
        .list_review_queue(query.guild_id.as_deref(), query.limit.unwrap_or(100))
        .await?;
    Ok(Json(items))
}

async fn approve_review_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let existing = state
        .storage
        .get_memory_entry(&id)
        .await?
        .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))?;
    require_review_and_conversations(&state, &ctx, &Scope::Server(existing.source_guild_id))
        .await?;
    let updated = state
        .memory
        .review_memory(&id, true, &ctx.account.id)
        .await?;
    Ok(Json(updated))
}

async fn reject_review_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    let existing = state
        .storage
        .get_memory_entry(&id)
        .await?
        .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))?;
    require_review_and_conversations(&state, &ctx, &Scope::Server(existing.source_guild_id))
        .await?;
    let updated = state
        .memory
        .review_memory(&id, false, &ctx.account.id)
        .await?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct SearchMemoryQuery {
    guild_id: String,
    q: Option<String>,
    user_id: Option<String>,
    bot_id: Option<String>,
    limit: Option<usize>,
}

async fn search_memory_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<SearchMemoryQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = Scope::Server(query.guild_id.clone());
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &scope)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &scope)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires memory.review or logs.conversations".to_owned(),
        )));
    }
    let items = state
        .memory
        .recall(RecallQuery {
            guild_id: query.guild_id,
            user_id: query.user_id,
            bot_id: query.bot_id,
            query: query.q.unwrap_or_default(),
            limit: query.limit.unwrap_or(20),
        })
        .await?;
    Ok(Json(items))
}

#[derive(Deserialize)]
struct RememberBody {
    bot_id: String,
    guild_id: String,
    user_id: String,
    #[serde(default)]
    kind: Option<String>,
    text: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    guild_local_only: bool,
}

async fn remember_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<RememberBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_MEMORY_REVIEW,
            &Scope::Server(body.guild_id.clone()),
        )
        .await?;
    let kind = body
        .kind
        .as_deref()
        .and_then(MemoryKind::parse)
        .unwrap_or(MemoryKind::Fact);
    let created = state
        .memory
        .remember(RememberInput {
            bot_id: body.bot_id,
            source_guild_id: body.guild_id,
            source_user_id: body.user_id,
            kind,
            text: body.text,
            pinned: body.pinned,
            guild_local_only: body.guild_local_only,
            actor_id: ctx.account.id,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn delete_memory_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    let existing = state
        .storage
        .get_memory_entry(&id)
        .await?
        .ok_or_else(|| MemoryError::NotFound(format!("memory '{id}'")))?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_MEMORY_REVIEW,
            &Scope::Server(existing.source_guild_id),
        )
        .await?;
    let deleted = state.memory.delete_memory(&id, &ctx.account.id).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn list_profiles_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_CONVERSATIONS, &Scope::Global)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires memory.review or logs.conversations".to_owned(),
        )));
    }
    Ok(Json(state.memory.list_profiles(200).await?))
}

async fn get_profile_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    if !is_self_discord_user(&ctx, &user_id) {
        state
            .auth
            .require_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
            .await?;
    }
    let profile = state
        .memory
        .get_profile(&user_id)
        .await?
        .ok_or_else(|| MemoryError::NotFound(format!("profile '{user_id}'")))?;
    Ok(Json(profile))
}

async fn upsert_profile_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(mut card): Json<ProfileCard>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    if !is_self_discord_user(&ctx, &user_id) {
        state
            .auth
            .require_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
            .await?;
    }
    card.user_id = user_id;
    let saved = state.memory.upsert_profile(card, &ctx.account.id).await?;
    Ok(Json(saved))
}

async fn delete_profile_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::DELETE, false).await?;
    if !is_self_discord_user(&ctx, &user_id) {
        state
            .auth
            .require_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
            .await?;
    }
    let deleted = state
        .memory
        .delete_profile(&user_id, &ctx.account.id)
        .await?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn export_profile_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    if !is_self_discord_user(&ctx, &user_id) {
        require_review_and_conversations(&state, &ctx, &Scope::Global).await?;
    }
    let exported = state
        .memory
        .export_user_data(&user_id, &ctx.account.id)
        .await?;
    Ok(Json(exported))
}

async fn forget_me_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    if !is_self_discord_user(&ctx, &user_id) {
        require_review_and_conversations(&state, &ctx, &Scope::Global).await?;
    }
    let outcome = state.memory.forget_me(&user_id, &ctx.account.id).await?;
    Ok(Json(outcome))
}

async fn list_guild_policies_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_SETTINGS_EDIT_MEMORY, &Scope::Global)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
            .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_STATS, &Scope::Global)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires settings.edit:memory, memory.review, or logs.stats".to_owned(),
        )));
    }
    Ok(Json(state.memory.list_guild_policies().await?))
}

async fn get_guild_memory_mode_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(guild_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let scope = Scope::Server(guild_id.clone());
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_SETTINGS_EDIT_MEMORY, &scope)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &scope)
            .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_LOGS_STATS, &scope)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires server memory view permission".to_owned(),
        )));
    }
    let shared_memory_enabled = state.memory.is_guild_shared(&guild_id).await?;
    Ok(Json(json!({
        "guild_id": guild_id,
        "shared_memory_enabled": shared_memory_enabled,
    })))
}

#[derive(Deserialize)]
struct SetGuildMemoryModeBody {
    isolated: bool,
    #[serde(default)]
    keep_local: bool,
}

async fn set_guild_memory_mode_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(guild_id): Path<String>,
    Json(body): Json<SetGuildMemoryModeBody>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::PUT, false).await?;
    state
        .auth
        .require_permission(
            &ctx.account.id,
            PERM_SETTINGS_EDIT_MEMORY,
            &Scope::Server(guild_id.clone()),
        )
        .await?;
    let res = state
        .memory
        .set_guild_isolation(&guild_id, body.isolated, body.keep_local, &ctx.account.id)
        .await?;
    Ok(Json(res))
}

async fn list_backups_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::GET, false).await?;
    let allowed = state
        .auth
        .check_permission(&ctx.account.id, PERM_MEMORY_ARCHIVE_RESTORE, &Scope::Global)
        .await?
        || state
            .auth
            .check_permission(&ctx.account.id, PERM_MEMORY_REVIEW, &Scope::Global)
            .await?;
    if !allowed {
        return Err(ApiError::from(AuthError::PermissionDenied(
            "requires memory.archive.restore or memory.review".to_owned(),
        )));
    }
    let runs = state.memory.list_backup_runs(25).await?;
    let remotes = state.memory.list_remote_backups().await.unwrap_or_default();
    let pending_purges = state.memory.list_pending_backup_purges().await?;
    Ok(Json(json!({
        "runs": runs,
        "remotes": remotes,
        "pending_purges": pending_purges,
    })))
}

async fn run_backup_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_MEMORY_ARCHIVE_RESTORE, &Scope::Global)
        .await?;
    let outcome = state.memory.create_backup(&ctx.account.id).await?;
    Ok((StatusCode::CREATED, Json(outcome)))
}

async fn restore_backup_handler(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(remote_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = authenticate(&state, &headers, &Method::POST, false).await?;
    state
        .auth
        .require_permission(&ctx.account.id, PERM_MEMORY_ARCHIVE_RESTORE, &Scope::Global)
        .await?;
    let outcome = state
        .memory
        .restore_backup(&remote_id, &ctx.account.id)
        .await?;
    Ok(Json(outcome))
}
