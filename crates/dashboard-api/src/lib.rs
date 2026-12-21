#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `dashboard-api` (HTTP surface implemented in Phase 1 and Phase 3).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `dashboard-api`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "dashboard-api",
    summary: "HTTP/JSON API surface for the embedded React dashboard",
    settings_group: "dashboard",
};

/// Returns the Phase 0 stub backend for `dashboard-api`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
