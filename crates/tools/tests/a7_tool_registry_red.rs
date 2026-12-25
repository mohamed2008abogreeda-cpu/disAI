use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use tools::{
    CausedBy, DiscordPermission, Initiative, ServerAutonomyPolicy, Tool, ToolCallContext,
    ToolCategory, ToolDescriptor, ToolError, ToolRegistry, ToolRisk, ToolRunOutcome,
};

struct StubTool {
    desc: ToolDescriptor,
    calls: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl Tool for StubTool {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.desc
    }

    async fn run(&self, _ctx: &ToolCallContext, args: Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push(args.clone());
        Ok(json!({ "ok": true, "tool": self.desc.name, "args": args }))
    }
}

fn base_ctx(perms: Vec<DiscordPermission>) -> ToolCallContext {
    ToolCallContext {
        bot_id: "bot-1".to_owned(),
        guild_id: "guild-1".to_owned(),
        channel_id: "chan-1".to_owned(),
        model_capabilities: BTreeSet::from(["chat".to_owned(), "tools".to_owned()]),
        bot_discord_perms: perms.iter().copied().collect(),
        enabled_categories: BTreeSet::from([
            ToolCategory::Memory,
            ToolCategory::Discord,
            ToolCategory::Search,
            ToolCategory::Utility,
            ToolCategory::Mcp,
        ]),
        disabled_tools: BTreeSet::new(),
        caused_by: CausedBy::Human {
            user_id: "user-1".to_owned(),
            discord_permissions: perms.into_iter().collect(),
        },
        autonomy: ServerAutonomyPolicy::default(),
        now_unix: 1_700_000_000,
    }
}

fn make_ping_tool() -> (Arc<StubTool>, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(StubTool {
        desc: ToolDescriptor {
            name: "ping".to_owned(),
            description: "Ping".to_owned(),
            schema: json!({ "type": "object" }),
            category: ToolCategory::Utility,
            risk: ToolRisk::Safe,
            required_capabilities: vec!["tools".to_owned()],
            required_discord_perms: Vec::new(),
            keywords: Vec::new(),
        },
        calls: calls.clone(),
    });
    (tool, calls)
}

fn make_vision_tool() -> (Arc<StubTool>, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(StubTool {
        desc: ToolDescriptor {
            name: "describe_image".to_owned(),
            description: "Describe image".to_owned(),
            schema: json!({ "type": "object" }),
            category: ToolCategory::Utility,
            risk: ToolRisk::Safe,
            required_capabilities: vec!["vision".to_owned()],
            required_discord_perms: Vec::new(),
            keywords: Vec::new(),
        },
        calls: calls.clone(),
    });
    (tool, calls)
}

fn make_ban_tool() -> (Arc<StubTool>, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(StubTool {
        desc: ToolDescriptor {
            name: "ban_member".to_owned(),
            description: "Ban a member".to_owned(),
            schema: json!({ "type": "object" }),
            category: ToolCategory::Discord,
            risk: ToolRisk::Dangerous,
            required_capabilities: vec!["tools".to_owned()],
            required_discord_perms: vec![DiscordPermission::BanMembers],
            keywords: vec!["حظر".to_owned(), "ban".to_owned()],
        },
        calls: calls.clone(),
    });
    (tool, calls)
}

#[tokio::test]
async fn execute_rejects_disabled_tool() {
    let mut reg = ToolRegistry::new(10);
    let (ping, calls) = make_ping_tool();
    reg.register(ping);

    let mut ctx = base_ctx(vec![]);
    ctx.disabled_tools.insert("ping".to_owned());

    let res = reg
        .execute(&ctx, "ping", json!({}), Initiative::OwnDecision)
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied for disabled tool, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn execute_rejects_disabled_category() {
    let mut reg = ToolRegistry::new(10);
    let (ping, calls) = make_ping_tool();
    reg.register(ping);

    let mut ctx = base_ctx(vec![]);
    ctx.enabled_categories.remove(&ToolCategory::Utility);

    let res = reg
        .execute(&ctx, "ping", json!({}), Initiative::OwnDecision)
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied for tool in disabled category, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn execute_rejects_missing_model_capability() {
    let mut reg = ToolRegistry::new(10);
    let (vision, calls) = make_vision_tool();
    reg.register(vision);

    let ctx = base_ctx(vec![]);
    let res = reg
        .execute(&ctx, "describe_image", json!({}), Initiative::OwnDecision)
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied when model lacks required capability, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn execute_rejects_missing_bot_discord_permission() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    // Human has BanMembers, but the bot itself lacks BanMembers.
    let mut ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    ctx.bot_discord_perms.clear();

    let res = reg
        .execute(
            &ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::OwnDecision,
        )
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied when bot lacks required Discord permission, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn confirm_rejects_different_bot_id() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    let ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    let queued = reg
        .execute(
            &ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::UserRequest,
        )
        .await
        .unwrap();
    let ToolRunOutcome::PendingConfirmation(pending) = queued else {
        panic!("expected PendingConfirmation");
    };

    let mut other_bot_ctx = ctx.clone();
    other_bot_ctx.bot_id = "bot-2".to_owned();

    let res = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &other_bot_ctx)
        .await;
    assert!(
        matches!(res, Err(ToolError::ConfirmationNotFound(_))),
        "expected ConfirmationNotFound for mismatched bot_id, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn confirm_rejects_different_guild_id() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    let ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    let queued = reg
        .execute(
            &ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::UserRequest,
        )
        .await
        .unwrap();
    let ToolRunOutcome::PendingConfirmation(pending) = queued else {
        panic!("expected PendingConfirmation");
    };

    let mut other_guild_ctx = ctx.clone();
    other_guild_ctx.guild_id = "guild-2".to_owned();

    let res = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &other_guild_ctx)
        .await;
    assert!(
        matches!(res, Err(ToolError::ConfirmationNotFound(_))),
        "expected ConfirmationNotFound for mismatched guild_id, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn confirm_is_single_use() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    let ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    let queued = reg
        .execute(
            &ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::UserRequest,
        )
        .await
        .unwrap();
    let ToolRunOutcome::PendingConfirmation(pending) = queued else {
        panic!("expected PendingConfirmation");
    };

    let first = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &ctx)
        .await;
    assert!(
        first.is_ok(),
        "first confirmation should succeed: {first:?}"
    );
    assert_eq!(calls.lock().unwrap().len(), 1);

    let second = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &ctx)
        .await;
    assert!(
        matches!(second, Err(ToolError::ConfirmationNotFound(_))),
        "replayed confirmation must be rejected, got {second:?}"
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn confirm_rejects_disabled_tool_at_confirm_time() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    let ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    let queued = reg
        .execute(
            &ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::UserRequest,
        )
        .await
        .unwrap();
    let ToolRunOutcome::PendingConfirmation(pending) = queued else {
        panic!("expected PendingConfirmation");
    };

    let mut disabled_ctx = ctx.clone();
    disabled_ctx.disabled_tools.insert("ban_member".to_owned());

    let res = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &disabled_ctx)
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied when tool is disabled at confirmation time, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn own_decision_never_bypasses_i1_for_unpermitted_human() {
    let mut reg = ToolRegistry::new(10);
    let (ban, calls) = make_ban_tool();
    reg.register(ban);

    // Owner decision 6.3: I-1 must never be bypassed by Initiative::OwnDecision.
    let member_ctx = base_ctx(vec![DiscordPermission::SendMessages]);
    let res = reg
        .execute(
            &member_ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::OwnDecision,
        )
        .await;
    assert!(
        matches!(res, Err(ToolError::Denied(_))),
        "expected Denied for human lacking BanMembers under OwnDecision, got {res:?}"
    );
    assert!(calls.lock().unwrap().is_empty());
}
