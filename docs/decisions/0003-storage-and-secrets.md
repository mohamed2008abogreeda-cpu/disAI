# 0003 — Storage trait, SQLite WAL backend, and AES-256-GCM secrets store

- **Status:** Accepted
- **Date:** 2026-12-21

## Context

Phase 1 requires persistent storage for accounts, sessions, invites, permission grants, encrypted secrets, settings, append-only audit logs, structured event/error logs, conversation logs, content-free usage counters, tombstones, and per-server retention rules. There is no local Rust compiler or local database for `sqlx` compile-time query macros.

## Decision

1. Introduce a dedicated `crates/storage` crate defining the transport- and engine-agnostic `StoragePort` trait. No crate outside `storage` may depend on SQLite or `sqlx` directly.
2. Implement `SqliteStorage` with `sqlx` runtime-checked queries (`sqlx::query` + `sqlx::Row`), WAL journal mode, foreign keys enabled, and a 5-second busy timeout.
3. Run embedded SQL migrations via `sqlx::raw_sql` tracked in a `schema_migrations` table on startup. Using `raw_sql` preserves SQLite trigger syntax (`BEGIN ... END;`) without fragile semicolon splitting.
4. Enforce `audit_log` append-only semantics both in the `StoragePort` trait (no update/delete methods) and in SQLite via `BEFORE UPDATE` and `BEFORE DELETE` triggers that abort mutations.
5. Encrypt stored secrets and TOTP secrets with AES-256-GCM (`aes-gcm` crate, fresh 12-byte random nonce per encryption) using the 32-byte base64 key from `FLEET_MASTER_KEY`. Keys are held in `Zeroizing<[u8; 32]>` and redacted in `Debug`.
6. Provide `fleet init` to generate and print a new `FLEET_MASTER_KEY` once with a recovery warning. In non-development mode (`--dev` / `FLEET_DEV_MODE` unset/false), `fleet` refuses to start without a valid `FLEET_MASTER_KEY`.

## Consequences

- Adding a PostgreSQL implementation later requires only a new `StoragePort` backend inside `crates/storage`.
- Static `x86_64-unknown-linux-musl` builds remain pure and self-contained via `sqlx`'s bundled SQLite.
- `RUSTSEC-2026-0459` (`CVE-2026-119375`) is temporarily ignored in `deny.toml` and `ci.yml` because `sqlx-sqlite 0.8.6` locks `libsqlite3-sys = "^0.30.1"` and Bot Fleet never opens untrusted external `.db`/`-wal` file pairs. Revisit once `sqlx` supports `libsqlite3-sys >= 0.39.0`.
