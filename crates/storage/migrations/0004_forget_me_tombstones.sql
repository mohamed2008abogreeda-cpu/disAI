-- A1 / Invariant I-14: persistent /forget-me tombstones that survive backup purge rotation
-- so restoring an older or offline snapshot can never resurrect a forgotten user.

CREATE TABLE IF NOT EXISTS forget_me_tombstones (
    user_id TEXT PRIMARY KEY,
    forgotten_at_unix INTEGER NOT NULL
);

INSERT OR IGNORE INTO forget_me_tombstones (user_id, forgotten_at_unix)
SELECT user_id, MAX(requested_at_unix)
FROM backup_purge_queue
GROUP BY user_id;
