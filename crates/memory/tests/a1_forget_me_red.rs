use async_trait::async_trait;
use logs_audit::LogsAuditService;
use memory::{
    ArchiveStore, BackupCipher, BackupRemoteMeta, GoogleDriveArchiveStore, InMemoryDriveFake,
    MemoryError, MemoryKind, MemoryService, ProfileCard, RememberInput,
};
use settings::SettingsRegistry;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use storage::{SecretCipher, SqliteStorage, StoragePort};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Test wrapper around [`InMemoryDriveFake`] that can simulate remote `list_backups`
/// and `delete_backup` failures and retain archived snapshots for restore-after-rotation tests.
#[derive(Clone, Default)]
struct FaultyArchiveFake {
    inner: InMemoryDriveFake,
    fail_deletes: Arc<Mutex<bool>>,
    fail_lists: Arc<Mutex<bool>>,
    archived_copies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl FaultyArchiveFake {
    fn new() -> Self {
        Self::default()
    }

    fn set_fail_deletes(&self, fail: bool) {
        let mut guard = self.fail_deletes.lock().unwrap();
        *guard = fail;
    }

    fn set_fail_lists(&self, fail: bool) {
        let mut guard = self.fail_lists.lock().unwrap();
        *guard = fail;
    }

    fn snapshot_copy(&self, remote_id: &str) -> Vec<u8> {
        self.archived_copies
            .lock()
            .unwrap()
            .get(remote_id)
            .cloned()
            .expect("snapshot copy must exist")
    }

    fn restore_raw_for_test(&self, remote_id: &str, bytes: Vec<u8>) {
        self.archived_copies
            .lock()
            .unwrap()
            .insert(remote_id.to_owned(), bytes);
    }

    fn has_active_remote(&self, remote_id: &str) -> bool {
        self.inner.raw_bytes(remote_id).unwrap().is_some()
    }
}

#[async_trait]
impl ArchiveStore for FaultyArchiveFake {
    async fn upload_backup(
        &self,
        filename: &str,
        encrypted_bytes: Vec<u8>,
        created_at_unix: i64,
    ) -> Result<BackupRemoteMeta, MemoryError> {
        let meta = self
            .inner
            .upload_backup(filename, encrypted_bytes.clone(), created_at_unix)
            .await?;
        self.archived_copies
            .lock()
            .unwrap()
            .insert(meta.remote_id.clone(), encrypted_bytes);
        Ok(meta)
    }

    async fn download_backup(&self, remote_id: &str) -> Result<Vec<u8>, MemoryError> {
        if let Ok(bytes) = self.inner.download_backup(remote_id).await {
            return Ok(bytes);
        }
        self.archived_copies
            .lock()
            .unwrap()
            .get(remote_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("remote backup '{remote_id}'")))
    }

    async fn list_backups(&self) -> Result<Vec<BackupRemoteMeta>, MemoryError> {
        if *self.fail_lists.lock().unwrap() {
            return Err(MemoryError::Backup(
                "simulated Drive list failure".to_owned(),
            ));
        }
        self.inner.list_backups().await
    }

    async fn delete_backup(&self, remote_id: &str) -> Result<(), MemoryError> {
        if *self.fail_deletes.lock().unwrap() {
            return Err(MemoryError::Backup(
                "simulated Drive delete failure".to_owned(),
            ));
        }
        self.inner.delete_backup(remote_id).await
    }
}

async fn setup_service(
    drive: Arc<FaultyArchiveFake>,
    cipher: BackupCipher,
) -> (MemoryService, Arc<SqliteStorage>) {
    let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
    let logs = Arc::new(LogsAuditService::new(storage.clone()));
    let settings = Arc::new(SettingsRegistry::with_core_defaults().unwrap());
    let svc = MemoryService::new(
        storage.clone(),
        logs,
        settings,
        drive as Arc<dyn ArchiveStore>,
        cipher,
    );
    (svc, storage)
}

async fn seed_arabic_users(svc: &MemoryService) {
    let mut card1 = ProfileCard::empty("user-1");
    card1.names = vec!["طارق".to_owned()];
    card1.dialect = Some("egyptian".to_owned());
    card1.timezone = Some("Africa/Cairo".to_owned());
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
        text: "طارق يحب الشاي بالنعناع ويكتب بلغة رست".to_owned(),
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
}

#[tokio::test]
async fn purge_stays_pending_when_remote_delete_fails() {
    let drive = Arc::new(FaultyArchiveFake::new());
    let cipher = BackupCipher::from_base64(&SecretCipher::generate_key_base64()).unwrap();
    let (svc, _storage) = setup_service(drive.clone(), cipher).await;

    seed_arabic_users(&svc).await;

    let backup1 = svc.create_backup("owner").await.unwrap();
    let remote_id_1 = backup1.run.remote_id.unwrap();

    svc.forget_me("user-1", "user-1").await.unwrap();
    assert_eq!(svc.list_pending_backup_purges().await.unwrap().len(), 1);

    // Simulate Drive refusing to delete the old archive containing user-1's data.
    drive.set_fail_deletes(true);
    let _ = svc.create_backup("system").await;

    // Invariant I-14: because remote_id_1 was NOT deleted, the purge must stay pending.
    let pending = svc.list_pending_backup_purges().await.unwrap();
    assert!(
        pending.iter().any(|p| p.user_id == "user-1"),
        "expected user-1 purge to remain pending when remote delete fails, got: {pending:?}"
    );
    assert!(
        drive.has_active_remote(&remote_id_1),
        "remote_id_1 should still exist on fake Drive after simulated delete failure"
    );
}

#[tokio::test]
async fn purge_stays_pending_when_remote_list_fails() {
    let drive = Arc::new(FaultyArchiveFake::new());
    let cipher = BackupCipher::from_base64(&SecretCipher::generate_key_base64()).unwrap();
    let (svc, _storage) = setup_service(drive.clone(), cipher).await;

    seed_arabic_users(&svc).await;

    let _backup1 = svc.create_backup("owner").await.unwrap();

    svc.forget_me("user-1", "user-1").await.unwrap();
    assert_eq!(svc.list_pending_backup_purges().await.unwrap().len(), 1);

    // Simulate Drive failing to list old archives during purge rotation.
    drive.set_fail_lists(true);
    let _ = svc.create_backup("system").await;

    // Invariant I-14: because old backups could not be listed/rotated, the purge must stay pending.
    let pending = svc.list_pending_backup_purges().await.unwrap();
    assert!(
        pending.iter().any(|p| p.user_id == "user-1"),
        "expected user-1 purge to remain pending when remote list fails, got: {pending:?}"
    );
}

#[tokio::test]
async fn restore_backup_never_resurrects_pending_forgotten_user() {
    let drive = Arc::new(FaultyArchiveFake::new());
    let cipher = BackupCipher::from_base64(&SecretCipher::generate_key_base64()).unwrap();
    let (svc, storage) = setup_service(drive.clone(), cipher).await;

    seed_arabic_users(&svc).await;

    let backup1 = svc.create_backup("owner").await.unwrap();
    let remote_id_1 = backup1.run.remote_id.unwrap();

    // Scenario A: user-1 runs /forget-me (purge pending), then older backup is restored.
    svc.forget_me("user-1", "user-1").await.unwrap();
    assert_eq!(svc.list_pending_backup_purges().await.unwrap().len(), 1);

    svc.restore_backup(&remote_id_1, "owner").await.unwrap();

    assert!(
        svc.get_profile("user-1").await.unwrap().is_none(),
        "forgotten user-1 profile must not be resurrected while purge is pending"
    );
    let user1_memories = storage
        .list_memory_entries(None, None, None, Some("user-1"), 50)
        .await
        .unwrap();
    assert!(
        user1_memories.is_empty(),
        "forgotten user-1 Arabic memories must not be resurrected while purge is pending: {user1_memories:?}"
    );

    // Non-forgotten user-2 must still restore normally.
    assert_eq!(
        svc.get_profile("user-2").await.unwrap().unwrap().names,
        vec!["نور".to_owned()]
    );
}

#[tokio::test]
async fn restore_backup_never_resurrects_forgotten_user_after_purge_rotation() {
    let drive = Arc::new(FaultyArchiveFake::new());
    let cipher = BackupCipher::from_base64(&SecretCipher::generate_key_base64()).unwrap();
    let (svc, storage) = setup_service(drive.clone(), cipher).await;

    seed_arabic_users(&svc).await;

    let backup1 = svc.create_backup("owner").await.unwrap();
    let remote_id_1 = backup1.run.remote_id.unwrap();
    let old_snapshot_bytes = drive.snapshot_copy(&remote_id_1);

    // Scenario B: user-1 runs /forget-me, then backup rotation completes and marks purge processed.
    svc.forget_me("user-1", "user-1").await.unwrap();
    let backup2 = svc.create_backup("system").await.unwrap();
    assert_eq!(backup2.rotated_remote_ids, vec![remote_id_1.clone()]);
    assert!(svc.list_pending_backup_purges().await.unwrap().is_empty());

    // Simulate restoring an older snapshot (e.g., an external/offline copy) containing user-1.
    let stale_id = "stale-external-snapshot-1";
    drive.restore_raw_for_test(stale_id, old_snapshot_bytes);
    svc.restore_backup(stale_id, "owner").await.unwrap();

    // Invariant I-14: tombstone must survive purge rotation so user-1 is never resurrected.
    assert!(
        svc.get_profile("user-1").await.unwrap().is_none(),
        "forgotten user-1 profile must not be resurrected after purge rotation"
    );
    let user1_memories = storage
        .list_memory_entries(None, None, None, Some("user-1"), 50)
        .await
        .unwrap();
    assert!(
        user1_memories.is_empty(),
        "forgotten user-1 Arabic memories must not be resurrected after purge rotation: {user1_memories:?}"
    );

    // Non-forgotten user-2 must still restore normally.
    assert_eq!(
        svc.get_profile("user-2").await.unwrap().unwrap().names,
        vec!["نور".to_owned()]
    );
    let user2_memories = storage
        .list_memory_entries(None, None, None, Some("user-2"), 50)
        .await
        .unwrap();
    assert_eq!(user2_memories.len(), 1);
}

#[tokio::test]
async fn google_drive_list_backups_scopes_to_folder_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let body = r#"{"files":[]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&buf)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    });

    let base = format!("http://{addr}");
    let folder_id = "folder-abc-123";
    let store =
        GoogleDriveArchiveStore::with_endpoints(&base, &base, "test-token", Some(folder_id.into()))
            .unwrap();

    let _ = store.list_backups().await.unwrap();
    let request_line = server.await.unwrap();

    assert!(
        request_line.contains(folder_id),
        "GoogleDriveArchiveStore::list_backups must scope the Drive query to folder_id '{folder_id}', got request line: {request_line}"
    );
}

#[tokio::test]
async fn google_drive_list_backups_paginates_next_page_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let mut request_lines = Vec::new();
        let responses = [
            r#"{"files":[{"id":"file-page-1","name":"backup-1.enc","size":"12"}],"nextPageToken":"tok+1/2="}"#,
            r#"{"files":[{"id":"file-page-2","name":"backup-2.enc","size":"34"}]}"#,
        ];
        for body in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req_line = String::from_utf8_lossy(&buf)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            request_lines.push(req_line);

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
        request_lines
    });

    let base = format!("http://{addr}");
    let store = GoogleDriveArchiveStore::with_endpoints(
        &base,
        &base,
        "test-token",
        Some("folder-paginated".into()),
    )
    .unwrap();

    let files = store.list_backups().await.unwrap();
    let request_lines = server.await.unwrap();

    assert_eq!(request_lines.len(), 2);
    assert!(
        request_lines[0].contains("fields=nextPageToken,files(id,name,size)"),
        "page 1 must request nextPageToken field, got: {}",
        request_lines[0]
    );
    assert!(
        request_lines[1].contains("pageToken=tok%2B1%2F2%3D"),
        "page 2 must send percent-encoded pageToken, got: {}",
        request_lines[1]
    );
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].remote_id, "file-page-1");
    assert_eq!(files[0].filename, "backup-1.enc");
    assert_eq!(files[0].size_bytes, 12);
    assert_eq!(files[1].remote_id, "file-page-2");
    assert_eq!(files[1].filename, "backup-2.enc");
    assert_eq!(files[1].size_bytes, 34);
}

#[tokio::test]
async fn google_drive_list_backups_fails_closed_without_folder_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    for folder_id in [None, Some("   ".to_owned())] {
        let store =
            GoogleDriveArchiveStore::with_endpoints(&base, &base, "test-token", folder_id.clone())
                .unwrap();
        let err = store.list_backups().await;
        assert!(
            matches!(err, Err(MemoryError::Backup(_))),
            "expected MemoryError::Backup for folder_id={folder_id:?}, got: {err:?}"
        );
    }
}

#[tokio::test]
async fn google_drive_list_backups_escapes_special_chars_and_rejects_control_chars() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    for bad_folder_id in [
        "folder\nbad",
        "folder\rbad",
        "folder\0bad",
        "\nfolder",
        "folder\r",
        "folder\x7fbad",
    ] {
        let store = GoogleDriveArchiveStore::with_endpoints(
            &base,
            &base,
            "test-token",
            Some(bad_folder_id.to_owned()),
        )
        .unwrap();
        let err = store.list_backups().await;
        assert!(
            matches!(err, Err(MemoryError::Backup(_))),
            "expected control-char folder_id {bad_folder_id:?} to fail closed, got: {err:?}"
        );
    }

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let body = r#"{"files":[]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&buf)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    });

    let special_folder = "folder 'a' \\b &c #d %e";
    let store = GoogleDriveArchiveStore::with_endpoints(
        &base,
        &base,
        "test-token",
        Some(special_folder.to_owned()),
    )
    .unwrap();
    let _ = store.list_backups().await.unwrap();
    let request_line = server.await.unwrap();

    let expected_query =
        "q=%27folder%20%5C%27a%5C%27%20%5C%5Cb%20%26c%20%23d%20%25e%27%20in%20parents%20and%20trashed%20%3D%20false";
    assert!(
        request_line.contains(expected_query),
        "expected properly escaped and encoded Drive query '{expected_query}', got: {request_line}"
    );
}

#[tokio::test]
async fn forget_me_and_restore_trim_user_id_whitespace() {
    let drive = Arc::new(FaultyArchiveFake::new());
    let cipher = BackupCipher::from_base64(&SecretCipher::generate_key_base64()).unwrap();
    let (svc, storage) = setup_service(drive.clone(), cipher.clone()).await;

    let mut card1 = ProfileCard::empty("user-ws");
    card1.names = vec!["سارة".to_owned()];
    svc.upsert_profile(card1, "user-ws").await.unwrap();

    let mut card2 = ProfileCard::empty("user-ws-2");
    card2.names = vec!["خالد".to_owned()];
    svc.upsert_profile(card2, "user-ws-2").await.unwrap();

    svc.remember(RememberInput {
        bot_id: "bot-1".to_owned(),
        source_guild_id: "guild-1".to_owned(),
        source_user_id: "user-ws".to_owned(),
        kind: MemoryKind::Fact,
        text: "سارة تفضل القهوة العربية".to_owned(),
        pinned: false,
        guild_local_only: false,
        actor_id: "owner".to_owned(),
    })
    .await
    .unwrap();

    svc.remember(RememberInput {
        bot_id: "bot-1".to_owned(),
        source_guild_id: "guild-1".to_owned(),
        source_user_id: "user-ws-2".to_owned(),
        kind: MemoryKind::Fact,
        text: "خالد يعيش في جدة".to_owned(),
        pinned: false,
        guild_local_only: false,
        actor_id: "owner".to_owned(),
    })
    .await
    .unwrap();

    let backup1 = svc.create_backup("owner").await.unwrap();
    let remote_id_1 = backup1.run.remote_id.unwrap();
    let stale_bytes = drive.snapshot_copy(&remote_id_1);

    // Forget with surrounding whitespace.
    svc.forget_me(" user-ws ", " user-ws ").await.unwrap();
    let pending = svc.list_pending_backup_purges().await.unwrap();
    assert!(
        pending.iter().any(|p| p.user_id == "user-ws"),
        "forget_me must persist trimmed user_id, got: {pending:?}"
    );
    assert!(svc.get_profile("user-ws").await.unwrap().is_none());

    // Restoring backup1 must skip "user-ws" while keeping "user-ws-2".
    let restore1 = svc.restore_backup(&remote_id_1, "owner").await.unwrap();
    assert_eq!(restore1.skipped_purged_users, 1);
    assert!(svc.get_profile("user-ws").await.unwrap().is_none());
    let ws1_memories = storage
        .list_memory_entries(None, None, None, Some("user-ws"), 50)
        .await
        .unwrap();
    assert!(ws1_memories.is_empty());

    // Seed a legacy whitespace-padded purge record for user-ws-2 and ensure create_backup
    // and restore_backup both trim before matching against stored/snapshot user IDs.
    storage
        .enqueue_backup_purge(&storage::BackupPurgeQueueRecord {
            id: "purge-ws-2".to_owned(),
            user_id: "  user-ws-2  ".to_owned(),
            requested_at_unix: 100,
            processed_at_unix: None,
        })
        .await
        .unwrap();

    let backup2 = svc.create_backup("system").await.unwrap();
    let remote_id_2 = backup2.run.remote_id.unwrap();
    let raw2 = drive.snapshot_copy(&remote_id_2);
    let plain2 = cipher.decrypt_bytes(&raw2).unwrap();
    let snap2: memory::BackupSnapshot = serde_json::from_slice(&plain2).unwrap();
    assert!(
        snap2
            .profiles
            .iter()
            .all(|p| p.user_id.trim() != "user-ws" && p.user_id.trim() != "user-ws-2"),
        "create_backup must exclude trimmed forgotten users from snapshot profiles"
    );
    assert!(
        snap2.memories.iter().all(|m| {
            m.source_user_id.trim() != "user-ws" && m.source_user_id.trim() != "user-ws-2"
        }),
        "create_backup must exclude trimmed forgotten users from snapshot memories"
    );

    let stale_id = "stale-ws-snapshot";
    drive.restore_raw_for_test(stale_id, stale_bytes);
    let restore2 = svc.restore_backup(stale_id, "owner").await.unwrap();
    assert_eq!(restore2.skipped_purged_users, 2);
}
