# Phase 2 Plan — Selective Hardening, Audit Closure, and Refactoring

> **Status:** DRAFT — **Owner approval gate required before any production code PR is opened.**  
> **Scope:** Plan only (Step 2). This document changes zero production code, tests, CI workflows, or existing docs.  
> **Branch / PR model:** GitHub PR workflow against `main`. No local Rust builds; all verification runs on GitHub Actions CI (`--locked`, toolchain `1.92.0`).

---

## 1. Context, Governance & Authority Order

This plan executes a **selective refactoring** of the existing codebase—not a rewrite. It closes every verified finding from the Step 1 audit while preserving working architecture and honoring the repository's binding governance rules in [`AGENTS.md`](../../AGENTS.md), [`docs/PRD.md`](../PRD.md), and [`docs/ENGINEERING.md`](../ENGINEERING.md).

### 1.1 Authority Order

When any document, comment, or code disagrees, follow this strict order:

1. **Owner Master Prompt**
2. **[`docs/PRD.md`](../PRD.md)** (any change to `docs/PRD.md` requires a dedicated PR with owner visibility)
3. **[`docs/ENGINEERING.md`](../ENGINEERING.md)**
4. **Existing code**

If a conflict touches a PRD invariant (`I-1` through `I-15`), **stop and escalate to the owner** rather than guessing.

### 1.2 Mandatory Task Lifecycle (Tasks A–J)

Every task in this plan follows the Red–Green lifecycle:

1. **Task card** — scoped to one root cause (or tight root-cause group) with invariant refs and acceptance criteria.
2. **Red commit** — failing test(s) pushed first proving the missing behaviour, bug, or abuse vector (including Arabic fixtures where relevant).
3. **Green fix** — minimal root-cause implementation with zero clippy warnings, zero bare `#[allow(...)]`, zero `unwrap`/`expect`/`panic!` in non-test code, and no swallowed errors.
4. **Adversarial review** — independent **Reviewer** (`Reviewer != Implementer`) checks correctness, anti-patching rules, invariants, and edge cases using Appendix B. Escalate to Lead / Owner after **3 rejections**.
5. **Security Auditor sign-off** — mandatory for every **security-tagged** task (`Yes` in Section 3) before merge.
6. **Shortcuts and compromises report** — every PR MUST include a `## Shortcuts and compromises` section (listing real compromises and their proper fix, or honestly `None`).
7. **Merge on green CI + approval** — never merge on red CI or without required review approval.

### 1.3 Owner Approval Gate

No production code PR for Tasks **A–J** may start until the owner approves this plan—specifically confirming:

- Wave sequencing and PR sizing (Section 4).
- The **H** service disposition decision table (implement/wire vs. keep disabled/parked behind feature flags vs. remove dead stubs).
- Any `docs/PRD.md` updates included in **A3** (TOTP removal + compensating controls) and **A7** (`tools.dangerous.own_decision_mode`).

---

## 2. Complete Step 1 Audit Closure

This section records the newly read and verified Step 1 findings across backend crates, gRPC contracts, web UI, docs, and tests.

### 2.1 Wired vs. Stub Services (`crates/fleet/src/main.rs`)

Total services tracked: **14** (4 wired with real health, 5 wired with `stub_backend()`, and 5 completely unwired stubs).

| Category | Count | Services | Actual Runtime / Health Status |
| --- | ---: | --- | --- |
| **Wired with real health** | 4 | `settings`, `memory`, `auth-perms`, `logs-audit` | Backed by real storage/runtime implementations and real health checks. |
| **Wired with `stub_backend()` health** | 5 | `discord-adapter` *(partial)*, `orchestrator`, `llm-router`, `persona`, `dashboard-api` | Running in-process, **but** `/healthz` and `/metrics` report `stub_backend()`. Specifically, `discord-adapter`'s `LiveDiscordPort::next_event` always returns `Ok(None)`. |
| **Completely unwired stubs** | 5 | `learning`, `tools`, `scheduler`, `media`, `voice` | Not wired into live `fleet` orchestration; no live runtime path or real readiness reporting. |

### 2.2 Backend Findings (Audit Reader A)

| Severity | Location | Finding | Target Task |
| --- | --- | --- | --- |
| **High** | `crates/fleet/src/main.rs:482-508` | Fail-open ephemeral `BackupCipher` generation and silent `InMemoryDriveFake` fallback when running in non-dev mode. Backups can silently be encrypted with an unpersisted key and discarded to RAM. | **A1** |
| **High** | `crates/service-api/src/{lib,memory_contract,voice_contract}.rs` | No authn/authz or caller-identity verification on gRPC server adapters. Any caller reaching the socket can invoke service RPCs. | **A4** |
| **Medium** | `crates/service-api/src/*.rs` (gRPC clients) | gRPC clients lack TLS, RPC timeouts, and message-size limits. | **A4 / G** |
| **Medium** | `crates/fleet/src/main.rs:820-826` | Fail-open `set_secrets_to_redact` error handling; redaction setup failure does not abort startup. | **G** |
| **Medium** | `crates/fleet/src/main.rs:197-214` | `collect_secrets_to_redact` omits `FLEET_MASTER_KEY`, `FLEET_BACKUP_KEY`, and `FLEET_GDRIVE_ACCESS_TOKEN`. | **G** |
| **Medium** | `crates/fleet/src/main.rs` | False-positive `/healthz` and `/metrics` readiness: 9/14 services report via `stub_backend()` instead of real readiness checks (see Section 2.1 and Task H). | **H** |
| **Medium** | `crates/storage/src/sqlite.rs` | Unbounded `SELECT` queries without `LIMIT`/pagination risk memory spikes (especially on `lite` 256 MB profile). | **G** |
| **Low/Info** | `crates/storage/src/sqlite.rs` | Expired sessions are not filtered out in `list_sessions_for_account`. | **G** |
| **Low/Info** | `crates/storage/src/sqlite.rs` / `memory` | `list_user_conversations` missing `include_dm_content` filtering. | **G / A4** |
| **Low/Info** | `crates/storage/src/sqlite.rs` / `memory` | Non-atomic `mark_backup_purges_processed`. | **A1** |
| **Low/Info** | `crates/fleet/src/main.rs` | Swallowed lock-poisoning, `record_error`, and `JoinError` handling. | **D / G** |
| **Low/Info** | `crates/fleet/src/main.rs` | Startup overwrites hydrated `ops.profile` / `voice.enabled` in memory only (not persisted/aligned with registry). | **G** |
| **Low/Info** | `crates/dashboard-api/src/lib.rs` | `openapi_document()` swallows parse errors. | **G** |
| **Low/Info** | `crates/dashboard-api/build.rs` | Silently skips unreadable UI assets during build. | **G** |
| **Low/Info** | `crates/service-api/src/*.rs` | `GrpcSettingsClient` silently coerces unknown enum values. | **G** |
| **Low/Info** | `crates/dashboard-api` | OpenAPI metadata drift (note: all 59/59 route paths match). | **G** |
| **Low/Info** | `crates/service-api` | Proto3 sentinel coercion on unset/zero scalar fields. | **G** |

**Refuted findings (verified non-issues, no fix needed):**

- **SQL injection in `crates/storage/src/sqlite.rs:151-1773`** — queries are parameterized.
- **OpenAPI route-path drift** — 59/59 route paths match.
- **Production `unwrap`/`expect`/`panic!` in read files** — none found in the audited backend files.

### 2.3 Web, Proto, Docs & Test Findings (Audit Reader B)

| Severity | Location | Finding | Target Task |
| --- | --- | --- | --- |
| **High** | `web/src/pages/MemoryPage.tsx:109,131,172` | **Double JSON-stringified request bodies** (`apiRequest()` already calls `JSON.stringify`). Breaks all 3 Memory mutations. | **G** *(prominent callout)* |
| **Medium** | `web/src/App.tsx`, `web/src/types.ts`, `web/src/lib/i18n.ts`, `phase3_dashboard.rs`, `phase4_memory_api.rs`, `auth_and_matrix.rs` | TOTP remnants and dead lock state across frontend types, UI state, translations, and Rust test harnesses. | **A3** |
| **Medium** | `web/src/App.tsx` | Swallowed fetch errors in `OverviewPage` and `/auth/status`. | **G** |
| **Medium** | `web/src/pages/SettingsPage.tsx` | Missing `can_edit` check on Revert button, unvalidated `Number(raw)`, hardcoded global scope. | **G** |
| **Medium** | `web/src/pages/MemoryPage.tsx` | Tab permission mismatch: `canBackups` and `canIsolate` erroneously include `memory.review`. | **G** |
| **Medium** | `proto/fleet/*` | 9/15 `.proto` files are `HealthCheck`-only stubs; `auth_perms.proto` is missing core RPCs. | **H** *(contracts tracked with service disposition)* |
| **Low/Info** | `web/src/` | Hardcoded English strings bypassing `i18n.ts` in Arabic RTL mode. | **J** |
| **Low/Info** | `web/src/pages/MemoryPage.tsx` | Missing `guildId` input for scoped memory operations. | **G / J** |
| **Low/Info** | `web/scripts/check.mjs` | Minimal lint/check rules; misses common bug classes (e.g., double `JSON.stringify`, raw `catch {}`). | **G** |
| **Low/Info** | `proto/fleet/voice/v1/voice.proto` | `int32` PCM representation carries unnecessary serialization overhead. | **H** *(if/when voice is wired)* |
| **Low/Info** | `web/src/` | Settings page visibility gating review. | **G** |
| **Low/Info** | `proto/fleet/logs_audit/v1/logs_audit.proto`, `proto/fleet/settings/v1/settings.proto` | Untyped JSON string payloads instead of typed proto messages. | **G / H** |

#### Missing Negative & Abuse Tests

- Zero CSRF / cookie-auth negative tests in `crates/dashboard-api/tests/`.
- No unauthenticated route sweep across all dashboard endpoints.
- No `/restore` tombstone skip test when the target user is already queued for deletion/purge.
- `phase8_hardening.rs` discards return values instead of asserting outcomes.
- SSRF edge cases missing (IPv4-mapped IPv6, DNS rebinding, redirect chain re-check, decimal/hex/octal IPs, link-local metadata endpoints).
- No `web/tests/` unit/component tests for `web/src/lib/api.ts` or page components.
- No `contract.rs` tests for `AuthPermsService` / `LogsAuditService`.

#### Documentation Conflicts & Drift

- **TOTP doc conflicts (resolve in A3 via PR):**
  - `docs/decisions/0003-storage-and-secrets.md:16`
  - `docs/PRD.md` lines 162, 180, 232, 381, 583, 598
  - `docs/runbook.md:15`
  - `docs/starter-prompt-phase-0-1.md:41`
- **Other doc drift:**
  - `docs/decisions/0008-phase5-tools-shortcuts-search-scheduler.md` references `normalize_for_match` instead of `normalize_for_matching`.
  - `docs/decisions/0001-service-transport-and-proto-layout.md` vs. actual state where 9/15 `.proto` files are `HealthCheck`-only stubs.
  - **Action item to verify in A1/F:** confirm whether `MemoryService::forget_me` calls `LearningService::forget_user` (Invariant `I-14`).

---

## 3. Detailed Execution Plan (Tasks A–J)

### 3.1 Summary Matrix

| Task | Title | Priority | Security-Tagged | Est. PRs | Primary Invariants | Parallel-Safe With (different crates) |
| --- | --- | --- | :---: | ---: | --- | --- |
| **A1** | `/forget-me`, backups & fail-closed cipher/drive | P0 | **Yes** | 2 | I-2, I-5, I-14 | A2, A5, A6 |
| **A2** | SSRF hardening | P0 | **Yes** | 1 | I-4 | A1, A3, A5, A6 |
| **A3** | TOTP removal + forward migration + compensating controls | P0 | **Yes** | 2 | I-7, I-9, I-10 | A2, A5, A7 |
| **A4** | AuthZ gaps + gRPC authn/authz design & hardening | P0 | **Yes** | 2 | I-1, I-7, I-9, I-10 | A2, A5 |
| **A5** | `start.sh` supply-chain hardening | P0 | **Yes** | 1 | I-3, I-5 | A1, A2, A4, A6, A7 |
| **A6** | Remove `session_token` from web login JSON | P0 | **Yes** | 1 | I-5, I-7 | A1, A2, A5, A7 |
| **A7** | `ToolRegistry::execute` guards & confirmation binding | P0 | **Yes** | 1 | I-1, I-3, I-7 | A2, A5, A6 |
| **B** | Prompt-injection hardening | P1 | **Yes** | 1 | I-6, I-15 | C, E, F |
| **C** | Gateway resilience (`discord-adapter` + `fleet`) | P1 | **No** | 1 | I-2, I-12 | B, E, F |
| **D** | Fail-closed guards (`social`, `voice`) | P1 | **Yes** | 1 | I-8, I-11 | E, F |
| **E** | Scheduler state machine, retry, RRULE & Arabic time | P1 | **No** | 1 | I-1 | B, C, D, F |
| **F** | Learning isolation, quarantine & deletion | P1 | **Yes** | 1 | I-13, I-14, I-15 | B, C, E |
| **G** | Medium audit findings + `MemoryPage.tsx` double-JSON fix | P1 | **Yes** *(redaction & CSRF)* | 3 | I-5, I-7, I-10 | — *(touches shared crates)* |
| **H** | No half-alive code & real health checks | P2 | **No** | 1–2 | I-5, I-8 | J |
| **I** | Structural module splits (zero behavior change) | P2 | **No** | 3 | — | J *(after G)* |
| **J** | Frontend tests & Arabic `i18n.ts` cleanup | P2 | **No** | 2 | I-10 | H, I |

**Total estimated PRs:** **24–25 small, reviewable PRs** (see Section 4).

---

### A1 — `/forget-me`, Backups & Fail-Closed Cipher/Drive

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 2
  - PR 1: `memory` + `storage` tombstone forward migration (`0004_*`), atomic `mark_backup_purges_processed`, `/restore` tombstone enforcement, verify `MemoryService::forget_me` calls `LearningService::forget_user`.
  - PR 2: `fleet/src/main.rs:482-508` fail-closed startup for backup cipher & Drive archive store in non-dev mode.
- **Files to touch:**
  - `crates/memory/src/lib.rs`, `crates/memory/src/backup.rs`
  - `crates/storage/migrations/0004_backup_tombstones.sql` *(new forward migration; never edit 0001–0003)*
  - `crates/storage/src/sqlite.rs`, `crates/storage/src/lib.rs`
  - `crates/fleet/src/main.rs` *(lines 482–508 — fail-open ephemeral `BackupCipher` & silent `InMemoryDriveFake` fallback)*
- **Callout:** In non-dev mode, `crates/fleet/src/main.rs:482-508` **must fail closed** if `FLEET_BACKUP_KEY` or Drive storage credentials are missing/invalid. Ephemeral keys and `InMemoryDriveFake` are permitted **only** behind explicit dev/test configuration.
- **Required Red tests:**
  - Positive: `/forget-me` removes user data across servers, shared memory, and records a durable tombstone; verify `LearningService::forget_user` invocation (I-14).
  - Negative: `/restore` **skips** any user already present in the tombstone queue (regression test explicitly missing per Step 1 audit).
  - Negative: `mark_backup_purges_processed` rolls back atomically on mid-batch DB error.
  - Abuse / Fail-closed: non-dev startup with missing/invalid `FLEET_BACKUP_KEY` or Drive config returns a hard startup error instead of creating an ephemeral cipher or `InMemoryDriveFake`.
  - Arabic fixture: Arabic username/content deleted cleanly with tombstone preserved and zero residual Arabic text in restored snapshot.
- **Risk & rollback plan:** Forward migration adds a new table only (non-destructive). If backup startup gating breaks an existing deployment env, operator supplies required env vars or sets explicit dev mode; rollback reverts the binary while leaving the additive `0004` table harmlessly intact.
- **Dependencies:** None (unblocks clean **F** integration check for I-14).

### A2 — SSRF Hardening

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/tools/src/ssrf.rs`
  - `crates/tools/tests/` *(new SSRF edge-case tests)*
- **Required Red tests:**
  - Positive: public HTTPS/HTTP host resolving to public IP passes guard.
  - Negative / Abuse: reject RFC1918 private ranges, loopback (`127.0.0.0/8`, `::1`), link-local / cloud metadata (`169.254.169.254`, `fe80::/10`), multicast/unspecified (`0.0.0.0`, `::`), IPv4-mapped IPv6 (`::ffff:127.0.0.1`), non-standard IP encodings (decimal/hex/octal), and redirect chains jumping from public → private/loopback (re-check **every** hop).
  - DNS failure / unresolvable host fails closed.
  - Arabic URL / IDN fixture handled safely without panic or bypass.
- **Risk & rollback plan:** Low risk; isolated to `crates/tools`. Could reject misconfigured local test URLs in dev (intended; tests should use mock transports, not real loopback bypasses). Rollback is a single PR revert.
- **Dependencies:** None. Parallel-safe with A1, A3, A5, A6.

### A3 — TOTP Removal, Forward Migration & Compensating Controls

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 2
  - PR 1: Storage forward migration (`0005_*` dropping/deprecating TOTP columns/state without editing `0001–0003`), backend compensating controls in `auth-perms` + `dashboard-api`, update test harnesses (`phase3_dashboard.rs`, `phase4_memory_api.rs`, `auth_and_matrix.rs`).
  - PR 2: Web UI cleanup (`App.tsx`, `types.ts`, `i18n.ts` — remove dead TOTP/lock state) + doc updates (`docs/PRD.md`, `docs/decisions/0003-storage-and-secrets.md`, `docs/runbook.md`, `docs/starter-prompt-phase-0-1.md`, plus new ADR documenting compensating controls).
- **Compensating controls (locked-in owner decision):**
  1. Password policy: **minimum 12 characters** + common-password blocklist check.
  2. **Step-up password re-entry** required for sensitive actions (secret access, permission changes, owner/admin mutations).
  3. **Optional Discord DM alert on new device / session login** (settings-driven).
- **Files to touch:**
  - `crates/storage/migrations/0005_remove_totp.sql` *(forward migration only)*
  - `crates/auth-perms/src/`
  - `crates/dashboard-api/src/`, `crates/dashboard-api/tests/{phase3_dashboard,phase4_memory_api,auth_and_matrix}.rs`
  - `web/src/App.tsx`, `web/src/types.ts`, `web/src/lib/i18n.ts`
  - `docs/PRD.md` (lines 162, 180, 232, 381, 583, 598), `docs/decisions/0003-storage-and-secrets.md:16`, `docs/runbook.md:15`, `docs/starter-prompt-phase-0-1.md:41`, `docs/decisions/0013-remove-totp-compensating-controls.md` *(new ADR)*
- **Required Red tests:**
  - Positive: account creation/password change accepts 12+ char strong password; step-up password check unlocks sensitive action; new-device login triggers DM alert when enabled.
  - Negative / Abuse: reject `< 12` char passwords, reject common passwords (case-insensitive / trimmed), reject sensitive action without fresh step-up password verification, reject stale/removed TOTP endpoints cleanly (404/410), confirm no dead lock state blocks login.
  - Arabic fixture: Arabic password/passphrase accepted if ≥ 12 Unicode chars and Arabic error messages render properly for weak password / step-up failure.
- **Risk & rollback plan:** Forward migration touches auth schema; test migration against a fixture populated by `0001–0003`. Because `docs/PRD.md` changes require owner visibility, PR 2 explicitly highlights all PRD line edits. Rollback requires restoring DB backup taken before migration if columns are dropped (prefer nullable deprecation first if zero-downtime rollback is desired—document choice in ADR 0013).
- **Dependencies:** Coordinates with **A4** / **A6** in `dashboard-api` (merge A3 PR 1 before A6 to avoid conflicts in auth routes).

### A4 — AuthZ Gaps & gRPC AuthN/AuthZ Design

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 2
  - PR 1: Dashboard HTTP AuthZ fixes (`/settings`, `/settings/{key}`, `/settings/{key}/history`, `send_as_bot` server scope, `create_password_reset` actor privilege check) + `AuthPermsService` / `LogsAuditService` contract tests.
  - PR 2: `service-api` gRPC authn/authz enforcement + TLS, timeouts, and message-size limits on gRPC clients/servers.
- **Design note — `service-api` gRPC authn/authz:**
  - All gRPC server adapters (`lib.rs`, `memory_contract.rs`, `voice_contract.rs`) must **fail closed** when caller identity metadata is missing or unverified.
  - Support two deployment modes without code changes:
    - *All-in-one*: direct in-process trait calls (no unauthenticated loopback socket exposed by default).
    - *Separate services*: mTLS or signed per-service bearer token verified in a Tonic interceptor, binding a typed `CallerIdentity { service_id, actor_id, guild_scope }` into request extensions before reaching any handler.
  - Configure client/server RPC timeouts, `max_decoding_message_size`, and `max_encoding_message_size` from settings.
- **Files to touch:**
  - `crates/dashboard-api/src/lib.rs` (and route tests)
  - `crates/auth-perms/src/`
  - `crates/service-api/src/{lib,memory_contract,voice_contract}.rs`
  - `crates/service-api/tests/contract.rs` *(add `AuthPermsService` & `LogsAuditService` tests)*
- **Required Red tests:**
  - Positive: authorized user accesses allowed settings/guild scope; verified gRPC caller invokes RPC within timeout and size cap.
  - Negative / Abuse: unauthorized user rejected (403) on `GET/PUT /settings`, `/settings/{key}`, `/settings/{key}/history`; user with permission in guild A rejected when calling `send_as_bot` for guild B; non-admin/lower-privilege actor rejected from `create_password_reset` for owner/higher-privilege account; unauthenticated gRPC call rejected (`UNAUTHENTICATED`); oversized gRPC payload rejected (`RESOURCE_EXHAUSTED`); slow peer times out (`DEADLINE_EXCEEDED`).
- **Risk & rollback plan:** Tightening AuthZ may break callers that relied on missing checks—audit dashboard UI permissions simultaneously (`G` covers `SettingsPage`/`MemoryPage` alignment). gRPC interceptor applies only to network transport; all-in-one mode remains unaffected if using in-process traits.
- **Dependencies:** Run PR 1 after **A3 PR 1** if modifying shared auth middleware; PR 2 is parallel-safe with **A2**, **A5**, **A6**.

### A5 — `start.sh` Supply-Chain Hardening

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `start.sh`
  - CI shell test (e.g., `.github/workflows/ci.yml` or dedicated script test harness)
- **Requirements:**
  - Pin exact release version (no `latest` floating fetch).
  - Verify SHA-256 checksum against pinned digest before executing binary.
  - Disable auto-update by default.
  - Fail closed (`set -euo pipefail`, exit non-zero on missing checksum, mismatch, HTTP error, or missing verification tool).
- **Required Red tests:**
  - Positive: valid pinned artifact matching SHA-256 starts cleanly.
  - Negative / Abuse: checksum mismatch aborts without executing binary; missing/empty SHA-256 aborts; simulated download failure aborts; auto-update flag ignored/off by default.
- **Risk & rollback plan:** Very low risk; binary upgrades become an intentional version+SHA bump in `start.sh`. Rollback reverts the single commit.
- **Dependencies:** None. Parallel-safe with all Rust/web tasks.

### A6 — Remove `session_token` from Web Login JSON

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/dashboard-api/src/lib.rs` (web login handler; add separate API-token route if non-browser clients require bearer tokens)
  - `crates/dashboard-api/tests/`
  - `web/src/lib/api.ts`, `web/src/components/AuthGate.tsx` *(confirm cookie + CSRF header flow only)*
- **Required Red tests:**
  - Positive: web login sets `HttpOnly; SameSite` session cookie and returns `csrf_token` (no `session_token` field in JSON body). Subsequent `/auth/me` and mutating calls succeed via cookie + CSRF header.
  - Negative / Abuse: assert `session_token` key is **absent** from web login JSON response; mutating request with cookie but missing/wrong CSRF header returns 403.
- **Risk & rollback plan:** Any legacy script reading `session_token` from the web login endpoint must switch to the dedicated API route or cookies. Low rollback cost.
- **Dependencies:** Merge after **A3 PR 1** (same auth handler area in `dashboard-api`).

### A7 — `ToolRegistry::execute` Guards & Confirmation Binding

- **Priority:** P0 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/tools/src/lib.rs` (and confirmation store/module)
  - `crates/settings/src/` (register `tools.dangerous.own_decision_mode`: `immediate` | `confirm`, default `immediate`)
  - `docs/PRD.md` *(only if wording adjustment is needed for locked-in decision #3)*
- **Requirements:**
  - `ToolRegistry::execute` enforces capability & enabled checks **internally** (never trusting caller pre-checks).
  - Confirmation tokens are cryptographically bound to `(bot_id, guild_id, requester_user_id)`, carry a TTL, and are **single-use**.
  - Initiative policy strictly controlled by `tools.dangerous.own_decision_mode` (`immediate` | `confirm`, default `immediate`).
- **Required Red tests:**
  - Positive: enabled tool with valid capability executes; confirmed dangerous action executes once when `(bot_id, guild_id, requester_user_id)` matches within TTL; `immediate` mode executes allowed initiative actions while `confirm` mode requires confirmation.
  - Negative / Abuse: disabled tool rejected inside `execute`; missing capability rejected even when caller bypasses pre-check; replayed confirmation token rejected; expired confirmation token rejected; token bound to guild A / user A / bot A rejected when presented with guild B / user B / bot B.
  - Arabic fixture: tool arguments containing Arabic text execute identically under confirmation binding without altering token hash/binding.
- **Risk & rollback plan:** Isolated to `tools` + one settings key. Default `immediate` preserves current initiative UX while making confirmation strictly opt-in/safe.
- **Dependencies:** Parallel-safe with **A2**, **A5**, **A6** (Wait: **A2** also touches `crates/tools/src/ssrf.rs`, so serialize A2 and A7 if touching `crates/tools` simultaneously or verify disjoint files).

### B — Prompt-Injection Hardening

- **Priority:** P1 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/orchestrator/src/lib.rs`
  - `crates/orchestrator/tests/`
- **Requirements (I-6, I-15):**
  - Keep fixed hard-rules layer strictly above persona in the `System` role.
  - Move all untrusted data (user messages, imported character cards, lore entries, web fetch output, learned content) **out of the `System` role**.
  - Wrap untrusted content in clearly delimited, length-limited blocks (escaping closing delimiters inside untrusted input).
- **Required Red tests:**
  - Positive: normal persona + Arabic conversation still builds valid prompt with hard rules first.
  - Negative / Abuse: payload attempting delimiter breakout or `"Ignore previous instructions"` inside user message, lore entry, character card, or web content never appears in the `System` role and cannot truncate/escape its delimited block; oversized untrusted block is truncated at the configured limit (UTF-8 / Arabic char boundary safe).
- **Risk & rollback plan:** Changes prompt assembly shape; verify token budget impact on Arabic samples. Single-PR revert if regressions appear.
- **Dependencies:** Parallel-safe with **C**, **E**, **F**.

### C — Gateway Resilience

- **Priority:** P1 | **Security-tagged:** No | **Est. PRs:** 1
- **Files to touch:**
  - `crates/discord-adapter/src/gateway.rs`
  - `crates/fleet/src/main.rs` *(per-bot worker lifecycle)*
- **Requirements:**
  - Per-bot gateway worker with heartbeat ACK tracking.
  - `RESUME` with sequence/session ID on transient disconnect.
  - Exponential backoff with jitter (no fixed-sleep hacks).
  - **Never drop `MESSAGE_DELETE` events** (backpressure/priority handling so I-2 purge obligations are preserved).
- **Required Red tests:**
  - Positive: heartbeat ACK resets liveness; disconnect with valid session triggers `RESUME` with last seq; `MESSAGE_DELETE` forwarded to purge handler even under heavy `MESSAGE_CREATE` load.
  - Negative: missed heartbeat ACK triggers reconnect with bounded backoff; invalid session falls back to fresh `IDENTIFY`; cancelled worker shuts down cleanly without orphaned task or swallowed `JoinError`.
  - Arabic fixture: Arabic `MESSAGE_CREATE` and matching `MESSAGE_DELETE` tombstone preserved intact.
- **Risk & rollback plan:** Touches live gateway loop; validate fully with offline mock WebSocket server in CI (no live Discord calls).
- **Dependencies:** Parallel-safe with **B**, **E**, **F**.

### D — Fail-Closed Guards

- **Priority:** P1 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/orchestrator/src/social.rs`
  - `crates/voice/src/lib.rs`
- **Requirements (I-8, I-11):**
  - Consolidate guard state under a single lock where split locks could race.
  - **Deny on lock poison** (fail closed)—never ignore poison errors or fall back to "allow".
- **Required Red tests:**
  - Positive: normal social turn cap/cooldown check and voice notice check pass under unpoisoned lock.
  - Negative / Abuse: poisoned lock causes **deny** (reject turn / refuse voice join/listen) and returns a typed error with context (no panic, no swallowed error).
- **Risk & rollback plan:** Minimal blast radius; isolated to `social.rs` and `voice/src/lib.rs`.
- **Dependencies:** Parallel-safe with **E**, **F**.

### E — Scheduler State Machine & Arabic Time

- **Priority:** P1 | **Security-tagged:** No | **Est. PRs:** 1
- **Files to touch:**
  - `crates/scheduler/src/lib.rs`
  - `crates/scheduler/src/arabic_time.rs`
- **Requirements:**
  - Explicit job state machine (`Pending` → `Running` → `Succeeded` / `RetryScheduled` / `DeadLetter` / `Cancelled`) with bounded retry and `RRULE` rescheduling.
  - Arabic adjacent-unit parsing (e.g., `"بعد ساعتين ونص"`, `"كل يوم الساعة ٩ الصبح"`).
  - DST and timezone transition handling.
- **Required Red tests:**
  - Positive: state transitions follow DAG; recurring `RRULE` job reschedules accurately; Arabic adjacent-unit expressions parse to expected durations/timestamps.
  - Negative: invalid state transition rejected; exhausted retries transition to `DeadLetter`; malformed Arabic time returns typed parse error; DST spring-forward/fall-back edge cases produce deterministic instants (no skipped/duplicated panic).
- **Risk & rollback plan:** Fully isolated in `crates/scheduler`; zero impact on currently wired services until Task **H**.
- **Dependencies:** Parallel-safe with **B**, **C**, **D**, **F**.

### F — Learning Isolation, Quarantine & Deletion

- **Priority:** P1 | **Security-tagged:** **Yes** (Security Auditor required) | **Est. PRs:** 1
- **Files to touch:**
  - `crates/learning/src/lib.rs`
- **Requirements (I-13, I-14, I-15):**
  - Strict `(bot_id, guild_id)` isolation on every read/write/query path.
  - Enforce **I-15 quarantine** on every ingestion and promotion path (instruction-like content quarantined; global lessons require ≥ 2 distinct people or trusted source).
  - Enforce **I-14 deletion**: `forget_user` removes/invalidates every derived lesson, style note, and proposal referencing deleted source data.
- **Required Red tests:**
  - Positive: two distinct users supporting a benign Arabic preference promote a guild-scoped lesson; bot A / guild A lessons stay invisible to bot A / guild B and bot B / guild A.
  - Negative / Abuse: single untrusted user cannot promote a global lesson; instruction-like injection (English and Arabic) is quarantined on **every** path (direct create, batch ingest, proposal promotion); `forget_user` invalidates all derived records whose provenance includes that user.
- **Risk & rollback plan:** Isolated to `crates/learning`. Verify `MemoryService::forget_me` integration (flagged in A1) so deletion spans both crates end-to-end.
- **Dependencies:** Parallel-safe with **B**, **C**, **E**.

### G — Medium Audit Findings & Critical `MemoryPage.tsx` Bug

> [!IMPORTANT]
> **Prominent Callout — Broken Production UI Mutation (`web/src/pages/MemoryPage.tsx:109,131,172`):**  
> `MemoryPage.tsx` calls `JSON.stringify(...)` before passing payloads into `apiRequest()`, which **already** calls `JSON.stringify`. All **3 Memory mutations** currently send double-encoded JSON strings and fail at runtime. Fix this in **G PR 3** with failing `web/tests/` coverage first.

- **Priority:** P1 | **Security-tagged:** **Yes** *(for secret redaction setup & CSRF negative tests)* | **Est. PRs:** 3
  - **PR 1 (Fleet / Storage / Dashboard Backend):**
    - `bootstrap-owner` race condition fix.
    - Transactional migrations runner.
    - Persona save error propagation (stop swallowing).
    - Settings write-through ordering (persist before in-memory update).
    - Startup alignment so hydrated `ops.profile` / `voice.enabled` are not silently overwritten in memory only.
    - Raw error redaction + `collect_secrets_to_redact` includes `FLEET_MASTER_KEY`, `FLEET_BACKUP_KEY`, `FLEET_GDRIVE_ACCESS_TOKEN` (`crates/fleet/src/main.rs:197-214`).
    - Fail-closed `set_secrets_to_redact` (`crates/fleet/src/main.rs:820-826`).
    - Unbounded `SELECT` queries → add `LIMIT` / pagination (`crates/storage/src/sqlite.rs`), unbounded maps capped, filter expired sessions in `list_sessions_for_account`, add `include_dm_content` in `list_user_conversations`.
    - Stop swallowing errors in `openapi_document()`, `build.rs` asset loading, `GrpcSettingsClient` enum coercion, and `main.rs` (`record_error`, `JoinError`).
    - Fix OpenAPI metadata drift & proto3 sentinel coercion notes.
  - **PR 2 (Dashboard Negative/Abuse Test Suite):**
    - CSRF & cookie-auth negative tests in `crates/dashboard-api/tests/`.
    - Unauthenticated route sweep covering all 59 routes.
    - Fix `phase8_hardening.rs` so return values are asserted (not discarded).
  - **PR 3 (Web UI Bug Fixes & `check.mjs`):**
    - Fix **double `JSON.stringify`** in `web/src/pages/MemoryPage.tsx:109,131,172`.
    - Fix `MemoryPage.tsx` tab permission mismatch (`canBackups`/`canIsolate` must not include `memory.review`) + add `guildId` input.
    - Fix `SettingsPage.tsx`: gate Revert button on `can_edit`, validate `Number(raw)` before submit, remove hardcoded global scope.
    - Fix swallowed fetch errors in `web/src/App.tsx` (`OverviewPage`, `/auth/status`).
    - Expand `web/scripts/check.mjs` rules (catch double `JSON.stringify` into `apiRequest`, empty `catch {}`, etc.).
- **Required Red tests:**
  - Backend: concurrent `bootstrap-owner` only succeeds once; migration failure rolls back cleanly; missing secret-redaction init aborts startup; `FLEET_MASTER_KEY`, `FLEET_BACKUP_KEY`, `FLEET_GDRIVE_ACCESS_TOKEN` are redacted in logs/errors; paginated `SELECT` enforces cap; expired sessions excluded; `include_dm_content=false` omits DMs; unauthenticated sweep rejects every protected route; CSRF mismatch rejects mutating routes.
  - Frontend: `MemoryPage` mutation sends single-encoded JSON object (not string-wrapped string); `memory.review`-only user cannot see/open Backups or Isolate tabs; non-editor cannot click Revert on `SettingsPage`; invalid numeric setting rejected client-side; `OverviewPage` and `/auth/status` surface error states.
- **Risk & rollback plan:** Split into 3 focused PRs so backend, tests, and frontend revert independently. Do not combine with structural splits (**I**).
- **Dependencies:** Merge after **A1**, **A3 PR 1**, **A4**, and **A6** to minimize merge conflicts in `fleet/src/main.rs`, `storage/src/sqlite.rs`, and `dashboard-api/src/lib.rs`.

### H — No Half-Alive Code & Real Health Checks

- **Priority:** P2 | **Security-tagged:** No | **Est. PRs:** 1–2
- **Files to touch:**
  - `crates/fleet/src/main.rs`
  - `proto/fleet/*` *(only where contract disposition requires updates)*
  - `docs/decisions/0001-service-transport-and-proto-layout.md` *(reconcile 9/15 stub proto drift)*
- **Decision Table — 5 Completely Unwired Stubs (Owner confirms at gate):**

| Service | Current State | Recommended Phase 2 Disposition | Notes |
| --- | --- | --- | --- |
| `tools` | Unwired stub; `HealthCheck`-only proto | **Wire in-process** (after A2 + A7) | Core agent capability; guarded by SSRF + `ToolRegistry::execute`. |
| `scheduler` | Unwired stub; `HealthCheck`-only proto | **Wire in-process** (after E) | Needed for PRD §4.1 renewal reminder (`ops.renewal_reminder`) & reminders. |
| `learning` | Unwired stub; `HealthCheck`-only proto | **Wire in-process** (after F) or gate behind `learning.enabled=false` | Must honor I-13–I-15; verify `MemoryService::forget_me` calls `LearningService::forget_user`. |
| `voice` | Unwired stub; `int32` PCM proto | **Keep feature-gated / explicitly `disabled`** on `lite` profile | Matches PRD §4.1 (`lite` disables voice by default). Report `Disabled`, never fake `Healthy`. |
| `media` | Unwired stub; `HealthCheck`-only proto | **Keep explicitly `disabled` stub module** | PRD §1 non-goal (module stub only, §7.9). Report `Disabled`, never fake `Healthy`. |

- **Real health checks for the 5 currently wired `stub_backend()` services:**
  - Replace `stub_backend()` on `discord-adapter`, `orchestrator`, `llm-router`, `persona`, and `dashboard-api` with honest readiness probes (e.g., `discord-adapter` reports `Degraded` / `Disconnected` while `LiveDiscordPort::next_event` is unimplemented or disconnected, until Task **C** lands).
- **Required Red tests:**
  - Positive: `/healthz` reports `Healthy` only when backed by real passing probes; disabled optional services (`voice`, `media`) report `Disabled` explicitly.
  - Negative: failing dependency check flips `/healthz` / `/metrics` readiness to `Unhealthy`/`Degraded` (no false-positive 200 OK).
- **Risk & rollback plan:** Honest health checks may cause monitoring/host health probes to notice previously hidden degradation—that is the intended root-cause fix. Coordinate rollout with Task **C** so `discord-adapter` reports healthy once live events work.
- **Dependencies:** Runs after **C**, **E**, **F**, **G** (and **A2**/**A7** for `tools`).

### I — Structural Module Splits (Zero Behavior Change)

- **Priority:** P2 | **Security-tagged:** No | **Est. PRs:** 3 (one crate per PR)
  - PR 1: Split `crates/dashboard-api/src/lib.rs` into cohesive submodules (`auth`, `settings`, `memory`, `bots`, `personas`, `logs`, `openapi`, etc.).
  - PR 2: Split `crates/storage/src/sqlite.rs` into cohesive submodules (`migrations`, `accounts`, `sessions`, `memory`, `backups`, `personas`, `settings`, `audit`).
  - PR 3: Split `crates/memory/src/lib.rs` into cohesive submodules (`profile`, `conversations`, `forget`, `backup`, `restore`).
- **Constraints:** **Zero behavior change.** Pure file/module reorganization with identical public APIs, covered by all existing tests + new tests from Tasks A–G.
- **Risk & rollback plan:** Purely structural; easy to review via moved-code diffs and easy to revert per crate. Do **not** interleave feature/bug fixes in these PRs.
- **Dependencies:** Execute **after** **G** (and A-series changes to those 3 files) so splits never collide with security fixes. Parallel-safe with **J**.

### J — Frontend Tests & Arabic `i18n.ts` Cleanup

- **Priority:** P2 | **Security-tagged:** No | **Est. PRs:** 2
  - PR 1: `web/tests/` unit & component tests for `api.ts`, auth flow (cookie + CSRF, no `session_token`), permission visibility (`SettingsPage`, `MemoryPage`), and Arabic RTL rendering.
  - PR 2: Clean up hardcoded English strings bypassing `web/src/lib/i18n.ts` in Arabic RTL mode (plus minor `0008` doc fix: `normalize_for_match` → `normalize_for_matching`).
- **Required Red tests:**
  - `api.ts`: single JSON serialization, CSRF header attachment, typed error propagation on 4xx/5xx.
  - Auth flow: login/me/logout without `session_token` in JSON; error banner rendered on failed `/auth/status`.
  - Permission visibility: edit/revert/tab controls hidden or disabled accurately per permission set.
  - RTL rendering: Arabic strings render with `dir="rtl"` and zero leaked hardcoded English UI labels on covered pages.
- **Risk & rollback plan:** Test-only (PR 1) and UI text cleanup (PR 2). Zero backend impact.
- **Dependencies:** Run after **A3 PR 2** and **G PR 3** so tests assert the final TOTP-free UI and fixed `MemoryPage.tsx`. Parallel-safe with **H** and **I**.

---

## 4. Sequencing Waves & Total PR Estimate

Total estimated PRs: **24–25 small PRs** across **5 sequential waves**. PRs inside the same wave touch **different crates** and may run in parallel; never parallelize two PRs modifying the same crate.

### Wave 0 — Owner Gate (Current Step)
- Owner reviews and approves this plan (`docs/plans/phase-2.md`), confirming service dispositions in **H** and PRD edits needed for **A3** / **A7**.

### Wave 1 — P0 Security Foundations (10 PRs)
- **Track 1 (storage / memory / fleet):** **A1** (2 PRs: `memory`/`storage` tombstones, then `fleet` fail-closed backup cipher/drive).
- **Track 2 (tools):** **A2** (1 PR: SSRF) → **A7** (1 PR: `ToolRegistry::execute` + confirmation binding).
- **Track 3 (auth / dashboard-api / docs):** **A3 PR 1** (migration + backend compensating controls) → **A3 PR 2** (web + docs/PRD) and **A6** (remove `session_token` from web login JSON) → **A4 PR 1** (HTTP AuthZ + contract tests).
- **Track 4 (service-api):** **A4 PR 2** (gRPC authn/authz interceptor, TLS, timeouts, size limits).
- **Track 5 (supply chain):** **A5** (1 PR: `start.sh` SHA-256 pinning, fail closed).

### Wave 2 — P1 Core Resilience & Invariants (5 PRs, parallel by crate)
- **B** (1 PR: `orchestrator` prompt-injection hardening)
- **C** (1 PR: `discord-adapter` + `fleet` gateway resilience)
- **D** (1 PR: `orchestrator/src/social.rs` + `voice` fail-closed lock guards) *(serialize with **B** since both touch `orchestrator`)*
- **E** (1 PR: `scheduler` state machine + Arabic time)
- **F** (1 PR: `learning` isolation, I-15 quarantine, I-14 deletion)

### Wave 3 — P1 Medium Audit Closure & Broken UI Mutations (3 PRs)
- **G PR 1** (backend medium fixes, redaction completeness, fail-closed redaction, bounded `SELECT`s)
- **G PR 2** (`dashboard-api` CSRF/unauth sweep negative tests, `phase8_hardening.rs` assertions)
- **G PR 3** (`MemoryPage.tsx` double-JSON fix, `SettingsPage.tsx`, `App.tsx`, `check.mjs`)

### Wave 4 — P2 Wiring Honesty, Structural Splits & Frontend Tests (6–7 PRs)
- **H** (1–2 PRs: service disposition + honest `/healthz` & `/metrics` replacing `stub_backend()`, align `0001` ADR)
- **I** (3 PRs: split `dashboard-api/src/lib.rs`, `storage/src/sqlite.rs`, `memory/src/lib.rs` — zero behavior change)
- **J** (2 PRs: `web/tests/` suite + `i18n.ts` hardcoded English cleanup + `0008` `normalize_for_matching` doc fix)

---

## 5. Exit Criteria for Phase 2

Phase 2 is complete when:

1. All 24–25 PRs are merged to `main` on green CI (`fmt`, `clippy -D warnings`, `test --locked`, `cargo deny`, `cargo audit`, `gitleaks`, `quality-bar`, and web checks).
2. Every security-tagged task (**A1–A7, B, D, F, G**) has independent **Security Auditor** sign-off and **Reviewer != Implementer** approval.
3. Zero High-severity findings remain open from Step 1; all Medium findings are closed or explicitly deferred via owner-approved ADR/issue.
4. `/healthz` and `/metrics` report honest service states with zero false-positive `stub_backend()` readiness.
5. `docs/PRD.md`, `docs/runbook.md`, and `docs/decisions/*` match implemented reality (no TOTP doc conflicts, accurate proto/ADR status).
