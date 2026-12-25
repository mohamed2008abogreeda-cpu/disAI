//! SQLite WAL implementation of [`StoragePort`] using runtime-checked `sqlx` queries.

use async_trait::async_trait;
use core_types::Scope;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use std::str::FromStr;
use std::time::Duration;

use crate::{
    scope_from_parts, scope_to_parts, AccountRecord, AuditEventRecord, AuditQuery,
    BackupPurgeQueueRecord, BackupRunRecord, ConversationLogRecord, ErrorLogRecord, EventLogRecord,
    GuildMemoryPolicyRecord, GuildRetentionRecord, InviteRecord, MemoryEntryRecord,
    PasswordResetRecord, PermissionGrantRecord, PersonaVersionRecord, ProfileCardRecord,
    SecretMetadata, SecretRecord, SessionRecord, SettingHistoryRecord, SettingValueRecord,
    StorageError, StoragePort, TombstoneRecord, UsageCounterRecord,
};

const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_phase1", include_str!("../migrations/0001_phase1.sql")),
    (
        "0002_phase4_memory_profiles",
        include_str!("../migrations/0002_phase4_memory_profiles.sql"),
    ),
    (
        "0003_persona_persistence",
        include_str!("../migrations/0003_persona_persistence.sql"),
    ),
    (
        "0004_forget_me_tombstones",
        include_str!("../migrations/0004_forget_me_tombstones.sql"),
    ),
];

/// SQLite-backed storage implementation (WAL mode, bundled SQLite).
#[derive(Clone)]
pub struct SqliteStorage {
    pool: SqlitePool,
}

impl SqliteStorage {
    /// Connects to a SQLite database URL (e.g. `sqlite://fleet.db?mode=rwc` or `sqlite::memory:`),
    /// configures WAL mode and foreign keys, and runs pending migrations.
    pub async fn connect(database_url: &str) -> Result<Self, StorageError> {
        let is_memory = database_url.contains(":memory:");
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| StorageError::InvalidArgument(format!("invalid sqlite url: {e}")))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let max_conns = if is_memory { 1 } else { 5 };
        let pool = SqlitePoolOptions::new()
            .max_connections(max_conns)
            .connect_with(options)
            .await
            .map_err(|e| StorageError::Database(e.to_string()))?;

        let storage = Self { pool };
        storage.run_migrations().await?;
        Ok(storage)
    }

    /// Creates an isolated in-memory SQLite instance for tests.
    pub async fn in_memory() -> Result<Self, StorageError> {
        Self::connect("sqlite::memory:").await
    }

    /// Returns a reference to the underlying pool (crate-internal and tests).
    #[cfg(test)]
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns the active SQLite `journal_mode` pragma value.
    pub async fn journal_mode(&self) -> Result<String, StorageError> {
        let row = sqlx::query("PRAGMA journal_mode;")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| StorageError::Database(e.to_string()))?;
        row.try_get::<String, _>(0)
            .map_err(|e| StorageError::Database(e.to_string()))
    }

    async fn run_migrations(&self) -> Result<(), StorageError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version TEXT PRIMARY KEY,
                applied_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| StorageError::Database(e.to_string()))?;

        for (version, sql) in MIGRATIONS {
            let existing = sqlx::query("SELECT version FROM schema_migrations WHERE version = ?1")
                .bind(*version)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| StorageError::Database(e.to_string()))?;
            if existing.is_some() {
                continue;
            }

            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| StorageError::Database(e.to_string()))?;

            sqlx::raw_sql(sql)
                .execute(&mut *conn)
                .await
                .map_err(|e| StorageError::Database(format!("migration {version} failed: {e}")))?;

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            sqlx::query("INSERT INTO schema_migrations (version, applied_at_unix) VALUES (?1, ?2)")
                .bind(*version)
                .bind(now)
                .execute(&mut *conn)
                .await
                .map_err(|e| StorageError::Database(e.to_string()))?;
        }

        Ok(())
    }
}

fn map_sqlx_err(err: sqlx::Error) -> StorageError {
    if let sqlx::Error::Database(ref db_err) = err {
        let msg = db_err.message();
        if msg.contains("UNIQUE constraint failed") {
            return StorageError::Conflict(msg.to_owned());
        }
    }
    StorageError::Database(err.to_string())
}

fn decode_account(row: &sqlx::sqlite::SqliteRow) -> Result<AccountRecord, StorageError> {
    Ok(AccountRecord {
        id: row.try_get("id").map_err(map_sqlx_err)?,
        username: row.try_get("username").map_err(map_sqlx_err)?,
        password_hash: row.try_get("password_hash").map_err(map_sqlx_err)?,
        discord_link: row.try_get("discord_link").map_err(map_sqlx_err)?,
        totp_secret_ciphertext: row
            .try_get("totp_secret_ciphertext")
            .map_err(map_sqlx_err)?,
        totp_secret_nonce: row.try_get("totp_secret_nonce").map_err(map_sqlx_err)?,
        totp_enabled: row
            .try_get::<i64, _>("totp_enabled")
            .map_err(map_sqlx_err)?
            != 0,
        is_owner: row.try_get::<i64, _>("is_owner").map_err(map_sqlx_err)? != 0,
        status: row.try_get("status").map_err(map_sqlx_err)?,
        failed_login_count: row.try_get("failed_login_count").map_err(map_sqlx_err)?,
        locked_until_unix: row.try_get("locked_until_unix").map_err(map_sqlx_err)?,
        created_at_unix: row.try_get("created_at_unix").map_err(map_sqlx_err)?,
    })
}

fn decode_session(row: &sqlx::sqlite::SqliteRow) -> Result<SessionRecord, StorageError> {
    Ok(SessionRecord {
        id: row.try_get("id").map_err(map_sqlx_err)?,
        account_id: row.try_get("account_id").map_err(map_sqlx_err)?,
        token_hash: row.try_get("token_hash").map_err(map_sqlx_err)?,
        csrf_token: row.try_get("csrf_token").map_err(map_sqlx_err)?,
        device_label: row.try_get("device_label").map_err(map_sqlx_err)?,
        totp_verified: row
            .try_get::<i64, _>("totp_verified")
            .map_err(map_sqlx_err)?
            != 0,
        created_at_unix: row.try_get("created_at_unix").map_err(map_sqlx_err)?,
        last_seen_at_unix: row.try_get("last_seen_at_unix").map_err(map_sqlx_err)?,
        expires_at_unix: row.try_get("expires_at_unix").map_err(map_sqlx_err)?,
        revoked_at_unix: row.try_get("revoked_at_unix").map_err(map_sqlx_err)?,
    })
}

fn decode_grant(row: &sqlx::sqlite::SqliteRow) -> Result<PermissionGrantRecord, StorageError> {
    let scope_type: String = row.try_get("scope_type").map_err(map_sqlx_err)?;
    let scope_id: String = row.try_get("scope_id").map_err(map_sqlx_err)?;
    Ok(PermissionGrantRecord {
        id: row.try_get("id").map_err(map_sqlx_err)?,
        account_id: row.try_get("account_id").map_err(map_sqlx_err)?,
        permission: row.try_get("permission").map_err(map_sqlx_err)?,
        scope: scope_from_parts(&scope_type, &scope_id)?,
        granted_by: row.try_get("granted_by").map_err(map_sqlx_err)?,
        created_at_unix: row.try_get("created_at_unix").map_err(map_sqlx_err)?,
    })
}

#[async_trait]
impl StoragePort for SqliteStorage {
    async fn insert_account(&self, account: &AccountRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO account (
                id, username, password_hash, discord_link,
                totp_secret_ciphertext, totp_secret_nonce, totp_enabled,
                is_owner, status, failed_login_count, locked_until_unix, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .bind(&account.id)
        .bind(&account.username)
        .bind(&account.password_hash)
        .bind(&account.discord_link)
        .bind(&account.totp_secret_ciphertext)
        .bind(&account.totp_secret_nonce)
        .bind(i64::from(account.totp_enabled))
        .bind(i64::from(account.is_owner))
        .bind(&account.status)
        .bind(account.failed_login_count)
        .bind(account.locked_until_unix)
        .bind(account.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_account_by_id(&self, id: &str) -> Result<Option<AccountRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM account WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(decode_account).transpose()
    }

    async fn get_account_by_username(
        &self,
        username: &str,
    ) -> Result<Option<AccountRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM account WHERE username = ?1")
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(decode_account).transpose()
    }

    async fn list_accounts(&self) -> Result<Vec<AccountRecord>, StorageError> {
        let rows = sqlx::query("SELECT * FROM account ORDER BY created_at_unix ASC, username ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        rows.iter().map(decode_account).collect()
    }

    async fn has_owner_account(&self) -> Result<bool, StorageError> {
        let row =
            sqlx::query("SELECT EXISTS(SELECT 1 FROM account WHERE is_owner = 1) AS has_owner")
                .fetch_one(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        Ok(row.try_get::<i64, _>("has_owner").map_err(map_sqlx_err)? != 0)
    }

    async fn update_account_login_state(
        &self,
        account_id: &str,
        failed_login_count: i64,
        locked_until_unix: Option<i64>,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE account SET failed_login_count = ?1, locked_until_unix = ?2 WHERE id = ?3",
        )
        .bind(failed_login_count)
        .bind(locked_until_unix)
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn update_account_password(
        &self,
        account_id: &str,
        password_hash: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE account SET password_hash = ?1 WHERE id = ?2")
            .bind(password_hash)
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn update_account_totp(
        &self,
        account_id: &str,
        secret_ciphertext: &[u8],
        secret_nonce: &[u8],
        enabled: bool,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE account SET totp_secret_ciphertext = ?1, totp_secret_nonce = ?2, totp_enabled = ?3 WHERE id = ?4",
        )
        .bind(secret_ciphertext)
        .bind(secret_nonce)
        .bind(i64::from(enabled))
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn update_account_discord_link(
        &self,
        account_id: &str,
        discord_user_id: Option<&str>,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE account SET discord_link = ?1 WHERE id = ?2")
            .bind(discord_user_id)
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn update_account_status(
        &self,
        account_id: &str,
        status: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE account SET status = ?1 WHERE id = ?2")
            .bind(status)
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn delete_account(&self, account_id: &str) -> Result<bool, StorageError> {
        let res = sqlx::query("DELETE FROM account WHERE id = ?1")
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn insert_session(&self, session: &SessionRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO session (
                id, account_id, token_hash, csrf_token, device_label, totp_verified,
                created_at_unix, last_seen_at_unix, expires_at_unix, revoked_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(&session.id)
        .bind(&session.account_id)
        .bind(&session.token_hash)
        .bind(&session.csrf_token)
        .bind(&session.device_label)
        .bind(i64::from(session.totp_verified))
        .bind(session.created_at_unix)
        .bind(session.last_seen_at_unix)
        .bind(session.expires_at_unix)
        .bind(session.revoked_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_session_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<SessionRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM session WHERE token_hash = ?1")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(decode_session).transpose()
    }

    async fn list_sessions_for_account(
        &self,
        account_id: &str,
    ) -> Result<Vec<SessionRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM session WHERE account_id = ?1 AND revoked_at_unix IS NULL ORDER BY created_at_unix DESC",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(decode_session).collect()
    }

    async fn touch_session(
        &self,
        session_id: &str,
        last_seen_at_unix: i64,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE session SET last_seen_at_unix = ?1 WHERE id = ?2")
            .bind(last_seen_at_unix)
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn revoke_session(
        &self,
        account_id: &str,
        session_id: &str,
        revoked_at_unix: i64,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE session SET revoked_at_unix = ?1 WHERE id = ?2 AND account_id = ?3 AND revoked_at_unix IS NULL",
        )
        .bind(revoked_at_unix)
        .bind(session_id)
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn revoke_all_sessions(
        &self,
        account_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64, StorageError> {
        let res = sqlx::query(
            "UPDATE session SET revoked_at_unix = ?1 WHERE account_id = ?2 AND revoked_at_unix IS NULL",
        )
        .bind(revoked_at_unix)
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn insert_invite(&self, invite: &InviteRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO invite (
                id, token_hash, preset_permissions_json, created_by,
                expires_at_unix, used_at_unix, used_by_account_id, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&invite.id)
        .bind(&invite.token_hash)
        .bind(&invite.preset_permissions_json)
        .bind(&invite.created_by)
        .bind(invite.expires_at_unix)
        .bind(invite.used_at_unix)
        .bind(&invite.used_by_account_id)
        .bind(invite.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_invite_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<InviteRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM invite WHERE token_hash = ?1")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some(InviteRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                token_hash: r.try_get("token_hash").map_err(map_sqlx_err)?,
                preset_permissions_json: r
                    .try_get("preset_permissions_json")
                    .map_err(map_sqlx_err)?,
                created_by: r.try_get("created_by").map_err(map_sqlx_err)?,
                expires_at_unix: r.try_get("expires_at_unix").map_err(map_sqlx_err)?,
                used_at_unix: r.try_get("used_at_unix").map_err(map_sqlx_err)?,
                used_by_account_id: r.try_get("used_by_account_id").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            })),
        }
    }

    async fn consume_invite(
        &self,
        invite_id: &str,
        used_at_unix: i64,
        used_by_account_id: &str,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE invite SET used_at_unix = ?1, used_by_account_id = ?2
             WHERE id = ?3 AND used_at_unix IS NULL AND expires_at_unix > ?1",
        )
        .bind(used_at_unix)
        .bind(used_by_account_id)
        .bind(invite_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_expired_invites(&self, now_unix: i64) -> Result<u64, StorageError> {
        let res =
            sqlx::query("DELETE FROM invite WHERE expires_at_unix <= ?1 AND used_at_unix IS NULL")
                .bind(now_unix)
                .execute(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn insert_password_reset(&self, reset: &PasswordResetRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO password_reset (
                id, account_id, token_hash, created_by, expires_at_unix, used_at_unix, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(&reset.id)
        .bind(&reset.account_id)
        .bind(&reset.token_hash)
        .bind(&reset.created_by)
        .bind(reset.expires_at_unix)
        .bind(reset.used_at_unix)
        .bind(reset.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_password_reset_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<PasswordResetRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM password_reset WHERE token_hash = ?1")
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some(PasswordResetRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                account_id: r.try_get("account_id").map_err(map_sqlx_err)?,
                token_hash: r.try_get("token_hash").map_err(map_sqlx_err)?,
                created_by: r.try_get("created_by").map_err(map_sqlx_err)?,
                expires_at_unix: r.try_get("expires_at_unix").map_err(map_sqlx_err)?,
                used_at_unix: r.try_get("used_at_unix").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            })),
        }
    }

    async fn consume_password_reset(
        &self,
        reset_id: &str,
        used_at_unix: i64,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query(
            "UPDATE password_reset SET used_at_unix = ?1
             WHERE id = ?2 AND used_at_unix IS NULL AND expires_at_unix > ?1",
        )
        .bind(used_at_unix)
        .bind(reset_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn insert_permission_grant(
        &self,
        grant: &PermissionGrantRecord,
    ) -> Result<(), StorageError> {
        let (scope_type, scope_id) = scope_to_parts(&grant.scope);
        sqlx::query(
            "INSERT INTO permission_grant (
                id, account_id, permission, scope_type, scope_id, granted_by, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(&grant.id)
        .bind(&grant.account_id)
        .bind(&grant.permission)
        .bind(scope_type)
        .bind(scope_id)
        .bind(&grant.granted_by)
        .bind(grant.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_permission_grant(
        &self,
        grant_id: &str,
    ) -> Result<Option<PermissionGrantRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM permission_grant WHERE id = ?1")
            .bind(grant_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(decode_grant).transpose()
    }

    async fn list_permission_grants_for_account(
        &self,
        account_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM permission_grant WHERE account_id = ?1 ORDER BY created_at_unix ASC",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(decode_grant).collect()
    }

    async fn list_permission_grants_by_grantor(
        &self,
        grantor_id: &str,
    ) -> Result<Vec<PermissionGrantRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM permission_grant WHERE granted_by = ?1 ORDER BY created_at_unix ASC",
        )
        .bind(grantor_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(decode_grant).collect()
    }

    async fn list_all_permission_grants(&self) -> Result<Vec<PermissionGrantRecord>, StorageError> {
        let rows = sqlx::query("SELECT * FROM permission_grant ORDER BY created_at_unix ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        rows.iter().map(decode_grant).collect()
    }

    async fn delete_permission_grant(&self, grant_id: &str) -> Result<bool, StorageError> {
        let res = sqlx::query("DELETE FROM permission_grant WHERE id = ?1")
            .bind(grant_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_permission_grants_by_grantor(
        &self,
        grantor_id: &str,
    ) -> Result<u64, StorageError> {
        let res = sqlx::query("DELETE FROM permission_grant WHERE granted_by = ?1")
            .bind(grantor_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn upsert_secret(&self, secret: &SecretRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO secret (id, name, ciphertext, nonce, created_by, updated_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(name) DO UPDATE SET
                 ciphertext = excluded.ciphertext,
                 nonce = excluded.nonce,
                 created_by = excluded.created_by,
                 updated_at_unix = excluded.updated_at_unix",
        )
        .bind(&secret.id)
        .bind(&secret.name)
        .bind(&secret.ciphertext)
        .bind(&secret.nonce)
        .bind(&secret.created_by)
        .bind(secret.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_secret_by_name(&self, name: &str) -> Result<Option<SecretRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM secret WHERE name = ?1")
            .bind(name)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some(SecretRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                name: r.try_get("name").map_err(map_sqlx_err)?,
                ciphertext: r.try_get("ciphertext").map_err(map_sqlx_err)?,
                nonce: r.try_get("nonce").map_err(map_sqlx_err)?,
                created_by: r.try_get("created_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            })),
        }
    }

    async fn list_secret_metadata(&self) -> Result<Vec<SecretMetadata>, StorageError> {
        let rows = sqlx::query(
            "SELECT id, name, created_by, updated_at_unix FROM secret ORDER BY name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(SecretMetadata {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                name: r.try_get("name").map_err(map_sqlx_err)?,
                created_by: r.try_get("created_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn delete_secret_by_name(&self, name: &str) -> Result<bool, StorageError> {
        let res = sqlx::query("DELETE FROM secret WHERE name = ?1")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn upsert_setting_value(&self, value: &SettingValueRecord) -> Result<(), StorageError> {
        let (scope_type, scope_id) = scope_to_parts(&value.scope);
        sqlx::query(
            "INSERT INTO setting_value (key, scope_type, scope_id, value_json, updated_by, updated_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(key, scope_type, scope_id) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_by = excluded.updated_by,
                 updated_at_unix = excluded.updated_at_unix",
        )
        .bind(&value.key)
        .bind(scope_type)
        .bind(scope_id)
        .bind(&value.value_json)
        .bind(&value.updated_by)
        .bind(value.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn delete_setting_value(&self, key: &str, scope: &Scope) -> Result<bool, StorageError> {
        let (scope_type, scope_id) = scope_to_parts(scope);
        let res = sqlx::query(
            "DELETE FROM setting_value WHERE key = ?1 AND scope_type = ?2 AND scope_id = ?3",
        )
        .bind(key)
        .bind(scope_type)
        .bind(scope_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn list_setting_values(&self) -> Result<Vec<SettingValueRecord>, StorageError> {
        let rows = sqlx::query("SELECT * FROM setting_value ORDER BY key ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let scope_type: String = r.try_get("scope_type").map_err(map_sqlx_err)?;
            let scope_id: String = r.try_get("scope_id").map_err(map_sqlx_err)?;
            out.push(SettingValueRecord {
                key: r.try_get("key").map_err(map_sqlx_err)?,
                scope: scope_from_parts(&scope_type, &scope_id)?,
                value_json: r.try_get("value_json").map_err(map_sqlx_err)?,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn insert_setting_history(
        &self,
        history: &SettingHistoryRecord,
    ) -> Result<(), StorageError> {
        let (scope_type, scope_id) = scope_to_parts(&history.scope);
        sqlx::query(
            "INSERT INTO setting_history (
                id, key, scope_type, scope_id, previous_value_json, new_value_json, updated_by, updated_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&history.id)
        .bind(&history.key)
        .bind(scope_type)
        .bind(scope_id)
        .bind(&history.previous_value_json)
        .bind(&history.new_value_json)
        .bind(&history.updated_by)
        .bind(history.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_setting_history(
        &self,
        key_filter: Option<&str>,
    ) -> Result<Vec<SettingHistoryRecord>, StorageError> {
        let rows = match key_filter {
            Some(key) => sqlx::query(
                "SELECT * FROM setting_history WHERE key = ?1 ORDER BY updated_at_unix ASC",
            )
            .bind(key)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?,
            None => sqlx::query("SELECT * FROM setting_history ORDER BY updated_at_unix ASC")
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?,
        };
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let scope_type: String = r.try_get("scope_type").map_err(map_sqlx_err)?;
            let scope_id: String = r.try_get("scope_id").map_err(map_sqlx_err)?;
            out.push(SettingHistoryRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                key: r.try_get("key").map_err(map_sqlx_err)?,
                scope: scope_from_parts(&scope_type, &scope_id)?,
                previous_value_json: r.try_get("previous_value_json").map_err(map_sqlx_err)?,
                new_value_json: r.try_get("new_value_json").map_err(map_sqlx_err)?,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn append_audit_event(&self, event: &AuditEventRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO audit_log (id, actor_id, action, target, detail_json, created_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&event.id)
        .bind(&event.actor_id)
        .bind(&event.action)
        .bind(&event.target)
        .bind(&event.detail_json)
        .bind(event.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_audit_events(
        &self,
        query: &AuditQuery,
    ) -> Result<Vec<AuditEventRecord>, StorageError> {
        let limit = if query.limit <= 0 {
            100
        } else {
            query.limit.min(500)
        };
        let offset = query.offset.max(0);
        let rows = sqlx::query(
            "SELECT * FROM audit_log
             WHERE (?1 IS NULL OR actor_id = ?1)
               AND (?2 IS NULL OR action = ?2)
               AND (?3 IS NULL OR target = ?3)
             ORDER BY created_at_unix DESC, id DESC
             LIMIT ?4 OFFSET ?5",
        )
        .bind(&query.actor_id)
        .bind(&query.action)
        .bind(&query.target)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(AuditEventRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                actor_id: r.try_get("actor_id").map_err(map_sqlx_err)?,
                action: r.try_get("action").map_err(map_sqlx_err)?,
                target: r.try_get("target").map_err(map_sqlx_err)?,
                detail_json: r.try_get("detail_json").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn insert_event_log(&self, entry: &EventLogRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO event_log (
                id, service, level, message, detail_json, source_guild_id, source_user_id, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&entry.id)
        .bind(&entry.service)
        .bind(&entry.level)
        .bind(&entry.message)
        .bind(&entry.detail_json)
        .bind(&entry.source_guild_id)
        .bind(&entry.source_user_id)
        .bind(entry.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_event_logs(&self, limit: i64) -> Result<Vec<EventLogRecord>, StorageError> {
        let clamped = if limit <= 0 { 100 } else { limit.min(500) };
        let rows =
            sqlx::query("SELECT * FROM event_log ORDER BY created_at_unix DESC, id DESC LIMIT ?1")
                .bind(clamped)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(EventLogRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                service: r.try_get("service").map_err(map_sqlx_err)?,
                level: r.try_get("level").map_err(map_sqlx_err)?,
                message: r.try_get("message").map_err(map_sqlx_err)?,
                detail_json: r.try_get("detail_json").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                source_user_id: r.try_get("source_user_id").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn insert_error_log(&self, entry: &ErrorLogRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO error_log (
                id, service, error_code, message, detail_json, source_guild_id, source_user_id, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&entry.id)
        .bind(&entry.service)
        .bind(&entry.error_code)
        .bind(&entry.message)
        .bind(&entry.detail_json)
        .bind(&entry.source_guild_id)
        .bind(&entry.source_user_id)
        .bind(entry.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_error_logs(&self, limit: i64) -> Result<Vec<ErrorLogRecord>, StorageError> {
        let clamped = if limit <= 0 { 100 } else { limit.min(500) };
        let rows =
            sqlx::query("SELECT * FROM error_log ORDER BY created_at_unix DESC, id DESC LIMIT ?1")
                .bind(clamped)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(ErrorLogRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                service: r.try_get("service").map_err(map_sqlx_err)?,
                error_code: r.try_get("error_code").map_err(map_sqlx_err)?,
                message: r.try_get("message").map_err(map_sqlx_err)?,
                detail_json: r.try_get("detail_json").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                source_user_id: r.try_get("source_user_id").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn insert_conversation_log(
        &self,
        entry: &ConversationLogRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO conversation_log (
                id, bot_id, source_guild_id, channel_id, message_id, source_user_id,
                direction, content, is_dm, deleted, created_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .bind(&entry.id)
        .bind(&entry.bot_id)
        .bind(&entry.source_guild_id)
        .bind(&entry.channel_id)
        .bind(&entry.message_id)
        .bind(&entry.source_user_id)
        .bind(&entry.direction)
        .bind(&entry.content)
        .bind(i64::from(entry.is_dm))
        .bind(i64::from(entry.deleted))
        .bind(entry.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_conversation_logs(
        &self,
        guild_id: Option<&str>,
        channel_id: Option<&str>,
        include_dm_content: bool,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, StorageError> {
        let clamped = if limit <= 0 { 100 } else { limit.min(500) };
        let rows = sqlx::query(
            "SELECT * FROM conversation_log
             WHERE (?1 IS NULL OR source_guild_id = ?1)
               AND (?2 IS NULL OR channel_id = ?2)
             ORDER BY created_at_unix DESC, id DESC
             LIMIT ?3",
        )
        .bind(guild_id)
        .bind(channel_id)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let is_dm = r.try_get::<i64, _>("is_dm").map_err(map_sqlx_err)? != 0;
            let deleted = r.try_get::<i64, _>("deleted").map_err(map_sqlx_err)? != 0;
            let mut content: String = r.try_get("content").map_err(map_sqlx_err)?;
            // PRD 7.11: Dashboard shows metadata only for DMs unless explicitly authorized.
            if is_dm && !include_dm_content {
                content = String::new();
            }
            out.push(ConversationLogRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                bot_id: r.try_get("bot_id").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                channel_id: r.try_get("channel_id").map_err(map_sqlx_err)?,
                message_id: r.try_get("message_id").map_err(map_sqlx_err)?,
                source_user_id: r.try_get("source_user_id").map_err(map_sqlx_err)?,
                direction: r.try_get("direction").map_err(map_sqlx_err)?,
                content,
                is_dm,
                deleted,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn purge_conversation_message(
        &self,
        guild_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<u64, StorageError> {
        let res = sqlx::query(
            "UPDATE conversation_log SET content = '', deleted = 1
             WHERE source_guild_id = ?1 AND channel_id = ?2 AND message_id = ?3",
        )
        .bind(guild_id)
        .bind(channel_id)
        .bind(message_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn purge_conversations_before(
        &self,
        guild_id: &str,
        cutoff_unix: i64,
    ) -> Result<u64, StorageError> {
        let res = sqlx::query(
            "DELETE FROM conversation_log WHERE source_guild_id = ?1 AND created_at_unix < ?2",
        )
        .bind(guild_id)
        .bind(cutoff_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn list_distinct_conversation_guilds(&self) -> Result<Vec<String>, StorageError> {
        let rows = sqlx::query("SELECT DISTINCT source_guild_id FROM conversation_log")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        rows.iter()
            .map(|r| r.try_get("source_guild_id").map_err(map_sqlx_err))
            .collect()
    }

    async fn increment_usage_counter(
        &self,
        bucket_date: &str,
        source_guild_id: &str,
        bot_id: &str,
        metric: &str,
        delta: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO usage_counter (bucket_date, source_guild_id, bot_id, metric, count)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(bucket_date, source_guild_id, bot_id, metric) DO UPDATE SET
                 count = usage_counter.count + excluded.count",
        )
        .bind(bucket_date)
        .bind(source_guild_id)
        .bind(bot_id)
        .bind(metric)
        .bind(delta)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_usage_counters(
        &self,
        guild_id: Option<&str>,
    ) -> Result<Vec<UsageCounterRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM usage_counter
             WHERE (?1 IS NULL OR source_guild_id = ?1)
             ORDER BY bucket_date DESC, source_guild_id ASC, metric ASC",
        )
        .bind(guild_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(UsageCounterRecord {
                bucket_date: r.try_get("bucket_date").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                bot_id: r.try_get("bot_id").map_err(map_sqlx_err)?,
                metric: r.try_get("metric").map_err(map_sqlx_err)?,
                count: r.try_get("count").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn insert_tombstone(&self, tombstone: &TombstoneRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO tombstone (id, source_guild_id, channel_id, message_id, created_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(&tombstone.id)
        .bind(&tombstone.source_guild_id)
        .bind(&tombstone.channel_id)
        .bind(&tombstone.message_id)
        .bind(tombstone.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_tombstones(
        &self,
        guild_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TombstoneRecord>, StorageError> {
        let clamped = if limit <= 0 { 100 } else { limit.min(500) };
        let rows = sqlx::query(
            "SELECT * FROM tombstone
             WHERE (?1 IS NULL OR source_guild_id = ?1)
             ORDER BY created_at_unix DESC, id DESC
             LIMIT ?2",
        )
        .bind(guild_id)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(TombstoneRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                channel_id: r.try_get("channel_id").map_err(map_sqlx_err)?,
                message_id: r.try_get("message_id").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn upsert_guild_retention(
        &self,
        record: &GuildRetentionRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO guild_retention (guild_id, retention_days, updated_by, updated_at_unix)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(guild_id) DO UPDATE SET
                 retention_days = excluded.retention_days,
                 updated_by = excluded.updated_by,
                 updated_at_unix = excluded.updated_at_unix",
        )
        .bind(&record.guild_id)
        .bind(record.retention_days)
        .bind(&record.updated_by)
        .bind(record.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_guild_retention(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildRetentionRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM guild_retention WHERE guild_id = ?1")
            .bind(guild_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some(GuildRetentionRecord {
                guild_id: r.try_get("guild_id").map_err(map_sqlx_err)?,
                retention_days: r.try_get("retention_days").map_err(map_sqlx_err)?,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            })),
        }
    }

    async fn list_guild_retentions(&self) -> Result<Vec<GuildRetentionRecord>, StorageError> {
        let rows = sqlx::query("SELECT * FROM guild_retention ORDER BY guild_id ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(GuildRetentionRecord {
                guild_id: r.try_get("guild_id").map_err(map_sqlx_err)?,
                retention_days: r.try_get("retention_days").map_err(map_sqlx_err)?,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn purge_user_conversations(&self, user_id: &str) -> Result<u64, StorageError> {
        let res = sqlx::query(
            "UPDATE conversation_log SET content = '', deleted = 1
             WHERE source_user_id = ?1 AND deleted = 0",
        )
        .bind(user_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn list_user_conversations(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<ConversationLogRecord>, StorageError> {
        let clamped = if limit <= 0 { 200 } else { limit.min(1_000) };
        let rows = sqlx::query(
            "SELECT * FROM conversation_log
             WHERE source_user_id = ?1 AND deleted = 0
             ORDER BY created_at_unix DESC, id DESC
             LIMIT ?2",
        )
        .bind(user_id)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(ConversationLogRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                bot_id: r.try_get("bot_id").map_err(map_sqlx_err)?,
                source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
                channel_id: r.try_get("channel_id").map_err(map_sqlx_err)?,
                message_id: r.try_get("message_id").map_err(map_sqlx_err)?,
                source_user_id: r.try_get("source_user_id").map_err(map_sqlx_err)?,
                direction: r.try_get("direction").map_err(map_sqlx_err)?,
                content: r.try_get("content").map_err(map_sqlx_err)?,
                is_dm: r.try_get::<i64, _>("is_dm").map_err(map_sqlx_err)? != 0,
                deleted: r.try_get::<i64, _>("deleted").map_err(map_sqlx_err)? != 0,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn upsert_guild_memory_policy(
        &self,
        policy: &GuildMemoryPolicyRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO guild_memory_policy
                (guild_id, shared_memory_enabled, updated_by, updated_at_unix)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(guild_id) DO UPDATE SET
                shared_memory_enabled = excluded.shared_memory_enabled,
                updated_by = excluded.updated_by,
                updated_at_unix = excluded.updated_at_unix",
        )
        .bind(&policy.guild_id)
        .bind(i64::from(policy.shared_memory_enabled))
        .bind(&policy.updated_by)
        .bind(policy.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_guild_memory_policy(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildMemoryPolicyRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM guild_memory_policy WHERE guild_id = ?1")
            .bind(guild_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some(GuildMemoryPolicyRecord {
                guild_id: r.try_get("guild_id").map_err(map_sqlx_err)?,
                shared_memory_enabled: r
                    .try_get::<i64, _>("shared_memory_enabled")
                    .map_err(map_sqlx_err)?
                    != 0,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            })),
        }
    }

    async fn list_guild_memory_policies(
        &self,
    ) -> Result<Vec<GuildMemoryPolicyRecord>, StorageError> {
        let rows = sqlx::query("SELECT * FROM guild_memory_policy ORDER BY guild_id ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(GuildMemoryPolicyRecord {
                guild_id: r.try_get("guild_id").map_err(map_sqlx_err)?,
                shared_memory_enabled: r
                    .try_get::<i64, _>("shared_memory_enabled")
                    .map_err(map_sqlx_err)?
                    != 0,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn upsert_profile_card(&self, profile: &ProfileCardRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO profile_card
                (user_id, names_json, nicknames_json, address_as, dialect,
                 style_notes_json, interests_json, relationship_notes,
                 avatar_description, timezone, updated_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(user_id) DO UPDATE SET
                names_json = excluded.names_json,
                nicknames_json = excluded.nicknames_json,
                address_as = excluded.address_as,
                dialect = excluded.dialect,
                style_notes_json = excluded.style_notes_json,
                interests_json = excluded.interests_json,
                relationship_notes = excluded.relationship_notes,
                avatar_description = excluded.avatar_description,
                timezone = excluded.timezone,
                updated_at_unix = excluded.updated_at_unix",
        )
        .bind(&profile.user_id)
        .bind(&profile.names_json)
        .bind(&profile.nicknames_json)
        .bind(&profile.address_as)
        .bind(&profile.dialect)
        .bind(&profile.style_notes_json)
        .bind(&profile.interests_json)
        .bind(&profile.relationship_notes)
        .bind(&profile.avatar_description)
        .bind(&profile.timezone)
        .bind(profile.updated_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_profile_card(
        &self,
        user_id: &str,
    ) -> Result<Option<ProfileCardRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM profile_card WHERE user_id = ?1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_profile).transpose()
    }

    async fn list_profile_cards(&self, limit: i64) -> Result<Vec<ProfileCardRecord>, StorageError> {
        let clamped = if limit <= 0 { 100 } else { limit.min(1_000) };
        let rows = sqlx::query(
            "SELECT * FROM profile_card ORDER BY updated_at_unix DESC, user_id ASC LIMIT ?1",
        )
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_profile).collect()
    }

    async fn delete_profile_card(&self, user_id: &str) -> Result<bool, StorageError> {
        let res = sqlx::query("DELETE FROM profile_card WHERE user_id = ?1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn upsert_memory_entry(&self, entry: &MemoryEntryRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO memory_entry
                (id, scope, bot_id, kind, text, normalized_text, search_tokens,
                 pinned, source_guild_id, source_user_id, review_status,
                 last_recalled_at_unix, created_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET
                scope = excluded.scope,
                bot_id = excluded.bot_id,
                kind = excluded.kind,
                text = excluded.text,
                normalized_text = excluded.normalized_text,
                search_tokens = excluded.search_tokens,
                pinned = excluded.pinned,
                source_guild_id = excluded.source_guild_id,
                source_user_id = excluded.source_user_id,
                review_status = excluded.review_status,
                last_recalled_at_unix = excluded.last_recalled_at_unix,
                created_at_unix = excluded.created_at_unix",
        )
        .bind(&entry.id)
        .bind(&entry.scope)
        .bind(&entry.bot_id)
        .bind(&entry.kind)
        .bind(&entry.text)
        .bind(&entry.normalized_text)
        .bind(&entry.search_tokens)
        .bind(i64::from(entry.pinned))
        .bind(&entry.source_guild_id)
        .bind(&entry.source_user_id)
        .bind(&entry.review_status)
        .bind(entry.last_recalled_at_unix)
        .bind(entry.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn get_memory_entry(&self, id: &str) -> Result<Option<MemoryEntryRecord>, StorageError> {
        let row = sqlx::query("SELECT * FROM memory_entry WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_memory).transpose()
    }

    async fn list_memory_entries(
        &self,
        review_status: Option<&str>,
        scope: Option<&str>,
        guild_id: Option<&str>,
        user_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MemoryEntryRecord>, StorageError> {
        let clamped = if limit <= 0 { 200 } else { limit.min(5_000) };
        let rows = sqlx::query(
            "SELECT * FROM memory_entry
             WHERE (?1 IS NULL OR review_status = ?1)
               AND (?2 IS NULL OR scope = ?2)
               AND (?3 IS NULL OR source_guild_id = ?3)
               AND (?4 IS NULL OR source_user_id = ?4)
             ORDER BY pinned DESC, created_at_unix DESC, id DESC
             LIMIT ?5",
        )
        .bind(review_status)
        .bind(scope)
        .bind(guild_id)
        .bind(user_id)
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_memory).collect()
    }

    async fn update_memory_review_status(
        &self,
        id: &str,
        review_status: &str,
    ) -> Result<bool, StorageError> {
        let res = sqlx::query("UPDATE memory_entry SET review_status = ?2 WHERE id = ?1")
            .bind(id)
            .bind(review_status)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn update_memory_pinned(&self, id: &str, pinned: bool) -> Result<bool, StorageError> {
        let res = sqlx::query("UPDATE memory_entry SET pinned = ?2 WHERE id = ?1")
            .bind(id)
            .bind(i64::from(pinned))
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn touch_memory_recalled(
        &self,
        id: &str,
        recalled_at_unix: i64,
    ) -> Result<(), StorageError> {
        sqlx::query("UPDATE memory_entry SET last_recalled_at_unix = ?2 WHERE id = ?1")
            .bind(id)
            .bind(recalled_at_unix)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn delete_memory_entry(&self, id: &str) -> Result<bool, StorageError> {
        let res = sqlx::query("DELETE FROM memory_entry WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn delete_memories_for_user(&self, user_id: &str) -> Result<u64, StorageError> {
        let res = sqlx::query("DELETE FROM memory_entry WHERE source_user_id = ?1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected())
    }

    async fn isolate_guild_memories(
        &self,
        guild_id: &str,
        keep_local: bool,
    ) -> Result<u64, StorageError> {
        let res = if keep_local {
            sqlx::query(
                "UPDATE memory_entry
                 SET scope = 'guild_local'
                 WHERE source_guild_id = ?1 AND scope = 'shared'",
            )
            .bind(guild_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "DELETE FROM memory_entry
                 WHERE source_guild_id = ?1 AND scope = 'shared'",
            )
            .bind(guild_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        Ok(res.rows_affected())
    }

    async fn enqueue_backup_purge(
        &self,
        item: &BackupPurgeQueueRecord,
    ) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await.map_err(map_sqlx_err)?;
        sqlx::query(
            "INSERT INTO backup_purge_queue (id, user_id, requested_at_unix, processed_at_unix)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&item.id)
        .bind(&item.user_id)
        .bind(item.requested_at_unix)
        .bind(item.processed_at_unix)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_err)?;
        sqlx::query(
            "INSERT INTO forget_me_tombstones (user_id, forgotten_at_unix)
             VALUES (?1, ?2)
             ON CONFLICT(user_id) DO UPDATE SET
                forgotten_at_unix = MAX(forgotten_at_unix, excluded.forgotten_at_unix)",
        )
        .bind(&item.user_id)
        .bind(item.requested_at_unix)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_err)?;
        tx.commit().await.map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_pending_backup_purges(
        &self,
    ) -> Result<Vec<BackupPurgeQueueRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM backup_purge_queue
             WHERE processed_at_unix IS NULL
             ORDER BY requested_at_unix ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(BackupPurgeQueueRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                user_id: r.try_get("user_id").map_err(map_sqlx_err)?,
                requested_at_unix: r.try_get("requested_at_unix").map_err(map_sqlx_err)?,
                processed_at_unix: r.try_get("processed_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn mark_backup_purges_processed(
        &self,
        ids: &[String],
        processed_at_unix: i64,
    ) -> Result<u64, StorageError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await.map_err(map_sqlx_err)?;
        let mut updated = 0u64;
        for id in ids {
            let res = sqlx::query(
                "UPDATE backup_purge_queue SET processed_at_unix = ?2
                 WHERE id = ?1 AND processed_at_unix IS NULL",
            )
            .bind(id)
            .bind(processed_at_unix)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_err)?;
            updated += res.rows_affected();
        }
        tx.commit().await.map_err(map_sqlx_err)?;
        Ok(updated)
    }

    async fn list_forgotten_user_ids(&self) -> Result<Vec<String>, StorageError> {
        let rows = sqlx::query(
            "SELECT user_id FROM forget_me_tombstones ORDER BY forgotten_at_unix ASC, user_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(r.try_get("user_id").map_err(map_sqlx_err)?);
        }
        Ok(out)
    }

    async fn insert_backup_run(&self, run: &BackupRunRecord) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO backup_run
                (id, remote_id, status, item_count, purged_users_json, error_message, created_at_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(&run.id)
        .bind(&run.remote_id)
        .bind(&run.status)
        .bind(run.item_count)
        .bind(&run.purged_users_json)
        .bind(&run.error_message)
        .bind(run.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_backup_runs(&self, limit: i64) -> Result<Vec<BackupRunRecord>, StorageError> {
        let clamped = if limit <= 0 { 50 } else { limit.min(200) };
        let rows = sqlx::query(
            "SELECT * FROM backup_run ORDER BY created_at_unix DESC, rowid DESC LIMIT ?1",
        )
        .bind(clamped)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(BackupRunRecord {
                id: r.try_get("id").map_err(map_sqlx_err)?,
                remote_id: r.try_get("remote_id").map_err(map_sqlx_err)?,
                status: r.try_get("status").map_err(map_sqlx_err)?,
                item_count: r.try_get("item_count").map_err(map_sqlx_err)?,
                purged_users_json: r.try_get("purged_users_json").map_err(map_sqlx_err)?,
                error_message: r.try_get("error_message").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }

    async fn save_persona_version(
        &self,
        record: &PersonaVersionRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT OR REPLACE INTO persona_version \
             (bot_id, version, updated_by, config_json, created_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(&record.bot_id)
        .bind(record.version)
        .bind(&record.updated_by)
        .bind(&record.config_json)
        .bind(record.created_at_unix)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    async fn list_persona_versions(
        &self,
        bot_id: &str,
    ) -> Result<Vec<PersonaVersionRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT bot_id, version, updated_by, config_json, created_at_unix \
             FROM persona_version WHERE bot_id = ?1 ORDER BY version ASC",
        )
        .bind(bot_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(PersonaVersionRecord {
                bot_id: r.try_get("bot_id").map_err(map_sqlx_err)?,
                version: r.try_get("version").map_err(map_sqlx_err)?,
                updated_by: r.try_get("updated_by").map_err(map_sqlx_err)?,
                config_json: r.try_get("config_json").map_err(map_sqlx_err)?,
                created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
            });
        }
        Ok(out)
    }
}

fn row_to_profile(r: &sqlx::sqlite::SqliteRow) -> Result<ProfileCardRecord, StorageError> {
    Ok(ProfileCardRecord {
        user_id: r.try_get("user_id").map_err(map_sqlx_err)?,
        names_json: r.try_get("names_json").map_err(map_sqlx_err)?,
        nicknames_json: r.try_get("nicknames_json").map_err(map_sqlx_err)?,
        address_as: r.try_get("address_as").map_err(map_sqlx_err)?,
        dialect: r.try_get("dialect").map_err(map_sqlx_err)?,
        style_notes_json: r.try_get("style_notes_json").map_err(map_sqlx_err)?,
        interests_json: r.try_get("interests_json").map_err(map_sqlx_err)?,
        relationship_notes: r.try_get("relationship_notes").map_err(map_sqlx_err)?,
        avatar_description: r.try_get("avatar_description").map_err(map_sqlx_err)?,
        timezone: r.try_get("timezone").map_err(map_sqlx_err)?,
        updated_at_unix: r.try_get("updated_at_unix").map_err(map_sqlx_err)?,
    })
}

fn row_to_memory(r: &sqlx::sqlite::SqliteRow) -> Result<MemoryEntryRecord, StorageError> {
    Ok(MemoryEntryRecord {
        id: r.try_get("id").map_err(map_sqlx_err)?,
        scope: r.try_get("scope").map_err(map_sqlx_err)?,
        bot_id: r.try_get("bot_id").map_err(map_sqlx_err)?,
        kind: r.try_get("kind").map_err(map_sqlx_err)?,
        text: r.try_get("text").map_err(map_sqlx_err)?,
        normalized_text: r.try_get("normalized_text").map_err(map_sqlx_err)?,
        search_tokens: r.try_get("search_tokens").map_err(map_sqlx_err)?,
        pinned: r.try_get::<i64, _>("pinned").map_err(map_sqlx_err)? != 0,
        source_guild_id: r.try_get("source_guild_id").map_err(map_sqlx_err)?,
        source_user_id: r.try_get("source_user_id").map_err(map_sqlx_err)?,
        review_status: r.try_get("review_status").map_err(map_sqlx_err)?,
        last_recalled_at_unix: r.try_get("last_recalled_at_unix").map_err(map_sqlx_err)?,
        created_at_unix: r.try_get("created_at_unix").map_err(map_sqlx_err)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrations_are_idempotent_and_audit_log_is_append_only() {
        let storage = SqliteStorage::in_memory().await.unwrap();
        // Re-running migrations should be a safe no-op.
        storage.run_migrations().await.unwrap();

        let event = AuditEventRecord {
            id: "a1".to_owned(),
            actor_id: "owner".to_owned(),
            action: "test.action".to_owned(),
            target: "target-1".to_owned(),
            detail_json: "{}".to_owned(),
            created_at_unix: 1000,
        };
        storage.append_audit_event(&event).await.unwrap();

        // SQLite triggers must reject both UPDATE and DELETE on audit_log.
        let update_res = sqlx::query("UPDATE audit_log SET action = 'tampered' WHERE id = 'a1'")
            .execute(storage.pool())
            .await;
        assert!(update_res.is_err());

        let delete_res = sqlx::query("DELETE FROM audit_log WHERE id = 'a1'")
            .execute(storage.pool())
            .await;
        assert!(delete_res.is_err());

        let rows = storage
            .list_audit_events(&AuditQuery::default())
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "test.action");
    }

    #[tokio::test]
    async fn file_sqlite_enables_wal_mode() {
        let tmp_path = std::env::temp_dir().join(format!(
            "fleet-wal-test-{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let url = format!("sqlite://{}?mode=rwc", tmp_path.display());
        let storage = SqliteStorage::connect(&url).await.unwrap();
        let mode = storage.journal_mode().await.unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        drop(storage);
        let _ = std::fs::remove_file(&tmp_path);
        let _ = std::fs::remove_file(format!("{}-wal", tmp_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", tmp_path.display()));
    }
}
