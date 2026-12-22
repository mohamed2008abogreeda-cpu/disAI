//! Dangerous-action alerts: DM owner & server owner, hidden admin log channel
//! fallback, dashboard notification centre fallback, and burst digesting (PRD 7.6).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertEvent {
    pub guild_id: String,
    pub bot_id: String,
    pub tool_name: String,
    pub summary: String,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredAlert {
    pub guild_id: String,
    pub channel: String,
    pub body: String,
    pub event_count: usize,
}

/// Delivery port implemented by `discord-adapter` in production and fakes in tests.
#[async_trait]
pub trait AlertDeliveryPort: Send + Sync {
    async fn send_dm(&self, user_id: &str, message: &str) -> Result<(), String>;
    async fn post_hidden_admin_channel(&self, guild_id: &str, message: &str) -> Result<(), String>;
    async fn record_dashboard_notification(&self, guild_id: &str, message: &str);
}

#[derive(Debug, Default)]
struct BurstBuffer {
    events: Vec<AlertEvent>,
    window_start_unix: u64,
}

/// Routes dangerous-action alerts with DM fallback and burst collapsing.
pub struct AlertDispatcher {
    burst_window_secs: u64,
    buffers: Mutex<HashMap<String, BurstBuffer>>,
}

impl AlertDispatcher {
    #[must_use]
    pub fn new(burst_window_secs: u64) -> Self {
        Self {
            burst_window_secs: burst_window_secs.max(1),
            buffers: Mutex::new(HashMap::new()),
        }
    }

    /// Buffers an alert event; if `burst_window_secs` has not elapsed, it accumulates
    /// for a single digest flush. Call [`Self::flush_guild`] or [`Self::dispatch_now`].
    pub fn record(&self, event: AlertEvent) -> Result<usize, String> {
        let mut guard = self
            .buffers
            .lock()
            .map_err(|_| "alert buffer lock poisoned".to_owned())?;
        let buf = guard.entry(event.guild_id.clone()).or_default();
        if buf.events.is_empty() {
            buf.window_start_unix = event.timestamp_unix;
        }
        buf.events.push(event);
        Ok(buf.events.len())
    }

    /// Flushes all buffered events for `guild_id` as a single message or burst digest.
    pub async fn flush_guild(
        &self,
        guild_id: &str,
        bot_owner_id: &str,
        server_owner_id: &str,
        delivery: &dyn AlertDeliveryPort,
    ) -> Result<Option<DeliveredAlert>, String> {
        let events = {
            let mut guard = self
                .buffers
                .lock()
                .map_err(|_| "alert buffer lock poisoned".to_owned())?;
            guard
                .remove(guild_id)
                .map(|b| b.events)
                .unwrap_or_default()
        };
        if events.is_empty() {
            return Ok(None);
        }
        let body = format_digest(guild_id, &events);
        let mut any_dm_ok = false;
        if delivery.send_dm(bot_owner_id, &body).await.is_ok() {
            any_dm_ok = true;
        }
        if server_owner_id != bot_owner_id
            && delivery.send_dm(server_owner_id, &body).await.is_ok()
        {
            any_dm_ok = true;
        }

        let channel = if any_dm_ok {
            "dm".to_owned()
        } else if delivery
            .post_hidden_admin_channel(guild_id, &body)
            .await
            .is_ok()
        {
            "hidden_admin_channel".to_owned()
        } else {
            delivery
                .record_dashboard_notification(guild_id, &body)
                .await;
            "dashboard_notification".to_owned()
        };

        Ok(Some(DeliveredAlert {
            guild_id: guild_id.to_owned(),
            channel,
            body,
            event_count: events.len(),
        }))
    }

    /// Returns whether the guild buffer has waited past `burst_window_secs`.
    pub fn is_window_elapsed(&self, guild_id: &str, now_unix: u64) -> Result<bool, String> {
        let guard = self
            .buffers
            .lock()
            .map_err(|_| "alert buffer lock poisoned".to_owned())?;
        Ok(guard.get(guild_id).is_some_and(|b| {
            !b.events.is_empty()
                && now_unix.saturating_sub(b.window_start_unix) >= self.burst_window_secs
        }))
    }
}

fn format_digest(guild_id: &str, events: &[AlertEvent]) -> String {
    if events.len() == 1 {
        let e = &events[0];
        return format!(
            "[ALERT guild={guild_id} bot={}] {}: {}",
            e.bot_id, e.tool_name, e.summary
        );
    }
    let mut lines = Vec::with_capacity(events.len() + 1);
    lines.push(format!(
        "[ALERT DIGEST guild={guild_id} count={}]",
        events.len()
    ));
    for e in events {
        lines.push(format!("- [bot={}] {}: {}", e.bot_id, e.tool_name, e.summary));
    }
    lines.join("\n")
}
