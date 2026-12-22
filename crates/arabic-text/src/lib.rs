#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Pure Arabic text normalization, matching, digit conversion, Arabizi hints,
//! token estimation, and dialect detection (PRD section 8.2 & Appendix A).

use serde::{Deserialize, Serialize};
use std::fmt;

/// Arabic dialect / register identifier used by persona and orchestrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArabicDialect {
    /// Egyptian Arabic.
    Egyptian,
    /// Iraqi Arabic.
    Iraqi,
    /// Gulf (Khaleeji) Arabic.
    Gulf,
    /// Levantine (Shami) Arabic.
    Levantine,
    /// Maghrebi (Algerian / Moroccan / Tunisian) Arabic.
    Maghrebi,
    /// Arabic written in Latin characters and digits (Arabizi).
    Arabizi,
    /// Modern Standard Arabic (Fusha).
    Msa,
}

impl ArabicDialect {
    /// Returns the canonical lowercase key matching `persona.dialect` settings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Egyptian => "egyptian",
            Self::Iraqi => "iraqi",
            Self::Gulf => "gulf",
            Self::Levantine => "levantine",
            Self::Maghrebi => "maghrebi",
            Self::Arabizi => "arabizi",
            Self::Msa => "msa",
        }
    }

    /// Parses a dialect string into [`ArabicDialect`], returning `None` for `auto` or unknown.
    #[must_use]
    pub fn from_setting(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "egyptian" => Some(Self::Egyptian),
            "iraqi" => Some(Self::Iraqi),
            "gulf" => Some(Self::Gulf),
            "levantine" => Some(Self::Levantine),
            "maghrebi" | "algerian" => Some(Self::Maghrebi),
            "arabizi" => Some(Self::Arabizi),
            "msa" => Some(Self::Msa),
            _ => None,
        }
    }

    /// Returns a concise instruction naming the target reply dialect for prompts.
    #[must_use]
    pub const fn prompt_instruction(self) -> &'static str {
        match self {
            Self::Egyptian => "Reply naturally in Egyptian Arabic (اللهجة المصرية).",
            Self::Iraqi => "Reply naturally in Iraqi Arabic (اللهجة العراقية).",
            Self::Gulf => "Reply naturally in Gulf Arabic (اللهجة الخليجية).",
            Self::Levantine => "Reply naturally in Levantine Arabic (اللهجة الشامية).",
            Self::Maghrebi => "Reply naturally in Maghrebi Arabic (الدارجة المغاربية).",
            Self::Arabizi => "Reply naturally in Arabizi (Arabic in Latin letters and digits).",
            Self::Msa => "Reply naturally in Modern Standard Arabic (الفصحى).",
        }
    }
}

impl fmt::Display for ArabicDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` if `ch` is an Arabic diacritic (tashkeel) or tatweel.
#[must_use]
pub const fn is_diacritic_or_tatweel(ch: char) -> bool {
    matches!(
        ch,
        '\u{0640}' | '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{06D6}'..='\u{06ED}'
    )
}

/// Removes Arabic diacritics (tashkeel) and tatweel while keeping all other text intact.
#[must_use]
pub fn remove_diacritics_and_tatweel(input: &str) -> String {
    input
        .chars()
        .filter(|ch| !is_diacritic_or_tatweel(*ch))
        .collect()
}

/// Converts Arabic-Indic (`٠`–`٩`) and Persian (`۰`–`۹`) digits to ASCII digits
/// without modifying any non-digit characters.
#[must_use]
pub fn normalize_digits(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '\u{0660}'..='\u{0669}' => {
                let offset = (ch as u32).saturating_sub(0x0660);
                char::from_u32(u32::from(b'0').saturating_add(offset)).unwrap_or(ch)
            }
            '\u{06F0}'..='\u{06F9}' => {
                let offset = (ch as u32).saturating_sub(0x06F0);
                char::from_u32(u32::from(b'0').saturating_add(offset)).unwrap_or(ch)
            }
            other => other,
        })
        .collect()
}

/// Normalizes Arabic and Latin text **for matching only** (never overwrite display text).
///
/// Applies: diacritic/tatweel removal, digit unification, alef unification
/// (`أ إ آ ٱ → ا`), `ى → ي`, `ة → ه`, hamza-seat unification (`ؤ → و`, `ئ → ي`),
/// lowercase folding, punctuation-to-space folding, and whitespace collapse.
#[must_use]
pub fn normalize_for_matching(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;

    for raw in input.chars() {
        if is_diacritic_or_tatweel(raw) {
            continue;
        }
        let mapped = match raw {
            '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0671}' => 'ا',
            '\u{0649}' => 'ي',
            '\u{0629}' => 'ه',
            '\u{0624}' => 'و',
            '\u{0626}' => 'ي',
            '\u{0660}'..='\u{0669}' => {
                let offset = (raw as u32).saturating_sub(0x0660);
                char::from_u32(u32::from(b'0').saturating_add(offset)).unwrap_or(raw)
            }
            '\u{06F0}'..='\u{06F9}' => {
                let offset = (raw as u32).saturating_sub(0x06F0);
                char::from_u32(u32::from(b'0').saturating_add(offset)).unwrap_or(raw)
            }
            c if c.is_alphanumeric() => {
                for lower in c.to_lowercase() {
                    out.push(lower);
                    prev_space = false;
                }
                continue;
            }
            _ => ' ',
        };

        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strips a single common Arabic prefix for matching (`وال`, `بال`, `كال`, `فال`,
/// `لل`, `ال`, `و`, `ف`, `ب`, `ك`, `ل`), requiring at least 3 chars in the stem.
#[must_use]
pub fn strip_light_prefix(word: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "وال", "بال", "كال", "فال", "لل", "ال", "و", "ف", "ب", "ك", "ل",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = word.strip_prefix(prefix) {
            if rest.chars().count() >= 3 {
                return rest;
            }
        }
    }
    word
}

/// Returns `true` if `keyword` matches `text` under Arabic normalization and
/// light prefix stripping (PRD Appendix A.1).
#[must_use]
pub fn keyword_matches(text: &str, keyword: &str) -> bool {
    let norm_text = normalize_for_matching(text);
    let norm_kw = normalize_for_matching(keyword);
    if norm_kw.is_empty() || norm_text.is_empty() {
        return false;
    }

    let text_tokens: Vec<&str> = norm_text.split_whitespace().collect();
    let kw_tokens: Vec<&str> = norm_kw.split_whitespace().collect();
    if kw_tokens.is_empty() || text_tokens.len() < kw_tokens.len() {
        return false;
    }

    let token_eq = |a: &str, b: &str| -> bool {
        if a == b {
            return true;
        }
        let sa = strip_light_prefix(a);
        let sb = strip_light_prefix(b);
        sa == b || a == sb || sa == sb
    };

    text_tokens
        .windows(kw_tokens.len())
        .any(|window| window.iter().zip(&kw_tokens).all(|(t, k)| token_eq(t, k)))
}

/// Optional Arabizi digit-to-Arabic hint pass (`3→ع`, `7→ح`, `5→خ`, `2→ء`, `9→ق`).
///
/// Only converts digits that appear inside or adjacent to ASCII Latin letters so
/// ordinary numbers such as `"30 days"` stay unchanged.
#[must_use]
pub fn transliterate_arabizi_hint(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());

    for (idx, &ch) in chars.iter().enumerate() {
        let prev_latin = idx
            .checked_sub(1)
            .and_then(|i| chars.get(i))
            .is_some_and(char::is_ascii_alphabetic);
        let next_latin = chars.get(idx + 1).is_some_and(char::is_ascii_alphabetic);
        let in_latin_word = prev_latin || next_latin;

        if in_latin_word {
            match ch {
                '3' => out.push('ع'),
                '7' => out.push('ح'),
                '5' => out.push('خ'),
                '2' => out.push('ء'),
                '9' => out.push('ق'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }

    out
}

/// Conservative Arabic-aware token count estimator (PRD section 8.5).
///
/// Arabic script typically consumes more tokens per character than English, so
/// Arabic characters are estimated at ~1 token per 2 chars and other chars at
/// ~1 token per 4 chars (always rounding up to at least 1 for non-empty input).
#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut arabic_chars: usize = 0;
    let mut other_chars: usize = 0;
    for ch in text.chars() {
        if ('\u{0600}'..='\u{06FF}').contains(&ch) || ('\u{0750}'..='\u{077F}').contains(&ch) {
            arabic_chars = arabic_chars.saturating_add(1);
        } else {
            other_chars = other_chars.saturating_add(1);
        }
    }
    let arabic_tokens = arabic_chars.div_ceil(2);
    let other_tokens = other_chars.div_ceil(4);
    arabic_tokens.saturating_add(other_tokens).max(1)
}

/// Deterministic dialect detector covering Appendix A.3 greetings and common markers.
#[must_use]
pub fn detect_dialect_hint(text: &str) -> Option<ArabicDialect> {
    let norm = normalize_for_matching(text);
    if norm.is_empty() {
        return None;
    }

    const EGYPTIAN: &[&str] = &[
        "عامل ايه",
        "ازيك",
        "ايه الاخبار",
        "عايز",
        "بتعمل ايه",
        "عشان",
        "يعني ايه",
        "مش",
        "كده",
    ];
    const IRAQI: &[&str] = &[
        "شلونك",
        "شكو ماكو",
        "هسه",
        "اني",
        "يمعود",
        "شبيك",
        "اكو",
        "ماكو",
    ];
    const GULF: &[&str] = &[
        "وش علومك",
        "وشلونك",
        "كيف حالك ياخوي",
        "وش",
        "ابي",
        "تبغي",
        "هلا والله",
        "زين",
    ];
    const LEVANTINE: &[&str] = &[
        "كيفك",
        "شو اخبارك",
        "شو",
        "بدي",
        "هلق",
        "كتير",
        "منيح",
        "يعطيك العافيه",
    ];
    const MAGHREBI: &[&str] = &[
        "واش راك",
        "لاباس",
        "بزاف",
        "كاين",
        "ديال",
        "علاش",
        "فين",
        "خويا",
    ];

    if EGYPTIAN.iter().any(|p| keyword_matches(&norm, p)) {
        return Some(ArabicDialect::Egyptian);
    }
    if IRAQI.iter().any(|p| keyword_matches(&norm, p)) {
        return Some(ArabicDialect::Iraqi);
    }
    if GULF.iter().any(|p| keyword_matches(&norm, p)) {
        return Some(ArabicDialect::Gulf);
    }
    if LEVANTINE.iter().any(|p| keyword_matches(&norm, p)) {
        return Some(ArabicDialect::Levantine);
    }
    if MAGHREBI.iter().any(|p| keyword_matches(&norm, p)) {
        return Some(ArabicDialect::Maghrebi);
    }

    if looks_like_arabizi(text) {
        return Some(ArabicDialect::Arabizi);
    }

    let has_arabic = norm.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
    if has_arabic {
        return Some(ArabicDialect::Msa);
    }
    None
}

fn looks_like_arabizi(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let has_arabic_script = lower
        .chars()
        .any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
    if has_arabic_script {
        return false;
    }

    let has_arabizi_token = lower.split_whitespace().any(|tok| {
        let has_alpha = tok.chars().any(|c| c.is_ascii_alphabetic());
        let has_arabizi_digit = tok
            .chars()
            .any(|c| matches!(c, '2' | '3' | '5' | '7' | '9'));
        has_alpha && has_arabizi_digit
    });
    if has_arabizi_token {
        return true;
    }

    const MARKERS: &[&str] = &["ezayak", "ehna", "habibi", "yalla", "khalas", "mashy"];
    MARKERS.iter().any(|m| lower.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appendix_a1_normalization_fixtures_match() {
        let cases = [
            ("الجامعة", "جامعة"),
            ("بالجامعه", "جامعة"),
            ("للجامعة", "جامعة"),
            ("مُحَمَّد", "محمد"),
            ("أحمد", "احمد"),
            ("احمد", "احمد"),
            ("إحمد", "احمد"),
            ("مدرسة", "مدرسة"),
            ("مدرسه", "مدرسة"),
            ("٣ أيام", "3 ايام"),
            ("ايه", "إيه"),
            ("إيه", "إيه"),
        ];

        for (text, keyword) in cases {
            assert!(
                keyword_matches(text, keyword),
                "expected '{text}' to match keyword '{keyword}'"
            );
        }
        assert!(!keyword_matches("صباح الخير", "جامعة"));
    }

    #[test]
    fn appendix_a3_dialect_greetings_detect_correctly() {
        let cases = [
            ("عامل إيه؟", ArabicDialect::Egyptian),
            ("شلونك؟", ArabicDialect::Iraqi),
            ("وش علومك؟", ArabicDialect::Gulf),
            ("كيفك؟", ArabicDialect::Levantine),
            ("واش راك؟", ArabicDialect::Maghrebi),
            ("ezayak ya 3am, a2dar a3mel eh?", ArabicDialect::Arabizi),
        ];

        for (sample, expected) in cases {
            assert_eq!(
                detect_dialect_hint(sample),
                Some(expected),
                "unexpected dialect for '{sample}'"
            );
        }
    }

    #[test]
    fn digits_normalize_without_destroying_non_digits() {
        let original = "بعد ٣ أيام و ۰ ساعات";
        let normalized = normalize_digits(original);
        assert_eq!(normalized, "بعد 3 أيام و 0 ساعات");
        assert_eq!(normalized.chars().count(), original.chars().count());
    }

    #[test]
    fn arabizi_hint_converts_only_word_embedded_digits() {
        assert_eq!(
            transliterate_arabizi_hint("ya 3am 30 days"),
            "ya عam 30 days"
        );
        assert_eq!(transliterate_arabizi_hint("7abibi 5alas"), "حabibi خalas");
    }

    #[test]
    fn normalization_is_idempotent_and_prefix_safe_property_checks() {
        let samples = [
            "",
            "   ",
            "ب",
            "ال",
            "وال",
            "مُحَمَّدٌ يَدرُسُ فِي الْجَامِعَةِ",
            "٣٢١٠ — ١٢٣!",
            "Hello, WORLD! 2026",
            "تـطـويـل",
            "ezayak ya 3am",
        ];

        for sample in samples {
            let once = normalize_for_matching(sample);
            let twice = normalize_for_matching(&once);
            assert_eq!(once, twice, "not idempotent for '{sample}'");
            for token in once.split_whitespace() {
                let stripped = strip_light_prefix(token);
                assert!(token.ends_with(stripped));
            }
        }
    }

    #[test]
    fn arabic_token_estimate_counts_arabic_higher_than_ascii() {
        let ar = "مرحبا بالعالم كيف حالك اليوم";
        let en = "hello world how are you today";
        assert!(estimate_tokens(ar) > estimate_tokens(en));
        assert_eq!(estimate_tokens(""), 0);
    }
}
