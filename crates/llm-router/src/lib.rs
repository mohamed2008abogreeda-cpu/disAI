#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `llm-router` (implemented in Phase 2).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `llm-router`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "llm-router",
    summary: "Provider adapters, quota tracking, fair queue, and fallback chains",
    settings_group: "llm",
};

/// Returns the Phase 0 stub backend for `llm-router`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
