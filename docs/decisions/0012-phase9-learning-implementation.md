# ADR 0012 — Phase 9 Bounded Learning Implementation

## Status
Accepted (2026-12-22)

## Summary
- Implements `crates/learning` per PRD v0.2 section 7.14 and invariants **I-13**, **I-14**, and **I-15**:
  - **I-13 (bounded):** `check_target_allowed` rejects `hard_rules`, `permissions`, `provider_keys`, `secrets`, `tool_enablement`, `dangerous_setting`, and `code`; learning cannot approve/enable a dangerous tool proposal.
  - **I-14 (provenance & deletion):** `forget_user` and `isolate_guild` purge derived style notes and proposals, strip matching `SourceRef`s from lessons, demote active lessons to `pending` when support drops below threshold (delete outright when empty), and mark `backup_purge_queued = true`.
  - **I-15 (anti-poisoning):** `min_distinct_supporters` is clamped to `>= 2`; instruction-like text (English & Arabic) is quarantined with an alert; style notes reject inferred sensitive traits.
- Reflection jobs respect daily caps and skip automatically when remaining provider quota is below threshold.
