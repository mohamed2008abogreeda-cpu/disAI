# Engineering Quality Bar

These rules are **binding** for every phase, every crate, and every pull request in this repository. Where possible, they are enforced automatically in `.github/workflows/ci.yml`.

1. **No patches.** Fix root causes. If something fails, find out why; never make a test pass by weakening it, skipping it, deleting it, adding retries or sleeps, or special-casing the test input. No commented-out code, no "temporary" hacks, no `TODO` without an issue number and an owner decision. If you are blocked, stop and report instead of working around it.

2. **Design for change.** Depend on traits (ports), not concrete types. Keep modules small with one responsibility and a documented public API. No global mutable state. Configuration comes from the settings registry, never from constants hidden in code. Keep business logic separate from I/O so it can be tested without Discord, the network, or a database.

3. **Safe to modify later.** Every behaviour has a test that explains it. Database changes only through forward migrations (never edit an applied migration). Protobuf contracts are never broken in place: add fields, or create `v2`. Public interfaces are versioned and documented. Prefer boring, explicit code over clever code.

4. **Refactor old code when a new requirement exposes a design flaw**, in the same pull request, with tests first. Do not stack workarounds on a weak foundation; improve the foundation, and say so in the PR.

5. **Clean build.** Zero clippy warnings; no `#[allow(...)]` without a comment explaining why and a link to a decision record. No `unwrap`/`expect`/`panic!` in non-test code. Errors are typed and carry context. Every public item has a doc comment.

6. **Evidence.** A pull request is complete only when CI is green, new behaviour has tests (including failure cases and Arabic fixtures where relevant), and the PR description lists what changed and why.

7. **Shortcut report.** In every pull request add a section **"Shortcuts and compromises"** listing anything that is not the best solution (even small things), why it was chosen, and what the proper fix is. If there are none, write `None`. Never hide a compromise.

8. **Decisions.** Any non-trivial choice gets a short record in `docs/decisions/`. If a choice might affect an invariant, ask the owner first.

## Automated Enforcement in CI

- `cargo fmt --all -- --check` enforces canonical formatting.
- `cargo clippy --workspace --all-targets -- -D warnings` enforces zero warnings; workspace crates enable `#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic))]` (being rolled out consistently across crates).
- `quality-bar` script check in CI verifies:
  - no bare `#[allow(...)]` without a preceding comment referencing `docs/decisions/`
  - no `TODO`/`FIXME` without an issue reference (`#<digits>`)
  - PR body contains a `Shortcuts and compromises` section (on pull requests)
- `cargo deny check`, `cargo audit`, and `gitleaks` enforce supply-chain hygiene, non-copyleft licenses, and secret safety.
