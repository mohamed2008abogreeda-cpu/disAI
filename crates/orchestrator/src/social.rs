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

/// Decision returned by [`BotToBotGuard::check_and_reserve`] before making any LLM call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotToBotDecision {
    Allow { chain_turn: u32 },
    SkipIrrelevant,
    HaltedByStopCommand,
    ChainCapReached(u32),
    CooldownActive { remaining_secs: u64 },
    DailyBudgetExhausted(u32),
    GuardStateUnavailable,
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

#[derive(Default)]
struct BotToBotState {
    channel_chain: HashMap<String, u32>,
    halted_channels: HashSet<String>,
    bot_last_reply: HashMap<(String, String), u64>,
    guild_daily_calls: HashMap<(String, u64), u32>,
}

/// Tracks per-channel bot-to-bot chains, cooldowns, `/stop` halts, and daily guild budgets.
pub struct BotToBotGuard {
    config: BotToBotConfig,
    state: Mutex<BotToBotState>,
}

impl BotToBotGuard {
    #[must_use]
    pub fn new(config: BotToBotConfig) -> Self {
        Self {
            config,
            state: Mutex::new(BotToBotState::default()),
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
    ///
    /// Fails closed with [`BotToBotDecision::GuardStateUnavailable`] if the internal
    /// guard state lock is poisoned.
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
        let Ok(mut state) = self.state.lock() else {
            return BotToBotDecision::GuardStateUnavailable;
        };

        if state.halted_channels.contains(channel_id) {
            return BotToBotDecision::HaltedByStopCommand;
        }

        if !Self::is_relevant(content, bot_names, is_direct_reply) {
            return BotToBotDecision::SkipIrrelevant;
        }

        let current_chain = state
            .channel_chain
            .get(channel_id)
            .copied()
            .unwrap_or_default();
        if current_chain >= self.config.max_consecutive_turns {
            return BotToBotDecision::ChainCapReached(self.config.max_consecutive_turns);
        }

        let last_key = (channel_id.to_owned(), bot_id.to_owned());
        if let Some(&last_ts) = state.bot_last_reply.get(&last_key) {
            let elapsed = now_unix.saturating_sub(last_ts);
            if elapsed < self.config.bot_cooldown_secs {
                return BotToBotDecision::CooldownActive {
                    remaining_secs: self.config.bot_cooldown_secs - elapsed,
                };
            }
        }

        let day_bucket = now_unix / 86_400;
        let budget_key = (guild_id.to_owned(), day_bucket);
        let used = state.guild_daily_calls.entry(budget_key).or_insert(0);
        if *used >= self.config.daily_budget_per_guild {
            return BotToBotDecision::DailyBudgetExhausted(self.config.daily_budget_per_guild);
        }
        *used += 1;

        let next_turn = current_chain.saturating_add(1);
        state.channel_chain.insert(channel_id.to_owned(), next_turn);
        state.bot_last_reply.insert(last_key, now_unix);

        BotToBotDecision::Allow {
            chain_turn: next_turn,
        }
    }

    /// A human message resets the consecutive bot-to-bot chain so humans always take priority.
    ///
    /// If the guard state lock is poisoned, the mutation is skipped and subsequent checks
    /// continue to fail closed with [`BotToBotDecision::GuardStateUnavailable`].
    pub fn on_human_message(&self, channel_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.channel_chain.insert(channel_id.to_owned(), 0);
        }
    }

    /// `/stop` kill switch: halts all bots in `channel_id` immediately.
    ///
    /// If the guard state lock is poisoned, subsequent checks already fail closed with
    /// [`BotToBotDecision::GuardStateUnavailable`].
    pub fn stop_channel(&self, channel_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.halted_channels.insert(channel_id.to_owned());
            state.channel_chain.insert(channel_id.to_owned(), 0);
        }
    }

    /// Clears a previous `/stop` halt for `channel_id`.
    ///
    /// If the guard state lock is poisoned, the halt cannot be cleared and checks fail closed
    /// with [`BotToBotDecision::GuardStateUnavailable`].
    pub fn resume_channel(&self, channel_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.halted_channels.remove(channel_id);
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

#[derive(Default)]
struct ProactiveDmState {
    opted_in: HashSet<String>,
    daily_sent: HashMap<(String, u64), u32>,
}

/// Proactive DMs: opt-in only, daily cap, and stop button in every message.
pub struct ProactiveDmController {
    daily_cap_per_user: u32,
    state: Mutex<ProactiveDmState>,
}

impl ProactiveDmController {
    #[must_use]
    pub fn new(daily_cap_per_user: u32) -> Self {
        Self {
            daily_cap_per_user: daily_cap_per_user.max(1),
            state: Mutex::new(ProactiveDmState::default()),
        }
    }

    /// Updates opt-in state for `user_id`.
    ///
    /// If the internal state lock is poisoned, subsequent reads and sends fail closed.
    pub fn set_opt_in(&self, user_id: &str, enabled: bool) {
        if let Ok(mut state) = self.state.lock() {
            if enabled {
                state.opted_in.insert(user_id.to_owned());
            } else {
                state.opted_in.remove(user_id);
            }
        }
    }

    #[must_use]
    pub fn is_opted_in(&self, user_id: &str) -> bool {
        match self.state.lock() {
            Ok(state) => state.opted_in.contains(user_id),
            Err(_) => false,
        }
    }

    /// Prepares a proactive DM only if the user opted in and is under their daily cap.
    ///
    /// Fails closed (returns `None`) if the internal state lock is poisoned.
    pub fn try_prepare(
        &self,
        user_id: &str,
        content: &str,
        now_unix: u64,
    ) -> Option<ProactiveDmPayload> {
        let mut state = self.state.lock().ok()?;
        if !state.opted_in.contains(user_id) {
            return None;
        }
        let day_bucket = now_unix / 86_400;
        let sent_key = (user_id.to_owned(), day_bucket);
        let count = state.daily_sent.entry(sent_key).or_insert(0);
        if *count >= self.daily_cap_per_user {
            return None;
        }
        *count += 1;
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
        match self.opted_in_users.lock() {
            Ok(guard) => guard.contains(user_id),
            Err(_) => false,
        }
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

#[cfg(test)]
mod fail_closed_red_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    fn poison_mutex<T>(lock: &Mutex<T>) {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(_guard) = lock.lock() {
                panic!("intentional mutex poison for Task D fail-closed test");
            }
        }));
        assert!(outcome.is_err(), "expected panic while holding mutex guard");
        assert!(lock.is_poisoned(), "mutex must be poisoned after panic");
    }

    fn bot_req<'a>(
        guild_id: &'a str,
        channel_id: &'a str,
        bot_id: &'a str,
        content: &'a str,
        bot_names: &'a [String],
        is_direct_reply: bool,
        now_unix: u64,
    ) -> BotToBotRequest<'a> {
        BotToBotRequest {
            guild_id,
            channel_id,
            bot_id,
            content,
            bot_names,
            is_direct_reply,
            now_unix,
        }
    }

    #[test]
    fn social_guard_allows_within_cap_and_enforces_cooldown_unpoisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig {
            max_consecutive_turns: 2,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 5,
        });
        let names = vec!["سالم".to_owned()];

        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "يا سالم؟", &names, false, 100)),
            BotToBotDecision::Allow { chain_turn: 1 }
        );
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "سالم", &names, false, 103)),
            BotToBotDecision::CooldownActive { remaining_secs: 5 }
        );
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "سالم", &names, false, 110)),
            BotToBotDecision::Allow { chain_turn: 2 }
        );
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "سالم", &names, false, 120)),
            BotToBotDecision::ChainCapReached(2)
        );
    }

    #[test]
    fn bot_to_bot_denies_when_halted_channels_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig::default());
        let names = vec!["salem".to_owned()];
        guard.stop_channel("c1");
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 100));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "poisoned halted_channels lock must fail closed, got {decision:?}"
        );
    }

    #[test]
    fn bot_to_bot_denies_when_channel_chain_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig {
            max_consecutive_turns: 1,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 10,
        });
        let names = vec!["salem".to_owned()];
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 100)),
            BotToBotDecision::Allow { chain_turn: 1 }
        );
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 200));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "poisoned channel_chain lock must fail closed, got {decision:?}"
        );
    }

    #[test]
    fn bot_to_bot_denies_when_bot_last_reply_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig {
            max_consecutive_turns: 5,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 10,
        });
        let names = vec!["salem".to_owned()];
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 100)),
            BotToBotDecision::Allow { chain_turn: 1 }
        );
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 102));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "poisoned bot_last_reply lock must fail closed, got {decision:?}"
        );
    }

    #[test]
    fn bot_to_bot_denies_when_guild_daily_calls_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig {
            max_consecutive_turns: 5,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 1,
        });
        let names = vec!["salem".to_owned()];
        assert_eq!(
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 100)),
            BotToBotDecision::Allow { chain_turn: 1 }
        );
        guard.on_human_message("c1");
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g1", "c1", "bot-a", "salem", &names, true, 200));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "poisoned guild_daily_calls lock must fail closed, got {decision:?}"
        );
    }

    #[test]
    fn bot_to_bot_denies_arabic_message_when_halted_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig::default());
        let names = vec!["سالم".to_owned(), "نورة".to_owned()];
        let msg = "يا سالم، ممكن ترد عليّ لو سمحت؟";
        guard.stop_channel("ch-ar");
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g-ar", "ch-ar", "bot-ar", msg, &names, false, 300));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "Arabic turn must be denied when halted_channels is poisoned, got {decision:?}"
        );
    }

    #[test]
    fn bot_to_bot_denies_arabic_message_when_budget_lock_poisoned() {
        let guard = BotToBotGuard::new(BotToBotConfig {
            max_consecutive_turns: 5,
            bot_cooldown_secs: 8,
            daily_budget_per_guild: 1,
        });
        let names = vec!["سالم".to_owned()];
        let msg = "يا سالم، إيه رأيك في الموضوع؟";
        assert_eq!(
            guard.check_and_reserve(bot_req("g-ar", "ch-ar", "bot-ar", msg, &names, false, 100)),
            BotToBotDecision::Allow { chain_turn: 1 }
        );
        guard.on_human_message("ch-ar");
        poison_mutex(&guard.state);

        let decision =
            guard.check_and_reserve(bot_req("g-ar", "ch-ar", "bot-ar", msg, &names, false, 200));
        assert!(
            !matches!(decision, BotToBotDecision::Allow { .. }),
            "Arabic turn must be denied when guild_daily_calls is poisoned, got {decision:?}"
        );
    }

    #[test]
    fn proactive_dm_denies_when_daily_sent_lock_poisoned() {
        let dm = ProactiveDmController::new(1);
        dm.set_opt_in("u1", true);
        assert!(dm.try_prepare("u1", "أهلاً بك!", 1_000).is_some());
        poison_mutex(&dm.state);

        let payload = dm.try_prepare("u1", "رسالة عربية إضافية", 1_100);
        assert!(
            payload.is_none(),
            "poisoned daily_sent lock must fail closed, got {payload:?}"
        );
    }

    #[test]
    fn proactive_dm_denies_when_opted_in_lock_poisoned() {
        let dm = ProactiveDmController::new(3);
        dm.set_opt_in("u1", true);
        poison_mutex(&dm.state);

        assert!(!dm.is_opted_in("u1"));
        assert!(dm.try_prepare("u1", "أهلاً بك!", 1_000).is_none());
    }

    #[test]
    fn roast_controller_denies_when_opted_in_lock_poisoned() {
        let roast = RoastController::new();
        roast.set_opt_in("u1", true);
        poison_mutex(&roast.opted_in_users);

        assert!(!roast.can_roast("u1"));
    }
}
