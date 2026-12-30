#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Phase 5 `scheduler` service: timezone-aware reminders, Arabic time parsing,
//! explicit job state machine, bounded retry, recurring RRULE rescheduling,
//! delivery fallback, third-party limits, and misfire handling (PRD section 7.7).

pub mod arabic_time;

pub use arabic_time::{next_rrule_occurrence, parse_arabic_time, ParsedSchedule, TimeParseError};

use arabic_time::parse_arabic_time_detailed;
use async_trait::async_trait;
use core_types::ServiceDescriptor;
use jiff::civil::{Date, Time};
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

/// Default maximum delivery attempts before transitioning a job to [`JobState::DeadLetter`].
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;
/// Default initial retry delay in seconds (doubles on each failed attempt up to max delay).
pub const DEFAULT_BASE_RETRY_DELAY_SECS: i64 = 60;
/// Default cap on exponential retry backoff delay in seconds.
pub const DEFAULT_MAX_RETRY_DELAY_SECS: i64 = 3_600;

/// Returns the Phase 0 health stub backend for `scheduler`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "ready")
}

/// Lifecycle state of a scheduled reminder job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Pending,
    Running,
    Succeeded,
    RetryScheduled,
    DeadLetter,
    Cancelled,
}

impl JobState {
    /// Returns `true` if transitioning from `self` to `next` is valid.
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::Running | Self::Cancelled)
                | (
                    Self::RetryScheduled,
                    Self::Running | Self::Cancelled | Self::DeadLetter
                )
                | (
                    Self::Running,
                    Self::Succeeded
                        | Self::RetryScheduled
                        | Self::Pending
                        | Self::DeadLetter
                        | Self::Cancelled
                )
        )
    }

    /// Validates and returns `next`, or [`SchedulerError::InvalidTransition`].
    pub fn transition_to(self, next: Self) -> Result<Self, SchedulerError> {
        if self.can_transition_to(next) {
            Ok(next)
        } else {
            Err(SchedulerError::InvalidTransition {
                from: self,
                to: next,
            })
        }
    }

    /// Returns `true` if this state counts as an active scheduled reminder.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Running | Self::RetryScheduled)
    }

    /// Returns `true` if this state is terminal (no further transitions allowed).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::DeadLetter | Self::Cancelled)
    }
}

/// Bounded retry configuration for failed deliveries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_secs: i64,
    pub max_delay_secs: i64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            base_delay_secs: DEFAULT_BASE_RETRY_DELAY_SECS,
            max_delay_secs: DEFAULT_MAX_RETRY_DELAY_SECS,
        }
    }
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
    #[error("invalid job state transition from {from:?} to {to:?}")]
    InvalidTransition { from: JobState, to: JobState },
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

struct ScheduledJob {
    reminder: Reminder,
    state: JobState,
    attempts: u32,
    next_attempt_at_unix: i64,
    anchor_date: Date,
    anchor_time: Time,
    last_error: Option<String>,
}

/// In-memory reminder scheduler enforcing timezone rules, limits, state transitions,
/// bounded retries, recurring RRULE rescheduling, fallback, and misfires.
pub struct ReminderService {
    max_active_per_person: usize,
    max_third_party_per_day: usize,
    retry_policy: RetryPolicy,
    jobs: Mutex<Vec<ScheduledJob>>,
    third_party_daily: Mutex<HashMap<(String, i64), usize>>,
}

impl ReminderService {
    #[must_use]
    pub fn new(max_active_per_person: usize, max_third_party_per_day: usize) -> Self {
        Self::with_retry_policy(
            max_active_per_person,
            max_third_party_per_day,
            RetryPolicy::default(),
        )
    }

    #[must_use]
    pub fn with_retry_policy(
        max_active_per_person: usize,
        max_third_party_per_day: usize,
        retry_policy: RetryPolicy,
    ) -> Self {
        let clamped_policy = RetryPolicy {
            max_attempts: retry_policy.max_attempts.max(1),
            base_delay_secs: retry_policy.base_delay_secs.max(0),
            max_delay_secs: retry_policy
                .max_delay_secs
                .max(retry_policy.base_delay_secs.max(0)),
        };
        Self {
            max_active_per_person: max_active_per_person.max(1),
            max_third_party_per_day: max_third_party_per_day.max(1),
            retry_policy: clamped_policy,
            jobs: Mutex::new(Vec::new()),
            third_party_daily: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(&self, input: CreateReminderInput) -> Result<Reminder, SchedulerError> {
        let is_third_party = input.creator_user_id != input.target_user_id;
        if is_third_party && input.delivery == DeliveryMode::Dm {
            return Err(SchedulerError::ThirdPartyDmForbidden);
        }

        let detailed =
            parse_arabic_time_detailed(&input.arabic_expression, input.now_utc, &input.timezone)?;
        let parsed = detailed.schedule;

        let mut jobs = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        let active_count = jobs
            .iter()
            .filter(|j| j.state.is_active() && j.reminder.creator_user_id == input.creator_user_id)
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

        let due_unix = parsed.due_at_utc.as_second();
        let reminder = Reminder {
            id: Uuid::new_v4().to_string(),
            guild_id: input.guild_id,
            channel_id: input.channel_id,
            creator_user_id: input.creator_user_id,
            target_user_id: input.target_user_id,
            message: input.message,
            due_at_unix: due_unix,
            timezone: parsed.timezone,
            rrule: parsed.rrule,
            delivery: input.delivery,
            active: true,
        };
        jobs.push(ScheduledJob {
            reminder: reminder.clone(),
            state: JobState::Pending,
            attempts: 0,
            next_attempt_at_unix: due_unix,
            anchor_date: detailed.anchor_date,
            anchor_time: detailed.anchor_time,
            last_error: None,
        });
        Ok(reminder)
    }

    /// Returns the current lifecycle state of the reminder with `id`, if present.
    pub fn job_state(&self, id: &str) -> Result<Option<JobState>, SchedulerError> {
        let guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        Ok(guard.iter().find(|j| j.reminder.id == id).map(|j| j.state))
    }

    /// Returns the number of failed attempts recorded for the current occurrence of `id`.
    pub fn attempts(&self, id: &str) -> Result<Option<u32>, SchedulerError> {
        let guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        Ok(guard
            .iter()
            .find(|j| j.reminder.id == id)
            .map(|j| j.attempts))
    }

    /// Returns the last delivery or reschedule error for `id`, if any.
    pub fn last_error(&self, id: &str) -> Result<Option<String>, SchedulerError> {
        let guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        Ok(guard
            .iter()
            .find(|j| j.reminder.id == id)
            .and_then(|j| j.last_error.clone()))
    }

    pub fn cancel(&self, id: &str, actor_user_id: &str) -> Result<bool, SchedulerError> {
        let mut guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
        let Some(job) = guard
            .iter_mut()
            .find(|j| j.reminder.id == id && j.reminder.creator_user_id == actor_user_id)
        else {
            return Err(SchedulerError::NotFound(id.to_owned()));
        };
        let next_state = job
            .state
            .transition_to(JobState::Cancelled)
            .map_err(|_| SchedulerError::NotFound(id.to_owned()))?;
        job.state = next_state;
        job.reminder.active = false;
        Ok(true)
    }

    /// Dispatches all due reminders as of `now_utc`, adding a late note for misfires,
    /// falling back to the channel with a mention if a DM fails, retrying bounded failures
    /// with exponential backoff, transitioning exhausted jobs to `DeadLetter`, and
    /// rescheduling recurring `RRULE` jobs using their anchored local wall-clock time.
    pub async fn dispatch_due(
        &self,
        now_utc: Timestamp,
        delivery: &dyn ReminderDeliveryPort,
    ) -> Result<Vec<DeliveredReminder>, SchedulerError> {
        let now_sec = now_utc.as_second();
        let due_list: Vec<Reminder> = {
            let mut guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
            let mut out = Vec::new();
            for job in guard.iter_mut() {
                if matches!(job.state, JobState::Pending | JobState::RetryScheduled)
                    && job.next_attempt_at_unix <= now_sec
                {
                    job.state = job.state.transition_to(JobState::Running)?;
                    out.push(job.reminder.clone());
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

            let send_outcome = match r.delivery {
                DeliveryMode::Dm => {
                    if delivery.send_dm(&r.target_user_id, &content).await.is_ok() {
                        Ok("dm".to_owned())
                    } else {
                        delivery
                            .send_channel(&r.channel_id, &r.target_user_id, &content)
                            .await
                            .map(|()| "channel_fallback".to_owned())
                    }
                }
                DeliveryMode::Channel => delivery
                    .send_channel(&r.channel_id, &r.target_user_id, &content)
                    .await
                    .map(|()| "channel".to_owned()),
            };

            let mut guard = self.jobs.lock().map_err(|_| SchedulerError::LockPoisoned)?;
            let Some(job) = guard.iter_mut().find(|j| j.reminder.id == r.id) else {
                continue;
            };

            // If cancelled concurrently while delivery was in flight, preserve terminal state.
            if job.state == JobState::Cancelled {
                continue;
            }

            match send_outcome {
                Ok(via) => {
                    if let Some(rrule) = job.reminder.rrule.clone() {
                        match next_rrule_occurrence(
                            &rrule,
                            job.anchor_date,
                            job.anchor_time,
                            &job.reminder.timezone,
                            now_utc,
                        ) {
                            Ok((next_date, next_due_utc)) => {
                                job.state = job.state.transition_to(JobState::Pending)?;
                                let next_unix = next_due_utc.as_second();
                                job.anchor_date = next_date;
                                job.reminder.due_at_unix = next_unix;
                                job.next_attempt_at_unix = next_unix;
                                job.attempts = 0;
                                job.last_error = None;
                                job.reminder.active = true;
                            }
                            Err(err) => {
                                job.state = job.state.transition_to(JobState::DeadLetter)?;
                                job.last_error = Some(err.to_string());
                                job.reminder.active = false;
                            }
                        }
                    } else {
                        job.state = job.state.transition_to(JobState::Succeeded)?;
                        job.last_error = None;
                        job.reminder.active = false;
                    }
                    delivered.push(DeliveredReminder {
                        reminder_id: r.id,
                        delivered_via: via,
                        content,
                        late_by_secs,
                    });
                }
                Err(err) => {
                    job.attempts = job.attempts.saturating_add(1);
                    job.last_error = Some(err);
                    if job.attempts >= self.retry_policy.max_attempts {
                        job.state = job.state.transition_to(JobState::DeadLetter)?;
                        job.reminder.active = false;
                    } else {
                        let delay = self.retry_delay_secs(job.attempts);
                        job.state = job.state.transition_to(JobState::RetryScheduled)?;
                        job.next_attempt_at_unix = now_sec.saturating_add(delay);
                        job.reminder.active = true;
                    }
                }
            }
        }
        Ok(delivered)
    }

    fn retry_delay_secs(&self, failed_attempts: u32) -> i64 {
        let shift = failed_attempts.saturating_sub(1).min(20);
        let factor = 1_i64.checked_shl(shift).unwrap_or(i64::MAX);
        self.retry_policy
            .base_delay_secs
            .saturating_mul(factor)
            .min(self.retry_policy.max_delay_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_state_machine_rejects_invalid_and_terminal_transitions() {
        assert_eq!(
            JobState::Pending.transition_to(JobState::Running),
            Ok(JobState::Running)
        );
        assert_eq!(
            JobState::Pending.transition_to(JobState::Cancelled),
            Ok(JobState::Cancelled)
        );
        assert_eq!(
            JobState::Pending.transition_to(JobState::Succeeded),
            Err(SchedulerError::InvalidTransition {
                from: JobState::Pending,
                to: JobState::Succeeded,
            })
        );
        assert_eq!(
            JobState::Running.transition_to(JobState::RetryScheduled),
            Ok(JobState::RetryScheduled)
        );
        assert_eq!(
            JobState::RetryScheduled.transition_to(JobState::Running),
            Ok(JobState::Running)
        );
        assert_eq!(
            JobState::RetryScheduled.transition_to(JobState::Succeeded),
            Err(SchedulerError::InvalidTransition {
                from: JobState::RetryScheduled,
                to: JobState::Succeeded,
            })
        );

        for terminal in [
            JobState::Succeeded,
            JobState::DeadLetter,
            JobState::Cancelled,
        ] {
            assert!(terminal.is_terminal());
            assert!(!terminal.is_active());
            for target in [
                JobState::Pending,
                JobState::Running,
                JobState::Succeeded,
                JobState::RetryScheduled,
                JobState::DeadLetter,
                JobState::Cancelled,
            ] {
                assert_eq!(
                    terminal.transition_to(target),
                    Err(SchedulerError::InvalidTransition {
                        from: terminal,
                        to: target,
                    })
                );
            }
        }
    }
}
