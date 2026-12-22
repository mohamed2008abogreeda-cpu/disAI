# 0005 — Phase 2 core chat architecture

- **Status:** Accepted
- **Date:** 2026-12-22

## Context

Phase 2 requires:
- Running multiple bots in one process where stopping or restarting one never affects another.
- An OpenAI-compatible LLM adapter with `429` `Retry-After` handling, fallback chains, quota ceilings, and a fair queue preventing bot starvation.
- Cheap pre-filtering in `orchestrator` so unaddressed messages make zero model calls and are not stored (I-12).
- Immutable hard rules placed strictly before persona, lore, reserved v0.2 `style_notes` / `learned_lessons` untrusted-data blocks (I-6, I-15), recent window, and memories, with Arabic token-budget enforcement (PRD 8.5).
- Deleting a Discord message purges stored conversation content and leaves a tombstone (I-2).
- Arabic normalization (PRD 8.2 / Appendix A.1) and dialect detection/echo across Appendix A.3 fixtures.

## Decision

1. **Pure `crates/arabic-text` crate (zero dependencies).** Centralizes diacritics/tatweel removal, non-destructive Arabic-Indic/Persian digit conversion, matching normalization (alef, `ى→ي`, `ة→ه`, hamza seats, Latin case-fold), light prefix stripping, optional Arabizi transliteration hint, conservative Arabic-aware token estimation, and deterministic dialect hint detection.
2. **Typed ports for external services.**
   - `DiscordPort` in `crates/discord-adapter` with `BotSupervisor` (one isolated `tokio` task + stop `watch` channel per bot) and `InMemoryDiscordFake`. Live `serenity` gateway wiring is deferred until a test bot token is available for smoke testing (PRD section 2 constraint 4: no real Discord calls in CI).
   - `LlmProvider` in `crates/llm-router` with `OpenAiCompatProvider` (`reqwest` with `rustls-tls`, `json`, no default OpenSSL dependency) tested against a local `axum` fake OpenAI-compatible server.
   - Injectable `Clock` traits in `llm-router` and `orchestrator` so cooldowns, quota windows, and active conversation windows are tested deterministically with zero sleeps.
3. **Hard-rules & untrusted-data prompt layering.** `persona::HARD_RULES_LAYER` is an immutable constant always emitted as the first system message. Persona text, lore parts, speaker style notes, and learned lessons (PRD v0.2 I-15 slots) are emitted below it and explicitly delimited as untrusted data; token-budget trimming drops lower-priority layers only and never touches `HARD_RULES_LAYER`.
4. **Secret redaction before egress and storage (I-5).** API keys use `core_types::RedactedString`; every outbound bot reply passes through `redact_secrets` before delivery to `DiscordPort` or persistence in `LogsAuditService`.
5. **Conservative token estimator.** `arabic_text::estimate_tokens` uses a deterministic Arabic-aware heuristic (~2 chars/token Arabic, ~4 chars/token ASCII) until live provider tokenizer calibration is added in Phase 8.

## Consequences

- Zero network calls to real Discord or LLM APIs in CI.
- Minimal memory footprint in `lite` profile (no unnecessary gateway caches or OpenSSL C library).
- Clean extension seams for Phase 3 (live dashboard controls), Phase 4 (memory recall & I-14 deletion hook), Phase 5 (tools), and Phase 9 (learning).
