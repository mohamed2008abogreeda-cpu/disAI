-- Phase 1 schema: accounts, sessions, invites, password resets, permissions,
-- secrets, settings, audit trail (append-only), logs, counters, tombstones, retention.

CREATE TABLE IF NOT EXISTS account (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    discord_link TEXT,
    totp_secret_ciphertext BLOB,
    totp_secret_nonce BLOB,
    totp_enabled INTEGER NOT NULL DEFAULT 0,
    is_owner INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active',
    failed_login_count INTEGER NOT NULL DEFAULT 0,
    locked_until_unix INTEGER,
    created_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    csrf_token TEXT NOT NULL,
    device_label TEXT NOT NULL,
    totp_verified INTEGER NOT NULL DEFAULT 0,
    created_at_unix INTEGER NOT NULL,
    last_seen_at_unix INTEGER NOT NULL,
    expires_at_unix INTEGER NOT NULL,
    revoked_at_unix INTEGER
);

CREATE INDEX IF NOT EXISTS idx_session_account_id ON session(account_id);

CREATE TABLE IF NOT EXISTS invite (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    preset_permissions_json TEXT NOT NULL,
    created_by TEXT NOT NULL,
    expires_at_unix INTEGER NOT NULL,
    used_at_unix INTEGER,
    used_by_account_id TEXT,
    created_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS password_reset (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    token_hash TEXT NOT NULL UNIQUE,
    created_by TEXT NOT NULL,
    expires_at_unix INTEGER NOT NULL,
    used_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS permission_grant (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    permission TEXT NOT NULL,
    scope_type TEXT NOT NULL,
    scope_id TEXT NOT NULL DEFAULT '',
    granted_by TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL,
    UNIQUE(account_id, permission, scope_type, scope_id)
);

CREATE INDEX IF NOT EXISTS idx_permission_grant_account ON permission_grant(account_id);
CREATE INDEX IF NOT EXISTS idx_permission_grant_grantor ON permission_grant(granted_by);

CREATE TABLE IF NOT EXISTS secret (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL,
    created_by TEXT NOT NULL,
    updated_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS setting_value (
    key TEXT NOT NULL,
    scope_type TEXT NOT NULL,
    scope_id TEXT NOT NULL DEFAULT '',
    value_json TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    PRIMARY KEY(key, scope_type, scope_id)
);

CREATE TABLE IF NOT EXISTS setting_history (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    scope_type TEXT NOT NULL,
    scope_id TEXT NOT NULL DEFAULT '',
    previous_value_json TEXT,
    new_value_json TEXT,
    updated_by TEXT NOT NULL,
    updated_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_setting_history_key ON setting_history(key);

CREATE TABLE IF NOT EXISTS audit_log (
    id TEXT PRIMARY KEY,
    actor_id TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_log_created_at ON audit_log(created_at_unix);
CREATE INDEX IF NOT EXISTS idx_audit_log_action ON audit_log(action);

-- Enforce append-only semantics at the database level (invariant I-7).
CREATE TRIGGER IF NOT EXISTS trg_audit_log_no_update
BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

CREATE TRIGGER IF NOT EXISTS trg_audit_log_no_delete
BEFORE DELETE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

CREATE TABLE IF NOT EXISTS event_log (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    level TEXT NOT NULL,
    message TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    source_guild_id TEXT,
    source_user_id TEXT,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_event_log_created_at ON event_log(created_at_unix);

CREATE TABLE IF NOT EXISTS error_log (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    error_code TEXT NOT NULL,
    message TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    source_guild_id TEXT,
    source_user_id TEXT,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_error_log_created_at ON error_log(created_at_unix);

CREATE TABLE IF NOT EXISTS conversation_log (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    source_guild_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    source_user_id TEXT NOT NULL,
    direction TEXT NOT NULL,
    content TEXT NOT NULL,
    is_dm INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_conversation_log_guild_created
    ON conversation_log(source_guild_id, created_at_unix);
CREATE INDEX IF NOT EXISTS idx_conversation_log_message_id
    ON conversation_log(source_guild_id, channel_id, message_id);

CREATE TABLE IF NOT EXISTS usage_counter (
    bucket_date TEXT NOT NULL,
    source_guild_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(bucket_date, source_guild_id, bot_id, metric)
);

CREATE TABLE IF NOT EXISTS tombstone (
    id TEXT PRIMARY KEY,
    source_guild_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tombstone_message
    ON tombstone(source_guild_id, channel_id, message_id);

CREATE TABLE IF NOT EXISTS guild_retention (
    guild_id TEXT PRIMARY KEY,
    retention_days INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at_unix INTEGER NOT NULL
);
