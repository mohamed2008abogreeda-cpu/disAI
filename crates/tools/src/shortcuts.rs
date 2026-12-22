//! Per-bot phrase shortcuts with Arabic normalization and safe import defaults (PRD 7.6).

use crate::policy::ToolRisk;
use arabic_text::normalize_for_matching;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// A phrase shortcut mapped to a tool with preset arguments and optional placeholders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortcut {
    pub id: String,
    pub bot_id: String,
    pub pattern: String,
    pub tool_name: String,
    #[serde(default)]
    pub preset_args: Map<String, Value>,
    #[serde(default)]
    pub enabled: bool,
}

/// Result of matching a message against a bot's enabled shortcuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutMatch {
    pub shortcut_id: String,
    pub tool_name: String,
    pub args: Value,
}

/// Stores shortcuts per bot and enforces that imported dangerous shortcuts arrive disabled.
#[derive(Debug, Default)]
pub struct ShortcutStore {
    shortcuts: Vec<Shortcut>,
}

impl ShortcutStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, shortcut: Shortcut) {
        self.shortcuts.push(shortcut);
    }

    #[must_use]
    pub fn list_for_bot(&self, bot_id: &str) -> Vec<&Shortcut> {
        self.shortcuts
            .iter()
            .filter(|s| s.bot_id == bot_id)
            .collect()
    }

    /// Imports shortcuts for `bot_id`, forcing `enabled = false` for any shortcut targeting
    /// a `ToolRisk::Dangerous` tool (PRD section 7.6 & Appendix A.4).
    pub fn import_shortcuts(
        &mut self,
        incoming: Vec<Shortcut>,
        risk_lookup: &HashMap<String, ToolRisk>,
    ) -> usize {
        let count = incoming.len();
        for mut sc in incoming {
            if matches!(risk_lookup.get(&sc.tool_name), Some(ToolRisk::Dangerous)) {
                sc.enabled = false;
            }
            self.shortcuts.push(sc);
        }
        count
    }

    /// Matches `message` against enabled shortcuts for `bot_id` using Arabic normalization.
    /// Extracts optional `<@USER>` / `<#CHANNEL>` placeholders when present.
    #[must_use]
    pub fn match_message(&self, bot_id: &str, message: &str) -> Option<ShortcutMatch> {
        let norm_msg = normalize_for_matching(message);
        let mentioned_user = extract_mention(message, "<@", ">");
        let mentioned_channel = extract_mention(message, "<#", ">");

        for sc in &self.shortcuts {
            if sc.bot_id != bot_id || !sc.enabled {
                continue;
            }
            let norm_pat = normalize_for_matching(&sc.pattern);
            if norm_pat.is_empty() {
                continue;
            }
            if norm_msg.contains(&norm_pat) {
                let mut args = sc.preset_args.clone();
                if let Some(ref uid) = mentioned_user {
                    args.entry("target_user_id".to_owned())
                        .or_insert_with(|| Value::String(uid.clone()));
                }
                if let Some(ref cid) = mentioned_channel {
                    args.entry("target_channel_id".to_owned())
                        .or_insert_with(|| Value::String(cid.clone()));
                }
                return Some(ShortcutMatch {
                    shortcut_id: sc.id.clone(),
                    tool_name: sc.tool_name.clone(),
                    args: Value::Object(args),
                });
            }
        }
        None
    }
}

fn extract_mention(text: &str, prefix: &str, suffix: &str) -> Option<String> {
    let start = text.find(prefix)? + prefix.len();
    let rest = &text[start..];
    let end = rest.find(suffix)?;
    let inner = rest[..end].trim_start_matches('!');
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_owned())
    }
}
