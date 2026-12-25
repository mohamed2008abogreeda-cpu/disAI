//! Execution policy, I-1 permission enforcement, and confirmation queue (PRD section 7.6).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// High-level category for a tool (toggleable as a group in settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    Memory,
    Discord,
    Search,
    Mcp,
    Utility,
    Media,
    Voice,
}

/// Risk classification driving alerts, shortcut import defaults, and autonomy rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    Safe,
    Medium,
    Dangerous,
}

/// Discord permissions checked under invariant I-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscordPermission {
    SendMessages,
    ManageMessages,
    ModerateMembers,
    KickMembers,
    BanMembers,
    MoveMembers,
    MuteMembers,
    ManageRoles,
    ManageChannels,
}

/// Who claimed to initiate the call (model-supplied, untrusted for authorization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Initiative {
    UserRequest,
    OwnDecision,
}

/// System-verified originator of a turn (NEVER supplied by the model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CausedBy {
    Human {
        user_id: String,
        discord_permissions: BTreeSet<DiscordPermission>,
    },
    System {
        source: String,
    },
}

/// Per-server autonomy rules for `caused_by = system` calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerAutonomyPolicy {
    pub allow_safe: bool,
    pub allow_medium: bool,
    pub allow_dangerous: bool,
}

impl Default for ServerAutonomyPolicy {
    fn default() -> Self {
        Self {
            allow_safe: true,
            allow_medium: false,
            allow_dangerous: false,
        }
    }
}

/// Outcome of evaluating the execution policy before running a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    ExecuteNow,
    RequireConfirmation,
    Deny { reason: String },
}

/// Controls whether `Initiative::OwnDecision` calls execute immediately or require confirmation.
/// Driven by the `tools.dangerous.own_decision_mode` setting (Owner decision 6.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnDecisionMode {
    #[default]
    Immediate,
    Confirm,
}

/// Evaluates PRD section 7.6 execution rules with invariant I-1 always checked first,
/// honoring the configured [`OwnDecisionMode`] (`tools.dangerous.own_decision_mode`).
///
/// Invariant I-1 (caller Discord permissions), rate caps, protected-user checks,
/// auditing, and alerts are never bypassed regardless of `initiative` or `own_decision_mode`.
#[must_use]
pub fn evaluate_policy_with_mode(
    required_perms: &[DiscordPermission],
    risk: ToolRisk,
    initiative: Initiative,
    caused_by: &CausedBy,
    autonomy: &ServerAutonomyPolicy,
    own_decision_mode: OwnDecisionMode,
) -> PolicyDecision {
    match caused_by {
        CausedBy::Human {
            discord_permissions,
            ..
        } => {
            // I-1 ALWAYS applies first, regardless of what the model claims in `initiative`
            // or what `own_decision_mode` is configured.
            for perm in required_perms {
                if !discord_permissions.contains(perm) {
                    return PolicyDecision::Deny {
                        reason: format!("I-1 violation: caller lacks Discord permission {perm:?}"),
                    };
                }
            }
            match initiative {
                Initiative::OwnDecision => match own_decision_mode {
                    OwnDecisionMode::Immediate => PolicyDecision::ExecuteNow,
                    OwnDecisionMode::Confirm => PolicyDecision::RequireConfirmation,
                },
                Initiative::UserRequest => PolicyDecision::RequireConfirmation,
            }
        }
        CausedBy::System { .. } => {
            let allowed = match risk {
                ToolRisk::Safe => autonomy.allow_safe,
                ToolRisk::Medium => autonomy.allow_medium,
                ToolRisk::Dangerous => autonomy.allow_dangerous,
            };
            if allowed {
                PolicyDecision::ExecuteNow
            } else {
                PolicyDecision::Deny {
                    reason: format!("system autonomy denies {risk:?} tool"),
                }
            }
        }
    }
}

/// Evaluates PRD section 7.6 execution rules with invariant I-1 always checked first.
/// Uses [`OwnDecisionMode::Immediate`] as the default mode.
#[must_use]
pub fn evaluate_policy(
    required_perms: &[DiscordPermission],
    risk: ToolRisk,
    initiative: Initiative,
    caused_by: &CausedBy,
    autonomy: &ServerAutonomyPolicy,
) -> PolicyDecision {
    evaluate_policy_with_mode(
        required_perms,
        risk,
        initiative,
        caused_by,
        autonomy,
        OwnDecisionMode::default(),
    )
}

/// Stored action awaiting explicit user confirmation (`initiative = user_request`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingConfirmation {
    pub confirmation_id: String,
    pub bot_id: String,
    pub guild_id: String,
    pub requester_user_id: String,
    pub tool_name: String,
    pub args: Value,
    pub created_at_unix: u64,
}
