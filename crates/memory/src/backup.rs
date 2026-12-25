//! Client-side AES-256-GCM encrypted offsite backup and restore (`ArchiveStore` port).
//!
//! The encryption key lives exclusively outside Drive (`FLEET_BACKUP_KEY` or operator
//! password manager) and is never serialized inside the backup object or metadata.

use crate::MemoryError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use storage::{GuildMemoryPolicyRecord, MemoryEntryRecord, ProfileCardRecord, SecretCipher};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Environment variable holding the base64-encoded 32-byte backup encryption key.
pub const BACKUP_KEY_ENV: &str = "FLEET_BACKUP_KEY";

const BACKUP_FORMAT_MAGIC: &[u8; 4] = b"FLBK";
const BACKUP_FORMAT_VERSION: u8 = 1;
const MAX_DRIVE_LIST_PAGES: usize = 1000;

/// Client-side AES-256-GCM backup cipher whose key never leaves memory or enters Drive.
#[derive(Clone)]
pub struct BackupCipher {
    inner: SecretCipher,
}

impl fmt::Debug for BackupCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupCipher")
            .field("inner", &"[REDACTED]")
            .finish()
    }
}

impl BackupCipher {
    /// Generates an ephemeral random backup cipher (used in tests or dev mode).
    #[must_use]
    pub fn generate_ephemeral() -> Self {
        Self {
            inner: SecretCipher::generate_ephemeral(),
        }
    }

    /// Loads the backup cipher from `FLEET_BACKUP_KEY` in the environment.
    pub fn from_env() -> Result<Self, MemoryError> {
        let raw = std::env::var(BACKUP_KEY_ENV).map_err(|_| {
            MemoryError::Backup(format!(
                "missing backup encryption key environment variable '{BACKUP_KEY_ENV}'"
            ))
        })?;
        let raw = Zeroizing::new(raw);
        Self::from_base64(&raw)
    }

    /// Constructs a backup cipher from a base64-encoded 32-byte key.
    pub fn from_base64(encoded: &str) -> Result<Self, MemoryError> {
        let inner = SecretCipher::from_base64(encoded)
            .map_err(|e| MemoryError::Backup(format!("invalid backup key: {e}")))?;
        Ok(Self { inner })
    }

    /// Encrypts plaintext backup bytes into a self-describing binary envelope
    /// containing only magic, version, 12-byte nonce, and AES-256-GCM ciphertext.
    ///
    /// The key is **never** included in the output.
    pub fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<Vec<u8>, MemoryError> {
        let blob = self
            .inner
            .encrypt(plaintext)
            .map_err(|e| MemoryError::Backup(format!("backup encryption failed: {e}")))?;
        let mut out = Vec::with_capacity(6 + blob.nonce.len() + blob.ciphertext.len());
        out.extend_from_slice(BACKUP_FORMAT_MAGIC);
        out.push(BACKUP_FORMAT_VERSION);
        out.push(
            u8::try_from(blob.nonce.len())
                .map_err(|_| MemoryError::Backup("nonce length exceeds u8".to_owned()))?,
        );
        out.extend_from_slice(&blob.nonce);
        out.extend_from_slice(&blob.ciphertext);
        Ok(out)
    }

    /// Decrypts a backup envelope created by [`BackupCipher::encrypt_bytes`].
    pub fn decrypt_bytes(&self, envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, MemoryError> {
        if envelope.len() < 6 || &envelope[0..4] != BACKUP_FORMAT_MAGIC {
            return Err(MemoryError::Backup(
                "invalid backup envelope header".to_owned(),
            ));
        }
        if envelope[4] != BACKUP_FORMAT_VERSION {
            return Err(MemoryError::Backup(format!(
                "unsupported backup envelope version {}",
                envelope[4]
            )));
        }
        let nonce_len = usize::from(envelope[5]);
        if envelope.len() < 6 + nonce_len {
            return Err(MemoryError::Backup(
                "truncated backup envelope nonce".to_owned(),
            ));
        }
        let nonce = &envelope[6..6 + nonce_len];
        let ciphertext = &envelope[6 + nonce_len..];
        self.inner
            .decrypt(ciphertext, nonce)
            .map_err(|e| MemoryError::Backup(format!("backup decryption failed: {e}")))
    }
}

/// Plaintext structured backup snapshot serialized prior to client-side encryption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupSnapshot {
    pub schema_version: u32,
    pub created_at_unix: i64,
    pub memories: Vec<MemoryEntryRecord>,
    pub profiles: Vec<ProfileCardRecord>,
    pub guild_policies: Vec<GuildMemoryPolicyRecord>,
}

/// Metadata returned by [`ArchiveStore`] for an uploaded encrypted backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRemoteMeta {
    pub remote_id: String,
    pub filename: String,
    pub size_bytes: usize,
    pub created_at_unix: i64,
}

/// Pluggable offsite archive storage trait (PRD section 7.4).
#[async_trait]
pub trait ArchiveStore: Send + Sync {
    /// Uploads encrypted backup bytes and returns remote object metadata.
    async fn upload_backup(
        &self,
        filename: &str,
        encrypted_bytes: Vec<u8>,
        created_at_unix: i64,
    ) -> Result<BackupRemoteMeta, MemoryError>;

    /// Downloads encrypted backup bytes by `remote_id`.
    async fn download_backup(&self, remote_id: &str) -> Result<Vec<u8>, MemoryError>;

    /// Lists available remote backups sorted newest first.
    async fn list_backups(&self) -> Result<Vec<BackupRemoteMeta>, MemoryError>;

    /// Deletes a remote backup (used during purge rotation).
    async fn delete_backup(&self, remote_id: &str) -> Result<(), MemoryError>;
}

#[derive(Clone)]
struct FakeRemoteObject {
    meta: BackupRemoteMeta,
    bytes: Vec<u8>,
}

/// In-memory fake Google Drive backend for deterministic CI and integration tests.
#[derive(Clone, Default)]
pub struct InMemoryDriveFake {
    objects: Arc<Mutex<HashMap<String, FakeRemoteObject>>>,
    fail_uploads: Arc<Mutex<bool>>,
}

impl InMemoryDriveFake {
    /// Creates an empty in-memory fake Drive store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures whether uploads should fail (for failure-path tests).
    pub fn set_fail_uploads(&self, fail: bool) -> Result<(), MemoryError> {
        let mut guard = self
            .fail_uploads
            .lock()
            .map_err(|_| MemoryError::LockPoisoned)?;
        *guard = fail;
        Ok(())
    }

    /// Inspects raw encrypted bytes stored on the fake Drive for verification in tests.
    pub fn raw_bytes(&self, remote_id: &str) -> Result<Option<Vec<u8>>, MemoryError> {
        let guard = self.objects.lock().map_err(|_| MemoryError::LockPoisoned)?;
        Ok(guard.get(remote_id).map(|o| o.bytes.clone()))
    }
}

#[async_trait]
impl ArchiveStore for InMemoryDriveFake {
    async fn upload_backup(
        &self,
        filename: &str,
        encrypted_bytes: Vec<u8>,
        created_at_unix: i64,
    ) -> Result<BackupRemoteMeta, MemoryError> {
        if *self
            .fail_uploads
            .lock()
            .map_err(|_| MemoryError::LockPoisoned)?
        {
            return Err(MemoryError::Backup(
                "simulated Drive upload failure".to_owned(),
            ));
        }
        let remote_id = format!("drive-{}", Uuid::new_v4());
        let meta = BackupRemoteMeta {
            remote_id: remote_id.clone(),
            filename: filename.to_owned(),
            size_bytes: encrypted_bytes.len(),
            created_at_unix,
        };
        let mut guard = self.objects.lock().map_err(|_| MemoryError::LockPoisoned)?;
        guard.insert(
            remote_id,
            FakeRemoteObject {
                meta: meta.clone(),
                bytes: encrypted_bytes,
            },
        );
        Ok(meta)
    }

    async fn download_backup(&self, remote_id: &str) -> Result<Vec<u8>, MemoryError> {
        let guard = self.objects.lock().map_err(|_| MemoryError::LockPoisoned)?;
        guard
            .get(remote_id)
            .map(|o| o.bytes.clone())
            .ok_or_else(|| MemoryError::NotFound(format!("remote backup '{remote_id}'")))
    }

    async fn list_backups(&self) -> Result<Vec<BackupRemoteMeta>, MemoryError> {
        let guard = self.objects.lock().map_err(|_| MemoryError::LockPoisoned)?;
        let mut list: Vec<BackupRemoteMeta> = guard.values().map(|o| o.meta.clone()).collect();
        list.sort_by(|a, b| {
            b.created_at_unix
                .cmp(&a.created_at_unix)
                .then_with(|| b.remote_id.cmp(&a.remote_id))
        });
        Ok(list)
    }

    async fn delete_backup(&self, remote_id: &str) -> Result<(), MemoryError> {
        let mut guard = self.objects.lock().map_err(|_| MemoryError::LockPoisoned)?;
        guard.remove(remote_id);
        Ok(())
    }
}

/// Google Drive REST v3 [`ArchiveStore`] implementation using OAuth bearer tokens.
pub struct GoogleDriveArchiveStore {
    client: reqwest::Client,
    api_base: String,
    upload_base: String,
    folder_id: Option<String>,
    bearer_token: Arc<Mutex<Zeroizing<String>>>,
}

impl GoogleDriveArchiveStore {
    /// Creates a Google Drive store targeting the official Drive v3 endpoints.
    pub fn new(
        bearer_token: impl Into<String>,
        folder_id: Option<String>,
    ) -> Result<Self, MemoryError> {
        Self::with_endpoints(
            "https://www.googleapis.com/drive/v3",
            "https://www.googleapis.com/upload/drive/v3",
            bearer_token,
            folder_id,
        )
    }

    /// Creates a Google Drive store with custom base URLs (for mock HTTP testing).
    pub fn with_endpoints(
        api_base: impl Into<String>,
        upload_base: impl Into<String>,
        bearer_token: impl Into<String>,
        folder_id: Option<String>,
    ) -> Result<Self, MemoryError> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| MemoryError::Backup(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            client,
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            upload_base: upload_base.into().trim_end_matches('/').to_owned(),
            folder_id,
            bearer_token: Arc::new(Mutex::new(Zeroizing::new(bearer_token.into()))),
        })
    }

    fn token(&self) -> Result<Zeroizing<String>, MemoryError> {
        self.bearer_token
            .lock()
            .map(|g| g.clone())
            .map_err(|_| MemoryError::LockPoisoned)
    }
}

#[derive(Deserialize)]
struct DriveFileObj {
    id: String,
    name: Option<String>,
    size: Option<String>,
}

#[derive(Deserialize)]
struct DriveListResp {
    files: Vec<DriveFileObj>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[async_trait]
impl ArchiveStore for GoogleDriveArchiveStore {
    async fn upload_backup(
        &self,
        filename: &str,
        encrypted_bytes: Vec<u8>,
        created_at_unix: i64,
    ) -> Result<BackupRemoteMeta, MemoryError> {
        let token = self.token()?;
        let size_bytes = encrypted_bytes.len();
        let meta_json = serde_json::json!({
            "name": filename,
            "parents": self.folder_id.as_ref().map(|id| vec![id]).unwrap_or_default(),
        });
        let boundary = format!("fleet_boundary_{}", Uuid::new_v4().simple());
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n",
                meta_json
            )
            .as_bytes(),
        );
        body.extend_from_slice(&encrypted_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let url = format!("{}/files?uploadType=multipart", self.upload_base);
        let resp = self
            .client
            .post(url)
            .bearer_auth(token.as_str())
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| MemoryError::Backup(format!("Drive upload request failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(MemoryError::Backup(format!(
                "Drive upload returned HTTP {}",
                resp.status()
            )));
        }
        let created: DriveFileObj = resp
            .json()
            .await
            .map_err(|e| MemoryError::Backup(format!("invalid Drive upload response: {e}")))?;

        Ok(BackupRemoteMeta {
            remote_id: created.id,
            filename: created.name.unwrap_or_else(|| filename.to_owned()),
            size_bytes,
            created_at_unix,
        })
    }

    async fn download_backup(&self, remote_id: &str) -> Result<Vec<u8>, MemoryError> {
        let token = self.token()?;
        let url = format!("{}/files/{remote_id}?alt=media", self.api_base);
        let resp = self
            .client
            .get(url)
            .bearer_auth(token.as_str())
            .send()
            .await
            .map_err(|e| MemoryError::Backup(format!("Drive download failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(MemoryError::Backup(format!(
                "Drive download returned HTTP {}",
                resp.status()
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| MemoryError::Backup(format!("Drive download body error: {e}")))?;
        Ok(bytes.to_vec())
    }

    async fn list_backups(&self) -> Result<Vec<BackupRemoteMeta>, MemoryError> {
        let raw_folder_id = self.folder_id.as_deref().ok_or_else(|| {
            MemoryError::Backup(
                "Drive folder_id must be configured before listing backups".to_owned(),
            )
        })?;
        if raw_folder_id.chars().any(|ch| ch.is_ascii_control()) {
            return Err(MemoryError::Backup(
                "Drive folder_id must not contain ASCII control characters".to_owned(),
            ));
        }
        let folder_id = raw_folder_id.trim();
        if folder_id.is_empty() {
            return Err(MemoryError::Backup(
                "Drive folder_id must not be empty before listing backups".to_owned(),
            ));
        }

        let token = self.token()?;
        let escaped = escape_drive_query_literal(folder_id);
        let query = format!("'{escaped}' in parents and trashed = false");
        let encoded_query = percent_encode_query_value(&query);
        let base_url = format!(
            "{}/files?fields=nextPageToken,files(id,name,size)&orderBy=createdTime%20desc&q={encoded_query}",
            self.api_base
        );

        let mut all_files = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();

        for _ in 0..MAX_DRIVE_LIST_PAGES {
            let url = match page_token.as_deref() {
                Some(tok) => {
                    let encoded_tok = percent_encode_query_value(tok);
                    format!("{base_url}&pageToken={encoded_tok}")
                }
                None => base_url.clone(),
            };
            let resp = self
                .client
                .get(&url)
                .bearer_auth(token.as_str())
                .send()
                .await
                .map_err(|e| MemoryError::Backup(format!("Drive list failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(MemoryError::Backup(format!(
                    "Drive list returned HTTP {}",
                    resp.status()
                )));
            }
            let parsed: DriveListResp = resp
                .json()
                .await
                .map_err(|e| MemoryError::Backup(format!("invalid Drive list response: {e}")))?;

            all_files.extend(parsed.files.into_iter().map(|f| BackupRemoteMeta {
                remote_id: f.id,
                filename: f.name.unwrap_or_default(),
                size_bytes: f.size.and_then(|s| s.parse().ok()).unwrap_or(0),
                created_at_unix: 0,
            }));

            match parsed.next_page_token.filter(|t| !t.is_empty()) {
                Some(next) => {
                    if !seen_tokens.insert(next.clone()) {
                        return Err(MemoryError::Backup(
                            "Drive list pagination loop detected: repeated nextPageToken"
                                .to_owned(),
                        ));
                    }
                    page_token = Some(next);
                }
                None => return Ok(all_files),
            }
        }

        Err(MemoryError::Backup(format!(
            "Drive list exceeded maximum page limit ({MAX_DRIVE_LIST_PAGES})"
        )))
    }

    async fn delete_backup(&self, remote_id: &str) -> Result<(), MemoryError> {
        let token = self.token()?;
        let url = format!("{}/files/{remote_id}", self.api_base);
        let resp = self
            .client
            .delete(url)
            .bearer_auth(token.as_str())
            .send()
            .await
            .map_err(|e| MemoryError::Backup(format!("Drive delete failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(MemoryError::Backup(format!(
                "Drive delete returned HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }
}

/// Escapes a literal value for use inside single quotes in a Google Drive v3 `q` query.
fn escape_drive_query_literal(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('\'', "\\'")
}

/// Percent-encodes a query parameter value according to RFC 3986 unreserved characters.
fn percent_encode_query_value(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}
