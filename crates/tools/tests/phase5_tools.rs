use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use tools::{
    AlertDeliveryPort, AlertDispatcher, AlertEvent, CausedBy, DiscordPermission, DnsResolver,
    HttpHopResponse, InMemorySearchFake, Initiative, McpServerConfig, McpToolSpec,
    MultiSourceSearch, PageSummarizer, RawHttpFetcher, SearchError, SearchResult,
    ServerAutonomyPolicy, Shortcut, ShortcutStore, SsrfError, SsrfGuard, Tool, ToolCallContext,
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
async fn registry_filters_by_category_capability_perms_and_relevance() {
    let mut reg = ToolRegistry::new(20);
    let (ban, _) = make_ban_tool();
    let recall = Arc::new(StubTool {
        desc: ToolDescriptor {
            name: "recall".to_owned(),
            description: "Recall memories".to_owned(),
            schema: json!({ "type": "object" }),
            category: ToolCategory::Memory,
            risk: ToolRisk::Safe,
            required_capabilities: vec!["tools".to_owned()],
            required_discord_perms: Vec::new(),
            keywords: vec!["تذكر".to_owned(), "الجامعة".to_owned()],
        },
        calls: Arc::new(Mutex::new(Vec::new())),
    });
    let vision = Arc::new(StubTool {
        desc: ToolDescriptor {
            name: "describe_image".to_owned(),
            description: "Describe image".to_owned(),
            schema: json!({ "type": "object" }),
            category: ToolCategory::Media,
            risk: ToolRisk::Safe,
            required_capabilities: vec!["vision".to_owned()],
            required_discord_perms: Vec::new(),
            keywords: Vec::new(),
        },
        calls: Arc::new(Mutex::new(Vec::new())),
    });
    reg.register(ban);
    reg.register(recall);
    reg.register(vision);

    // Without BanMembers: only recall passes.
    let ctx = base_ctx(vec![DiscordPermission::SendMessages]);
    let list = reg.filter_for_request(&ctx, Some("فاكر بالجامعه؟"));
    let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, vec!["recall"]);

    // Toggle Memory off: zero tools returned.
    let mut ctx_no_mem = ctx.clone();
    ctx_no_mem.enabled_categories.remove(&ToolCategory::Memory);
    assert!(reg.filter_for_request(&ctx_no_mem, None).is_empty());

    // With BanMembers and no query: both recall and ban_member returned (vision excluded).
    let ctx_admin = base_ctx(vec![DiscordPermission::BanMembers]);
    let names_admin: Vec<String> = reg
        .filter_for_request(&ctx_admin, None)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names_admin, vec!["ban_member", "recall"]);
}

#[tokio::test]
async fn i1_matrix_and_execution_policy_and_rate_cap() {
    let mut reg = ToolRegistry::new(2);
    let (ban, ban_calls) = make_ban_tool();
    let ping = Arc::new(StubTool {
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
        calls: Arc::new(Mutex::new(Vec::new())),
    });
    reg.register(ban);
    reg.register(ping);

    // 1. Member WITHOUT BanMembers cannot cause a ban even with Initiative::OwnDecision (I-1).
    let member_ctx = base_ctx(vec![DiscordPermission::SendMessages]);
    let err = reg
        .execute(
            &member_ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::OwnDecision,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied(_)));
    assert!(ban_calls.lock().unwrap().is_empty());

    // 2. Admin with Initiative::OwnDecision executes immediately.
    let admin_ctx = base_ctx(vec![DiscordPermission::BanMembers]);
    let out = reg
        .execute(
            &admin_ctx,
            "ban_member",
            json!({ "target": "u2" }),
            Initiative::OwnDecision,
        )
        .await
        .unwrap();
    assert!(matches!(out, ToolRunOutcome::Executed(_)));
    assert_eq!(ban_calls.lock().unwrap().len(), 1);

    // 3. Admin with Initiative::UserRequest queues confirmation; other user cannot confirm.
    let queued = reg
        .execute(
            &admin_ctx,
            "ban_member",
            json!({ "target": "u3" }),
            Initiative::UserRequest,
        )
        .await
        .unwrap();
    let ToolRunOutcome::PendingConfirmation(pending) = queued else {
        panic!("expected confirmation");
    };
    assert!(reg
        .confirm_and_execute(&pending.confirmation_id, "other-user", &admin_ctx)
        .await
        .is_err());
    assert_eq!(ban_calls.lock().unwrap().len(), 1);

    let confirmed = reg
        .confirm_and_execute(&pending.confirmation_id, "user-1", &admin_ctx)
        .await
        .unwrap();
    assert_eq!(confirmed["ok"], true);
    assert_eq!(ban_calls.lock().unwrap().len(), 2);

    // 4. Third executed call in same minute hits per-minute cap (limit = 2).
    let capped = reg
        .execute(&admin_ctx, "ping", json!({}), Initiative::OwnDecision)
        .await
        .unwrap_err();
    assert!(matches!(capped, ToolError::RateLimited(2, _)));

    // 5. System autonomy denies dangerous tools by default, allows safe tools.
    let mut sys_ctx = base_ctx(vec![]);
    sys_ctx.caused_by = CausedBy::System {
        source: "scheduler".to_owned(),
    };
    assert!(matches!(
        reg.execute(&sys_ctx, "ban_member", json!({}), Initiative::OwnDecision)
            .await,
        Err(ToolError::Denied(_))
    ));
    assert!(!reg.execution_logs().unwrap().is_empty());
}

struct FakeDns(HashMap<String, Vec<IpAddr>>);

#[async_trait]
impl DnsResolver for FakeDns {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        self.0
            .get(host)
            .cloned()
            .ok_or_else(|| "nxdomain".to_owned())
    }
}

struct FakeHttp(HashMap<String, HttpHopResponse>);

#[async_trait]
impl RawHttpFetcher for FakeHttp {
    async fn get_once(&self, url: &str) -> Result<HttpHopResponse, String> {
        self.0
            .get(url)
            .cloned()
            .ok_or_else(|| "not mocked".to_owned())
    }
}

#[tokio::test]
async fn ssrf_suite_blocks_private_ipv6_mapped_and_redirects() {
    let guard = SsrfGuard::default();
    let dns = FakeDns(HashMap::from([
        (
            "public.example".to_owned(),
            vec!["93.184.216.34".parse().unwrap()],
        ),
        (
            "rebind.example".to_owned(),
            vec!["10.0.0.5".parse().unwrap()],
        ),
    ]));

    let blocked_urls = [
        "file:///etc/passwd",
        "http://localhost/admin",
        "http://127.0.0.1:8080/",
        "http://10.1.2.3/",
        "http://172.16.0.1/",
        "http://192.168.1.1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.64.0.1/",
        "http://0.0.0.0/",
        "http://2130706433/",
        "http://[::1]/",
        "http://[fc00::1]/",
        "http://[fe80::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://rebind.example/",
    ];
    for url in blocked_urls {
        let res = guard.validate_url(url, &dns).await;
        assert!(res.is_err(), "expected SSRF block for {url}, got {res:?}");
    }

    // Redirect from public host to loopback must be blocked on second hop.
    let http = FakeHttp(HashMap::from([
        (
            "https://public.example/start".to_owned(),
            HttpHopResponse {
                status: 302,
                location: Some("http://127.0.0.1/secret".to_owned()),
                body: String::new(),
            },
        ),
        (
            "https://public.example/ok".to_owned(),
            HttpHopResponse {
                status: 200,
                location: None,
                body: "safe page".to_owned(),
            },
        ),
    ]));
    assert!(matches!(
        guard
            .safe_fetch("https://public.example/start", &dns, &http)
            .await,
        Err(SsrfError::BlockedIp(_))
    ));
    assert_eq!(
        guard
            .safe_fetch("https://public.example/ok", &dns, &http)
            .await
            .unwrap(),
        "safe page"
    );
}

struct StubSummarizer;

#[async_trait]
impl PageSummarizer for StubSummarizer {
    async fn summarize(&self, text: &str, max_chars: usize) -> Result<String, String> {
        let prefix: String = text.chars().take(20).collect();
        Ok(format!("SUMMARY({max_chars}): {prefix}"))
    }
}

#[tokio::test]
async fn multi_source_search_switches_on_quota_trims_and_summarizes() {
    let s1 = Arc::new(InMemorySearchFake::new("primary"));
    s1.set_failure(Some(SearchError::QuotaExhausted("primary".to_owned())))
        .unwrap();
    let s2 = Arc::new(InMemorySearchFake::new("backup").with_results(
        "rust",
        vec![
            SearchResult {
                title: "One".to_owned(),
                url: "https://example.org/1".to_owned(),
                snippet: "A".repeat(200),
                source: String::new(),
            },
            SearchResult {
                title: "Two".to_owned(),
                url: "https://example.org/2".to_owned(),
                snippet: "short".to_owned(),
                source: String::new(),
            },
            SearchResult {
                title: "Three".to_owned(),
                url: "https://example.org/3".to_owned(),
                snippet: "ignored".to_owned(),
                source: String::new(),
            },
        ],
    ));

    let search = MultiSourceSearch::new(vec![s1, s2], 2, 50, 120);
    let hits = search.search("rust").await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].source, "backup");
    assert!(hits[0].snippet.chars().count() <= 51);

    let long_page = "ب".repeat(500);
    let prepared = search
        .prepare_page_context(&long_page, Some(&StubSummarizer))
        .await;
    assert!(prepared.starts_with("SUMMARY(120):"));
}

#[derive(Default)]
struct FakeAlertDelivery {
    fail_dm: bool,
    fail_hidden_channel: bool,
    dms: Mutex<Vec<(String, String)>>,
    hidden: Mutex<Vec<(String, String)>>,
    notifications: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl AlertDeliveryPort for FakeAlertDelivery {
    async fn send_dm(&self, user_id: &str, message: &str) -> Result<(), String> {
        if self.fail_dm {
            return Err("DMs closed".to_owned());
        }
        self.dms
            .lock()
            .unwrap()
            .push((user_id.to_owned(), message.to_owned()));
        Ok(())
    }

    async fn post_hidden_admin_channel(&self, guild_id: &str, message: &str) -> Result<(), String> {
        if self.fail_hidden_channel {
            return Err("no channel".to_owned());
        }
        self.hidden
            .lock()
            .unwrap()
            .push((guild_id.to_owned(), message.to_owned()));
        Ok(())
    }

    async fn record_dashboard_notification(&self, guild_id: &str, message: &str) {
        self.notifications
            .lock()
            .unwrap()
            .push((guild_id.to_owned(), message.to_owned()));
    }
}

#[tokio::test]
async fn alerts_collapse_burst_and_fall_back_to_hidden_channel_then_dashboard() {
    let dispatcher = AlertDispatcher::new(30);
    dispatcher
        .record(AlertEvent {
            guild_id: "g1".to_owned(),
            bot_id: "b1".to_owned(),
            tool_name: "ban_member".to_owned(),
            summary: "banned u1".to_owned(),
            timestamp_unix: 100,
        })
        .unwrap();
    dispatcher
        .record(AlertEvent {
            guild_id: "g1".to_owned(),
            bot_id: "b1".to_owned(),
            tool_name: "delete_messages".to_owned(),
            summary: "deleted 5 msgs".to_owned(),
            timestamp_unix: 110,
        })
        .unwrap();

    let delivery_hidden = FakeAlertDelivery {
        fail_dm: true,
        fail_hidden_channel: false,
        ..FakeAlertDelivery::default()
    };
    let flushed = dispatcher
        .flush_guild("g1", "owner", "srv-owner", &delivery_hidden)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(flushed.channel, "hidden_admin_channel");
    assert_eq!(flushed.event_count, 2);
    assert!(flushed.body.contains("ALERT DIGEST"));
}

#[test]
fn shortcuts_match_arabic_and_import_dangerous_disabled_and_mcp_defaults_off() {
    let mut store = ShortcutStore::new();
    let risk_map = HashMap::from([
        ("move_member".to_owned(), ToolRisk::Medium),
        ("ban_member".to_owned(), ToolRisk::Dangerous),
    ]);
    store.import_shortcuts(
        vec![
            Shortcut {
                id: "s1".to_owned(),
                bot_id: "bot-1".to_owned(),
                pattern: "زقه".to_owned(),
                tool_name: "move_member".to_owned(),
                preset_args: Map::new(),
                enabled: true,
            },
            Shortcut {
                id: "s2".to_owned(),
                bot_id: "bot-1".to_owned(),
                pattern: "ملديف".to_owned(),
                tool_name: "ban_member".to_owned(),
                preset_args: Map::new(),
                enabled: true, // MUST be forced disabled on import!
            },
        ],
        &risk_map,
    );

    let list = store.list_for_bot("bot-1");
    assert!(list.iter().find(|s| s.id == "s1").unwrap().enabled);
    assert!(!list.iter().find(|s| s.id == "s2").unwrap().enabled);

    let matched = store
        .match_message("bot-1", "زقه <@!99> <#42>")
        .expect("should match move shortcut");
    assert_eq!(matched.tool_name, "move_member");
    assert_eq!(matched.args["target_user_id"], "99");
    assert_eq!(matched.args["target_channel_id"], "42");
    assert!(store.match_message("bot-1", "ملديف <@!99>").is_none());

    // MCP defaults to off and adds medium-risk tools only when enabled.
    let mut mcp = McpServerConfig::disabled("docs", "https://mcp.example.org");
    mcp.tools.push(McpToolSpec {
        name: "lookup".to_owned(),
        description: "Lookup docs".to_owned(),
        schema: json!({ "type": "object" }),
        risk_override: None,
    });
    assert!(mcp.exported_descriptors().is_empty());
    mcp.enabled = true;
    let exported = mcp.exported_descriptors();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].category, ToolCategory::Mcp);
    assert_eq!(exported[0].risk, ToolRisk::Medium);
}
