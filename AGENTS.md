# AGENTS.md — Binding Governance for All AI Agents

> **Scope:** These rules are **binding** for every AI agent and every future session working in this repository. They are enforced through code review, PR checks, and `.github/workflows/ci.yml`.

## 1. Sources of Truth & Authority Order

Read these documents before making changes:

- [`docs/PRD.md`](docs/PRD.md) — single source of truth for product requirements and invariants.
- [`docs/ENGINEERING.md`](docs/ENGINEERING.md) — binding engineering quality bar and CI enforcement rules.

When sources conflict, follow this strict authority order:

1. **Owner Master Prompt**
2. **`docs/PRD.md`**
3. **`docs/ENGINEERING.md`**
4. **Existing code**

If a conflict affects an invariant or requirement, stop and escalate to the owner rather than guessing.

## 2. Environment Rules

- **No local Rust toolchain builds:** do NOT install toolchains/dependencies locally and do NOT run `cargo build` or `cargo test` locally (Windows environment, no MSVC/`link.exe`, limited internet quota). All compilation, clippy, test, security, and musl builds run on GitHub Actions CI.
- **GitHub PR workflow only:** work on a feature/chore branch, push to `origin`, and open a pull request against `main`.
- **Never push directly to `main`.**
- **Never merge on red CI** and never merge without required review approval.
- **Never commit secrets** (tokens, keys, passwords, `.env` files, credentials).
- **No live external calls in tests:** tests must run offline without Discord, live APIs, or external networks.
- **Stay inside the repository:** never modify files outside `E:\dicAI`.

## 3. Anti-Patching & Root-Cause Fix Rules

Fix root causes. Patches and workarounds are rejected:

- Never weaken, skip, ignore, or delete tests to make CI pass.
- Never add undocumented `#[allow(...)]` (must have a preceding comment linking `docs/decisions/`), and never add untracked `TODO`/`FIXME` (must include `#<issue>`). No `HACK`, `todo!`, or `unimplemented!`.
- Never swallow errors (no ignored `Result`, empty catch blocks, or silent fallbacks). No `unwrap`/`expect`/`panic!` in non-test code.
- Never use `sleep`, arbitrary retries, or bigger-buffer hacks to hide races or bugs.
- Never special-case test inputs in production code.
- Never introduce fail-open security paths; security checks must fail closed.
- Never add `.clone()`, `Arc<Mutex<...>>`, or `unsafe` just to appease the compiler without solving ownership/design properly.
- Fix sibling defects discovered while fixing a root cause (or report and track them explicitly if truly out of scope).
- Never leave dead code, commented-out code, or "temporary" scaffolding for later.
- If blocked, stop and report the blocker instead of working around it.

## 4. Agent Team Roles & Independence

| Role | Responsibility |
| --- | --- |
| **Lead** | Coordinates tasks, enforces authority order, handles escalations, and gates merges. |
| **Test Engineer** | Writes failing tests (Red commit) that encode requirements, failure cases, and Arabic fixtures where relevant. |
| **Implementer** | Implements minimal, root-cause fixes (Green fix) with clean design and zero warnings. |
| **Reviewer** | Performs adversarial review using Appendix B and verifies no patching or shortcuts. |
| **Security Auditor** | Audits security boundaries, invariants, auth/session controls, supply chain, and fail-closed behaviour. |
| **CI Doctor** | Diagnoses CI failures from logs and proposes root-cause fixes (never weakens CI checks). |
| **Doc Keeper** | Maintains governance docs (`AGENTS.md`, `docs/PRD.md`, `docs/ENGINEERING.md`, `docs/decisions/`), lockfile/CI parity, and PR documentation. |

**Independence rule:** `Reviewer != Implementer`. An agent must never approve its own implementation. If a task is rejected **3 times** in review, stop iterating and escalate to the Lead / Owner.

## 5. Task Lifecycle

Every code change follows this lifecycle:

1. **Task card** — clearly scoped task with requirement/invariant references and acceptance criteria.
2. **Red commit** — failing test(s) committed first demonstrating the missing behaviour or bug.
3. **Green fix** — root-cause implementation making the tests pass cleanly with no regressions.
4. **Adversarial review with Appendix B** — independent reviewer checks correctness, root-cause fix, anti-patching rules, invariants, and edge cases.
5. **Shortcuts and compromises report** — every PR MUST include a `## Shortcuts and compromises` section listing any non-ideal choice, why it was made, and the proper fix (or `None` honestly).
6. **Merge on green CI + approval** — only after all CI checks are green and required review approves.

*(Note: Pure setup/governance tasks with no production code bug—such as Step 0—follow the PR and shortcut-report rules; Red-Green applies starting at implementation tasks A–J.)*

## 6. Locked-In Owner Decisions

1. **No OTP/TOTP:** OTP/TOTP is removed from scope. The removal plan is tracked as task **A3** with compensating controls and a forward database migration (never edit applied migrations).
2. **Reproducible Rust builds:** `Cargo.lock` is committed, CI runs with `--locked`, and `rust-toolchain.toml` is pinned (`1.92.0`, `rustfmt`, `clippy`, `x86_64-unknown-linux-musl`).
3. **Initiative policy setting:** controlled via `tools.dangerous.own_decision_mode`.
4. **Learning & `/forget-me` deletion rules (I-14):** user deletion requests strictly enforce invariant I-14.
5. **Learning isolation & quarantine (I-15):** learning is strictly isolated per `(bot_id, guild_id)` and I-15 quarantine is enforced on every path.
6. **PRD changes via PR:** any change to `docs/PRD.md` must go through a pull request with owner visibility.
7. **Product principles:** clean-room design, Arabic-first UX/fixtures, settings-driven behaviour (no hidden constants), supporting both separate services and all-in-one deployment.
