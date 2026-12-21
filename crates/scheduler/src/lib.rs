#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `scheduler` (implemented in Phase 5).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `scheduler`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "scheduler",
    summary: "Timezone-aware reminders, recurring jobs, and maintenance tasks",
    settings_group: "scheduler",
};

/// Returns the Phase 0 stub backend for `scheduler`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
