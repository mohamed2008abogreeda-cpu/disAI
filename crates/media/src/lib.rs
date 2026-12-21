#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `media` (extensible stub finalized in Phase 8).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `media`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "media",
    summary: "Extensible image/video generation interface (no provider enabled by default)",
    settings_group: "media",
};

/// Returns the Phase 0 stub backend for `media`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
