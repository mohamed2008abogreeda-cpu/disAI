#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `discord-adapter` (implemented in Phase 2).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `discord-adapter`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "discord-adapter",
    summary: "Manages Discord gateway sessions, event normalization, and REST actions",
    settings_group: "discord",
};

/// Returns the Phase 0 stub backend for `discord-adapter`.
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
    async fn stub_reports_healthy() {
        let client = InProcessServiceClient::new(Arc::new(stub_backend()));
        let health = client.health_check("test").await.unwrap();
        assert_eq!(health.service_name, "discord-adapter");
    }
}
