#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `tools` (implemented in Phase 5).

pub mod builtin;

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `tools`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "tools",
    summary: "Tool registry, risk policies, shortcuts, approvals, and alerts",
    settings_group: "tools",
};

/// Returns the Phase 0 stub backend for `tools`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
