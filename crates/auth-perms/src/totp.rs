//! Pure-Rust RFC 6238 TOTP (HMAC-SHA1, 6 digits, 30-second step).

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha1::Sha1;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Default TOTP time step in seconds.
pub const TOTP_PERIOD_SECS: u64 = 30;

/// Number of decimal digits in generated TOTP codes.
pub const TOTP_DIGITS: u32 = 6;

/// Secret length in bytes (160 bits, standard RFC 4226/6238 recommendation).
pub const TOTP_SECRET_BYTES: usize = 20;

type HmacSha1 = Hmac<Sha1>;

/// Generates a random base32-encoded TOTP secret (unpadded uppercase RFC 4648).
#[must_use]
pub fn generate_secret_base32() -> Zeroizing<String> {
    let mut raw = Zeroizing::new([0u8; TOTP_SECRET_BYTES]);
    OsRng.fill_bytes(&mut *raw);
    Zeroizing::new(BASE32_NOPAD.encode(&*raw))
}

/// Builds an `otpauth://totp/...` provisioning URI for authenticator apps.
#[must_use]
pub fn otpauth_uri(issuer: &str, username: &str, secret_base32: &str) -> String {
    let encoded_issuer = url_encode(issuer);
    let encoded_user = url_encode(username);
    format!(
        "otpauth://totp/{encoded_issuer}:{encoded_user}?secret={secret_base32}&issuer={encoded_issuer}&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_PERIOD_SECS}"
    )
}

/// Computes the 6-digit TOTP code for `unix_secs`.
pub fn generate_code(secret_base32: &str, unix_secs: u64) -> Option<String> {
    let secret = decode_secret(secret_base32)?;
    let counter = unix_secs / TOTP_PERIOD_SECS;
    hotp(&secret, counter)
}

/// Verifies a 6-digit TOTP code allowing `±window` adjacent time steps, in constant time.
#[must_use]
pub fn verify_code(secret_base32: &str, code: &str, unix_secs: u64, window: i64) -> bool {
    let trimmed = code.trim();
    if trimmed.len() != TOTP_DIGITS as usize || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(secret) = decode_secret(secret_base32) else {
        return false;
    };
    let current_step = (unix_secs / TOTP_PERIOD_SECS) as i64;
    let mut matched = 0u8;
    for offset in -window..=window {
        let Some(step) = current_step.checked_add(offset) else {
            continue;
        };
        if step < 0 {
            continue;
        }
        if let Some(expected) = hotp(&secret, step as u64) {
            if bool::from(expected.as_bytes().ct_eq(trimmed.as_bytes())) {
                matched = 1;
            }
        }
    }
    matched == 1
}

fn decode_secret(secret_base32: &str) -> Option<Zeroizing<Vec<u8>>> {
    let cleaned = secret_base32.trim().replace(' ', "").to_ascii_uppercase();
    BASE32_NOPAD
        .decode(cleaned.as_bytes())
        .ok()
        .map(Zeroizing::new)
}

fn hotp(secret: &[u8], counter: u64) -> Option<String> {
    let mut mac = HmacSha1::new_from_slice(secret).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0F) as usize;
    let binary = (u32::from(digest[offset] & 0x7F) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let modulo = 10u32.pow(TOTP_DIGITS);
    Some(format!("{:06}", binary % modulo))
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            other => {
                out.push_str(&format!("%{other:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vector_matches_and_window_works() {
        // RFC 6238 test secret: ASCII "12345678901234567890" in base32
        let secret = BASE32_NOPAD.encode(b"12345678901234567890");
        // At t = 59s, RFC 6238 8-digit value is 94287082 -> last 6 digits 287082
        let code = generate_code(&secret, 59).unwrap();
        assert_eq!(code, "287082");
        assert!(verify_code(&secret, "287082", 59, 1));
        assert!(verify_code(&secret, "287082", 89, 1));
        assert!(!verify_code(&secret, "287082", 150, 1));
        assert!(!verify_code(&secret, "000000", 59, 1));
        assert!(!verify_code(&secret, "12ab34", 59, 1));
    }

    #[test]
    fn generated_secret_and_uri_round_trip() {
        let secret = generate_secret_base32();
        let uri = otpauth_uri("Bot Fleet", "owner", &secret);
        assert!(uri.starts_with("otpauth://totp/Bot%20Fleet:owner?secret="));
        let code = generate_code(&secret, 1_700_000_000).unwrap();
        assert_eq!(code.len(), 6);
        assert!(verify_code(&secret, &code, 1_700_000_000, 1));
    }
}
