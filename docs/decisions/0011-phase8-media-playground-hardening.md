# ADR 0011 — Phase 8 Media Stub, Playground, and Hardening

## Status
Accepted (2026-12-22)

## Summary
- `crates/media` exposes the extensible `MediaGenerator` trait and `MediaRegistry` shipping **empty** by default; `generate_image` returns `"no provider configured"` and blocks real-person likeness requests.
- `crates/llm-router::playground` adds side-by-side multi-model comparison with persona context, latency/token/quota estimates, mandatory pre-run warning, and daily cap enforcement.
- `crates/tools::youtube` adds the heavy `analyze_youtube` tool **off by default** with strict HTTPS YouTube host validation.
- Hardening tests cover malformed, null-byte, bidi, and oversized inputs across the Arabic normalizer and URL validator.
- `docs/runbook.md` documents first-run setup, Free-plan renewal, encrypted backup restoration, token rotation, and splitting services from all-in-one to gRPC mode.
