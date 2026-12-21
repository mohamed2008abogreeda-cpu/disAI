//! AES-256-GCM secret encryption backed by `FLEET_MASTER_KEY` (invariant I-5).

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::fmt;
use zeroize::Zeroizing;

use crate::StorageError;

/// Length of an AES-256 key in bytes.
pub const MASTER_KEY_LEN: usize = 32;

/// Length of an AES-GCM standard 96-bit nonce in bytes.
pub const NONCE_LEN: usize = 12;

/// Environment variable holding the base64-encoded 32-byte master key.
pub const MASTER_KEY_ENV: &str = "FLEET_MASTER_KEY";

/// Encrypted payload produced by [`SecretCipher::encrypt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedBlob {
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
}

/// AES-256-GCM cipher holding the master key in zeroized memory.
#[derive(Clone)]
pub struct SecretCipher {
    key: Zeroizing<[u8; MASTER_KEY_LEN]>,
}

impl fmt::Debug for SecretCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretCipher")
            .field("key", &"[REDACTED]")
            .finish()
    }
}

impl SecretCipher {
    /// Generates a fresh random 32-byte master key encoded as standard base64.
    ///
    /// Intended for `fleet init` (printed once to the operator terminal, never logged).
    #[must_use]
    pub fn generate_key_base64() -> Zeroizing<String> {
        let mut bytes = Zeroizing::new([0u8; MASTER_KEY_LEN]);
        OsRng.fill_bytes(&mut *bytes);
        Zeroizing::new(STANDARD.encode(*bytes))
    }

    /// Generates an ephemeral random cipher instance (used only in development mode or tests).
    #[must_use]
    pub fn generate_ephemeral() -> Self {
        let mut bytes = Zeroizing::new([0u8; MASTER_KEY_LEN]);
        OsRng.fill_bytes(&mut *bytes);
        Self { key: bytes }
    }

    /// Constructs a cipher from a base64-encoded 32-byte key.
    pub fn from_base64(encoded: &str) -> Result<Self, StorageError> {
        let trimmed = encoded.trim();
        let decoded = Zeroizing::new(
            STANDARD
                .decode(trimmed)
                .map_err(|_| StorageError::InvalidMasterKey("invalid base64 encoding".to_owned()))?,
        );
        if decoded.len() != MASTER_KEY_LEN {
            return Err(StorageError::InvalidMasterKey(format!(
                "expected {MASTER_KEY_LEN} decoded bytes, got {}",
                decoded.len()
            )));
        }
        let mut key = Zeroizing::new([0u8; MASTER_KEY_LEN]);
        key.copy_from_slice(&decoded);
        Ok(Self { key })
    }

    /// Loads the cipher from the `FLEET_MASTER_KEY` environment variable.
    pub fn from_env() -> Result<Self, StorageError> {
        let raw = std::env::var(MASTER_KEY_ENV)
            .map_err(|_| StorageError::MissingMasterKey(MASTER_KEY_ENV.to_owned()))?;
        let raw = Zeroizing::new(raw);
        if raw.trim().is_empty() {
            return Err(StorageError::MissingMasterKey(MASTER_KEY_ENV.to_owned()));
        }
        Self::from_base64(&raw)
    }

    /// Encrypts `plaintext` with a fresh random 12-byte nonce.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<EncryptedBlob, StorageError> {
        let cipher = Aes256Gcm::new_from_slice(&*self.key)
            .map_err(|_| StorageError::Crypto("failed to initialize AES-256-GCM".to_owned()))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| StorageError::Crypto("encryption failed".to_owned()))?;
        Ok(EncryptedBlob {
            ciphertext,
            nonce: nonce_bytes.to_vec(),
        })
    }

    /// Decrypts `ciphertext` with `nonce`, returning zeroized plaintext bytes.
    pub fn decrypt(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        if nonce.len() != NONCE_LEN {
            return Err(StorageError::Crypto(format!(
                "invalid nonce length: expected {NONCE_LEN}, got {}",
                nonce.len()
            )));
        }
        let cipher = Aes256Gcm::new_from_slice(&*self.key)
            .map_err(|_| StorageError::Crypto("failed to initialize AES-256-GCM".to_owned()))?;
        let nonce = Nonce::from_slice(nonce);
        let plaintext = cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| StorageError::Crypto("decryption failed".to_owned()))?;
        Ok(Zeroizing::new(plaintext))
    }

    /// Encrypts a UTF-8 string secret.
    pub fn encrypt_str(&self, plaintext: &str) -> Result<EncryptedBlob, StorageError> {
        self.encrypt(plaintext.as_bytes())
    }

    /// Decrypts a UTF-8 string secret into a zeroized `String`.
    pub fn decrypt_str(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<Zeroizing<String>, StorageError> {
        let bytes = self.decrypt(ciphertext, nonce)?;
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|_| StorageError::Crypto("decrypted payload is not valid UTF-8".to_owned()))?;
        Ok(Zeroizing::new(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_round_trip_and_unique_nonces() {
        let key_b64 = SecretCipher::generate_key_base64();
        let cipher = SecretCipher::from_base64(&key_b64).unwrap();

        let blob1 = cipher.encrypt_str("fake-api-key-12345").unwrap();
        let blob2 = cipher.encrypt_str("fake-api-key-12345").unwrap();

        assert_ne!(blob1.nonce, blob2.nonce);
        assert_ne!(blob1.ciphertext, blob2.ciphertext);
        assert!(!format!("{cipher:?}").contains(key_b64.as_str()));
        assert!(format!("{cipher:?}").contains("[REDACTED]"));

        let dec1 = cipher.decrypt_str(&blob1.ciphertext, &blob1.nonce).unwrap();
        assert_eq!(dec1.as_str(), "fake-api-key-12345");
    }

    #[test]
    fn wrong_key_or_tampered_ciphertext_fails_decrypt() {
        let c1 = SecretCipher::generate_ephemeral();
        let c2 = SecretCipher::generate_ephemeral();
        let mut blob = c1.encrypt_str("top-secret").unwrap();

        assert!(c2.decrypt_str(&blob.ciphertext, &blob.nonce).is_err());
        blob.ciphertext[0] ^= 0xFF;
        assert!(c1.decrypt_str(&blob.ciphertext, &blob.nonce).is_err());
    }

    #[test]
    fn invalid_key_length_is_rejected() {
        let short = STANDARD.encode([1u8; 16]);
        assert!(SecretCipher::from_base64(&short).is_err());
        assert!(SecretCipher::from_base64("not-valid-base64!!!").is_err());
    }
}
