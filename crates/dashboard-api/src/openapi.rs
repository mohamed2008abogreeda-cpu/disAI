//! OpenAPI 3.1 document describing the Phase 1 HTTP API.

use serde_json::{json, Value};

/// Returns the OpenAPI 3.1 JSON specification for all Phase 1 endpoints.
#[must_use]
pub fn openapi_document() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Bot Fleet Dashboard API (Phase 1)",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Foundation HTTP API covering accounts, Argon2id login, TOTP 2FA, sessions, 48h hashed single-use invites, password resets, scoped permissions, encrypted secrets, settings, audit trail, logs, tombstones, and retention."
        },
        "components": {
            "securitySchemes": {
                "cookieAuth": {
                    "type": "apiKey",
                    "in": "cookie",
                    "name": "fleet_session"
                },
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer"
                }
            }
        },
        "paths": {
            "/api/v1/openapi.json": {
                "get": { "summary": "OpenAPI 3.1 description", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/auth/bootstrap-owner": {
                "post": { "summary": "Create initial owner account (only when none exists)", "responses": { "201": { "description": "Created" }, "409": { "description": "Owner already exists" } } }
            },
            "/api/v1/auth/login": {
                "post": { "summary": "Log in with Argon2id password and optional/mandatory TOTP", "responses": { "200": { "description": "Authenticated" }, "401": { "description": "Invalid credentials or TOTP" }, "423": { "description": "Temporarily locked out" } } }
            },
            "/api/v1/auth/logout": {
                "post": { "summary": "Revoke current session", "responses": { "200": { "description": "Logged out" } } }
            },
            "/api/v1/auth/logout-all": {
                "post": { "summary": "Revoke all active sessions (log out everywhere)", "responses": { "200": { "description": "All sessions revoked" } } }
            },
            "/api/v1/auth/me": {
                "get": { "summary": "Return current authenticated account and session state", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/auth/sessions": {
                "get": { "summary": "List active device sessions", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/auth/sessions/{session_id}": {
                "delete": { "summary": "Revoke a specific session", "responses": { "200": { "description": "Revoked" } } }
            },
            "/api/v1/auth/totp/enroll": {
                "post": { "summary": "Start TOTP 2FA enrollment", "responses": { "200": { "description": "Enrollment secret and otpauth URI" } } }
            },
            "/api/v1/auth/totp/confirm": {
                "post": { "summary": "Verify TOTP code and enable 2FA", "responses": { "200": { "description": "Enabled" } } }
            },
            "/api/v1/auth/invites": {
                "post": { "summary": "Create single-use 48h hashed invite link", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/auth/invites/accept": {
                "post": { "summary": "Accept single-use invite and create account", "responses": { "201": { "description": "Created" }, "400": { "description": "Invalid/expired/used invite" } } }
            },
            "/api/v1/auth/password-reset": {
                "post": { "summary": "Create one-time password reset link", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/auth/password-reset/accept": {
                "post": { "summary": "Redeem one-time password reset link", "responses": { "200": { "description": "Reset" } } }
            },
            "/api/v1/accounts": {
                "get": { "summary": "List accounts", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/accounts/{account_id}": {
                "delete": { "summary": "Delete account (owner protected)", "responses": { "200": { "description": "Deleted" }, "403": { "description": "Owner protected" } } }
            },
            "/api/v1/accounts/{account_id}/demote": {
                "post": { "summary": "Demote/disable account (owner protected)", "responses": { "200": { "description": "Demoted" }, "403": { "description": "Owner protected" } } }
            },
            "/api/v1/permissions/catalogue": {
                "get": { "summary": "List permission catalogue and owner-only subset", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/permissions/grants": {
                "get": { "summary": "List permission grants", "responses": { "200": { "description": "OK" } } },
                "post": { "summary": "Grant scoped permission", "responses": { "201": { "description": "Granted" } } }
            },
            "/api/v1/permissions/grants/{grant_id}": {
                "delete": { "summary": "Revoke grant (returns delegated list without cascading)", "responses": { "200": { "description": "Revoked" } } }
            },
            "/api/v1/permissions/copy": {
                "post": { "summary": "Copy permissions from one account to another", "responses": { "200": { "description": "Copied" } } }
            },
            "/api/v1/permissions/granted-by/{grantor_id}": {
                "get": { "summary": "List all grants issued by a grantor", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/permissions/granted-by/{grantor_id}/revoke-all": {
                "post": { "summary": "Explicitly revoke all grants issued by a grantor", "responses": { "200": { "description": "Revoked" } } }
            },
            "/api/v1/secrets": {
                "get": { "summary": "List secret metadata (never returns plaintext)", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/secrets/{name}": {
                "put": { "summary": "Encrypt and store secret (audited)", "responses": { "200": { "description": "Stored" } } },
                "delete": { "summary": "Delete secret (audited)", "responses": { "200": { "description": "Deleted" } } }
            },
            "/api/v1/secrets/{name}/reveal": {
                "get": { "summary": "Decrypt and reveal secret (audited)", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/settings": {
                "get": { "summary": "List setting definitions", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/settings/{key}": {
                "get": { "summary": "Resolve setting value", "responses": { "200": { "description": "OK" } } },
                "put": { "summary": "Update setting (persisted, live-reloaded, audited)", "responses": { "200": { "description": "Updated" } } }
            },
            "/api/v1/settings/{key}/history": {
                "get": { "summary": "List change history for a setting", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/audit": {
                "get": { "summary": "Query append-only audit log", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/logs/events": {
                "get": { "summary": "List structured event logs", "responses": { "200": { "description": "OK" } } },
                "post": { "summary": "Record structured event log", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/logs/errors": {
                "get": { "summary": "List structured error logs", "responses": { "200": { "description": "OK" } } },
                "post": { "summary": "Record structured error log", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/logs/usage": {
                "get": { "summary": "List content-free usage counters", "responses": { "200": { "description": "OK" } } }
            },
            "/api/v1/logs/conversations": {
                "get": { "summary": "View conversation logs (requires logs.conversations, audited)", "responses": { "200": { "description": "OK" } } },
                "post": { "summary": "Record conversation log entry", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/logs/tombstones": {
                "get": { "summary": "List message deletion tombstones", "responses": { "200": { "description": "OK" } } },
                "post": { "summary": "Purge deleted message content and record tombstone", "responses": { "201": { "description": "Created" } } }
            },
            "/api/v1/servers/{guild_id}/retention": {
                "put": { "summary": "Update per-server retention days (1..=90)", "responses": { "200": { "description": "Updated" } } }
            },
            "/api/v1/logs/retention/run": {
                "post": { "summary": "Run retention purge job immediately", "responses": { "200": { "description": "OK" } } }
            }
        }
    })
}
