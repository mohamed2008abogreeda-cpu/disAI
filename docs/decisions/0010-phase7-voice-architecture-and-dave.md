# ADR 0010 — Phase 7 Voice Architecture and DAVE Protocol Verification

## Status
Accepted (2026-12-22)

## Context
PRD section 7.8 requires a `full`-profile `voice` service with:
- Discord E2EE voice (DAVE) verification (`[VERIFY]`),
- one connection per bot per server and auto-leave on empty room,
- mandatory text + spoken notices, `/deaf-me`, optional explicit consent, and **zero raw audio persistence** (I-8),
- VAD, Arabic-normalized pre-filter, model decision gate with daily cap, ignoring other bots' audio,
- TTS fallback chain and per-persona Voice Studio config,
- splittable gRPC deployment (`fleet.voice.v1`) verified by identical contract tests.

## Decision
1. Keep native C audio codecs (Opus/FFmpeg/libdave) out of the default static `x86_64-unknown-linux-musl` build so CI and `lite` Free-tier deployments stay lean and free of AGPL/GPL native deps.
2. Implement the complete domain logic, consent/I-8 enforcement, VAD, Arabic pre-filter, daily cap, TTS fallback, Voice Studio validation, and dual-transport contract (`InProcessVoiceClient` + `GrpcVoiceClient` / `GrpcVoiceServer`) in `crates/voice` and `crates/service-api`.
3. Track the live Discord DAVE E2EE smoke test (with `songbird` pinned to a DAVE-capable release and a test bot token) via `DaveProtocolCapability.live_smoke_test_pending` and `docs/open-questions.md`.
