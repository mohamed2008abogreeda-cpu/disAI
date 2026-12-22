# 0009 — Phase 6: Social Behaviour Guard Rails & Utilities

- **Status:** Accepted
- **Date:** 2026-12-22

## Context
Phase 6 introduces spontaneous bot-to-bot conversations, proactive DMs, new-member greetings, opt-in roast mode, and small toggleable utility commands while protecting LLM quotas and user consent (PRD v0.2 §7.2, §7.5, §12 Phase 6).

## Decisions
1. **Bot-to-bot guard (`crates/orchestrator/src/social.rs`):** Runs a cheap Arabic-normalized relevance check before any LLM call, enforces consecutive chain cap (default 6), per-bot channel cooldown (default 8 s), per-guild daily budget (default 100), human-message chain reset, and sticky `/stop` channel kill switch.
2. **Consent-first proactive DMs & roast mode:** Both default to off and require explicit user opt-in; proactive DMs enforce a daily cap and always include a stop action/button; `/stop` ends roast mode immediately.
3. **New-member greeting & utilities:** Greetings default to off until enabled with a target channel; dice and role-play actions are toggleable pure functions requiring zero extra crates.
