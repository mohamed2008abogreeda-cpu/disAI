//! Task D integration tests for social guard rails (PRD I-11, section 7.2).
//!
//! All `Mutex` fields on `BotToBotGuard`, `ProactiveDmController`, and
//! `RoastController` are private, so lock-poisoning Red tests live in
//! `crates/orchestrator/src/social.rs` (`#[cfg(test)] mod fail_closed_red_tests`)
//! to avoid weakening encapsulation.

use orchestrator::social::{
    BotToBotConfig, BotToBotDecision, BotToBotGuard, BotToBotRequest, ProactiveDmController,
};

#[test]
fn social_turn_cap_cooldown_halt_and_arabic_match_unpoisoned() {
    let guard = BotToBotGuard::new(BotToBotConfig {
        max_consecutive_turns: 2,
        bot_cooldown_secs: 8,
        daily_budget_per_guild: 3,
    });
    let names = vec!["سالم".to_owned()];
    let req = |bot_id: &'static str, content: &'static str, now_unix: u64| BotToBotRequest {
        guild_id: "g-ar",
        channel_id: "ch-ar",
        bot_id,
        content,
        bot_names: &names,
        is_direct_reply: false,
        now_unix,
    };

    assert_eq!(
        guard.check_and_reserve(req("bot-a", "يا سالم، كيف حالك؟", 100)),
        BotToBotDecision::Allow { chain_turn: 1 }
    );
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم؟", 105)),
        BotToBotDecision::CooldownActive { remaining_secs: 3 }
    );
    assert_eq!(
        guard.check_and_reserve(req("bot-b", "يا سالم، سؤال ثاني", 106)),
        BotToBotDecision::Allow { chain_turn: 2 }
    );
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "يا سالم", 120)),
        BotToBotDecision::ChainCapReached(2)
    );

    guard.stop_channel("ch-ar");
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "يا سالم", 1_000)),
        BotToBotDecision::HaltedByStopCommand
    );
}

#[test]
fn proactive_dm_opt_in_and_daily_cap_unpoisoned() {
    let dm = ProactiveDmController::new(1);
    assert!(dm.try_prepare("u1", "أهلاً بك!", 1_000).is_none());

    dm.set_opt_in("u1", true);
    let payload = dm
        .try_prepare("u1", "مرحباً! هذه رسالة تجريبية.", 1_000)
        .expect("opted-in user under cap should receive DM payload");
    assert!(payload.includes_stop_button);
    assert!(dm.try_prepare("u1", "رسالة ثانية", 1_100).is_none());
}
