#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `voice` (implemented in Phase 7 for the `full` profile).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `voice`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "voice",
    summary: "Voice channel I/O, STT/TTS chains, and consent notices",
    settings_group: "voice",
};

/// Returns the Phase 0 stub backend for `voice`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
