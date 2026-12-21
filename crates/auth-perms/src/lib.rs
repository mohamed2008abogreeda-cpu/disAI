#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 0 stub for `auth-perms` (implemented in Phase 1).

use core_types::ServiceDescriptor;
use service_api::StaticHealthBackend;

/// Static module descriptor for `auth-perms`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "auth-perms",
    summary: "Accounts, Argon2id authentication, TOTP 2FA, invites, and scoped permissions",
    settings_group: "auth",
};

/// Returns the Phase 0 stub backend for `auth-perms`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}
