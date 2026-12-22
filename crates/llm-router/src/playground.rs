//! Side-by-side model playground with persona prompt, latency/token metrics,
//! pre-run quota warning, and daily run cap (PRD section 7.3 & Phase 8).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// One candidate `(provider, model)` evaluated in a playground run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaygroundCandidate {
    pub provider_id: String,
    pub model: String,
}

/// Request to compare multiple models side by side using a bot's real persona.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaygroundRunRequest {
    pub bot_id: String,
    pub persona_system_prompt: String,
    pub user_message: String,
    pub candidates: Vec<PlaygroundCandidate>,
    pub now_unix: u64,
}

/// Per-model result inside a playground comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaygroundCandidateResult {
    pub provider_id: String,
    pub model: String,
    pub reply: String,
    pub latency_ms: u64,
    pub estimated_tokens: u32,
    pub estimated_quota_requests: u32,
}

/// Full response returned by [`PlaygroundService::preview_warning`] / `record_and_run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaygroundRunResponse {
    pub warning: String,
    pub daily_runs_used: u32,
    pub daily_cap: u32,
    pub results: Vec<PlaygroundCandidateResult>,
}

/// Error returned when a playground request exceeds caps or fails validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaygroundError {
    DailyCapReached(u32),
    NoCandidates,
    MessageTooLong(usize),
}

/// Tracks daily playground quota caps and builds pre-run quota warnings.
pub struct PlaygroundService {
    daily_cap: u32,
    max_input_chars: usize,
    daily_runs: Mutex<HashMap<u64, u32>>,
}

impl PlaygroundService {
    #[must_use]
    pub fn new(daily_cap: u32, max_input_chars: usize) -> Self {
        Self {
            daily_cap: daily_cap.max(1),
            max_input_chars: max_input_chars.max(64),
            daily_runs: Mutex::new(HashMap::new()),
        }
    }

    /// Generates the mandatory warning shown before running a comparison.
    #[must_use]
    pub fn preview_warning(candidate_count: usize) -> String {
        format!(
            "تحذير: سيستهلك هذا التشغيل {candidate_count} طلبات من حصة المزودين (طلب واحد لكل نموذج)."
        )
    }

    /// Reserves a playground run against the daily cap and executes `runner` for each candidate.
    pub fn run_comparison<F>(
        &self,
        req: &PlaygroundRunRequest,
        runner: F,
    ) -> Result<PlaygroundRunResponse, PlaygroundError>
    where
        F: Fn(&PlaygroundCandidate, &str, &str) -> PlaygroundCandidateResult,
    {
        if req.candidates.is_empty() {
            return Err(PlaygroundError::NoCandidates);
        }
        if req.user_message.chars().count() > self.max_input_chars {
            return Err(PlaygroundError::MessageTooLong(self.max_input_chars));
        }
        let day_bucket = req.now_unix / 86_400;
        let used = {
            let mut guard = self.daily_runs.lock().unwrap_or_else(|e| e.into_inner());
            let count = guard.entry(day_bucket).or_insert(0);
            if *count >= self.daily_cap {
                return Err(PlaygroundError::DailyCapReached(self.daily_cap));
            }
            *count += 1;
            *count
        };
        let results = req
            .candidates
            .iter()
            .map(|c| runner(c, &req.persona_system_prompt, &req.user_message))
            .collect();
        Ok(PlaygroundRunResponse {
            warning: Self::preview_warning(req.candidates.len()),
            daily_runs_used: used,
            daily_cap: self.daily_cap,
            results,
        })
    }
}
