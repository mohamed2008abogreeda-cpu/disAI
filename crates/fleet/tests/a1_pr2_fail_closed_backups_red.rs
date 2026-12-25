//! Red tests for Task A1 PR 2: fail-closed backup cipher and Google Drive archive store
//! initialization in non-development mode (`crates/fleet/src/main.rs:482-508`).
//!
//! References:
//! - PRD invariants I-2 (deletion on request), I-5 (secrets protection), I-14 (learning deletion)
//! - `docs/plans/phase-2.md` — Task A1, PR 2

use memory::BACKUP_KEY_ENV;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use storage::{SecretCipher, MASTER_KEY_ENV};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::task::JoinHandle;

const GDRIVE_ACCESS_TOKEN_ENV: &str = "FLEET_GDRIVE_ACCESS_TOKEN";
const GDRIVE_FOLDER_ID_ENV: &str = "FLEET_GDRIVE_FOLDER_ID";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_GDRIVE_TOKEN: &str = "offline-test-gdrive-token-placeholder";
const TEST_GDRIVE_FOLDER_ID: &str = "offline-test-gdrive-folder-id";

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new(label: &str) -> Self {
        let seq = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "fleet-a1-pr2-{label}-{}-{nanos}-{seq}.db",
            std::process::id()
        ));
        Self { path }
    }

    fn sqlite_url(&self) -> String {
        let normalized = self.path.to_string_lossy().replace('\\', "/");
        format!("sqlite://{normalized}?mode=rwc")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut target = self.path.as_os_str().to_os_string();
            target.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(target));
        }
    }
}

struct StartupFailure {
    exit_code: Option<i32>,
    combined_output: String,
}

fn base_non_dev_command(db: &TempDb) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fleet"));
    for (key, _) in std::env::vars_os() {
        let key_str = key.to_string_lossy();
        if key_str.starts_with("FLEET_")
            || key_str.starts_with("GROQ_")
            || key_str.starts_with("FALLBACK_LLM_")
            || key_str.starts_with("DISCORD_BOT_")
        {
            cmd.env_remove(&key);
        }
    }

    let master_key = SecretCipher::generate_key_base64();
    cmd.arg("--profile")
        .arg("lite")
        .arg("--listen")
        .arg("127.0.0.1:0")
        .arg("--database-url")
        .arg(db.sqlite_url())
        .env(MASTER_KEY_ENV, master_key.as_str())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn read_output_task(handle: Option<JoinHandle<Vec<u8>>>) -> String {
    match handle {
        Some(task) => {
            let bytes = task.await.expect("pipe reader task failed");
            String::from_utf8_lossy(&bytes).into_owned()
        }
        None => String::new(),
    }
}

async fn expect_non_dev_fail_closed(case: &str, mut cmd: Command) -> StartupFailure {
    let mut child = cmd.spawn().expect("failed to spawn fleet binary");

    let stdout_task = child.stdout.take().map(|mut stdout| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            stdout
                .read_to_end(&mut buf)
                .await
                .expect("failed to read fleet stdout");
            buf
        })
    });
    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            stderr
                .read_to_end(&mut buf)
                .await
                .expect("failed to read fleet stderr");
            buf
        })
    });

    let status = match tokio::time::timeout(STARTUP_TIMEOUT, child.wait()).await {
        Ok(wait_result) => wait_result.expect("failed waiting for fleet binary"),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stdout = read_output_task(stdout_task).await;
            let stderr = read_output_task(stderr_task).await;
            panic!(
                "expected fleet in non-dev mode to fail closed ({case}), \
                 but it stayed running past {STARTUP_TIMEOUT:?}.\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    };

    let stdout = read_output_task(stdout_task).await;
    let stderr = read_output_task(stderr_task).await;
    let combined_output = format!("stdout:\n{stdout}\nstderr:\n{stderr}");

    assert!(
        !status.success(),
        "expected non-zero exit status for {case}, got {status}.\n{combined_output}"
    );

    StartupFailure {
        exit_code: status.code(),
        combined_output,
    }
}

#[tokio::test]
async fn non_dev_startup_missing_backup_key_fails_closed() {
    let db = TempDb::new("missing-backup-key");
    let mut cmd = base_non_dev_command(&db);
    cmd.env(GDRIVE_ACCESS_TOKEN_ENV, TEST_GDRIVE_TOKEN)
        .env(GDRIVE_FOLDER_ID_ENV, TEST_GDRIVE_FOLDER_ID);

    let failure = expect_non_dev_fail_closed("missing FLEET_BACKUP_KEY", cmd).await;
    let lower = failure.combined_output.to_ascii_lowercase();
    assert!(
        lower.contains("fleet_backup_key") || lower.contains("backup"),
        "expected backup key error (exit {:?}), got:\n{}",
        failure.exit_code,
        failure.combined_output
    );
}

#[tokio::test]
async fn non_dev_startup_blank_backup_key_fails_closed() {
    let db = TempDb::new("blank-backup-key");
    let mut cmd = base_non_dev_command(&db);
    cmd.env(BACKUP_KEY_ENV, "   ")
        .env(GDRIVE_ACCESS_TOKEN_ENV, TEST_GDRIVE_TOKEN)
        .env(GDRIVE_FOLDER_ID_ENV, TEST_GDRIVE_FOLDER_ID);

    let failure = expect_non_dev_fail_closed("blank FLEET_BACKUP_KEY", cmd).await;
    let lower = failure.combined_output.to_ascii_lowercase();
    assert!(
        lower.contains("fleet_backup_key") || lower.contains("backup"),
        "expected backup key error (exit {:?}), got:\n{}",
        failure.exit_code,
        failure.combined_output
    );
}

#[tokio::test]
async fn non_dev_startup_invalid_backup_key_fails_closed() {
    let db = TempDb::new("invalid-backup-key");
    let mut cmd = base_non_dev_command(&db);
    cmd.env(BACKUP_KEY_ENV, "not-valid-base64!!!")
        .env(GDRIVE_ACCESS_TOKEN_ENV, TEST_GDRIVE_TOKEN)
        .env(GDRIVE_FOLDER_ID_ENV, TEST_GDRIVE_FOLDER_ID);

    let failure = expect_non_dev_fail_closed("invalid FLEET_BACKUP_KEY", cmd).await;
    let lower = failure.combined_output.to_ascii_lowercase();
    assert!(
        lower.contains("fleet_backup_key") || lower.contains("backup"),
        "expected backup key error (exit {:?}), got:\n{}",
        failure.exit_code,
        failure.combined_output
    );
}

#[tokio::test]
async fn non_dev_startup_missing_gdrive_access_token_fails_closed() {
    let db = TempDb::new("missing-gdrive-token");
    let backup_key = SecretCipher::generate_key_base64();
    let mut cmd = base_non_dev_command(&db);
    cmd.env(BACKUP_KEY_ENV, backup_key.as_str())
        .env(GDRIVE_FOLDER_ID_ENV, TEST_GDRIVE_FOLDER_ID);

    let failure = expect_non_dev_fail_closed("missing FLEET_GDRIVE_ACCESS_TOKEN", cmd).await;
    let lower = failure.combined_output.to_ascii_lowercase();
    assert!(
        lower.contains("fleet_gdrive") || lower.contains("gdrive") || lower.contains("drive"),
        "expected Google Drive configuration error (exit {:?}), got:\n{}",
        failure.exit_code,
        failure.combined_output
    );
}

#[tokio::test]
async fn non_dev_startup_missing_gdrive_folder_id_fails_closed() {
    let db = TempDb::new("missing-gdrive-folder");
    let backup_key = SecretCipher::generate_key_base64();
    let mut cmd = base_non_dev_command(&db);
    cmd.env(BACKUP_KEY_ENV, backup_key.as_str())
        .env(GDRIVE_ACCESS_TOKEN_ENV, TEST_GDRIVE_TOKEN);

    let failure = expect_non_dev_fail_closed("missing FLEET_GDRIVE_FOLDER_ID", cmd).await;
    let lower = failure.combined_output.to_ascii_lowercase();
    assert!(
        lower.contains("fleet_gdrive_folder_id")
            || lower.contains("folder")
            || lower.contains("drive"),
        "expected Google Drive folder ID error (exit {:?}), got:\n{}",
        failure.exit_code,
        failure.combined_output
    );
}
