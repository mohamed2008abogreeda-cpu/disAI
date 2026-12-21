# ADR 0002: Settings Registry Snapshot Model and Live Reload

- **Date:** 2026-12-21
- **Status:** Accepted

## Context

PRD section 7.13 specifies typed settings with validation, four override scopes (`user -> server -> bot -> global -> default`), change history, and live reload without restarting the host.

## Decision

1. `SettingsRegistry` stores definitions, scoped overrides, and an append-only `Vec<SettingChangeRecord>` history behind a `RwLock`, while publishing immutable `SettingsSnapshot` values on a `tokio::sync::watch` channel whenever definitions or overrides change.
2. Services subscribe via `SettingsRegistry::subscribe()` and read from their `watch::Receiver<SettingsSnapshot>` without contending on the registry write lock on hot paths.
3. `SettingsService` adapts `Arc<SettingsRegistry>` to `service_api::SettingsBackend`, making the registry accessible over both `InProcessSettingsClient` and `GrpcSettingsClient`.

## Consequences

- Resolution precedence (`User > Server > Bot > Global > Default`) is implemented once in `SettingsSnapshot::resolve`.
- In Phase 1, persistent backing storage (`sqlx`/SQLite) will load overrides into the registry at startup and persist mutations before publishing the updated snapshot.
