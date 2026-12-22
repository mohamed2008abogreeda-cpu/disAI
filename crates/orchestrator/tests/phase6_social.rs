use orchestrator::social::{
    run_dice, run_roleplay_action, BotToBotConfig, BotToBotDecision, BotToBotGuard,
    BotToBotRequest, GreetingConfig, ProactiveDmController, RoastController, SocialUsageStats,
};

#[test]
fn bot_to_bot_chain_cap_cooldown_human_reset_stop_and_daily_budget() {
    let guard = BotToBotGuard::new(BotToBotConfig {
        max_consecutive_turns: 2,
        bot_cooldown_secs: 8,
        daily_budget_per_guild: 3,
    });
    let names = vec!["سالم".to_owned(), "salem".to_owned()];

    let req =
        |bot_id: &'static str, content: &'static str, is_direct_reply: bool, now_unix: u64| {
            BotToBotRequest {
                guild_id: "g1",
                channel_id: "c1",
                bot_id,
                content,
                bot_names: &names,
                is_direct_reply,
                now_unix,
            }
        };

    // Irrelevant message makes zero calls.
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "الطقس جميل", false, 100)),
        BotToBotDecision::SkipIrrelevant
    );

    // Turn 1 allowed.
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "يا سالم إيه رأيك؟", false, 100)),
        BotToBotDecision::Allow { chain_turn: 1 }
    );

    // Same bot within cooldown (8s) is blocked.
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم؟", false, 104)),
        BotToBotDecision::CooldownActive { remaining_secs: 4 }
    );

    // Another bot replies -> turn 2 allowed (reaches chain cap = 2).
    assert_eq!(
        guard.check_and_reserve(req("bot-b", "رد مباشر", true, 105)),
        BotToBotDecision::Allow { chain_turn: 2 }
    );

    // Third consecutive bot turn stops at chain cap.
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم", false, 120)),
        BotToBotDecision::ChainCapReached(2)
    );

    // Human message resets chain -> turn 1 allowed again (uses 3rd and last daily call).
    guard.on_human_message("c1");
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم", false, 125)),
        BotToBotDecision::Allow { chain_turn: 1 }
    );

    // Next call hits daily budget (3).
    assert_eq!(
        guard.check_and_reserve(req("bot-b", "سالم", false, 140)),
        BotToBotDecision::DailyBudgetExhausted(3)
    );

    // /stop halts channel immediately.
    guard.stop_channel("c1");
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم", false, 999)),
        BotToBotDecision::HaltedByStopCommand
    );
    guard.resume_channel("c1");
    assert_eq!(
        guard.check_and_reserve(req("bot-a", "سالم", false, 90_000)),
        BotToBotDecision::Allow { chain_turn: 1 }
    );
}

#[test]
fn proactive_dm_opt_in_cap_stop_button_greeting_roast_and_utilities() {
    // Proactive DMs default off.
    let dm = ProactiveDmController::new(1);
    assert!(dm.try_prepare("u1", "أهلاً!", 1_000).is_none());
    dm.set_opt_in("u1", true);
    let payload = dm
        .try_prepare("u1", "أخبارك؟", 1_000)
        .expect("opted-in user gets DM");
    assert!(payload.includes_stop_button);
    assert!(payload.stop_action_id.contains("u1"));
    // Daily cap (1) blocks second DM same day.
    assert!(dm.try_prepare("u1", "تانية", 1_100).is_none());
    // Stop opt-out blocks next day too.
    dm.set_opt_in("u1", false);
    assert!(dm.try_prepare("u1", "بكرة", 90_000).is_none());

    // Greeting defaults off; renders only when enabled with channel.
    let mut greet = GreetingConfig::default();
    assert!(!greet.enabled);
    assert!(greet.render_for_member("<@u1>").is_none());
    greet.enabled = true;
    greet.channel_id = Some("welcome".to_owned());
    let (chan, text) = greet.render_for_member("<@u1>").unwrap();
    assert_eq!(chan, "welcome");
    assert!(text.contains("<@u1>"));

    // Roast mode is strictly opt-in and stopped by /stop.
    let roast = RoastController::new();
    assert!(!roast.can_roast("u1"));
    roast.set_opt_in("u1", true);
    assert!(roast.can_roast("u1"));
    roast.stop_for_user("u1");
    assert!(!roast.can_roast("u1"));

    // Utilities are toggleable.
    assert!(run_dice(false, 2, 6, 42).is_none());
    let dice = run_dice(true, 2, 6, 42).unwrap();
    assert_eq!(dice.command, "dice 2d6");
    assert!(dice.output.contains("المجموع"));

    assert!(run_roleplay_action(false, "hug", "Ali", "Mona").is_none());
    let rp = run_roleplay_action(true, "hug", "Ali", "Mona").unwrap();
    assert!(rp.output.contains("يعانق"));

    let stats = SocialUsageStats {
        utility_calls: 2,
        ..SocialUsageStats::default()
    };
    assert_eq!(stats.utility_calls, 2);
}
