//! Secret, payment-card, and national-ID detection for memory extraction and storage.
//!
//! Ensures passwords, API tokens, card numbers, and government ID numbers never
//! enter extracted or manually stored memories or profile cards (PRD section 7.4).

use arabic_text::normalize_digits;

/// Checks whether `text` contains a secret, credential, payment-card pattern, or ID number.
///
/// Returns a short category label describing why the text was rejected, or `None` if safe.
#[must_use]
pub fn detect_sensitive_secret(text: &str, extra_secrets: &[&str]) -> Option<&'static str> {
    if text.trim().is_empty() {
        return None;
    }

    for secret in extra_secrets {
        if !secret.is_empty() && text.contains(secret) {
            return Some("configured_secret");
        }
    }

    let normalized_digits = normalize_digits(text);
    let lower = normalized_digits.to_ascii_lowercase();

    if contains_token_pattern(&normalized_digits, &lower) {
        return Some("token_or_api_key");
    }

    if contains_password_phrase(&normalized_digits, &lower) {
        return Some("password_or_secret_phrase");
    }

    if contains_card_number(&normalized_digits) {
        return Some("card_number");
    }

    if contains_id_number(&normalized_digits, &lower) {
        return Some("government_id");
    }

    None
}

fn contains_token_pattern(raw: &str, lower: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "gsk_",
        "xai-",
        "ghp_",
        "gho_",
        "github_pat_",
        "aiza",
        "akia",
        "xoxb-",
        "xoxp-",
    ];

    for token in raw.split_whitespace() {
        let trimmed = token
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '.');
        let trimmed_lower = trimmed.to_ascii_lowercase();
        if PREFIXES
            .iter()
            .any(|p| trimmed_lower.starts_with(p) && trimmed.len() >= 16)
        {
            return true;
        }
        if looks_like_discord_token(trimmed) {
            return true;
        }
    }

    if lower.contains("bearer ") {
        for segment in lower.split("bearer ").skip(1) {
            let tok = segment.split_whitespace().next().unwrap_or("");
            if tok.len() >= 16 {
                return true;
            }
        }
    }

    false
}

fn looks_like_discord_token(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(p1), Some(p2), Some(p3), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let is_token_part = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    p1.len() >= 20
        && p2.len() >= 5
        && p3.len() >= 20
        && is_token_part(p1)
        && is_token_part(p2)
        && is_token_part(p3)
}

fn contains_password_phrase(raw: &str, lower: &str) -> bool {
    const EN_KEYS: &[&str] = &[
        "password",
        "passwd",
        "api_key",
        "apikey",
        "api key",
        "secret_key",
        "secret key",
        "access_token",
        "bot token",
        "passcode",
        "pin code",
    ];
    const AR_KEYS: &[&str] = &[
        "كلمة السر",
        "كلمه السر",
        "كلمة المرور",
        "كلمه المرور",
        "الرقم السري",
        "رمز سري",
        "باسورد",
        "الباسورد",
        "توكين",
        "التوكين",
        "مفتاح الـapi",
        "مفتاح api",
    ];

    for kw in EN_KEYS {
        if let Some(idx) = lower.find(kw) {
            let after = lower[idx + kw.len()..].trim_start();
            if has_secret_assignment(after) {
                return true;
            }
        }
    }

    for kw in AR_KEYS {
        if let Some(idx) = raw.find(kw) {
            let after = raw[idx + kw.len()..].trim_start();
            if has_secret_assignment(after) {
                return true;
            }
        }
    }

    false
}

fn has_secret_assignment(after: &str) -> bool {
    let stripped = after
        .trim_start_matches([':', '=', '-', ' ', '\t'])
        .trim_start();
    let stripped = stripped
        .strip_prefix("is ")
        .or_else(|| stripped.strip_prefix("هو "))
        .or_else(|| stripped.strip_prefix("هي "))
        .unwrap_or(stripped)
        .trim_start();
    !stripped.is_empty()
}

fn contains_card_number(text: &str) -> bool {
    // Collect candidate runs of ASCII digits separated only by single spaces or hyphens.
    let chars: Vec<char> = text.chars().collect();
    let mut idx = 0;
    while idx < chars.len() {
        if !chars[idx].is_ascii_digit() {
            idx += 1;
            continue;
        }
        let mut digits = Vec::new();
        let mut end = idx;
        while end < chars.len() {
            let ch = chars[end];
            if ch.is_ascii_digit() {
                digits.push(ch as u8 - b'0');
                end += 1;
            } else if (ch == '-' || ch == ' ')
                && end + 1 < chars.len()
                && chars[end + 1].is_ascii_digit()
            {
                end += 1;
            } else {
                break;
            }
        }
        if (13..=19).contains(&digits.len())
            && (passes_luhn(&digits) || matches!(digits.first(), Some(3..=6)))
        {
            return true;
        }
        idx = end;
    }
    false
}

fn passes_luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d);
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn contains_id_number(raw: &str, lower: &str) -> bool {
    // SSN pattern: XXX-XX-XXXX
    for token in raw.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() == 3
            && parts[0].len() == 3
            && parts[1].len() == 2
            && parts[2].len() == 4
            && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
    }

    // Standalone 10-14 digit numbers (e.g. national IDs / iqama / phone-linked IDs).
    for token in raw.split(|c: char| !c.is_ascii_digit()) {
        if (10..=14).contains(&token.len()) {
            return true;
        }
    }

    const ID_KEYWORDS: &[&str] = &[
        "national id",
        "passport",
        "iqama",
        "ssn",
        "id number",
        "رقم الهوية",
        "رقم الهويه",
        "الرقم القومي",
        "جواز سفر",
        "جواز السفر",
        "رقم الإقامة",
        "رقم الاقامه",
        "الاقامة",
        "الإقامة",
        "بطاقة شخصية",
    ];
    if ID_KEYWORDS
        .iter()
        .any(|k| lower.contains(k) || raw.contains(k))
    {
        // Any digit sequence >= 6 digits alongside an ID keyword.
        if raw
            .split(|c: char| !c.is_ascii_digit())
            .any(|tok| tok.len() >= 6)
        {
            return true;
        }
    }

    false
}
