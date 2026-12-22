#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Stub crate for `learning` (implemented in Phase 9, PRD section 7.14).
//!
//! Enforces invariants I-13 (bounded learning), I-14 (provenance and deletion),
//! and I-15 (anti-poisoning). Full reflection jobs, lessons, style notes, and
//! change proposals are deferred to Phase 9.

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `learning`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "learning",
    summary: "Bounded reflection jobs, lessons, per-person style notes, and change proposals",
    settings_group: "learning",
};

/// Returns the stub health backend for `learning`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

#[cfg(test)]
mod tests {
    use super::*;
    use service_api::{InProcessServiceClient, ServiceClient};
    use std::sync::Arc;

    #[tokio::test]
    async fn stub_reports_healthy_descriptor() {
        let client = InProcessServiceClient::new(Arc::new(stub_backend()));
        let health = client.health_check("test").await.unwrap();
        assert_eq!(health.service_name, "learning");
        assert_eq!(DESCRIPTOR.settings_group, "learning");
    }
}
