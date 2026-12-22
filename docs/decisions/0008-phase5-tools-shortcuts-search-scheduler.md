# 0008 — Phase 5: Tools, Shortcuts, Web Search, SSRF Guard, Alerts, and Reminders

- **Status:** Accepted
- **Date:** 2026-12-22

## Context
Phase 5 requires delivering the `tools` and `scheduler` modules from PRD v0.2 (`7.6`, `7.7`, `12` Phase 5) while keeping the static musl binary lightweight and keeping all external network/Discord interactions behind testable ports.

## Decisions
1. **Zero new external crates:** Reuse workspace dependencies (`jiff` with bundled IANA tzdb, `arabic-text`, `async-trait`, `serde_json`, `thiserror`, `tokio`, `uuid`) so license/audit and musl builds remain unchanged.
2. **SSRF guard (`crates/tools/src/ssrf.rs`):** Validate scheme (`http`/`https`), host literal (`localhost`, `.local`, `.internal`, decimal/hex IPv4), all resolved DNS IPs (RFC 1918, loopback, link-local, CGNAT, unspecified, multicast, IPv6 unique-local/link-local, IPv4-mapped IPv6), and **every redirect hop** before following.
3. **I-1 authorization always first (`crates/tools/src/policy.rs`):** Even if the model sets `initiative = own_decision`, a human caller lacking the tool's required Discord permission is immediately denied and logged.
4. **Alerts & Shortcuts & MCP:**
   - Alerts burst-collapse per guild and deliver DM → hidden admin channel → dashboard notification fallback.
   - Shortcuts use `arabic_text::normalize_for_match` and force `enabled = false` for imported dangerous tools.
   - MCP servers ship disabled and export `ToolCategory::Mcp` / `ToolRisk::Medium` tools only when explicitly enabled.
5. **Reminders (`crates/scheduler`):** Store UTC instants plus IANA timezone names (never fixed offsets) and optional RFC 5545 `RRULE`, handling DST transitions cleanly via `jiff`. Third-party DM reminders are forbidden; misfires include a late note.
