#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `orchestrator` (implemented in Phase 2).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `orchestrator`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "orchestrator",
    summary: "Turn engine, prompt assembly, model-tool loop, and bot-to-bot guard rails",
    settings_group: "orchestrator",
};

/// Returns the Phase 0 stub backend for `orchestrator`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
