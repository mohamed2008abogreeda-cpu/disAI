#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! LLM provider port, OpenAI-compatible HTTP adapter, quota tracking, fair
//! round-robin queue, and slot-based fallback routing (PRD section 7.3 & 4.2).
//!
//! No multi-account key rotation or limit-evasion logic is permitted here.

pub mod playground;
pub use playground::{
    PlaygroundCandidate, PlaygroundCandidateResult, PlaygroundError, PlaygroundRunRequest,
    PlaygroundRunResponse, PlaygroundService,
};

use async_trait::async_trait;
use core_types::{BotId, GuildId, RedactedString, ServiceDescriptor};
use reqwest::header::RETRY_AFTER;
use serde::{Deserialize, Serialize};
use service_api::StaticHealthBackend;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Static module descriptor for `llm-router`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "llm-router",
    summary: "Provider adapters, quota tracking, fair queue, and fallback chains",
    settings_group: "llm",
};

/// Returns the Phase 0 compatibility health stub backend for `llm-router`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "stub ready")
}

/// Injectable clock so quota windows and `Retry-After` cooldowns test deterministically.
pub trait Clock: Send + Sync {
    /// Returns the current Unix timestamp in seconds.
    fn now_unix(&self) -> u64;
}

/// Production clock backed by [`SystemTime`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// Logical task slot with its own model fallback chain (PRD section 7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSlot {
    Chat,
    MemoryExtraction,
    Vision,
    SpeechToText,
    TextToSpeech,
    VoiceChat,
    Gating,
}

impl ModelSlot {
    /// Returns the canonical snake_case name of this slot.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::MemoryExtraction => "memory_extraction",
            Self::Vision => "vision",
            Self::SpeechToText => "speech_to_text",
            Self::TextToSpeech => "text_to_speech",
            Self::VoiceChat => "voice_chat",
            Self::Gating => "gating",
        }
    }

    /// Parses a snake_case slot name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "chat" => Some(Self::Chat),
            "memory_extraction" => Some(Self::MemoryExtraction),
            "vision" => Some(Self::Vision),
            "speech_to_text" => Some(Self::SpeechToText),
            "text_to_speech" => Some(Self::TextToSpeech),
            "voice_chat" => Some(Self::VoiceChat),
            "gating" => Some(Self::Gating),
            _ => None,
        }
    }
}

/// Queue priority (interactive turns take precedence over background work).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RequestPriority {
    #[default]
    Interactive,
    Background,
}

/// Message role in an LLM chat completion request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

/// Single message sent to or returned by an LLM provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

/// Target `(provider_id, model)` entry inside a slot fallback chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainTarget {
    pub provider_id: String,
    pub model: String,
}

/// Normalized chat request passed through [`LlmRouter`] and [`LlmProvider`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmRequest {
    pub bot_id: BotId,
    pub guild_id: Option<GuildId>,
    pub slot: ModelSlot,
    pub priority: RequestPriority,
    pub messages: Vec<ChatMessage>,
    pub max_tokens: u32,
    pub temperature: f32,
    pub estimated_prompt_tokens: u64,
}

/// Normalized chat response returned by a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmResponse {
    pub provider_id: String,
    pub model: String,
    pub content: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
}

/// Per-provider quota ceiling configured honestly for one organization (PRD section 4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderQuota {
    pub rpm_limit: u64,
    pub rpd_limit: u64,
    pub tpm_limit: u64,
}

impl Default for ProviderQuota {
    fn default() -> Self {
        Self {
            rpm_limit: 10,
            rpd_limit: 100,
            tpm_limit: 8_000,
        }
    }
}

/// Errors produced by providers, quota enforcement, and routing.
#[derive(Debug, Error)]
pub enum LlmError {
    #[error("provider '{provider_id}' rate limited; retry after {retry_after_secs}s")]
    RateLimited {
        provider_id: String,
        retry_after_secs: u64,
    },

    #[error("provider '{provider_id}' quota ceiling reached: {ceiling}")]
    QuotaExceeded {
        provider_id: String,
        ceiling: &'static str,
    },

    #[error("provider '{provider_id}' cooling down until unix {until_unix}")]
    Cooldown {
        provider_id: String,
        until_unix: u64,
    },

    #[error("provider '{provider_id}' returned HTTP {status}: {message}")]
    ProviderHttp {
        provider_id: String,
        status: u16,
        message: String,
    },

    #[error("provider '{provider_id}' transport error: {message}")]
    Transport {
        provider_id: String,
        message: String,
    },

    #[error("no fallback chain configured for slot '{0:?}'")]
    NoChainConfigured(ModelSlot),

    #[error("all providers in fallback chain failed: {0:?}")]
    AllProvidersFailed(Vec<String>),

    #[error("invalid provider configuration: {0}")]
    InvalidConfig(String),

    #[error("router lock poisoned")]
    LockPoisoned,
}

/// Port trait implemented by OpenAI-compatible adapters and test fakes.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Unique identifier for this provider (e.g., `groq`, `fake-primary`).
    fn id(&self) -> &str;

    /// Executes a single chat completion call against `model`.
    async fn chat(&self, model: &str, req: &LlmRequest) -> Result<LlmResponse, LlmError>;
}

/// Generic OpenAI-compatible HTTP chat-completions adapter.
pub struct OpenAiCompatProvider {
    id: String,
    base_url: String,
    api_key: RedactedString,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    /// Constructs an OpenAI-compatible adapter pointing at `base_url` (e.g. `https://api.groq.com/openai/v1`).
    pub fn new(
        id: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, LlmError> {
        let base = base_url.into().trim_end_matches('/').to_owned();
        if base.is_empty() {
            return Err(LlmError::InvalidConfig("base_url must not be empty".into()));
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| LlmError::InvalidConfig(e.to_string()))?;

        Ok(Self {
            id: id.into(),
            base_url: base,
            api_key: RedactedString::new(api_key),
            client,
        })
    }
}

#[derive(Serialize)]
struct OpenAiChatRequest<'a> {
    model: &'a str,
    messages: Vec<OpenAiMessage<'a>>,
    max_tokens: u32,
    temperature: f32,
}

#[derive(Serialize)]
struct OpenAiMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Deserialize)]
struct OpenAiChatResponse {
    #[serde(default)]
    model: String,
    choices: Vec<OpenAiChoice>,
    #[serde(default)]
    usage: OpenAiUsage,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiChoiceMessage,
}

#[derive(Deserialize)]
struct OpenAiChoiceMessage {
    content: String,
}

#[derive(Default, Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> u64 {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(60)
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn chat(&self, model: &str, req: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let url = format!("{}/chat/completions", self.base_url);
        let payload = OpenAiChatRequest {
            model,
            messages: req
                .messages
                .iter()
                .map(|m| OpenAiMessage {
                    role: match m.role {
                        ChatRole::System => "system",
                        ChatRole::User => "user",
                        ChatRole::Assistant => "assistant",
                    },
                    content: &m.content,
                })
                .collect(),
            max_tokens: req.max_tokens,
            temperature: req.temperature,
        };

        let started = Instant::now();
        let response = self
            .client
            .post(&url)
            .bearer_auth(self.api_key.expose())
            .json(&payload)
            .send()
            .await
            .map_err(|err| LlmError::Transport {
                provider_id: self.id.clone(),
                message: err.to_string(),
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after_secs = parse_retry_after_secs(response.headers());
            return Err(LlmError::RateLimited {
                provider_id: self.id.clone(),
                retry_after_secs,
            });
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::ProviderHttp {
                provider_id: self.id.clone(),
                status: status.as_u16(),
                message: body,
            });
        }

        let parsed: OpenAiChatResponse =
            response.json().await.map_err(|err| LlmError::Transport {
                provider_id: self.id.clone(),
                message: format!("invalid JSON response: {err}"),
            })?;

        let content = parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message.content)
            .unwrap_or_default();

        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let returned_model = if parsed.model.is_empty() {
            model.to_owned()
        } else {
            parsed.model
        };

        Ok(LlmResponse {
            provider_id: self.id.clone(),
            model: returned_model,
            content,
            prompt_tokens: parsed.usage.prompt_tokens,
            completion_tokens: parsed.usage.completion_tokens,
            latency_ms,
        })
    }
}

#[derive(Default)]
struct ProviderUsage {
    minute_bucket: u64,
    day_bucket: u64,
    rpm_used: u64,
    rpd_used: u64,
    tpm_used: u64,
    cooldown_until_unix: u64,
}

impl ProviderUsage {
    fn roll_windows(&mut self, now_unix: u64) {
        let minute = now_unix / 60;
        let day = now_unix / 86_400;
        if self.minute_bucket != minute {
            self.minute_bucket = minute;
            self.rpm_used = 0;
            self.tpm_used = 0;
        }
        if self.day_bucket != day {
            self.day_bucket = day;
            self.rpd_used = 0;
        }
    }
}

/// Snapshot of quota usage for inspection and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub rpm_used: u64,
    pub rpd_used: u64,
    pub tpm_used: u64,
    pub cooldown_until_unix: u64,
}

/// Summary of a registered provider's quotas and current usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: String,
    pub rpm_limit: u64,
    pub rpd_limit: u64,
    pub tpm_limit: u64,
    pub usage: QuotaSnapshot,
}

struct RegisteredProvider {
    adapter: Arc<dyn LlmProvider>,
    quota: ProviderQuota,
    usage: ProviderUsage,
}

struct RouterInner {
    providers: HashMap<String, RegisteredProvider>,
    default_chains: HashMap<ModelSlot, Vec<ChainTarget>>,
    bot_chains: HashMap<(BotId, ModelSlot), Vec<ChainTarget>>,
}

/// Router handling fallback chains, `429` `Retry-After` cooldowns, and quota ceilings.
#[derive(Clone)]
pub struct LlmRouter {
    inner: Arc<Mutex<RouterInner>>,
    clock: Arc<dyn Clock>,
}

impl LlmRouter {
    /// Creates an empty router backed by `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RouterInner {
                providers: HashMap::new(),
                default_chains: HashMap::new(),
                bot_chains: HashMap::new(),
            })),
            clock,
        }
    }

    /// Creates a router using the production [`SystemClock`].
    #[must_use]
    pub fn with_system_clock() -> Self {
        Self::new(Arc::new(SystemClock))
    }

    /// Registers a provider adapter with its honest per-org quota limits.
    pub fn register_provider(
        &self,
        adapter: Arc<dyn LlmProvider>,
        quota: ProviderQuota,
    ) -> Result<(), LlmError> {
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        let id = adapter.id().to_owned();
        guard.providers.insert(
            id,
            RegisteredProvider {
                adapter,
                quota,
                usage: ProviderUsage::default(),
            },
        );
        Ok(())
    }

    /// Sets the default fallback chain for `slot`.
    pub fn set_default_chain(
        &self,
        slot: ModelSlot,
        chain: Vec<ChainTarget>,
    ) -> Result<(), LlmError> {
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        guard.default_chains.insert(slot, chain);
        Ok(())
    }

    /// Sets a per-bot override chain for `slot`.
    pub fn set_bot_chain(
        &self,
        bot_id: BotId,
        slot: ModelSlot,
        chain: Vec<ChainTarget>,
    ) -> Result<(), LlmError> {
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        guard.bot_chains.insert((bot_id, slot), chain);
        Ok(())
    }

    /// Returns the effective chain for `(bot_id, slot)` (bot override or default).
    pub fn get_effective_chain(
        &self,
        bot_id: &BotId,
        slot: ModelSlot,
    ) -> Result<Vec<ChainTarget>, LlmError> {
        let guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        Ok(guard
            .bot_chains
            .get(&(bot_id.clone(), slot))
            .or_else(|| guard.default_chains.get(&slot))
            .cloned()
            .unwrap_or_default())
    }

    /// Lists all registered providers with their quotas and live usage snapshots.
    pub fn list_providers(&self) -> Result<Vec<ProviderStatus>, LlmError> {
        let now = self.clock.now_unix();
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        let mut items: Vec<ProviderStatus> = guard
            .providers
            .iter_mut()
            .map(|(id, entry)| {
                entry.usage.roll_windows(now);
                ProviderStatus {
                    id: id.clone(),
                    rpm_limit: entry.quota.rpm_limit,
                    rpd_limit: entry.quota.rpd_limit,
                    tpm_limit: entry.quota.tpm_limit,
                    usage: QuotaSnapshot {
                        rpm_used: entry.usage.rpm_used,
                        rpd_used: entry.usage.rpd_used,
                        tpm_used: entry.usage.tpm_used,
                        cooldown_until_unix: entry.usage.cooldown_until_unix,
                    },
                }
            })
            .collect();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(items)
    }

    /// Returns a snapshot of quota counters and cooldown for `provider_id`.
    pub fn quota_snapshot(&self, provider_id: &str) -> Result<Option<QuotaSnapshot>, LlmError> {
        let now = self.clock.now_unix();
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        let Some(entry) = guard.providers.get_mut(provider_id) else {
            return Ok(None);
        };
        entry.usage.roll_windows(now);
        Ok(Some(QuotaSnapshot {
            rpm_used: entry.usage.rpm_used,
            rpd_used: entry.usage.rpd_used,
            tpm_used: entry.usage.tpm_used,
            cooldown_until_unix: entry.usage.cooldown_until_unix,
        }))
    }

    /// Routes `req` along the bot's (or default) chain for `req.slot`, enforcing quotas
    /// and honouring `429` `Retry-After` cooldowns before falling through.
    pub async fn route(&self, req: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let chain = {
            let guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
            guard
                .bot_chains
                .get(&(req.bot_id.clone(), req.slot))
                .or_else(|| guard.default_chains.get(&req.slot))
                .cloned()
                .ok_or(LlmError::NoChainConfigured(req.slot))?
        };

        let mut errors = Vec::new();
        for target in chain {
            let adapter = match self.reserve_provider(&target.provider_id, req) {
                Ok(adapter) => adapter,
                Err(err) => {
                    errors.push(err.to_string());
                    continue;
                }
            };

            match adapter.chat(&target.model, req).await {
                Ok(resp) => {
                    self.record_tokens(
                        &target.provider_id,
                        resp.prompt_tokens,
                        resp.completion_tokens,
                    )?;
                    return Ok(resp);
                }
                Err(LlmError::RateLimited {
                    provider_id,
                    retry_after_secs,
                }) => {
                    let until = self
                        .clock
                        .now_unix()
                        .saturating_add(retry_after_secs.max(1));
                    self.set_cooldown(&provider_id, until)?;
                    errors.push(format!(
                        "{provider_id}: rate limited (retry_after={retry_after_secs}s)"
                    ));
                }
                Err(err) => {
                    errors.push(err.to_string());
                }
            }
        }

        Err(LlmError::AllProvidersFailed(errors))
    }

    fn reserve_provider(
        &self,
        provider_id: &str,
        req: &LlmRequest,
    ) -> Result<Arc<dyn LlmProvider>, LlmError> {
        let now = self.clock.now_unix();
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        let entry = guard
            .providers
            .get_mut(provider_id)
            .ok_or_else(|| LlmError::InvalidConfig(format!("unknown provider '{provider_id}'")))?;
        entry.usage.roll_windows(now);

        if now < entry.usage.cooldown_until_unix {
            return Err(LlmError::Cooldown {
                provider_id: provider_id.to_owned(),
                until_unix: entry.usage.cooldown_until_unix,
            });
        }
        if entry.usage.rpm_used >= entry.quota.rpm_limit {
            return Err(LlmError::QuotaExceeded {
                provider_id: provider_id.to_owned(),
                ceiling: "rpm",
            });
        }
        if entry.usage.rpd_used >= entry.quota.rpd_limit {
            return Err(LlmError::QuotaExceeded {
                provider_id: provider_id.to_owned(),
                ceiling: "rpd",
            });
        }
        if entry
            .usage
            .tpm_used
            .saturating_add(req.estimated_prompt_tokens)
            > entry.quota.tpm_limit
        {
            return Err(LlmError::QuotaExceeded {
                provider_id: provider_id.to_owned(),
                ceiling: "tpm",
            });
        }

        entry.usage.rpm_used = entry.usage.rpm_used.saturating_add(1);
        entry.usage.rpd_used = entry.usage.rpd_used.saturating_add(1);
        Ok(Arc::clone(&entry.adapter))
    }

    fn record_tokens(
        &self,
        provider_id: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> Result<(), LlmError> {
        let now = self.clock.now_unix();
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        if let Some(entry) = guard.providers.get_mut(provider_id) {
            entry.usage.roll_windows(now);
            let total = prompt_tokens.saturating_add(completion_tokens);
            entry.usage.tpm_used = entry.usage.tpm_used.saturating_add(total);
        }
        Ok(())
    }

    fn set_cooldown(&self, provider_id: &str, until_unix: u64) -> Result<(), LlmError> {
        let mut guard = self.inner.lock().map_err(|_| LlmError::LockPoisoned)?;
        if let Some(entry) = guard.providers.get_mut(provider_id) {
            entry.usage.cooldown_until_unix = until_unix;
        }
        Ok(())
    }
}

/// Fair round-robin queue ensuring interactive turns run before background jobs
/// and no single bot can starve other bots (PRD section 7.3).
pub struct FairQueue<T> {
    interactive: HashMap<BotId, VecDeque<T>>,
    interactive_order: VecDeque<BotId>,
    background: HashMap<BotId, VecDeque<T>>,
    background_order: VecDeque<BotId>,
}

impl<T> Default for FairQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FairQueue<T> {
    /// Creates an empty fair queue.
    #[must_use]
    pub fn new() -> Self {
        Self {
            interactive: HashMap::new(),
            interactive_order: VecDeque::new(),
            background: HashMap::new(),
            background_order: VecDeque::new(),
        }
    }

    /// Enqueues `item` for `bot_id` under `priority`.
    pub fn push(&mut self, bot_id: BotId, priority: RequestPriority, item: T) {
        let (buckets, order) = match priority {
            RequestPriority::Interactive => (&mut self.interactive, &mut self.interactive_order),
            RequestPriority::Background => (&mut self.background, &mut self.background_order),
        };
        let queue = buckets.entry(bot_id.clone()).or_default();
        if queue.is_empty() {
            order.push_back(bot_id);
        }
        queue.push_back(item);
    }

    /// Pops the next item fairly (interactive round-robin, then background round-robin).
    pub fn pop_next(&mut self) -> Option<(BotId, T)> {
        if let Some(item) = pop_from_lane(&mut self.interactive, &mut self.interactive_order) {
            return Some(item);
        }
        pop_from_lane(&mut self.background, &mut self.background_order)
    }

    /// Returns total queued items across all priorities and bots.
    #[must_use]
    pub fn len(&self) -> usize {
        let inter: usize = self.interactive.values().map(VecDeque::len).sum();
        let bg: usize = self.background.values().map(VecDeque::len).sum();
        inter.saturating_add(bg)
    }

    /// Returns `true` when no items are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn pop_from_lane<T>(
    buckets: &mut HashMap<BotId, VecDeque<T>>,
    order: &mut VecDeque<BotId>,
) -> Option<(BotId, T)> {
    while let Some(bot_id) = order.pop_front() {
        if let Some(queue) = buckets.get_mut(&bot_id) {
            if let Some(item) = queue.pop_front() {
                if !queue.is_empty() {
                    order.push_back(bot_id.clone());
                } else {
                    buckets.remove(&bot_id);
                }
                return Some((bot_id, item));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fair_queue_prevents_starvation_and_prioritizes_interactive() {
        let mut q = FairQueue::new();
        let bot_a = BotId::new("bot-a");
        let bot_b = BotId::new("bot-b");

        q.push(bot_a.clone(), RequestPriority::Background, "bg-a");
        q.push(bot_a.clone(), RequestPriority::Interactive, "a1");
        q.push(bot_a.clone(), RequestPriority::Interactive, "a2");
        q.push(bot_a.clone(), RequestPriority::Interactive, "a3");
        q.push(bot_b.clone(), RequestPriority::Interactive, "b1");

        let popped: Vec<&str> = std::iter::from_fn(|| q.pop_next().map(|(_, v)| v)).collect();
        assert_eq!(popped, vec!["a1", "b1", "a2", "a3", "bg-a"]);
        assert!(q.is_empty());
    }
}
