#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 5 `tools` service: registry, per-request filtering, I-1 execution policy,
//! confirmation queue, SSRF guard, multi-source web search, alerts, shortcuts, and MCP.

pub mod alerts;
pub mod mcp;
pub mod policy;
pub mod search;
pub mod shortcuts;
pub mod ssrf;
pub mod youtube;

pub use alerts::{AlertDeliveryPort, AlertDispatcher, AlertEvent, DeliveredAlert};
pub use mcp::{McpServerConfig, McpToolSpec};
pub use policy::{
    evaluate_policy, evaluate_policy_with_mode, CausedBy, DiscordPermission, Initiative,
    OwnDecisionMode, PendingConfirmation, PolicyDecision, ServerAutonomyPolicy, ToolCategory,
    ToolRisk,
};
pub use search::{
    InMemorySearchFake, MultiSourceSearch, PageSummarizer, SearchError, SearchPort, SearchResult,
};
pub use shortcuts::{Shortcut, ShortcutMatch, ShortcutStore};
pub use ssrf::{
    is_blocked_ip, parse_http_url, validate_host_literal, DnsResolver, HttpHopResponse,
    RawHttpFetcher, SsrfError, SsrfGuard,
};
pub use youtube::{analyze_youtube, validate_youtube_url, YouTubeError, YouTubeToolConfig};

use arabic_text::normalize_for_matching;
use async_trait::async_trait;
use core_types::ServiceDescriptor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use service_api::StaticHealthBackend;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use uuid::Uuid;

/// Static module descriptor for `tools`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "tools",
    summary: "Tool registry, risk policies, shortcuts, approvals, and alerts",
    settings_group: "tools",
};

/// Returns the Phase 0 health stub backend for `tools`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "ready")
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ToolError {
    #[error("unknown tool '{0}'")]
    NotFound(String),
    #[error("tool call denied: {0}")]
    Denied(String),
    #[error("per-minute tool call cap ({0}) exceeded for bot '{1}'")]
    RateLimited(u32, String),
    #[error("confirmation '{0}' not found or belongs to another user")]
    ConfirmationNotFound(String),
    #[error("execution failed: {0}")]
    ExecutionFailed(String),
    #[error("internal lock error")]
    LockPoisoned,
}

/// Static metadata describing a tool in the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub schema: Value,
    pub category: ToolCategory,
    pub risk: ToolRisk,
    pub required_capabilities: Vec<String>,
    pub required_discord_perms: Vec<DiscordPermission>,
    pub keywords: Vec<String>,
}

/// Per-request context used when filtering tools or executing a call.
#[derive(Debug, Clone)]
pub struct ToolCallContext {
    pub bot_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub model_capabilities: BTreeSet<String>,
    pub bot_discord_perms: BTreeSet<DiscordPermission>,
    pub enabled_categories: BTreeSet<ToolCategory>,
    pub disabled_tools: BTreeSet<String>,
    pub caused_by: CausedBy,
    pub autonomy: ServerAutonomyPolicy,
    pub now_unix: u64,
}

/// Trait implemented by every executable tool.
#[async_trait]
pub trait Tool: Send + Sync {
    fn descriptor(&self) -> &ToolDescriptor;
    async fn run(&self, ctx: &ToolCallContext, args: Value) -> Result<Value, String>;
}

/// Audit log entry written for every attempted tool execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExecutionLogEntry {
    pub id: String,
    pub bot_id: String,
    pub guild_id: String,
    pub tool_name: String,
    pub outcome: String,
    pub reason: Option<String>,
    pub initiative: Initiative,
    pub caused_by_label: String,
    pub timestamp_unix: u64,
}

/// Outcome of calling [`ToolRegistry::execute`].
#[derive(Debug, Clone)]
pub enum ToolRunOutcome {
    Executed(Value),
    PendingConfirmation(PendingConfirmation),
}

/// Default lifetime in seconds for pending user confirmations.
pub const DEFAULT_CONFIRMATION_TTL_SECS: u64 = 300;

/// Central tool registry with filtering, I-1 enforcement, rate limiting, and execution logs.
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    max_calls_per_minute: u32,
    confirmation_ttl_secs: u64,
    own_decision_mode: OwnDecisionMode,
    call_windows: Mutex<HashMap<String, (u64, u32)>>,
    pending: Mutex<BTreeMap<String, PendingConfirmation>>,
    logs: Mutex<Vec<ToolExecutionLogEntry>>,
    mcp_servers: Mutex<HashMap<String, McpServerConfig>>,
}

impl ToolRegistry {
    #[must_use]
    pub fn new(max_calls_per_minute: u32) -> Self {
        Self {
            tools: HashMap::new(),
            max_calls_per_minute: max_calls_per_minute.max(1),
            confirmation_ttl_secs: DEFAULT_CONFIRMATION_TTL_SECS,
            own_decision_mode: OwnDecisionMode::default(),
            call_windows: Mutex::new(HashMap::new()),
            pending: Mutex::new(BTreeMap::new()),
            logs: Mutex::new(Vec::new()),
            mcp_servers: Mutex::new(HashMap::new()),
        }
    }

    /// Configures the TTL in seconds for pending user confirmations.
    #[must_use]
    pub fn with_confirmation_ttl_secs(mut self, ttl_secs: u64) -> Self {
        self.confirmation_ttl_secs = ttl_secs;
        self
    }

    /// Configures how `Initiative::OwnDecision` calls are handled (`tools.dangerous.own_decision_mode`).
    #[must_use]
    pub fn with_own_decision_mode(mut self, mode: OwnDecisionMode) -> Self {
        self.own_decision_mode = mode;
        self
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.descriptor().name.clone();
        self.tools.insert(name, tool);
    }

    #[must_use]
    pub fn risk_map(&self) -> HashMap<String, ToolRisk> {
        self.tools
            .iter()
            .map(|(k, v)| (k.clone(), v.descriptor().risk))
            .collect()
    }

    /// Registers an MCP server config (defaults to disabled; adds descriptors only when enabled).
    pub fn register_mcp_server(
        &self,
        cfg: McpServerConfig,
    ) -> Result<Vec<ToolDescriptor>, ToolError> {
        let descriptors = cfg.exported_descriptors();
        let mut guard = self
            .mcp_servers
            .lock()
            .map_err(|_| ToolError::LockPoisoned)?;
        guard.insert(cfg.id.clone(), cfg);
        Ok(descriptors)
    }

    /// Returns tools visible to a given request, applying category toggles, disabled list,
    /// model capabilities, bot Discord permissions, and optional Arabic-normalized relevance.
    #[must_use]
    pub fn filter_for_request(
        &self,
        ctx: &ToolCallContext,
        relevance_query: Option<&str>,
    ) -> Vec<ToolDescriptor> {
        let norm_query = relevance_query.map(normalize_for_matching);
        let mut out = Vec::new();
        for tool in self.tools.values() {
            let d = tool.descriptor();
            if validate_tool_context(ctx, d).is_err() {
                continue;
            }
            if let Some(ref q) = norm_query {
                if !q.is_empty() && !d.keywords.is_empty() {
                    let matches = d.keywords.iter().any(|kw| {
                        let nkw = normalize_for_matching(kw);
                        !nkw.is_empty() && q.contains(&nkw)
                    });
                    if !matches {
                        continue;
                    }
                }
            }
            out.push(d.clone());
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Evaluates context guards and policy (I-1 always enforced), enforces the per-minute cap,
    /// runs or queues the call, and writes an entry to `tool_execution_log`.
    pub async fn execute(
        &self,
        ctx: &ToolCallContext,
        tool_name: &str,
        args: Value,
        initiative: Initiative,
    ) -> Result<ToolRunOutcome, ToolError> {
        let Some(tool) = self.tools.get(tool_name).cloned() else {
            return Err(ToolError::NotFound(tool_name.to_owned()));
        };
        let desc = tool.descriptor().clone();
        let caused_by_label = match &ctx.caused_by {
            CausedBy::Human { user_id, .. } => format!("human:{user_id}"),
            CausedBy::System { source } => format!("system:{source}"),
        };

        if let Err(reason) = validate_tool_context(ctx, &desc) {
            self.push_log(
                ctx,
                tool_name,
                "denied",
                Some(reason.clone()),
                initiative,
                caused_by_label,
            )?;
            return Err(ToolError::Denied(reason));
        }

        // Always enforce I-1 & execution policy before rate limiting or running.
        match evaluate_policy_with_mode(
            &desc.required_discord_perms,
            desc.risk,
            initiative,
            &ctx.caused_by,
            &ctx.autonomy,
            self.own_decision_mode,
        ) {
            PolicyDecision::Deny { reason } => {
                self.push_log(
                    ctx,
                    tool_name,
                    "denied",
                    Some(reason.clone()),
                    initiative,
                    caused_by_label,
                )?;
                return Err(ToolError::Denied(reason));
            }
            PolicyDecision::RequireConfirmation => {
                let requester_user_id = match &ctx.caused_by {
                    CausedBy::Human { user_id, .. } => user_id.clone(),
                    CausedBy::System { source } => source.clone(),
                };
                let pending = PendingConfirmation {
                    confirmation_id: Uuid::new_v4().to_string(),
                    bot_id: ctx.bot_id.clone(),
                    guild_id: ctx.guild_id.clone(),
                    requester_user_id,
                    tool_name: tool_name.to_owned(),
                    args,
                    created_at_unix: ctx.now_unix,
                };
                self.pending
                    .lock()
                    .map_err(|_| ToolError::LockPoisoned)?
                    .insert(pending.confirmation_id.clone(), pending.clone());
                self.push_log(
                    ctx,
                    tool_name,
                    "pending_confirmation",
                    None,
                    initiative,
                    caused_by_label,
                )?;
                return Ok(ToolRunOutcome::PendingConfirmation(pending));
            }
            PolicyDecision::ExecuteNow => {}
        }

        self.check_and_increment_rate(&ctx.bot_id, ctx.now_unix)?;
        match tool.run(ctx, args).await {
            Ok(val) => {
                self.push_log(
                    ctx,
                    tool_name,
                    "executed",
                    None,
                    initiative,
                    caused_by_label,
                )?;
                Ok(ToolRunOutcome::Executed(val))
            }
            Err(err) => {
                self.push_log(
                    ctx,
                    tool_name,
                    "failed",
                    Some(err.clone()),
                    initiative,
                    caused_by_label,
                )?;
                Err(ToolError::ExecutionFailed(err))
            }
        }
    }

    /// Confirms and executes a previously queued `user_request` action for its requester.
    pub async fn confirm_and_execute(
        &self,
        confirmation_id: &str,
        actor_user_id: &str,
        ctx: &ToolCallContext,
    ) -> Result<Value, ToolError> {
        let pending = {
            let mut guard = self.pending.lock().map_err(|_| ToolError::LockPoisoned)?;
            let Some(item) = guard.get(confirmation_id) else {
                return Err(ToolError::ConfirmationNotFound(confirmation_id.to_owned()));
            };
            if item.requester_user_id != actor_user_id
                || item.bot_id != ctx.bot_id
                || item.guild_id != ctx.guild_id
            {
                return Err(ToolError::ConfirmationNotFound(confirmation_id.to_owned()));
            }
            let item = guard
                .remove(confirmation_id)
                .ok_or_else(|| ToolError::ConfirmationNotFound(confirmation_id.to_owned()))?;
            if ctx.now_unix.saturating_sub(item.created_at_unix) > self.confirmation_ttl_secs {
                return Err(ToolError::ConfirmationNotFound(confirmation_id.to_owned()));
            }
            item
        };

        let Some(tool) = self.tools.get(&pending.tool_name).cloned() else {
            return Err(ToolError::NotFound(pending.tool_name));
        };
        let desc = tool.descriptor();
        let actor_label = format!("human:{actor_user_id}");

        // Re-check tool/category/capability/bot-perm guards at confirmation time.
        if let Err(reason) = validate_tool_context(ctx, desc) {
            self.push_log(
                ctx,
                &pending.tool_name,
                "denied",
                Some(reason.clone()),
                Initiative::UserRequest,
                actor_label,
            )?;
            return Err(ToolError::Denied(reason));
        }

        // Re-check I-1 at confirmation time in case permissions changed.
        if let PolicyDecision::Deny { reason } = evaluate_policy_with_mode(
            &desc.required_discord_perms,
            desc.risk,
            Initiative::OwnDecision,
            &ctx.caused_by,
            &ctx.autonomy,
            OwnDecisionMode::Immediate,
        ) {
            self.push_log(
                ctx,
                &pending.tool_name,
                "denied",
                Some(reason.clone()),
                Initiative::UserRequest,
                actor_label,
            )?;
            return Err(ToolError::Denied(reason));
        }

        self.check_and_increment_rate(&ctx.bot_id, ctx.now_unix)?;
        let res = tool
            .run(ctx, pending.args)
            .await
            .map_err(ToolError::ExecutionFailed)?;
        self.push_log(
            ctx,
            &pending.tool_name,
            "executed_confirmed",
            None,
            Initiative::UserRequest,
            actor_label,
        )?;
        Ok(res)
    }

    /// Returns a snapshot of recorded tool execution log entries.
    pub fn execution_logs(&self) -> Result<Vec<ToolExecutionLogEntry>, ToolError> {
        Ok(self
            .logs
            .lock()
            .map_err(|_| ToolError::LockPoisoned)?
            .clone())
    }

    fn check_and_increment_rate(&self, bot_id: &str, now_unix: u64) -> Result<(), ToolError> {
        let minute_bucket = now_unix / 60;
        let mut guard = self
            .call_windows
            .lock()
            .map_err(|_| ToolError::LockPoisoned)?;
        let entry = guard.entry(bot_id.to_owned()).or_insert((minute_bucket, 0));
        if entry.0 != minute_bucket {
            *entry = (minute_bucket, 0);
        }
        if entry.1 >= self.max_calls_per_minute {
            return Err(ToolError::RateLimited(
                self.max_calls_per_minute,
                bot_id.to_owned(),
            ));
        }
        entry.1 += 1;
        Ok(())
    }

    fn push_log(
        &self,
        ctx: &ToolCallContext,
        tool_name: &str,
        outcome: &str,
        reason: Option<String>,
        initiative: Initiative,
        caused_by_label: String,
    ) -> Result<(), ToolError> {
        self.logs
            .lock()
            .map_err(|_| ToolError::LockPoisoned)?
            .push(ToolExecutionLogEntry {
                id: Uuid::new_v4().to_string(),
                bot_id: ctx.bot_id.clone(),
                guild_id: ctx.guild_id.clone(),
                tool_name: tool_name.to_owned(),
                outcome: outcome.to_owned(),
                reason,
                initiative,
                caused_by_label,
                timestamp_unix: ctx.now_unix,
            });
        Ok(())
    }
}

fn validate_tool_context(ctx: &ToolCallContext, desc: &ToolDescriptor) -> Result<(), String> {
    if ctx.disabled_tools.contains(&desc.name) {
        return Err(format!("tool '{}' is disabled", desc.name));
    }
    if !ctx.enabled_categories.contains(&desc.category) {
        return Err(format!("tool category {:?} is disabled", desc.category));
    }
    for cap in &desc.required_capabilities {
        if !ctx.model_capabilities.contains(cap) {
            return Err(format!("model lacks required capability '{cap}'"));
        }
    }
    for perm in &desc.required_discord_perms {
        if !ctx.bot_discord_perms.contains(perm) {
            return Err(format!("bot lacks required Discord permission {perm:?}"));
        }
    }
    Ok(())
}
