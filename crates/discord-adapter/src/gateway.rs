//! Live Discord Gateway v10 (WebSocket) and REST v10 adapter.
//!
//! Uses `tokio-tungstenite` with pure-Rust TLS (`rustls-tls-webpki-roots`) and
//! `reqwest` so the resulting `x86_64-unknown-linux-musl` binary remains static
//! and lightweight.

use crate::{DeletedMessage, InboundEvent, InboundMessage};
use core_types::{BotId, GuildId, RedactedString, UserId};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, error, info, warn};

/// Default Discord Gateway v10 WebSocket URL.
pub const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
/// Default Discord REST v10 API base URL.
pub const DEFAULT_API_BASE_URL: &str = "https://discord.com/api/v10";
/// Gateway intents: `GUILDS | GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT`.
pub const DEFAULT_INTENTS: u64 = (1 << 0) | (1 << 9) | (1 << 12) | (1 << 15);
/// Maximum length of a single Discord message.
pub const MAX_DISCORD_MESSAGE_LEN: usize = 2000;

/// Configuration for one live Discord bot connection.
#[derive(Clone)]
pub struct LiveDiscordConfig {
    pub bot_id: BotId,
    pub display_name: String,
    pub token: RedactedString,
    pub gateway_url: String,
    pub api_base_url: String,
    pub intents: u64,
}

impl LiveDiscordConfig {
    /// Builds a configuration targeting Discord's standard v10 endpoints.
    #[must_use]
    pub fn new(bot_id: BotId, display_name: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            bot_id,
            display_name: display_name.into(),
            token: RedactedString::new(token),
            gateway_url: DEFAULT_GATEWAY_URL.to_owned(),
            api_base_url: DEFAULT_API_BASE_URL.to_owned(),
            intents: DEFAULT_INTENTS,
        }
    }
}

/// Errors produced by [`DiscordRestClient`] and the Gateway runner.
#[derive(Debug, Error)]
pub enum LiveDiscordError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Discord REST returned HTTP {status}: {body}")]
    Api { status: u16, body: String },

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("gateway closed with fatal code {code}: {reason}")]
    FatalClose { code: u16, reason: String },

    #[error("invalid Discord identifier '{0}'")]
    InvalidId(String),

    #[error("channel '{channel_id}' does not belong to guild '{expected_guild_id}'")]
    ChannelGuildMismatch {
        channel_id: String,
        expected_guild_id: String,
    },
}

/// Validates a Discord resource identifier (guild or channel ID) against empty
/// values, relative path segments, path-injection characters, whitespace, and
/// ASCII control characters.
#[must_use]
pub fn is_valid_discord_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && !id.contains("..")
        && !id.chars().any(|c| {
            matches!(c, '/' | '\\' | '?' | '#' | '%') || c.is_whitespace() || c.is_ascii_control()
        })
}

/// Lightweight Discord REST v10 client for sending replies and typing indicators.
#[derive(Clone)]
pub struct DiscordRestClient {
    http: reqwest::Client,
    base_url: String,
    token: RedactedString,
}

impl DiscordRestClient {
    /// Creates a new REST client for a single bot token.
    pub fn new(
        base_url: impl Into<String>,
        token: RedactedString,
    ) -> Result<Self, LiveDiscordError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent("BotFleet (https://github.com/mohamed2008abogreeda-cpu/disAI, 0.1)")
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// Verifies via Discord REST `GET /channels/{channel_id}` that `channel_id`
    /// belongs to `expected_guild_id`. Fails closed on invalid IDs, HTTP errors,
    /// invalid JSON, DM/missing `guild_id`, or guild mismatches.
    pub async fn verify_channel_guild(
        &self,
        channel_id: &str,
        expected_guild_id: &str,
    ) -> Result<(), LiveDiscordError> {
        if !is_valid_discord_id(channel_id) {
            return Err(LiveDiscordError::InvalidId(channel_id.to_owned()));
        }
        if !is_valid_discord_id(expected_guild_id) {
            return Err(LiveDiscordError::InvalidId(expected_guild_id.to_owned()));
        }
        let url = format!("{}/channels/{channel_id}", self.base_url);
        let auth = format!("Bot {}", self.token.expose());
        let resp = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LiveDiscordError::Api {
                status: status.as_u16(),
                body: text,
            });
        }
        let text = resp.text().await?;
        let payload: Value = serde_json::from_str(&text)?;
        let actual_guild_id = payload.get("guild_id").and_then(Value::as_str);
        if actual_guild_id != Some(expected_guild_id) {
            return Err(LiveDiscordError::ChannelGuildMismatch {
                channel_id: channel_id.to_owned(),
                expected_guild_id: expected_guild_id.to_owned(),
            });
        }
        Ok(())
    }

    /// Verifies that `channel_id` belongs to `expected_guild_id` before sending a message.
    pub async fn send_message_in_guild(
        &self,
        expected_guild_id: &str,
        channel_id: &str,
        content: &str,
        reply_to_message_id: Option<&str>,
    ) -> Result<(), LiveDiscordError> {
        self.verify_channel_guild(channel_id, expected_guild_id)
            .await?;
        self.send_message(channel_id, content, reply_to_message_id)
            .await
    }

    /// Sends a message to `channel_id`, splitting cleanly on UTF-8 boundaries at 2000 chars.
    pub async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
        reply_to_message_id: Option<&str>,
    ) -> Result<(), LiveDiscordError> {
        if !is_valid_discord_id(channel_id) {
            return Err(LiveDiscordError::InvalidId(channel_id.to_owned()));
        }
        let chunks = split_discord_message(content, MAX_DISCORD_MESSAGE_LEN);
        for (idx, chunk) in chunks.iter().enumerate() {
            let reply_ref = if idx == 0 { reply_to_message_id } else { None };
            self.send_single_chunk(channel_id, chunk, reply_ref).await?;
        }
        Ok(())
    }

    /// Sends a typing indicator to `channel_id` (best effort).
    pub async fn send_typing(&self, channel_id: &str) {
        if !is_valid_discord_id(channel_id) {
            warn!(
                channel_id,
                "refusing to send typing indicator to invalid channel_id"
            );
            return;
        }
        let url = format!("{}/channels/{channel_id}/typing", self.base_url);
        let auth = format!("Bot {}", self.token.expose());
        let _ = self
            .http
            .post(url)
            .header(reqwest::header::AUTHORIZATION, auth)
            .send()
            .await;
    }

    async fn send_single_chunk(
        &self,
        channel_id: &str,
        chunk: &str,
        reply_to_message_id: Option<&str>,
    ) -> Result<(), LiveDiscordError> {
        let url = format!("{}/channels/{channel_id}/messages", self.base_url);
        let auth = format!("Bot {}", self.token.expose());

        let mut body = json!({
            "content": chunk,
            "allowed_mentions": { "parse": [], "replied_user": false }
        });
        if let Some(msg_id) = reply_to_message_id {
            if let Some(obj) = body.as_object_mut() {
                obj.insert(
                    "message_reference".to_owned(),
                    json!({ "message_id": msg_id, "fail_if_not_exists": false }),
                );
            }
        }

        for attempt in 0..2 {
            let resp = self
                .http
                .post(&url)
                .header(reqwest::header::AUTHORIZATION, &auth)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            if status.as_u16() == 429 && attempt == 0 {
                let text = resp.text().await.unwrap_or_default();
                let retry_ms = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.get("retry_after").and_then(Value::as_f64))
                    .map_or(1500, |secs| (secs.clamp(0.1, 15.0) * 1000.0).round() as u64);
                warn!(
                    channel_id,
                    retry_ms, "Discord REST rate limited; backing off"
                );
                tokio::time::sleep(Duration::from_millis(retry_ms)).await;
                continue;
            }
            let text = resp.text().await.unwrap_or_default();
            return Err(LiveDiscordError::Api {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(())
    }
}

/// Splits `text` into non-empty chunks each at most `max_chars` Unicode scalar values.
#[must_use]
pub fn split_discord_message(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if max_chars == 0 {
        return vec![trimmed.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for ch in trimmed.chars() {
        if current_len >= max_chars {
            chunks.push(current);
            current = String::new();
            current_len = 0;
        }
        current.push(ch);
        current_len += 1;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Parsed inbound event paired with the bot's own Discord user ID when known.
#[derive(Debug, Clone)]
pub struct LiveInboundEnvelope {
    pub bot_id: BotId,
    pub bot_user_id: String,
    pub event: InboundEvent,
}

/// Runs a persistent Discord Gateway v10 loop for one bot until `stop_rx` signals `true`
/// or Discord returns a fatal close code (e.g. invalid token or disallowed intents).
pub async fn run_gateway_loop(
    config: LiveDiscordConfig,
    events_tx: mpsc::Sender<LiveInboundEnvelope>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut backoff_secs = 2u64;
    loop {
        if *stop_rx.borrow() {
            info!(bot = %config.bot_id, "gateway loop stopping on request");
            break;
        }

        info!(
            bot = %config.bot_id,
            name = %config.display_name,
            "connecting to Discord Gateway v10"
        );

        match run_single_session(&config, &events_tx, &mut stop_rx).await {
            Ok(()) => {
                info!(bot = %config.bot_id, "gateway session closed cleanly");
                if *stop_rx.borrow() {
                    break;
                }
                backoff_secs = 2;
            }
            Err(LiveDiscordError::FatalClose { code, reason }) => {
                error!(
                    bot = %config.bot_id,
                    code,
                    reason = %reason,
                    "fatal Discord Gateway close code; stopping bot worker"
                );
                break;
            }
            Err(err) => {
                warn!(
                    bot = %config.bot_id,
                    error = %err,
                    retry_in_secs = backoff_secs,
                    "Discord Gateway disconnected; reconnecting"
                );
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {
                backoff_secs = (backoff_secs * 2).min(60);
            }
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
        }
    }
}

fn is_fatal_close_code(code: u16) -> bool {
    matches!(code, 4004 | 4010 | 4011 | 4012 | 4013 | 4014)
}

async fn run_single_session(
    config: &LiveDiscordConfig,
    events_tx: &mpsc::Sender<LiveInboundEnvelope>,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<(), LiveDiscordError> {
    let (ws_stream, _) = tokio_tungstenite::connect_async(&config.gateway_url)
        .await
        .map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;
    let (mut write, mut read) = ws_stream.split();

    let hello_interval_ms = wait_for_hello(&mut read).await?;
    let identify = json!({
        "op": 2,
        "d": {
            "token": config.token.expose(),
            "intents": config.intents,
            "properties": {
                "os": "linux",
                "browser": "bot-fleet",
                "device": "bot-fleet"
            }
        }
    });
    write
        .send(WsMessage::Text(identify.to_string().into()))
        .await
        .map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;

    let mut hb_timer = tokio::time::interval(Duration::from_millis(hello_interval_ms.max(5_000)));
    hb_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Skip immediate first tick because we just connected.
    hb_timer.tick().await;

    let mut last_seq: Option<u64> = None;
    let mut bot_user_id = String::new();

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    let _ = write.close().await;
                    return Ok(());
                }
            }
            _ = hb_timer.tick() => {
                let hb = json!({ "op": 1, "d": last_seq });
                write
                    .send(WsMessage::Text(hb.to_string().into()))
                    .await
                    .map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;
                debug!(bot = %config.bot_id, seq = ?last_seq, "sent gateway heartbeat");
            }
            maybe_msg = read.next() => {
                let Some(frame_res) = maybe_msg else {
                    return Ok(());
                };
                let frame = frame_res.map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;
                match frame {
                    WsMessage::Text(text) => {
                        let payload: Value = serde_json::from_str(&text)?;
                        if let Some(seq) = payload.get("s").and_then(Value::as_u64) {
                            last_seq = Some(seq);
                        }
                        let op = payload.get("op").and_then(Value::as_u64).unwrap_or(999);
                        match op {
                            0 => {
                                let event_type = payload.get("t").and_then(Value::as_str).unwrap_or("");
                                let Some(data) = payload.get("d") else { continue; };
                                handle_dispatch(
                                    config,
                                    event_type,
                                    data,
                                    &mut bot_user_id,
                                    events_tx,
                                ).await;
                            }
                            1 => {
                                let hb = json!({ "op": 1, "d": last_seq });
                                write
                                    .send(WsMessage::Text(hb.to_string().into()))
                                    .await
                                    .map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;
                            }
                            7 | 9 => {
                                warn!(bot = %config.bot_id, op, "Discord requested reconnect");
                                return Ok(());
                            }
                            11 => {
                                debug!(bot = %config.bot_id, "received heartbeat ACK");
                            }
                            _ => {}
                        }
                    }
                    WsMessage::Ping(bytes) => {
                        let _ = write.send(WsMessage::Pong(bytes)).await;
                    }
                    WsMessage::Close(Some(cf)) => {
                        let code: u16 = cf.code.into();
                        let reason = cf.reason.to_string();
                        if is_fatal_close_code(code) {
                            return Err(LiveDiscordError::FatalClose { code, reason });
                        }
                        warn!(bot = %config.bot_id, code, reason = %reason, "gateway closed");
                        return Ok(());
                    }
                    WsMessage::Close(None) => return Ok(()),
                    _ => {}
                }
            }
        }
    }
}

async fn wait_for_hello<S>(read: &mut S) -> Result<u64, LiveDiscordError>
where
    S: StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let timeout = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(frame_res) = read.next().await {
            let frame = frame_res.map_err(|e| LiveDiscordError::WebSocket(e.to_string()))?;
            match frame {
                WsMessage::Text(text) => {
                    let payload: Value = serde_json::from_str(&text)?;
                    if payload.get("op").and_then(Value::as_u64) == Some(10) {
                        let ms = payload
                            .get("d")
                            .and_then(|d| d.get("heartbeat_interval"))
                            .and_then(Value::as_u64)
                            .unwrap_or(41_250);
                        return Ok(ms);
                    }
                }
                WsMessage::Close(Some(cf)) => {
                    let code: u16 = cf.code.into();
                    let reason = cf.reason.to_string();
                    if is_fatal_close_code(code) || cf.code == CloseCode::Policy {
                        return Err(LiveDiscordError::FatalClose { code, reason });
                    }
                    return Err(LiveDiscordError::WebSocket(format!(
                        "closed before HELLO ({code}): {reason}"
                    )));
                }
                _ => {}
            }
        }
        Err(LiveDiscordError::WebSocket(
            "stream ended before HELLO".to_owned(),
        ))
    })
    .await;

    match timeout {
        Ok(res) => res,
        Err(_) => Err(LiveDiscordError::WebSocket(
            "timed out waiting for HELLO".to_owned(),
        )),
    }
}

async fn handle_dispatch(
    config: &LiveDiscordConfig,
    event_type: &str,
    data: &Value,
    bot_user_id: &mut String,
    events_tx: &mpsc::Sender<LiveInboundEnvelope>,
) {
    match event_type {
        "READY" => {
            if let Some(id) = data
                .get("user")
                .and_then(|u| u.get("id"))
                .and_then(Value::as_str)
            {
                *bot_user_id = id.to_owned();
                let username = data
                    .get("user")
                    .and_then(|u| u.get("username"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                info!(
                    bot = %config.bot_id,
                    discord_user_id = %bot_user_id,
                    username = %username,
                    "Discord bot READY"
                );
            }
        }
        "MESSAGE_CREATE" => {
            let Some(msg) = parse_message_create(data, bot_user_id) else {
                return;
            };
            let _ = events_tx
                .send(LiveInboundEnvelope {
                    bot_id: config.bot_id.clone(),
                    bot_user_id: bot_user_id.clone(),
                    event: InboundEvent::Message(msg),
                })
                .await;
        }
        "MESSAGE_DELETE" => {
            let Some(del) = parse_message_delete(data) else {
                return;
            };
            let _ = events_tx
                .send(LiveInboundEnvelope {
                    bot_id: config.bot_id.clone(),
                    bot_user_id: bot_user_id.clone(),
                    event: InboundEvent::MessageDeleted(del),
                })
                .await;
        }
        _ => {}
    }
}

/// Parses a Discord `MESSAGE_CREATE` payload into an [`InboundMessage`].
#[must_use]
pub fn parse_message_create(data: &Value, bot_user_id: &str) -> Option<InboundMessage> {
    let author = data.get("author")?;
    let author_id = author.get("id").and_then(Value::as_str)?;
    if !bot_user_id.is_empty() && author_id == bot_user_id {
        return None;
    }
    let author_is_bot = author.get("bot").and_then(Value::as_bool).unwrap_or(false);
    let message_id = data.get("id").and_then(Value::as_str)?.to_owned();
    let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
    let content = data
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let guild_opt = data.get("guild_id").and_then(Value::as_str);
    let is_dm = guild_opt.is_none();
    let guild_id = GuildId::new(guild_opt.unwrap_or("dm"));

    let mentions_bot = !bot_user_id.is_empty()
        && (content.contains(&format!("<@{bot_user_id}>"))
            || content.contains(&format!("<@!{bot_user_id}>"))
            || data
                .get("mentions")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|m| m.get("id").and_then(Value::as_str) == Some(bot_user_id))
                }));

    let is_reply_to_bot = !bot_user_id.is_empty()
        && data
            .get("referenced_message")
            .and_then(|rm| rm.get("author"))
            .and_then(|a| a.get("id"))
            .and_then(Value::as_str)
            == Some(bot_user_id);

    Some(InboundMessage {
        guild_id,
        channel_id,
        message_id,
        author_id: UserId::new(author_id),
        author_is_bot,
        content,
        mentions_bot,
        is_reply_to_bot,
        is_dm,
        created_at_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    })
}

/// Parses a Discord `MESSAGE_DELETE` payload into a [`DeletedMessage`].
#[must_use]
pub fn parse_message_delete(data: &Value) -> Option<DeletedMessage> {
    let message_id = data.get("id").and_then(Value::as_str)?.to_owned();
    let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
    let guild_id = GuildId::new(data.get("guild_id").and_then(Value::as_str).unwrap_or("dm"));
    Some(DeletedMessage {
        guild_id,
        channel_id,
        message_id,
        actor_id: "discord-gateway".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_arabic_messages_safely() {
        let text = "أ".repeat(4500);
        let parts = split_discord_message(&text, MAX_DISCORD_MESSAGE_LEN);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].chars().count(), 2000);
        assert_eq!(parts[1].chars().count(), 2000);
        assert_eq!(parts[2].chars().count(), 500);
    }

    #[test]
    fn parses_message_create_mentions_and_replies() {
        let payload = json!({
            "id": "m-1",
            "channel_id": "c-1",
            "guild_id": "g-1",
            "content": "يا <@12345> عامل ايه؟",
            "author": { "id": "u-9", "bot": false },
            "mentions": [{ "id": "12345" }],
            "referenced_message": { "author": { "id": "12345" } }
        });
        let msg = parse_message_create(&payload, "12345").unwrap();
        assert!(msg.mentions_bot);
        assert!(msg.is_reply_to_bot);
        assert!(!msg.is_dm);
        assert!(!msg.author_is_bot);
        assert_eq!(msg.guild_id.as_str(), "g-1");
    }

    #[test]
    fn ignores_own_messages() {
        let payload = json!({
            "id": "m-2",
            "channel_id": "c-1",
            "content": "hi",
            "author": { "id": "12345", "bot": true }
        });
        assert!(parse_message_create(&payload, "12345").is_none());
    }

    #[test]
    fn parses_message_delete_event() {
        let payload = json!({
            "id": "m-99",
            "channel_id": "c-7",
            "guild_id": "g-2"
        });
        let del = parse_message_delete(&payload).unwrap();
        assert_eq!(del.message_id, "m-99");
        assert_eq!(del.channel_id, "c-7");
        assert_eq!(del.guild_id.as_str(), "g-2");
    }

    #[test]
    fn validates_discord_ids_against_path_injection() {
        for valid in ["123456789012345678", "guild-a", "chan-a", "g-1", "c-1"] {
            assert!(
                is_valid_discord_id(valid),
                "expected valid id '{valid}' to pass"
            );
        }
        for invalid in [
            "",
            ".",
            "..",
            "../other",
            "123/messages?x=1",
            "123\\other",
            "123#frag",
            "123%2fother",
            "123\n456",
            "123\r456",
            "123 456",
            " 123",
            "123 ",
            "123\0",
        ] {
            assert!(
                !is_valid_discord_id(invalid),
                "expected invalid id '{invalid:?}' to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn rest_client_rejects_invalid_ids_before_network() {
        let client = DiscordRestClient::new("http://127.0.0.1:9", RedactedString::new("test"))
            .expect("client build should succeed");
        for bad in ["../other", "123/messages?x=1", "123\n456"] {
            let err = client
                .send_message(bad, "hello", None)
                .await
                .expect_err("send_message must reject invalid channel_id");
            assert!(matches!(err, LiveDiscordError::InvalidId(_)));

            let err = client
                .verify_channel_guild(bad, "guild-a")
                .await
                .expect_err("verify_channel_guild must reject invalid channel_id");
            assert!(matches!(err, LiveDiscordError::InvalidId(_)));

            let err = client
                .verify_channel_guild("chan-a", bad)
                .await
                .expect_err("verify_channel_guild must reject invalid guild_id");
            assert!(matches!(err, LiveDiscordError::InvalidId(_)));
        }
    }
}
