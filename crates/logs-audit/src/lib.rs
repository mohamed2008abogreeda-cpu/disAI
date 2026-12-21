#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `logs-audit` (implemented in Phase 1).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `logs-audit`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "logs-audit",
    summary: "Append-only audit trail, structured logs, tombstones, and retention enforcement",
    settings_group: "logs",
};

/// Returns the Phase 0 stub backend for `logs-audit`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
