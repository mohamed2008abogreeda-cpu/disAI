//! Arabic-normalized indexing and recall scoring built on `arabic-text`.

use arabic_text::{
    keyword_matches, normalize_for_matching, strip_light_prefix, transliterate_arabizi_hint,
};
use std::collections::BTreeSet;

/// Builds normalized search tokens (including light-prefix-stripped stems and Arabizi hints)
/// for persistence alongside a memory entry.
#[must_use]
pub fn build_search_tokens(text: &str) -> String {
    let mut set = BTreeSet::new();
    let norm = normalize_for_matching(text);
    for tok in norm.split_whitespace() {
        set.insert(tok.to_owned());
        let stem = strip_light_prefix(tok);
        if stem != tok {
            set.insert(stem.to_owned());
        }
    }
    let arabizi = transliterate_arabizi_hint(text);
    let arabizi_norm = normalize_for_matching(&arabizi);
    for tok in arabizi_norm.split_whitespace() {
        set.insert(tok.to_owned());
        let stem = strip_light_prefix(tok);
        if stem != tok {
            set.insert(stem.to_owned());
        }
    }
    set.into_iter().collect::<Vec<_>>().join(" ")
}

/// Computes a positive relevance score if `query` matches the stored memory entry
/// under Arabic normalization and light-prefix stripping (Appendix A.1).
#[must_use]
pub fn score_memory_match(
    entry_text: &str,
    entry_normalized: &str,
    entry_search_tokens: &str,
    query: &str,
    pinned: bool,
) -> Option<usize> {
    let q_norm = normalize_for_matching(query);
    if q_norm.is_empty() {
        return Some(usize::from(pinned) + 1);
    }

    let mut score: usize = 0;

    if keyword_matches(entry_text, query) {
        score += 100;
    }

    let q_arabizi = normalize_for_matching(&transliterate_arabizi_hint(query));
    if !q_arabizi.is_empty() && q_arabizi != q_norm && keyword_matches(entry_text, &q_arabizi) {
        score += 90;
    }

    let entry_toks: Vec<&str> = entry_search_tokens.split_whitespace().collect();
    let query_toks: Vec<&str> = q_norm.split_whitespace().collect();
    let mut matched_tokens = 0usize;
    for qt in &query_toks {
        let q_stem = strip_light_prefix(qt);
        let hit = entry_toks
            .iter()
            .any(|et| *et == *qt || *et == q_stem || strip_light_prefix(et) == q_stem);
        if hit {
            matched_tokens += 1;
        }
    }

    if matched_tokens == 0 && !entry_normalized.contains(&q_norm) && score == 0 {
        return None;
    }

    score += matched_tokens * 20;
    if entry_normalized.contains(&q_norm) {
        score += 30;
    }
    if pinned {
        score += 10;
    }

    Some(score)
}
