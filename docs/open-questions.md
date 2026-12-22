# Open Questions and Verification Items

Items marked **[VERIFY]** or left open in `docs/PRD.md` are tracked here so they are checked before relying on them in the corresponding phase.

## From Phase 0

1. **`Cargo.lock` commitment without a local Rust toolchain:** Because no local `cargo` binary is installed on the owner's machine (PRD section 0.7), `Cargo.lock` is generated on-demand in CI during Phase 0 (`cargo generate-lockfile` when absent). Once CI runs, we should decide whether to commit the generated `Cargo.lock` into git (recommended by starter prompt section 2.7) or keep generating it until Phase 1 stabilizes dependencies.
2. **Project license selection:** `Cargo.toml` currently uses `MIT` as a placeholder (`workspace.package.license`); confirm final license choice (PRD Appendix B).

## Carried forward from `docs/PRD.md` section 14 (`[VERIFY]` / Owner decisions)

3. **Proactive DMs:** Owner undecided; current default is opt-in only with a daily cap and stop button.
4. **Bot-Hosting.net Free plan limits:** Verify dashboard HTTP port availability, outbound UDP for voice (Phase 7), terms regarding AI bots, and supported deployment API/CLI/GitHub integration.
5. **Discord E2EE voice (DAVE):** Verify `songbird` support before starting Phase 7.
6. **Free LLM quotas & Arabic dialect quality:** Measure live Groq / provider headers and Arabic dialect quality in Phase 2 / Phase 8 playground.
7. **Lite profile RSS target:** Initial CI target is `< 150 MB` idle RSS; tune after the first CI measurement on `fleet` in `lite` profile.
8. **Google Drive backup credentials:** `GoogleDriveArchiveStore` expects `FLEET_BACKUP_KEY` (32-byte base64 key stored outside Drive, e.g. generated with `openssl rand -base64 32` or `fleet init`) plus `FLEET_GDRIVE_ACCESS_TOKEN` and optional `FLEET_GDRIVE_FOLDER_ID`. If `FLEET_GDRIVE_ACCESS_TOKEN` is unset, `fleet` falls back to `InMemoryDriveFake` until Drive credentials are configured; a full OAuth refresh-token exchange UI can be added when configuring production backups.
9. **Search providers:** Select and verify at least two free search sources before Phase 5 (PRD v0.2 item 11).

## From Phase 1

10. **`RUSTSEC-2026-0459` (`CVE-2026-119375`) in bundled SQLite:** `sqlx-sqlite 0.8.6` pins `libsqlite3-sys = "^0.30.1"` (SQLite `< 3.54.0`). The vulnerability requires opening an attacker-crafted local `.db` + `-wal` file pair with mismatched page sizes, which Bot Fleet does not do. It is temporarily ignored in `deny.toml` and `ci.yml` (`cargo audit`) until `sqlx` supports `libsqlite3-sys >= 0.39.0`.

## From PRD v0.2 (`learning`, Phase 9)

11. **Learning reflection quality & thresholds (PRD v0.2 section 14 item 10):** Reflection quality of free models on Arabic is unknown; thresholds (2 distinct supporters, 30 active lessons, 200-char limit, 90-day expiry, 5 proposals/week) should be tuned after live usage.
12. **I-14 multi-source deletion semantics (owner decision):** When user A triggers `/forget-me` and a lesson has support from both A and B, our proposed default (ADR `0004`) strips A's `source_ref` and demotes the lesson from `active` to `pending` if support falls below threshold (deleting outright only when `source_refs` is empty, and always purging A's personal `style_note`). Confirm whether outright deletion of the shared lesson is preferred instead.
