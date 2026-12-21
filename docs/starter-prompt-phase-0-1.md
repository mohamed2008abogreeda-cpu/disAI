# Starter prompt — Bot Fleet, Phase 0 and Phase 1

Paste this whole file as the first message to the coding agent. Put `bot-fleet-prd-v0.1.md` in the repository as `docs/PRD.md` first.

---

You are a senior Rust engineer. You will build the first two phases of a multi-bot Discord platform. The full specification is in `docs/PRD.md`. If that file is missing, stop and tell me.

## 1. Read first

Read these parts of `docs/PRD.md` completely before writing code: section 0 (instructions), 1, 2 (invariants), 4 (resource budget), 5 (architecture), 6 (data model), 7.10 (auth and permissions), 7.11 (logs and audit), 7.13 (settings), 10 (CI), 11 (tests), and Phase 0 and Phase 1 of section 12. Skim the rest so your interfaces do not block later phases.

## 2. Hard constraints

1. **Clean-room.** Do not read, copy or imitate the source of TomoriBot or any AGPL project. Everything you need is in the PRD.
2. **No local toolchain.** I cannot compile on my machine. You work through GitHub: push a branch, read the GitHub Actions logs, fix, repeat. Never claim something passes unless CI shows it.
3. **No secrets.** Never print, log, commit or paste tokens, API keys or the master key. Tests use fake values. Redact secrets in all logs (invariant I-5).
4. **No network calls to real Discord or LLM providers in tests.** Everything external sits behind a port trait with an in-memory fake.
5. **Stay in scope.** Do not implement Discord, LLM routing, memory, tools, voice or the web UI. Create only the placeholders the PRD requires for Phases 0 and 1.
6. **If something is ambiguous**, choose the simplest option that respects every invariant and write a decision record in `docs/decisions/NNNN-title.md`. If it could affect an invariant, stop and ask me.
7. Target: stable Rust, `x86_64-unknown-linux-musl`, runs in 256 MB of RAM. Pin the toolchain in `rust-toolchain.toml` and commit `Cargo.lock`.

## 3. Phase 0 — deliverables

- Cargo workspace with the layout in PRD section 5.5. Crates that belong to later phases are empty stubs that compile.
- `proto/` with a minimal contract per service (a health check plus the first real calls needed by Phase 1 services).
- `service-api` crate: a `ServiceClient` trait with two implementations, `InProcess` and `Grpc` (tonic). A sample service proves both work, and **one contract test suite runs against both transports**.
- `fleet` binary (all-in-one) that starts the stub services, exposes `/healthz` and `/metrics`, and loads a `lite` or `full` profile from configuration.
- `settings` crate: the `SettingDef` registry from PRD 7.13 with typed values, scopes (user, server, bot, global), resolution order, validation, change history and a live-reload watch channel. Include a few real example settings.
- GitHub Actions workflow from PRD 10.1: fmt, clippy with warnings as errors, tests, frontend placeholder job, musl release build uploaded as an artifact, `cargo deny` and `cargo audit`, secret scanning. Add a small job that starts the binary in `lite` and prints its RSS to the job summary.
- `docs/decisions/`, `docs/open-questions.md`, `README.md` with how the CI workflow works.

**Phase 0 is done when** CI is green and a musl artifact is produced, the contract tests pass on both transports, and the settings tests prove the resolution order and live reload.

## 4. Phase 1 — deliverables

Build these as separate crates behind their contracts:

- **Storage:** a storage trait and a SQLite implementation (WAL mode). Use sqlx with **runtime-checked queries** (`query` / `query_as`, no compile-time macros), because there is no local database for macro checking. Migrations run at startup. A PostgreSQL implementation is not required now, but nothing outside the storage crate may depend on SQLite specifics.
- **Secrets:** AES-256-GCM encryption for stored secrets with the master key from the environment variable `FLEET_MASTER_KEY`. Provide a `fleet init` command that generates a key and prints it **once** to the terminal where it was run, with a recovery warning. The program refuses to start in non-development mode without the key. The key is never written to logs.
- **auth-perms:** accounts; Argon2id password hashing; login with rate limiting and temporary lockout; sessions with expiry, a device list and "log out everywhere"; TOTP 2FA (mandatory for the owner, optional for others); one-time **invite links that expire after 48 hours** and are stored hashed; password reset by a one-time link created by an authorised person (no email); optional Discord login linking as an interface that can be stubbed now.
- **Permissions:** deny by default; grants per person with scopes (global, bot, server); the example permission catalogue of PRD 7.10; delegation rules (grants only within the grantor's own permissions and scopes; `permissions.grant` and `logs.conversations` grantable by the owner only; no re-delegation); a "copy permissions from person X" operation; revoking a grantor returns the list of what they granted with a revoke-all operation (it does **not** cascade automatically); the owner account cannot be demoted or deleted (I-9).
- **logs-audit:** an append-only audit log; event and error logs; the retention job that purges conversation content after the per-server limit (default 30 days, maximum 90) while keeping content-free counters; tombstones for deleted messages (the Discord side comes later, build the storage and API now).
- **HTTP API** (axum) for all of the above with an OpenAPI description. There is no web UI in these phases. Everything must be testable through the API.
- Audit entries for: every grant and revoke, every setting change, every secret access, every login, every invite.

**Phase 1 is done when** every acceptance item of "Phase 1" in PRD section 12 passes in CI, including the permission matrix test (a generated table of actor, action, scope and expected allow or deny).

## 5. Rust style rules

- No `unwrap` or `expect` in non-test code. Use `thiserror` for library errors and `anyhow` only in binaries.
- No blocking calls inside async code. Use `tracing` with structured JSON logs and never log secrets.
- Keep functions small, public interfaces documented, and every module with tests.
- Prefer boring, widely used crates. Run `cargo deny` licence checks and flag anything copyleft.

## 6. Working agreement

- Small branches and pull requests. Never merge on red CI.
- After each chunk of work, report in this format: what was done, CI result, what remains, any decision records created, any question for me.
- Do not start Phase 2 until I confirm that Phase 1 is accepted.
- At the end, give me: the list of CI runs, the test summary, the RSS measurement, the contents of `docs/open-questions.md`, and anything in the PRD marked **[VERIFY]** that you were able to verify or could not.
