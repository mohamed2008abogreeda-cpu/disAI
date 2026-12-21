# Bot Fleet (`disAI`)

Multi-bot AI Discord platform built in Rust with a modular service architecture (`all-in-one` mode for low-memory hosts and `split` gRPC mode for scaling).

Full specification: [docs/PRD.md](docs/PRD.md)  
Binding quality bar: [docs/ENGINEERING.md](docs/ENGINEERING.md)

## Repository Layout

```text
/proto                 Protobuf service contracts (fleet.*.v1)
/crates
  /core-types          Shared IDs, scopes, health types, secret redaction (I-5)
  /service-api         ServiceClient/SettingsClient traits + InProcess & gRPC transports
  /settings            Typed settings registry, hierarchical resolution, live reload
  /fleet               All-in-one host binary (/healthz, /metrics, lite/full profiles)
  /<service>           Service crates (Phase 0 stubs for Phase 1+ services)
/web                   Dashboard frontend placeholder (React/TS/Vite in Phase 3)
/docs                  PRD, decision records (ADRs), and open questions
/.github/workflows     GitHub Actions CI pipeline
```

## How CI Works (`.github/workflows/ci.yml`)

Because development runs without a local Rust toolchain, every build, lint, test, security check, and static `x86_64-unknown-linux-musl` release build runs in GitHub Actions on pull requests and pushes to `main`:

1. **Rustfmt (`fmt`):** `cargo fmt --all -- --check`
2. **Clippy (`clippy`):** `cargo clippy --workspace --all-targets -- -D warnings`
3. **Workspace Tests (`test`):** `cargo test --workspace` (includes `service-api` dual-transport contract tests, `settings` resolution/live-reload tests, and `fleet` HTTP endpoint tests)
4. **Frontend Placeholder (`frontend`):** runs lint, typecheck, unit test, and build checks in `web/`
5. **Security & Licenses (`security`):** `cargo deny check` (enforcing non-copyleft licenses via `deny.toml`), `cargo audit`, and `gitleaks` secret scanning
6. **Musl Release Build (`build-musl`):** compiles static `x86_64-unknown-linux-musl` `fleet` binary, strips symbols, and uploads the `fleet-linux-musl` artifact
7. **RSS Gate (`rss-gate`):** boots the built `fleet` binary in `--profile lite`, verifies `/healthz` and `/metrics`, reports idle RSS to the job summary, and asserts RSS < 150 MB.
