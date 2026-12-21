#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `persona` (implemented in Phase 2/3).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `persona`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "persona",
    summary: "Persona definitions, lore parts, versioning, and card import/export",
    settings_group: "persona",
};

/// Returns the Phase 0 stub backend for `persona`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
