use async_trait::async_trait;
use core_types::{BotId, GuildId, PersonaId, UserId};
use discord_adapter::{InMemoryDiscordFake, InboundMessage};
use llm_router::{
    ChainTarget, Clock, LlmError, LlmProvider, LlmRequest, LlmResponse, LlmRouter, ModelSlot,
    ProviderQuota,
};
use logs_audit::LogsAuditService;
use memory::{
    ArchiveStore, BackupCipher, InMemoryDriveFake, MemoryKind, MemoryService, RecallQuery,
    RememberInput,
};
use orchestrator::{TriggerFilter, TurnEngine, TurnOutcome};
use persona::{PersonaConfig, PersonaRegistry, ToneProfile};
use settings::SettingsRegistry;
use std::sync::{Arc, Mutex};
use storage::{SqliteStorage, StoragePort};

struct FixedClock(u64);

impl Clock for FixedClock {
    fn now_unix(&self) -> u64 {
        self.0
    }
}

struct CaptureLlm {
    seen_prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl LlmProvider for CaptureLlm {
    fn id(&self) -> &str {
        "capture-llm"
    }

    async fn chat(&self, model: &str, req: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let joined = req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.seen_prompts.lock().unwrap().push(joined);
        Ok(LlmResponse {
            provider_id: "capture-llm".to_owned(),
            model: model.to_owned(),
            content: "تمام يا سيدي!".to_owned(),
            prompt_tokens: 20,
            completion_tokens: 5,
            latency_ms: 1,
        })
    }
}

#[tokio::test]
async fn orchestrator_memory_commands_and_context_injection() {
    let clock = Arc::new(FixedClock(1_700_000_000));
    let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
    let logs = Arc::new(LogsAuditService::new(storage.clone()));
    let settings = Arc::new(SettingsRegistry::with_core_defaults().unwrap());
    let drive = Arc::new(InMemoryDriveFake::new());
    let memory = Arc::new(MemoryService::new(
        storage.clone(),
        logs.clone(),
        settings.clone(),
        drive as Arc<dyn ArchiveStore>,
        BackupCipher::generate_ephemeral(),
    ));

    let personas = PersonaRegistry::new();
    personas
        .bind_persona(
            BotId::new("bot-1"),
            PersonaConfig {
                id: PersonaId::new("p1"),
                name: "فارس".to_owned(),
                description: "مساعد".to_owned(),
                description_enabled: true,
                personality: "هادئ".to_owned(),
                personality_enabled: true,
                speech_style: "بسيط".to_owned(),
                speech_style_enabled: true,
                pinned_dialect: None,
                tone_profile: ToneProfile::Neutral,
                profanity_level: 0,
                greeting_message: "أهلاً".to_owned(),
                trigger_words: vec!["فارس".to_owned()],
                lore_enabled: false,
                lore: vec![],
            },
            "owner",
        )
        .unwrap();

    let seen_prompts = Arc::new(Mutex::new(Vec::new()));
    let router = LlmRouter::new(clock.clone());
    router
        .register_provider(
            Arc::new(CaptureLlm {
                seen_prompts: seen_prompts.clone(),
            }),
            ProviderQuota {
                rpm_limit: 50,
                rpd_limit: 500,
                tpm_limit: 50_000,
            },
        )
        .unwrap();
    router
        .set_default_chain(
            ModelSlot::Chat,
            vec![ChainTarget {
                provider_id: "capture-llm".to_owned(),
                model: "m1".to_owned(),
            }],
        )
        .unwrap();

    let discord = Arc::new(InMemoryDiscordFake::new());
    let engine = TurnEngine::new(
        TriggerFilter::new(clock),
        personas,
        router,
        discord.clone(),
        logs.clone(),
        settings,
    )
    .with_memory(memory.clone());

    let bot_id = BotId::new("bot-1");
    let mk_msg = |id: &str, content: &str, mention: bool| InboundMessage {
        guild_id: GuildId::new("guild-1"),
        channel_id: "ch-1".to_owned(),
        message_id: id.to_owned(),
        author_id: UserId::new("user-1"),
        author_is_bot: false,
        content: content.to_owned(),
        mentions_bot: mention,
        is_reply_to_bot: false,
        is_dm: false,
        created_at_unix: 1_700_000_000,
    };

    // 1. /privacy discloses providers, retention, and memory sharing status.
    let priv_out = engine
        .handle_message(&bot_id, &mk_msg("m1", "/privacy", false))
        .await
        .unwrap();
    match priv_out {
        TurnOutcome::Replied { content, .. } => {
            assert!(content.contains("capture-llm"));
            assert!(content.contains("/forget-me"));
        }
        TurnOutcome::Ignored => panic!("expected privacy reply"),
    }

    // 2. /profile edit + view + export
    engine
        .handle_message(&bot_id, &mk_msg("m2", "/profile edit name سليم", false))
        .await
        .unwrap();
    let prof_view = engine
        .handle_message(&bot_id, &mk_msg("m3", "/profile view", false))
        .await
        .unwrap();
    match prof_view {
        TurnOutcome::Replied { content, .. } => assert!(content.contains("سليم")),
        TurnOutcome::Ignored => panic!("expected profile reply"),
    }

    // 3. Approved memory gets injected on Arabic-normalized query.
    memory
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-1".to_owned(),
            kind: MemoryKind::Fact,
            text: "يدرس الهندسة في الجامعة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();

    engine
        .handle_message(&bot_id, &mk_msg("m4", "اخبارك بالجامعه ايه؟", true))
        .await
        .unwrap();
    {
        let prompts = seen_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("سليم"));
        assert!(prompts[0].contains("يدرس الهندسة في الجامعة"));
    }

    // 4. Safe fact in normal turn enters review queue; /forget-me clears everything.
    engine
        .handle_message(&bot_id, &mk_msg("m5", "بحب القهوة التركي", true))
        .await
        .unwrap();
    assert_eq!(memory.list_review_queue(None, 20).await.unwrap().len(), 1);

    let forget_out = engine
        .handle_message(&bot_id, &mk_msg("m6", "/forget-me", false))
        .await
        .unwrap();
    match forget_out {
        TurnOutcome::Replied { content, .. } => assert!(content.contains("تم حذف بياناتك")),
        TurnOutcome::Ignored => panic!("expected forget-me reply"),
    }
    assert!(memory.get_profile("user-1").await.unwrap().is_none());
    assert!(memory
        .recall(RecallQuery {
            guild_id: "guild-1".to_owned(),
            user_id: None,
            bot_id: None,
            query: "جامعة".to_owned(),
            limit: 5,
        })
        .await
        .unwrap()
        .is_empty());
    assert!(storage
        .list_user_conversations("user-1", 50)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(memory.list_pending_backup_purges().await.unwrap().len(), 1);
}
