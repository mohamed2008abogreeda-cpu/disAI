use logs_audit::{LogsAuditService, NewConversationEntry};
use memory::{
    ArchiveStore, BackupCipher, ExtractTurnInput, InMemoryDriveFake, MemoryError, MemoryKind,
    MemoryScope, MemoryService, ProfileCard, RecallQuery, RememberInput, ReviewStatus,
};
use settings::SettingsRegistry;
use std::sync::Arc;
use storage::{SecretCipher, SqliteStorage, StoragePort};

async fn setup_memory_service(
    drive: Arc<InMemoryDriveFake>,
    cipher: BackupCipher,
) -> (
    MemoryService,
    Arc<SqliteStorage>,
    Arc<LogsAuditService>,
    Arc<SettingsRegistry>,
) {
    let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
    let logs = Arc::new(LogsAuditService::new(storage.clone()));
    let settings = Arc::new(SettingsRegistry::with_core_defaults().unwrap());
    let svc = MemoryService::new(
        storage.clone(),
        logs.clone(),
        settings.clone(),
        drive as Arc<dyn ArchiveStore>,
        cipher,
    );
    (svc, storage, logs, settings)
}

#[tokio::test]
async fn auto_extraction_uses_review_queue_and_rejects_secret_fixtures() {
    let drive = Arc::new(InMemoryDriveFake::new());
    let (svc, _, _, _) = setup_memory_service(drive, BackupCipher::generate_ephemeral()).await;
    svc.set_secrets_to_redact(vec!["custom-runtime-secret-xyz".to_owned()])
        .unwrap();

    // Safe Arabic statement enters review queue as pending and stays hidden from recall until approved.
    let extracted = svc
        .extract_from_turn(ExtractTurnInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-1".to_owned(),
            user_message: "اسمي كريم وبحب القهوة العربية".to_owned(),
            assistant_reply: "أهلاً يا كريم!".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].review_status, ReviewStatus::Pending.as_str());

    let before_approve = svc
        .recall(RecallQuery {
            guild_id: "guild-1".to_owned(),
            user_id: None,
            bot_id: None,
            query: "قهوة".to_owned(),
            limit: 5,
        })
        .await
        .unwrap();
    assert!(before_approve.is_empty());

    let approved = svc
        .review_memory(&extracted[0].id, true, "owner")
        .await
        .unwrap();
    assert_eq!(approved.review_status, ReviewStatus::Approved.as_str());

    let after_approve = svc
        .recall(RecallQuery {
            guild_id: "guild-1".to_owned(),
            user_id: None,
            bot_id: None,
            query: "قهوه".to_owned(),
            limit: 5,
        })
        .await
        .unwrap();
    assert_eq!(after_approve.len(), 1);

    // Build token fixtures dynamically so static scanners do not treat test strings as live keys.
    let groq_like = format!("{}{}", "gsk_", "000000000000000000000000");
    let discord_like = format!(
        "{}.{}.{}",
        "MTIzNDU2Nzg5MDEyMzQ1Njc4OTA", "AbCdEf", "1234567890123456789012"
    );
    let bearer_like = format!("{} {}", "Bearer", "tok_000000000000000000000");

    let secret_fixtures = [
        format!("اسمي كريم ومفتاحي {groq_like}"),
        format!("تذكّر التوكين {discord_like}"),
        format!("my name is Ali and {bearer_like}"),
        "اسمي كريم وكلمة المرور: my-secret-pass-99".to_owned(),
        "بطاقتي 4532-1234-5678-9010 واحفظها".to_owned(),
        "رقم الهوية: ١٠٢٩٣٨٤٧٥٦".to_owned(),
        "my ssn is 123-45-6789".to_owned(),
        "اسمي كريم custom-runtime-secret-xyz".to_owned(),
    ];

    for fixture in &secret_fixtures {
        let extracted_bad = svc
            .extract_from_turn(ExtractTurnInput {
                bot_id: "bot-1".to_owned(),
                source_guild_id: "guild-1".to_owned(),
                source_user_id: "user-1".to_owned(),
                user_message: fixture.clone(),
                assistant_reply: "لن أحفظ ذلك".to_owned(),
            })
            .await
            .unwrap();
        assert!(
            extracted_bad.is_empty(),
            "secret fixture should not be extracted: {fixture}"
        );

        let manual_res = svc
            .remember(RememberInput {
                bot_id: "bot-1".to_owned(),
                source_guild_id: "guild-1".to_owned(),
                source_user_id: "user-1".to_owned(),
                kind: MemoryKind::Fact,
                text: fixture.clone(),
                pinned: false,
                guild_local_only: false,
                actor_id: "owner".to_owned(),
            })
            .await;
        assert!(
            matches!(manual_res, Err(MemoryError::SecretRejected(_))),
            "manual remember must reject secret fixture: {fixture}"
        );
    }
}

#[tokio::test]
async fn provenance_prevents_merging_different_sources() {
    let drive = Arc::new(InMemoryDriveFake::new());
    let (svc, storage, _, _) =
        setup_memory_service(drive, BackupCipher::generate_ephemeral()).await;

    let m1 = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-a".to_owned(),
            kind: MemoryKind::Fact,
            text: "يسكن في القاهرة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();

    let m2 = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-a".to_owned(),
            kind: MemoryKind::Fact,
            text: "يعمل مهندس برمجيات".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();

    let m_other_user = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-b".to_owned(),
            kind: MemoryKind::Fact,
            text: "يسكن في القاهرة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();

    // Cross-source merge must fail!
    let cross_err = svc
        .consolidate_memories(
            &[m1.id.clone(), m_other_user.id.clone()],
            "يسكنان في القاهرة",
            "owner",
        )
        .await;
    assert!(matches!(cross_err, Err(MemoryError::ProvenanceMismatch(_))));

    // Same-source merge succeeds and preserves provenance.
    let merged = svc
        .consolidate_memories(
            &[m1.id.clone(), m2.id.clone()],
            "مهندس برمجيات يسكن في القاهرة",
            "owner",
        )
        .await
        .unwrap();
    assert_eq!(merged.source_guild_id, "guild-1");
    assert_eq!(merged.source_user_id, "user-a");
    assert!(storage.get_memory_entry(&m1.id).await.unwrap().is_none());
    assert!(storage.get_memory_entry(&m2.id).await.unwrap().is_none());

    // Deduplication keeps identical text from different users intact.
    let dup_a = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-c".to_owned(),
            kind: MemoryKind::Fact,
            text: "يحب الشاي".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();
    let dup_a2 = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-c".to_owned(),
            kind: MemoryKind::Fact,
            text: "يحب الشاي".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();
    let dup_b = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            source_user_id: "user-d".to_owned(),
            kind: MemoryKind::Fact,
            text: "يحب الشاي".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();

    let removed = svc
        .deduplicate_preserving_provenance("owner")
        .await
        .unwrap();
    assert_eq!(removed, 1);
    let remaining_c = storage
        .list_memory_entries(None, None, None, Some("user-c"), 10)
        .await
        .unwrap();
    let remaining_d = storage
        .list_memory_entries(None, None, None, Some("user-d"), 10)
        .await
        .unwrap();
    assert_eq!(remaining_c.len(), 1);
    assert_eq!(remaining_d.len(), 1);
    assert!(remaining_c[0].id == dup_a.id || remaining_c[0].id == dup_a2.id);
    assert_eq!(remaining_d[0].id, dup_b.id);
}

#[tokio::test]
async fn guild_isolation_purges_or_localizes_shared_memory_and_blocks_cross_reads() {
    let drive = Arc::new(InMemoryDriveFake::new());
    let (svc, storage, _, _) =
        setup_memory_service(drive, BackupCipher::generate_ephemeral()).await;

    let from_a = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-a".to_owned(),
            source_user_id: "user-1".to_owned(),
            kind: MemoryKind::Fact,
            text: "نكتة من السيرفر الأول عن البرمجة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();
    let from_b = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-b".to_owned(),
            source_user_id: "user-2".to_owned(),
            kind: MemoryKind::Fact,
            text: "معلومة مشتركة من السيرفر الثاني عن البرمجة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(from_a.scope, MemoryScope::Shared.as_str());
    assert_eq!(from_b.scope, MemoryScope::Shared.as_str());

    // Isolate guild-a without keeping local copies.
    let res = svc
        .set_guild_isolation("guild-a", true, false, "guild-a-owner")
        .await
        .unwrap();
    assert!(!res.shared_memory_enabled);
    assert_eq!(res.affected_entries, 1);
    assert!(storage
        .get_memory_entry(&from_a.id)
        .await
        .unwrap()
        .is_none());

    // guild-a neither reads shared memories from guild-b nor writes to shared memory.
    let recall_a = svc
        .recall(RecallQuery {
            guild_id: "guild-a".to_owned(),
            user_id: None,
            bot_id: None,
            query: "البرمجة".to_owned(),
            limit: 10,
        })
        .await
        .unwrap();
    assert!(recall_a.is_empty());

    let new_in_a = svc
        .remember(RememberInput {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-a".to_owned(),
            source_user_id: "user-1".to_owned(),
            kind: MemoryKind::Fact,
            text: "معلومة محلية بعد العزل عن البرمجة".to_owned(),
            pinned: false,
            guild_local_only: false,
            actor_id: "owner".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(new_in_a.scope, MemoryScope::GuildLocal.as_str());

    // guild-b cannot see guild-a's local entry.
    let recall_b = svc
        .recall(RecallQuery {
            guild_id: "guild-b".to_owned(),
            user_id: None,
            bot_id: None,
            query: "البرمجة".to_owned(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(recall_b.len(), 1);
    assert_eq!(recall_b[0].id, from_b.id);

    // Isolate guild-b WITH keep_local = true: removes from shared, keeps locally for guild-b.
    let res_b = svc
        .set_guild_isolation("guild-b", true, true, "guild-b-owner")
        .await
        .unwrap();
    assert_eq!(res_b.affected_entries, 1);
    let moved_b = storage.get_memory_entry(&from_b.id).await.unwrap().unwrap();
    assert_eq!(moved_b.scope, MemoryScope::GuildLocal.as_str());

    let recall_b_after = svc
        .recall(RecallQuery {
            guild_id: "guild-b".to_owned(),
            user_id: None,
            bot_id: None,
            query: "البرمجة".to_owned(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(recall_b_after.len(), 1);
}

#[tokio::test]
async fn recall_matches_arabic_appendix_a1_fixtures() {
    let drive = Arc::new(InMemoryDriveFake::new());
    let (svc, _, _, _) = setup_memory_service(drive, BackupCipher::generate_ephemeral()).await;

    svc.remember(RememberInput {
        bot_id: "bot-1".to_owned(),
        source_guild_id: "guild-1".to_owned(),
        source_user_id: "user-1".to_owned(),
        kind: MemoryKind::Fact,
        text: "مُحَمَّد وأَحمد في الجامعة وفي مدرسه منذ ٣ أيام إيه".to_owned(),
        pinned: false,
        guild_local_only: false,
        actor_id: "owner".to_owned(),
    })
    .await
    .unwrap();

    for query in [
        "جامعة",
        "بالجامعه",
        "للجامعة",
        "محمد",
        "احمد",
        "إحمد",
        "مدرسة",
        "مدرسه",
        "3 ايام",
        "ايه",
    ] {
        let hits = svc
            .recall(RecallQuery {
                guild_id: "guild-1".to_owned(),
                user_id: None,
                bot_id: None,
                query: query.to_owned(),
                limit: 5,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected A.1 match for query '{query}'");
    }
}

#[tokio::test]
async fn profile_forget_me_and_encrypted_backup_restore_rotation() {
    let drive = Arc::new(InMemoryDriveFake::new());
    let key_b64 = SecretCipher::generate_key_base64();
    let cipher = BackupCipher::from_base64(&key_b64).unwrap();
    let (svc, storage, logs, _) = setup_memory_service(drive.clone(), cipher.clone()).await;

    // Seed profile, memory, and conversation log for user-1 and user-2.
    let mut card1 = ProfileCard::empty("user-1");
    card1.names = vec!["طارق".to_owned()];
    card1.dialect = Some("egyptian".to_owned());
    card1.timezone = Some("Africa/Cairo".to_owned());
    card1.avatar_description = Some("صورة قطة رمادية".to_owned());
    svc.upsert_profile(card1, "user-1").await.unwrap();

    let mut card2 = ProfileCard::empty("user-2");
    card2.names = vec!["نور".to_owned()];
    card2.timezone = Some("Asia/Riyadh".to_owned());
    svc.upsert_profile(card2, "user-2").await.unwrap();

    svc.remember(RememberInput {
        bot_id: "bot-1".to_owned(),
        source_guild_id: "guild-1".to_owned(),
        source_user_id: "user-1".to_owned(),
        kind: MemoryKind::Fact,
        text: "طارق يحب الشاي بالنعناع".to_owned(),
        pinned: true,
        guild_local_only: false,
        actor_id: "owner".to_owned(),
    })
    .await
    .unwrap();

    svc.remember(RememberInput {
        bot_id: "bot-1".to_owned(),
        source_guild_id: "guild-1".to_owned(),
        source_user_id: "user-2".to_owned(),
        kind: MemoryKind::Fact,
        text: "نور تسكن في الرياض".to_owned(),
        pinned: false,
        guild_local_only: false,
        actor_id: "owner".to_owned(),
    })
    .await
    .unwrap();

    logs.record_conversation_entry(
        NewConversationEntry {
            bot_id: "bot-1".to_owned(),
            source_guild_id: "guild-1".to_owned(),
            channel_id: "ch-1".to_owned(),
            message_id: "msg-u1".to_owned(),
            source_user_id: "user-1".to_owned(),
            direction: "inbound".to_owned(),
            content: "أهلاً يا بوت".to_owned(),
            is_dm: false,
            created_at_unix: Some(1_700_000_000),
        },
        &[],
    )
    .await
    .unwrap();

    // Export user-1 data before deletion.
    let export = svc.export_user_data("user-1", "user-1").await.unwrap();
    assert!(export.profile.is_some());
    assert_eq!(export.memories.len(), 1);
    assert_eq!(export.conversations.len(), 1);

    // 1. Create encrypted backup to fake Drive; verify ciphertext contains neither plaintext nor key.
    let backup1 = svc.create_backup("owner").await.unwrap();
    let remote_id_1 = backup1.run.remote_id.clone().unwrap();
    let raw_bytes = drive.raw_bytes(&remote_id_1).unwrap().unwrap();
    let raw_lossy = String::from_utf8_lossy(&raw_bytes);
    assert!(!raw_lossy.contains("طارق"));
    assert!(!raw_lossy.contains("الرياض"));
    assert!(!raw_lossy.contains(key_b64.as_str()));

    // Wrong key cannot decrypt.
    let wrong_cipher = BackupCipher::generate_ephemeral();
    assert!(wrong_cipher.decrypt_bytes(&raw_bytes).is_err());

    // 2. Restore into a fresh database using the same fake Drive and key.
    let (restored_svc, _, _, _) = setup_memory_service(drive.clone(), cipher.clone()).await;
    let restore_outcome = restored_svc
        .restore_backup(&remote_id_1, "owner")
        .await
        .unwrap();
    assert_eq!(restore_outcome.restored_memories, 2);
    assert_eq!(restore_outcome.restored_profiles, 2);
    assert_eq!(
        restored_svc
            .get_profile("user-1")
            .await
            .unwrap()
            .unwrap()
            .names,
        vec!["طارق".to_owned()]
    );

    // 3. /forget-me for user-1 removes memories, profile, logs, and queues backup purge.
    let forget = svc.forget_me("user-1", "user-1").await.unwrap();
    assert_eq!(forget.deleted_memories, 1);
    assert!(forget.deleted_profile);
    assert_eq!(forget.purged_conversation_rows, 1);
    assert!(forget.backup_purge_queued);
    assert!(svc.get_profile("user-1").await.unwrap().is_none());
    assert!(storage
        .list_user_conversations("user-1", 50)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(svc.list_pending_backup_purges().await.unwrap().len(), 1);

    // 4. Next backup rotates/deletes remote_id_1 and leaves only user-2 in Drive.
    let backup2 = svc.create_backup("system").await.unwrap();
    assert_eq!(backup2.rotated_remote_ids, vec![remote_id_1.clone()]);
    assert!(svc.list_pending_backup_purges().await.unwrap().is_empty());
    let remotes = drive.list_backups().await.unwrap();
    assert_eq!(remotes.len(), 1);
    assert_ne!(remotes[0].remote_id, remote_id_1);

    // 5. Simulated Drive upload failure records a failed run + error log.
    drive.set_fail_uploads(true).unwrap();
    assert!(svc.create_backup("owner").await.is_err());
    let runs = svc.list_backup_runs(10).await.unwrap();
    assert_eq!(runs[0].status, "failed");
    assert!(!logs.list_errors(10).await.unwrap().is_empty());
}
