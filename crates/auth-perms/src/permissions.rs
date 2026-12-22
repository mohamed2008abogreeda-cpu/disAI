//! Permission catalogue, scope matching, and delegation rules (PRD section 7.10).

use core_types::Scope;

/// Permission required to grant permissions to other accounts (owner-only to grant).
pub const PERM_PERMISSIONS_GRANT: &str = "permissions.grant";

/// Permission required to view conversation contents in the dashboard (invariant I-10).
pub const PERM_LOGS_CONVERSATIONS: &str = "logs.conversations";

/// Permission required to create invite links and password-reset links.
pub const PERM_ACCOUNTS_INVITE: &str = "accounts.invite";

/// Permission required to manage encrypted secrets.
pub const PERM_SECRETS_MANAGE: &str = "secrets.manage";

/// Permission required to edit per-server retention limits.
pub const PERM_SERVER_RETENTION_EDIT: &str = "server.retention.edit";

/// Permission required to inspect error and event logs.
pub const PERM_LOGS_ERRORS: &str = "logs.errors";

/// Permission required to inspect usage statistics and audit metadata.
pub const PERM_LOGS_STATS: &str = "logs.stats";

/// Permission required to view bots and their live status.
pub const PERM_BOT_VIEW: &str = "bot.view";

/// Permission required to start, stop, restart, or switch chains for a bot.
pub const PERM_BOT_CONTROL: &str = "bot.control";

/// Permission required to register a new bot.
pub const PERM_BOT_CREATE: &str = "bot.create";

/// Permission required to view a bot's persona and version history.
pub const PERM_PERSONA_VIEW: &str = "persona.view";

/// Permission required to edit a bot's persona.
pub const PERM_PERSONA_EDIT: &str = "persona.edit";

/// Permission required to restore a previous persona version.
pub const PERM_PERSONA_RESTORE: &str = "persona.restore";

/// Permission required to send a message as a bot from the dashboard.
pub const PERM_SEND_AS_BOT: &str = "send_as_bot";

/// Permission required to manage model providers and fallback chains.
pub const PERM_PROVIDERS_MANAGE: &str = "providers.manage";

/// Permission required to review extracted memory queue items.
pub const PERM_MEMORY_REVIEW: &str = "memory.review";

/// Permission required to run or restore encrypted memory archive backups.
pub const PERM_MEMORY_ARCHIVE_RESTORE: &str = "memory.archive.restore";

/// Permission required to edit memory settings (including server memory isolation).
pub const PERM_SETTINGS_EDIT_MEMORY: &str = "settings.edit:memory";

/// Permissions that **only the owner** may ever grant (PRD section 7.10, invariant I-10).
pub const OWNER_ONLY_PERMISSIONS: &[&str] = &[PERM_PERMISSIONS_GRANT, PERM_LOGS_CONVERSATIONS];

/// Initial permission catalogue from PRD section 7.10.
pub const PERMISSION_CATALOGUE: &[&str] = &[
    "bot.view",
    "bot.control",
    "bot.create",
    "persona.view",
    "persona.edit",
    "persona.restore",
    "logs.errors",
    "logs.stats",
    "logs.conversations",
    "server.retention.edit",
    "memory.review",
    "memory.archive.restore",
    "voice.studio",
    "models.playground",
    "tools.manage",
    "shortcuts.manage",
    "send_as_bot",
    "settings.edit:ops",
    "settings.edit:memory",
    "settings.edit:orchestrator",
    "settings.edit:voice",
    "settings.edit:auth",
    "settings.edit:logs",
    "settings.edit:dashboard",
    "settings.edit:learning",
    "providers.manage",
    "secrets.manage",
    "accounts.invite",
    "permissions.grant",
];

/// Returns `true` if `permission` is in the catalogue or is a `settings.edit:<group>` key.
#[must_use]
pub fn is_valid_permission(permission: &str) -> bool {
    if PERMISSION_CATALOGUE.contains(&permission) {
        return true;
    }
    if let Some(group) = permission.strip_prefix("settings.edit:") {
        return !group.is_empty()
            && group
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    }
    false
}

/// Returns `true` if `permission` may only be granted by the owner account.
#[must_use]
pub fn is_owner_only_permission(permission: &str) -> bool {
    OWNER_ONLY_PERMISSIONS.contains(&permission)
}

/// Returns `true` if a grant at `granted_scope` satisfies a check/delegation for `requested_scope`.
#[must_use]
pub fn scope_covers(granted_scope: &Scope, requested_scope: &Scope) -> bool {
    match granted_scope {
        Scope::Global => true,
        Scope::Bot(g) => matches!(requested_scope, Scope::Bot(r) if r == g),
        Scope::Server(g) => matches!(requested_scope, Scope::Server(r) if r == g),
        Scope::User(g) => matches!(requested_scope, Scope::User(r) if r == g),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_coverage_rules_match_prd() {
        assert!(scope_covers(&Scope::Global, &Scope::Global));
        assert!(scope_covers(&Scope::Global, &Scope::Bot("b1".to_owned())));
        assert!(scope_covers(
            &Scope::Global,
            &Scope::Server("s1".to_owned())
        ));
        assert!(scope_covers(
            &Scope::Bot("b1".to_owned()),
            &Scope::Bot("b1".to_owned())
        ));
        assert!(!scope_covers(
            &Scope::Bot("b1".to_owned()),
            &Scope::Bot("b2".to_owned())
        ));
        assert!(!scope_covers(
            &Scope::Server("s1".to_owned()),
            &Scope::Global
        ));
        assert!(!scope_covers(
            &Scope::Server("s1".to_owned()),
            &Scope::Bot("s1".to_owned())
        ));
    }

    #[test]
    fn permission_validation_accepts_catalogue_and_settings_groups() {
        assert!(is_valid_permission("bot.view"));
        assert!(is_valid_permission("logs.conversations"));
        assert!(is_valid_permission("settings.edit:custom_module"));
        assert!(!is_valid_permission("settings.edit:"));
        assert!(!is_valid_permission("unknown.perm"));
        assert!(is_owner_only_permission("permissions.grant"));
        assert!(is_owner_only_permission("logs.conversations"));
        assert!(!is_owner_only_permission("bot.view"));
    }
}
