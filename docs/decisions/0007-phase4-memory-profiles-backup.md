# 0007 — Phase 4 memory, profiles, server isolation, and encrypted backup

- **Status:** Accepted
- **Date:** 2026-12-22

## Context

Phase 4 implements `crates/memory` (`MemoryService`), user profile cards, per-server shared/isolated memory policies, `/profile`, `/forget-me`, `/privacy`, and client-side encrypted Google Drive backups behind `ArchiveStore`.

## Decision

1. **Forward migration `0002_phase4_memory_profiles.sql`:**
   - Adds `guild_memory_policy`, `profile_card`, `memory_entry`, `backup_purge_queue`, and `backup_run` without touching `0001_phase1.sql` (`ENGINEERING.md` rule 3).
   - Stores pre-normalized Arabic text (`arabic_text::normalize_for_matching`) and light-prefix-stripped tokens (`search_tokens`) alongside raw `text` so Appendix A.1 queries match reliably on bundled SQLite without losing display text.
2. **Strict provenance & anti-secret filtering:**
   - Every memory entry records `(scope, source_guild_id, source_user_id)`. Consolidation rejects merging entries from differing sources (`MemoryError::ProvenanceMismatch`).
   - `secret_filter::detect_sensitive_secret` blocks API tokens, Discord-token shapes, password phrases, credit-card digit runs, and government IDs (including Arabic-Indic digits) before extraction or manual storage.
3. **Server isolation & `/forget-me` backup rotation:**
   - Switching a server to isolated mode (`memory.shared_enabled = false`) immediately removes its `shared` entries from shared memory (converting to `guild_local` only when `keep_local` is requested) and restricts both reads and writes for that server to `guild_local`.
   - `/forget-me` deletes the user's memories and profile card, purges their conversation log content in `logs-audit`, and appends to `backup_purge_queue`. The next backup run excludes purged users and rotates (deletes) older Drive snapshots.
4. **Client-side encryption & `ArchiveStore` port:**
   - `BackupCipher` uses AES-256-GCM via `FLEET_BACKUP_KEY` (never serialized inside the `FLBK` envelope or Drive metadata).
   - `ArchiveStore` separates `InMemoryDriveFake` (CI/offline) from `GoogleDriveArchiveStore` (REST v3 over `reqwest` rustls).
5. **Splittable `memory` service contract (`fleet.memory.v1`):**
   - `MemoryBackend` / `MemoryClient` (`InProcessMemoryClient` and `GrpcMemoryClient` / `GrpcMemoryServer`) verify parity across both transports in `crates/service-api/tests/contract.rs`.

## Consequences

- `memory` replaces its Phase 0 stub in `crates/fleet` and participates in `TurnEngine` context injection and `dashboard-api` endpoints.
- Setting up live Google Drive credentials (`FLEET_BACKUP_KEY`, `FLEET_GDRIVE_ACCESS_TOKEN`, `FLEET_GDRIVE_FOLDER_ID`) is documented in `docs/open-questions.md`.
