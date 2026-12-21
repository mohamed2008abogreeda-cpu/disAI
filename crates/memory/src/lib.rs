#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `memory` (implemented in Phase 4).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `memory`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "memory",
    summary: "Shared/isolated memory archive, user profile cards, and encrypted backups",
    settings_group: "memory",
};

/// Returns the Phase 0 stub backend for `memory`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
