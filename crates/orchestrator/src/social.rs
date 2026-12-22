//! Phase 6 social behaviour guard rails: bot-to-bot conversations, proactive DMs,
//! new-member greetings, opt-in roast mode, utility commands, and usage counters
//! (PRD section 7.2, 7.5, and 12 Phase 6).

use arabic_text::normalize_for_matching;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Configuration for bot-to-bot spontaneous conversations (PRD section 7.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotToBotConfig {
    pub max_consecutive_turns: u32,
    pub bot_cooldown_secs: u64,
    pub daily_budget_per_guild: u32,
}

impl Default for BotToBotConfig {
    fn default() -> Self {
        Self {
            max_consecutive_turns: 6,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 100,
        }
    }
}

/// Decision returned by [`BotToBotGuard::check_turn`] before making any LLM call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotToBotDecision {
    Allow { chain_turn: u32 },
    SkipIrrelevant,
    HaltedByStopCommand,
    ChainCapReached(u32),
    CooldownActive { remaining_secs: u64 },
    DailyBudgetExhausted(u32),
}

/// Request context evaluated by [`BotToBotGuard::check_and_reserve`].
#[derive(Debug, Clone, Copy)]
pub struct BotToBotRequest<'a> {
    pub guild_id: &'a str,
    pub channel_id: &'a str,
    pub bot_id: &'a str,
    pub content: &'a str,
    pub bot_names: &'a [String],
    pub is_direct_reply: bool,
    pub now_unix: u64,
}

/// Tracks per-channel bot-to-bot chains, cooldowns, `/stop` halts, and daily guild budgets.
pub struct BotToBotGuard {
    config: BotToBotConfig,
    channel_chain: Mutex<HashMap<String, u32>>,
    halted_channels: Mutex<HashSet<String>>,
    bot_last_reply: Mutex<HashMap<(String, String), u64>>,
    guild_daily_calls: Mutex<HashMap<(String, u64), u32>>,
}

impl BotToBotGuard {
    #[must_use]
    pub fn new(config: BotToBotConfig) -> Self {
        Self {
            config,
            channel_chain: Mutex::new(HashMap::new()),
            halted_channels: Mutex::new(HashSet::new()),
            bot_last_reply: Mutex::new(HashMap::new()),
            guild_daily_calls: Mutex::new(HashMap::new()),
        }
    }

    /// Cheap local relevance check before spending any tokens on a bot-to-bot turn.
    #[must_use]
    pub fn is_relevant(content: &str, bot_names: &[String], is_direct_reply: bool) -> bool {
        if is_direct_reply {
            return true;
        }
        let norm_content = normalize_for_matching(content);
        bot_names.iter().any(|name| {
            let norm_name = normalize_for_matching(name);
            !norm_name.is_empty() && norm_content.contains(&norm_name)
        })
    }

    /// Checks all guard rails and reserves a bot-to-bot turn when allowed.
    pub fn check_and_reserve(&self, req: BotToBotRequest<'_>) -> BotToBotDecision {
        let BotToBotRequest {
            guild_id,
            channel_id,
            bot_id,
            content,
            bot_names,
            is_direct_reply,
            now_unix,
        } = req;
        if self
            .halted_channels
            .lock()
            .is_ok_and(|g| g.contains(channel_id))
        {
            return BotToBotDecision::HaltedByStopCommand;
        }

        if !Self::is_relevant(content, bot_names, is_direct_reply) {
            return BotToBotDecision::SkipIrrelevant;
        }

        let current_chain = self
            .channel_chain
            .lock()
            .map(|g| g.get(channel_id).copied().unwrap_or(0))
            .unwrap_or(0);
        if current_chain >= self.config.max_consecutive_turns {
            return BotToBotDecision::ChainCapReached(self.config.max_consecutive_turns);
        }

        let last_ts = self
            .bot_last_reply
            .lock()
            .map(|g| {
                g.get(&(channel_id.to_owned(), bot_id.to_owned()))
                    .copied()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        if last_ts > 0 {
            let elapsed = now_unix.saturating_sub(last_ts);
            if elapsed < self.config.bot_cooldown_secs {
                return BotToBotDecision::CooldownActive {
                    remaining_secs: self.config.bot_cooldown_secs - elapsed,
                };
            }
        }

        let day_bucket = now_unix / 86_400;
        if let Ok(mut budget) = self.guild_daily_calls.lock() {
            let used = budget.entry((guild_id.to_owned(), day_bucket)).or_insert(0);
            if *used >= self.config.daily_budget_per_guild {
                return BotToBotDecision::DailyBudgetExhausted(self.config.daily_budget_per_guild);
            }
            *used += 1;
        }

        let next_turn = current_chain + 1;
        if let Ok(mut chain) = self.channel_chain.lock() {
            chain.insert(channel_id.to_owned(), next_turn);
        }
        if let Ok(mut last) = self.bot_last_reply.lock() {
            last.insert((channel_id.to_owned(), bot_id.to_owned()), now_unix);
        }

        BotToBotDecision::Allow {
            chain_turn: next_turn,
        }
    }

    /// A human message resets the consecutive bot-to-bot chain so humans always take priority.
    pub fn on_human_message(&self, channel_id: &str) {
        if let Ok(mut chain) = self.channel_chain.lock() {
            chain.insert(channel_id.to_owned(), 0);
        }
    }

    /// `/stop` kill switch: halts all bots in `channel_id` immediately.
    pub fn stop_channel(&self, channel_id: &str) {
        if let Ok(mut halted) = self.halted_channels.lock() {
            halted.insert(channel_id.to_owned());
        }
        if let Ok(mut chain) = self.channel_chain.lock() {
            chain.insert(channel_id.to_owned(), 0);
        }
    }

    /// Clears a previous `/stop` halt for `channel_id`.
    pub fn resume_channel(&self, channel_id: &str) {
        if let Ok(mut halted) = self.halted_channels.lock() {
            halted.remove(channel_id);
        }
    }
}

/// Prepared proactive DM payload always carrying a stop button/action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProactiveDmPayload {
    pub user_id: String,
    pub content: String,
    pub includes_stop_button: bool,
    pub stop_action_id: String,
}

/// Proactive DMs: opt-in only, daily cap, and stop button in every message.
pub struct ProactiveDmController {
    daily_cap_per_user: u32,
    opted_in: Mutex<HashSet<String>>,
    daily_sent: Mutex<HashMap<(String, u64), u32>>,
}

impl ProactiveDmController {
    #[must_use]
    pub fn new(daily_cap_per_user: u32) -> Self {
        Self {
            daily_cap_per_user: daily_cap_per_user.max(1),
            opted_in: Mutex::new(HashSet::new()),
            daily_sent: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_opt_in(&self, user_id: &str, enabled: bool) {
        if let Ok(mut guard) = self.opted_in.lock() {
            if enabled {
                guard.insert(user_id.to_owned());
            } else {
                guard.remove(user_id);
            }
        }
    }

    #[must_use]
    pub fn is_opted_in(&self, user_id: &str) -> bool {
        self.opted_in.lock().is_ok_and(|g| g.contains(user_id))
    }

    /// Prepares a proactive DM only if the user opted in and is under their daily cap.
    pub fn try_prepare(
        &self,
        user_id: &str,
        content: &str,
        now_unix: u64,
    ) -> Option<ProactiveDmPayload> {
        if !self.is_opted_in(user_id) {
            return None;
        }
        let day_bucket = now_unix / 86_400;
        if let Ok(mut sent) = self.daily_sent.lock() {
            let count = sent.entry((user_id.to_owned(), day_bucket)).or_insert(0);
            if *count >= self.daily_cap_per_user {
                return None;
            }
            *count += 1;
        }
        Some(ProactiveDmPayload {
            user_id: user_id.to_owned(),
            content: content.to_owned(),
            includes_stop_button: true,
            stop_action_id: format!("proactive_dm:stop:{user_id}"),
        })
    }
}

/// New-member greeting configuration (ships disabled by default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GreetingConfig {
    pub enabled: bool,
    pub channel_id: Option<String>,
    pub template: String,
}

impl Default for GreetingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            channel_id: None,
            template: "أهلاً بك يا {user} في السيرفر!".to_owned(),
        }
    }
}

impl GreetingConfig {
    /// Renders a greeting when enabled and a channel is configured.
    #[must_use]
    pub fn render_for_member(&self, member_mention: &str) -> Option<(String, String)> {
        if !self.enabled {
            return None;
        }
        let channel = self.channel_id.clone()?;
        Some((channel, self.template.replace("{user}", member_mention)))
    }
}

/// Opt-in roast mode (`/roast me on|off`), immediately ended by `/stop`.
#[derive(Debug, Default)]
pub struct RoastController {
    opted_in_users: Mutex<HashSet<String>>,
}

impl RoastController {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_opt_in(&self, user_id: &str, enabled: bool) {
        if let Ok(mut guard) = self.opted_in_users.lock() {
            if enabled {
                guard.insert(user_id.to_owned());
            } else {
                guard.remove(user_id);
            }
        }
    }

    /// `/stop` immediately removes the user from roast mode.
    pub fn stop_for_user(&self, user_id: &str) {
        self.set_opt_in(user_id, false);
    }

    #[must_use]
    pub fn can_roast(&self, user_id: &str) -> bool {
        self.opted_in_users
            .lock()
            .is_ok_and(|g| g.contains(user_id))
    }
}

/// Small toggleable utility commands (dice and role-play actions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtilityCommandResult {
    pub command: String,
    pub output: String,
}

/// Rolls `count` dice with `sides` faces deterministically from `seed`.
#[must_use]
pub fn run_dice(enabled: bool, count: u8, sides: u8, seed: u64) -> Option<UtilityCommandResult> {
    if !enabled {
        return None;
    }
    let c = count.clamp(1, 10);
    let s = u64::from(sides.clamp(2, 100));
    let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut rolls = Vec::with_capacity(usize::from(c));
    let mut sum = 0u64;
    for _ in 0..c {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let roll = (state >> 33) % s + 1;
        rolls.push(roll.to_string());
        sum += roll;
    }
    Some(UtilityCommandResult {
        command: format!("dice {c}d{s}"),
        output: format!("النتائج: [{}] (المجموع: {sum})", rolls.join(", ")),
    })
}

/// Executes a toggleable role-play action (`hug`, `wave`, `pat`, `highfive`, `salute`).
#[must_use]
pub fn run_roleplay_action(
    enabled: bool,
    action: &str,
    actor: &str,
    target: &str,
) -> Option<UtilityCommandResult> {
    if !enabled {
        return None;
    }
    let verb = match action.trim().to_ascii_lowercase().as_str() {
        "hug" => "يعانق",
        "wave" => "يلوّح لـ",
        "pat" => "يربّت على",
        "highfive" => "يعطي هاي فايف لـ",
        "salute" => "يؤدي التحية لـ",
        _ => return None,
    };
    Some(UtilityCommandResult {
        command: action.to_owned(),
        output: format!("{actor} {verb} {target}!"),
    })
}

/// Content-free social usage counters suitable for the dashboard overview/stats page.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialUsageStats {
    pub bot_to_bot_turns: u64,
    pub proactive_dms_sent: u64,
    pub greetings_sent: u64,
    pub roast_turns: u64,
    pub utility_calls: u64,
}
