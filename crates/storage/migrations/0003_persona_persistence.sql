-- Phase 10 schema: persist bot persona versions so edits from the dashboard
-- survive process restarts and stay synced with the live TurnEngine.

CREATE TABLE IF NOT EXISTS persona_version (
    bot_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    config_json TEXT NOT NULL,
    created_at_unix INTEGER NOT NULL,
    PRIMARY KEY(bot_id, version)
);

CREATE INDEX IF NOT EXISTS idx_persona_version_bot
    ON persona_version(bot_id, version DESC);
