# 0006 — Phase 3 dashboard architecture

- **Status:** Accepted
- **Date:** 2026-12-22

## Context

Phase 3 delivers the embedded React/TypeScript/Vite dashboard (Arabic RTL first, English LTR toggle, dark/light themes) backed by live bot lifecycle control, live model-chain hot-swap, versioned persona editing with diff/restore and audited `send-as-bot`, chat-style conversation logs audited on every content view, and registry-generated settings with revert support.

## Decision

1. **Zero-extra-crate static embedding (`crates/dashboard-api/build.rs` + `static_ui.rs`).**
   - `build.rs` scans `web/dist` when present and generates a sorted static table using `include_bytes!`, keeping the release binary free of external asset-bundling dependencies and license overhead.
   - Requests under `/api/` always return JSON `404` on unknown routes rather than falling back to `index.html`.
   - CI builds `web/dist` in the `frontend` job, uploads it as an artifact, and passes it into `build-musl` so the released static `fleet` binary embeds the real UI and the RSS gate measures it directly.
2. **In-process `BotFleetController` on `ApiState`.**
   - Avoids global mutable state (`ENGINEERING.md` rule 2) by injecting `BotSupervisor`, `PersonaRegistry`, `LlmRouter`, `DiscordPort`, and `LogsAuditService` through `ApiState::bots`.
   - Enforces one fixed persona ID per bot, append-only persona version history (restore appends a new version), secret redaction on `send-as-bot` (I-5), and mandatory audit records on every bot lifecycle action, chain change, persona edit/restore, and `send-as-bot` message.
3. **Server-owner audit visibility & Arabic-normalized log search.**
   - `GET /api/v1/audit?target=<guild_id>` permits server owners holding server-scoped `logs.conversations` or `logs.stats` to inspect `logs.conversations.view` events for their server.
   - Conversation log filtering uses `arabic_text::normalize_for_matching` after calling `LogsAuditService::view_conversations`, guaranteeing every view generates an audit entry even when filtered results are empty.
4. **Pure frontend modules tested with `node --test`.**
   - No external CDN assets or fonts (strict `Content-Security-Policy: default-src 'self'`).
   - CSS logical properties (`margin-inline`, `padding-inline`, `border-inline-start`) ensure clean RTL/LTR flipping.
   - Pure `permissions.ts` and `i18n.ts` modules are tested directly via Node 22 native test runner without browser overhead.

## Consequences

- `fleet` remains a single self-contained static binary with the full React dashboard embedded and strict CSP enabled.
- Live `serenity` Discord gateway wiring and persistent bot/persona storage remain cleanly separated behind ports for the next integration step (documented in the PR shortcut report).
