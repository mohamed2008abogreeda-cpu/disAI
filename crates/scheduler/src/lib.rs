#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Phase 5 `scheduler` service: timezone-aware reminders, Arabic time parsing,
//! delivery fallback, third-party limits, and misfire handling (PRD section 7.7).

pub mod arabic_time;

pub use arabic_time::{parse_arabic_time, ParsedSchedule, TimeParseError};

use async_trait::async_trait;
use core_types::ServiceDescriptor;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use service_api::StaticHealthBackend;
use std::collections::HashMap;
use std::sync::Mutex;
use thiserror::Error;
use uuid::Uuid;

/// Static module descriptor for `scheduler`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "scheduler",
    summary: "Timezone-aware reminders, recurring jobs, and maintenance tasks",
    settings_group: "scheduler",
};

/// Returns the Phase 0 health stub backend for `scheduler`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "ready")
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    #[error("time parse error: {0}")]
    TimeParse(#[from] TimeParseError),
    #[error("active reminder limit ({0}) reached for user '{1}'")]
    PerPersonLimitReached(usize, String),
    #[error("daily third-party reminder limit ({0}) reached for user '{1}'")]
    ThirdPartyDailyLimitReached(usize, String),
    #[error("cannot DM a third party on someone else's request")]
    ThirdPartyDmForbidden,
    #[error("reminder '{0}' not found")]
    NotFound(String),
    #[error("internal lock error")]
    LockPoisoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Channel,
    Dm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    pub id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub creator_user_id: String,
    pub target_user_id: String,
    pub message: String,
    pub due_at_unix: i64,
    pub timezone: String,
    pub rrule: Option<String>,
    pub delivery: DeliveryMode,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateReminderInput {
    pub guild_id: String,
    pub channel_id: String,
    pub creator_user_id: String,
    pub target_user_id: String,
    pub message: String,
    pub arabic_expression: String,
    pub timezone: String,
    pub delivery: DeliveryMode,
    pub now_utc: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredReminder {
    pub reminder_id: String,
    pub delivered_via: String,
    pub content: String,
    pub late_by_secs: i64,
}

/// Delivery port implemented by `discord-adapter` in production and fakes in tests.
#[async_trait]
pub trait ReminderDeliveryPort: Send + Sync {
    async fn send_dm(&self, user_id: &str, content: &str) -> Result<(), String>;
    async fn send_channel(
        &self,
        channel_id: &str,
        target_user_id: &str,
        content: &str,
    ) -> Result<(), String>;
}

/// In-memory reminder scheduler enforcing timezone rules, limits, fallback, and misfires.
pub struct ReminderService {
    max_active_per_person: usize,
    max_third_party_per_day: usize,
    reminders: Mutex<Vec<Reminder>>,
    third_party_daily: Mutex<HashMap<(String, i64), usize>>,
}

impl ReminderService {
    #[must_use]
    pub fn new(max_active_per_person: usize, max_third_party_per_day: usize) -> Self {
        Self {
            max_active_per_person: max_active_per_person.max(1),
            max_third_party_per_day: max_third_party_per_day.max(1),
            reminders: Mutex::new(Vec::new()),
            third_party_daily: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(&self, input: CreateReminderInput) -> Result<Reminder, SchedulerError> {
        let is_third_party = input.creator_user_id != input.target_user_id;
        if is_third_party && input.delivery == DeliveryMode::Dm {
            return Err(SchedulerError::ThirdPartyDmForbidden);
        }

        let parsed = parse_arabic_time(&input.arabic_expression, input.now_utc, &input.timezone)?;

        let mut reminders = self
            .reminders
            .lock()
            .map_err(|_| SchedulerError::LockPoisoned)?;
        let active_count = reminders
            .iter()
            .filter(|r| r.active && r.creator_user_id == input.creator_user_id)
            .count();
        if active_count >= self.max_active_per_person {
            return Err(SchedulerError::PerPersonLimitReached(
                self.max_active_per_person,
                input.creator_user_id,
            ));
        }

        if is_third_party {
            let day_bucket = input.now_utc.as_second() / 86_400;
            let mut daily = self
                .third_party_daily
                .lock()
                .map_err(|_| SchedulerError::LockPoisoned)?;
            let count = daily
                .entry((input.creator_user_id.clone(), day_bucket))
                .or_insert(0);
            if *count >= self.max_third_party_per_day {
                return Err(SchedulerError::ThirdPartyDailyLimitReached(
                    self.max_third_party_per_day,
                    input.creator_user_id,
                ));
            }
            *count += 1;
        }

        let reminder = Reminder {
            id: Uuid::new_v4().to_string(),
            guild_id: input.guild_id,
            channel_id: input.channel_id,
            creator_user_id: input.creator_user_id,
            target_user_id: input.target_user_id,
            message: input.message,
            due_at_unix: parsed.due_at_utc.as_second(),
            timezone: parsed.timezone,
            rrule: parsed.rrule,
            delivery: input.delivery,
            active: true,
        };
        reminders.push(reminder.clone());
        Ok(reminder)
    }

    pub fn cancel(&self, id: &str, actor_user_id: &str) -> Result<bool, SchedulerError> {
        let mut guard = self
            .reminders
            .lock()
            .map_err(|_| SchedulerError::LockPoisoned)?;
        let Some(r) = guard
            .iter_mut()
            .find(|r| r.id == id && r.creator_user_id == actor_user_id && r.active)
        else {
            return Err(SchedulerError::NotFound(id.to_owned()));
        };
        r.active = false;
        Ok(true)
    }

    /// Dispatches all due reminders as of `now_utc`, adding a late note for misfires
    /// and falling back to the channel with a mention if a DM fails.
    pub async fn dispatch_due(
        &self,
        now_utc: Timestamp,
        delivery: &dyn ReminderDeliveryPort,
    ) -> Result<Vec<DeliveredReminder>, SchedulerError> {
        let now_sec = now_utc.as_second();
        let due_list: Vec<Reminder> = {
            let mut guard = self
                .reminders
                .lock()
                .map_err(|_| SchedulerError::LockPoisoned)?;
            let mut out = Vec::new();
            for r in guard.iter_mut() {
                if r.active && r.due_at_unix <= now_sec {
                    r.active = false;
                    out.push(r.clone());
                }
            }
            out
        };

        let mut delivered = Vec::with_capacity(due_list.len());
        for r in due_list {
            let late_by_secs = (now_sec - r.due_at_unix).max(0);
            let content = if late_by_secs >= 60 {
                let mins = late_by_secs / 60;
                format!(
                    "تذكير (متأخر بـ {mins} دقيقة / late by {mins}m): {}",
                    r.message
                )
            } else {
                format!("تذكير: {}", r.message)
            };

            let via = match r.delivery {
                DeliveryMode::Dm => {
                    if delivery.send_dm(&r.target_user_id, &content).await.is_ok() {
                        "dm".to_owned()
                    } else {
                        let _ = delivery
                            .send_channel(&r.channel_id, &r.target_user_id, &content)
                            .await;
                        "channel_fallback".to_owned()
                    }
                }
                DeliveryMode::Channel => {
                    let _ = delivery
                        .send_channel(&r.channel_id, &r.target_user_id, &content)
                        .await;
                    "channel".to_owned()
                }
            };

            delivered.push(DeliveredReminder {
                reminder_id: r.id,
                delivered_via: via,
                content,
                late_by_secs,
            });
        }
        Ok(delivered)
    }
}
