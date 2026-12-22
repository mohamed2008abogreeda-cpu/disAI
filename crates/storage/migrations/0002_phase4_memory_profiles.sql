-- Phase 4 schema: memory entries, per-guild isolation policy, user profile cards,
-- backup purge queue (I-2), and encrypted backup runs.

CREATE TABLE IF NOT EXISTS guild_memory_policy (
    guild_id TEXT PRIMARY KEY,
    shared_memory_enabled INTEGER NOT NULL DEFAULT 1,
    updated_by TEXT NOT NULL,
    updated_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS profile_card (
    user_id TEXT PRIMARY KEY,
    names_json TEXT NOT NULL DEFAULT '[]',
    nicknames_json TEXT NOT NULL DEFAULT '[]',
    address_as TEXT,
    dialect TEXT,
    style_notes_json TEXT NOT NULL DEFAULT '[]',
    interests_json TEXT NOT NULL DEFAULT '[]',
    relationship_notes TEXT,
    avatar_description TEXT,
    timezone TEXT,
    updated_at_unix INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS memory_entry (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    normalized_text TEXT NOT NULL,
    search_tokens TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    source_guild_id TEXT NOT NULL,
    source_user_id TEXT NOT NULL,
    review_status TEXT NOT NULL,
    last_recalled_at_unix INTEGER,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_entry_scope_status_guild
    ON memory_entry(scope, review_status, source_guild_id);
CREATE INDEX IF NOT EXISTS idx_memory_entry_user
    ON memory_entry(source_user_id);
CREATE INDEX IF NOT EXISTS idx_memory_entry_status_created
    ON memory_entry(review_status, created_at_unix);

CREATE TABLE IF NOT EXISTS backup_purge_queue (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    requested_at_unix INTEGER NOT NULL,
    processed_at_unix INTEGER
);

CREATE INDEX IF NOT EXISTS idx_backup_purge_pending
    ON backup_purge_queue(processed_at_unix, requested_at_unix);

CREATE TABLE IF NOT EXISTS backup_run (
    id TEXT PRIMARY KEY,
    remote_id TEXT,
    status TEXT NOT NULL,
    item_count INTEGER NOT NULL DEFAULT 0,
    purged_users_json TEXT NOT NULL DEFAULT '[]',
    error_message TEXT,
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_backup_run_created
    ON backup_run(created_at_unix);
