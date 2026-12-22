#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Phase 7 `voice` service (PRD section 7.8, invariant I-8).
//!
//! Designed for the `full` profile and splittable into its own process via
//! `fleet.voice.v1` gRPC. No raw audio is ever persisted anywhere.

use arabic_text::normalize_for_matching;
use async_trait::async_trait;
use core_types::{ServiceDescriptor, ServiceHealth, ServiceState};
use serde::{Deserialize, Serialize};
use service_api::{
    AudioSegmentReq, AudioSegmentRes, HealthBackend, JoinVoiceReq, JoinVoiceRes, ServiceError,
    SpeakTextReq, SpeakTextRes, StaticHealthBackend, VoiceBackend, VoiceStudioDto,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Static module descriptor for `voice`.
pub const DESCRIPTOR: ServiceDescriptor = ServiceDescriptor {
    name: "voice",
    summary: "Voice channel I/O, STT/TTS chains, and consent notices",
    settings_group: "voice",
};

/// Mandatory text notice posted in channel chat on join (PRD section 7.8 / I-8).
pub const JOIN_TEXT_NOTICE: &str =
    "تنبيه: انضممت إلى القناة الصوتية وأستمع فقط للمقاطع الموجهة لي بعد التحقق. لا يتم حفظ الصوت الخام. استخدم /deaf-me لتجاهل صوتك فورًا.";

/// Mandatory spoken sentence played on join and for each newcomer (I-8).
pub const JOIN_SPOKEN_NOTICE: &str =
    "تنبيه: أنا موجود في القناة الصوتية الآن، ولا يتم تسجيل أو حفظ الصوت الخام.";

/// Returns the Phase 0-compatible static health backend for `voice`.
#[must_use]
pub fn stub_backend() -> StaticHealthBackend {
    StaticHealthBackend::new(DESCRIPTOR, env!("CARGO_PKG_VERSION"), "voice service ready")
}

/// Describes Discord E2EE (DAVE) voice protocol readiness without pulling
/// native C codecs into static musl builds (see ADR 0010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaveProtocolCapability {
    pub adapter_name: &'static str,
    pub dave_e2ee_required: bool,
    pub port_ready: bool,
    pub live_smoke_test_pending: bool,
}

impl Default for DaveProtocolCapability {
    fn default() -> Self {
        Self {
            adapter_name: "port-abstracted (songbird DAVE live smoke test pending)",
            dave_e2ee_required: true,
            port_ready: true,
            live_smoke_test_pending: true,
        }
    }
}

/// Active connection state for one bot in one guild (max 1 per bot per guild).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceConnection {
    pub bot_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub trigger: String,
    pub require_explicit_consent: bool,
    pub members: HashSet<String>,
    pub explicit_consent_given: HashSet<String>,
}

/// Simple energy-based Voice Activity Detector (drops silence frames).
#[derive(Debug, Clone, Copy)]
pub struct EnergyVad {
    pub rms_threshold: f64,
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self {
            rms_threshold: 300.0,
        }
    }
}

impl EnergyVad {
    /// Returns `true` when the frame energy exceeds the speech threshold.
    #[must_use]
    pub fn is_speech(&self, pcm_samples: &[i32]) -> bool {
        if pcm_samples.is_empty() {
            return false;
        }
        let sum_sq: f64 = pcm_samples
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        let rms = (sum_sq / pcm_samples.len() as f64).sqrt();
        rms >= self.rms_threshold
    }
}

/// Cheap Arabic-normalized local pre-filter run before invoking the decision model.
#[must_use]
pub fn voice_pre_filter(transcript: &str, bot_names: &[String], in_active_exchange: bool) -> bool {
    if in_active_exchange {
        return true;
    }
    let norm = normalize_for_matching(transcript);
    if norm.is_empty() {
        return false;
    }
    let name_hit = bot_names.iter().any(|name| {
        let n = normalize_for_matching(name);
        !n.is_empty() && norm.contains(&n)
    });
    if name_hit {
        return true;
    }
    norm.contains('؟') || norm.contains('?')
}

/// Decision model port answering "is this spoken turn directed at the bot?".
pub trait VoiceDecisionPort: Send + Sync {
    fn should_respond(&self, transcript: &str, bot_names: &[String]) -> bool;
}

/// Deterministic fake decision gate used in tests and lite/offline checks.
#[derive(Debug, Default)]
pub struct StubVoiceDecisionGate;

impl VoiceDecisionPort for StubVoiceDecisionGate {
    fn should_respond(&self, transcript: &str, bot_names: &[String]) -> bool {
        voice_pre_filter(transcript, bot_names, false)
    }
}

/// Output of a TTS synthesis call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsResult {
    pub provider: String,
    pub voice_id: String,
    pub bytes_len: u32,
}

/// Pluggable TTS provider trait.
pub trait TtsProvider: Send + Sync {
    fn name(&self) -> &str;
    fn synthesize(&self, voice_id: &str, text: &str, speed: f64) -> Result<TtsResult, String>;
}

/// In-memory fake TTS provider that can simulate primary outages.
pub struct InMemoryTtsFake {
    pub provider_name: String,
    pub fail: bool,
}

impl TtsProvider for InMemoryTtsFake {
    fn name(&self) -> &str {
        &self.provider_name
    }

    fn synthesize(&self, voice_id: &str, text: &str, speed: f64) -> Result<TtsResult, String> {
        if self.fail {
            return Err(format!("{} unavailable", self.provider_name));
        }
        let scale = if speed > 0.1 { speed } else { 1.0 };
        let approx = ((text.len() as f64) * 32.0 / scale).round() as u32;
        Ok(TtsResult {
            provider: self.provider_name.clone(),
            voice_id: voice_id.to_owned(),
            bytes_len: approx.max(1),
        })
    }
}

/// Validates voice studio settings for a persona.
pub fn validate_studio_config(cfg: &VoiceStudioDto) -> Result<(), ServiceError> {
    if cfg.persona_id.trim().is_empty() {
        return Err(ServiceError::InvalidArgument(
            "persona_id is required".to_owned(),
        ));
    }
    if cfg.primary_voice_id.trim().is_empty() {
        return Err(ServiceError::InvalidArgument(
            "primary_voice_id is required".to_owned(),
        ));
    }
    if !(0.5..=2.0).contains(&cfg.speed) {
        return Err(ServiceError::InvalidArgument(
            "speed must be between 0.5 and 2.0".to_owned(),
        ));
    }
    if !(-12.0..=12.0).contains(&cfg.pitch_semitones) {
        return Err(ServiceError::InvalidArgument(
            "pitch_semitones must be between -12.0 and 12.0".to_owned(),
        ));
    }
    Ok(())
}

/// In-memory voice service implementing [`VoiceBackend`] and [`HealthBackend`].
/// Never persists raw audio to disk or database (I-8).
pub struct VoiceService {
    vad: EnergyVad,
    decision_gate: Arc<dyn VoiceDecisionPort>,
    primary_tts: Arc<dyn TtsProvider>,
    fallback_tts: Arc<dyn TtsProvider>,
    daily_decision_cap: u32,
    connections: Mutex<HashMap<(String, String), VoiceConnection>>,
    deafened: Mutex<HashSet<(String, String)>>,
    daily_decisions: Mutex<HashMap<(String, u64), u32>>,
    studios: Mutex<HashMap<String, VoiceStudioDto>>,
}

impl VoiceService {
    #[must_use]
    pub fn new(
        vad: EnergyVad,
        decision_gate: Arc<dyn VoiceDecisionPort>,
        primary_tts: Arc<dyn TtsProvider>,
        fallback_tts: Arc<dyn TtsProvider>,
        daily_decision_cap: u32,
    ) -> Self {
        Self {
            vad,
            decision_gate,
            primary_tts,
            fallback_tts,
            daily_decision_cap: daily_decision_cap.max(1),
            connections: Mutex::new(HashMap::new()),
            deafened: Mutex::new(HashSet::new()),
            daily_decisions: Mutex::new(HashMap::new()),
            studios: Mutex::new(HashMap::new()),
        }
    }

    /// Creates a service wired with deterministic in-memory fakes for tests.
    #[must_use]
    pub fn with_fakes(daily_decision_cap: u32, primary_tts_fails: bool) -> Self {
        Self::new(
            EnergyVad::default(),
            Arc::new(StubVoiceDecisionGate),
            Arc::new(InMemoryTtsFake {
                provider_name: "primary-tts".to_owned(),
                fail: primary_tts_fails,
            }),
            Arc::new(InMemoryTtsFake {
                provider_name: "fallback-tts".to_owned(),
                fail: false,
            }),
            daily_decision_cap,
        )
    }

    /// Records a newcomer entering the voice channel and returns the spoken notice.
    pub fn on_member_joined(
        &self,
        bot_id: &str,
        guild_id: &str,
        user_id: &str,
    ) -> Option<&'static str> {
        let mut conns = self.connections.lock().ok()?;
        let conn = conns.get_mut(&(bot_id.to_owned(), guild_id.to_owned()))?;
        conn.members.insert(user_id.to_owned());
        Some(JOIN_SPOKEN_NOTICE)
    }

    /// Records explicit one-click consent when a guild requires it.
    pub fn grant_explicit_consent(&self, bot_id: &str, guild_id: &str, user_id: &str) -> bool {
        if let Ok(mut conns) = self.connections.lock() {
            if let Some(conn) = conns.get_mut(&(bot_id.to_owned(), guild_id.to_owned())) {
                conn.explicit_consent_given.insert(user_id.to_owned());
                return true;
            }
        }
        false
    }

    /// Removes a member; automatically disconnects when the room empties.
    pub fn on_member_left(&self, bot_id: &str, guild_id: &str, user_id: &str) -> bool {
        if let Ok(mut conns) = self.connections.lock() {
            let key = (bot_id.to_owned(), guild_id.to_owned());
            if let Some(conn) = conns.get_mut(&key) {
                conn.members.remove(user_id);
                if conn.members.is_empty() {
                    conns.remove(&key);
                    return true;
                }
            }
        }
        false
    }

    /// Returns whether `(bot_id, guild_id)` currently holds a voice connection.
    #[must_use]
    pub fn is_connected(&self, bot_id: &str, guild_id: &str) -> bool {
        self.connections
            .lock()
            .is_ok_and(|g| g.contains_key(&(bot_id.to_owned(), guild_id.to_owned())))
    }

    fn default_studio(persona_id: &str) -> VoiceStudioDto {
        VoiceStudioDto {
            persona_id: persona_id.to_owned(),
            primary_voice_id: "ar-neutral-1".to_owned(),
            fallback_voice_id: "ar-fallback-1".to_owned(),
            speed: 1.0,
            pitch_semitones: 0.0,
            preview_text: "أهلاً بك، هذا اختبار للصوت.".to_owned(),
        }
    }
}

#[async_trait]
impl HealthBackend for VoiceService {
    async fn health_check(&self, _caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: DESCRIPTOR.name.to_owned(),
            state: ServiceState::Healthy,
            message: "voice service ready (no raw audio persisted)".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

#[async_trait]
impl VoiceBackend for VoiceService {
    async fn join_channel(&self, req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError> {
        let key = (req.bot_id.clone(), req.guild_id.clone());
        let mut conns = self
            .connections
            .lock()
            .map_err(|_| ServiceError::Internal("connections lock poisoned".to_owned()))?;
        let replaced_existing = conns.contains_key(&key);
        let members: HashSet<String> = req.initial_human_members.into_iter().collect();
        conns.insert(
            key,
            VoiceConnection {
                bot_id: req.bot_id,
                guild_id: req.guild_id,
                channel_id: req.channel_id,
                trigger: req.trigger,
                require_explicit_consent: req.require_explicit_consent,
                members,
                explicit_consent_given: HashSet::new(),
            },
        );
        Ok(JoinVoiceRes {
            joined: true,
            text_notice: JOIN_TEXT_NOTICE.to_owned(),
            spoken_notice: JOIN_SPOKEN_NOTICE.to_owned(),
            replaced_existing,
        })
    }

    async fn leave_channel(
        &self,
        bot_id: &str,
        guild_id: &str,
        _reason: &str,
    ) -> Result<bool, ServiceError> {
        let mut conns = self
            .connections
            .lock()
            .map_err(|_| ServiceError::Internal("connections lock poisoned".to_owned()))?;
        Ok(conns
            .remove(&(bot_id.to_owned(), guild_id.to_owned()))
            .is_some())
    }

    async fn set_deaf_me(
        &self,
        guild_id: &str,
        user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError> {
        let mut set = self
            .deafened
            .lock()
            .map_err(|_| ServiceError::Internal("deafened lock poisoned".to_owned()))?;
        let key = (guild_id.to_owned(), user_id.to_owned());
        if deafened {
            set.insert(key);
        } else {
            set.remove(&key);
        }
        Ok(deafened)
    }

    async fn submit_audio_segment(
        &self,
        req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError> {
        if req.speaker_is_bot {
            return Ok(AudioSegmentRes {
                ignored: true,
                ignore_reason: "speaker_is_bot".to_owned(),
                vad_speech_detected: false,
                should_reply: false,
                daily_decisions_used: 0,
            });
        }
        let is_deaf = self
            .deafened
            .lock()
            .is_ok_and(|g| g.contains(&(req.guild_id.clone(), req.speaker_id.clone())));
        if is_deaf {
            return Ok(AudioSegmentRes {
                ignored: true,
                ignore_reason: "deaf_me".to_owned(),
                vad_speech_detected: false,
                should_reply: false,
                daily_decisions_used: 0,
            });
        }
        let consent_missing = self.connections.lock().is_ok_and(|g| {
            g.get(&(req.bot_id.clone(), req.guild_id.clone()))
                .is_some_and(|c| {
                    c.require_explicit_consent
                        && !c.explicit_consent_given.contains(&req.speaker_id)
                })
        });
        if consent_missing {
            return Ok(AudioSegmentRes {
                ignored: true,
                ignore_reason: "explicit_consent_required".to_owned(),
                vad_speech_detected: false,
                should_reply: false,
                daily_decisions_used: 0,
            });
        }

        // Ephemeral PCM is inspected in memory only and dropped when `req` returns.
        if !self.vad.is_speech(&req.pcm_samples) {
            return Ok(AudioSegmentRes {
                ignored: true,
                ignore_reason: "silence_vad".to_owned(),
                vad_speech_detected: false,
                should_reply: false,
                daily_decisions_used: 0,
            });
        }

        if !voice_pre_filter(&req.transcript, &req.bot_names, false) {
            return Ok(AudioSegmentRes {
                ignored: true,
                ignore_reason: "pre_filter_miss".to_owned(),
                vad_speech_detected: true,
                should_reply: false,
                daily_decisions_used: 0,
            });
        }

        let day_bucket = req.now_unix / 86_400;
        let used = {
            let mut map = self
                .daily_decisions
                .lock()
                .map_err(|_| ServiceError::Internal("decisions lock poisoned".to_owned()))?;
            let count = map.entry((req.bot_id.clone(), day_bucket)).or_insert(0);
            if *count >= self.daily_decision_cap {
                return Ok(AudioSegmentRes {
                    ignored: true,
                    ignore_reason: "daily_decision_cap".to_owned(),
                    vad_speech_detected: true,
                    should_reply: false,
                    daily_decisions_used: *count,
                });
            }
            *count += 1;
            *count
        };

        let should_reply = self
            .decision_gate
            .should_respond(&req.transcript, &req.bot_names);
        Ok(AudioSegmentRes {
            ignored: false,
            ignore_reason: String::new(),
            vad_speech_detected: true,
            should_reply,
            daily_decisions_used: used,
        })
    }

    async fn speak_text(&self, req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError> {
        let cfg = self.get_studio_config(&req.persona_id).await?;
        match self
            .primary_tts
            .synthesize(&cfg.primary_voice_id, &req.text, cfg.speed)
        {
            Ok(res) => Ok(SpeakTextRes {
                provider_used: res.provider,
                voice_id_used: res.voice_id,
                used_fallback: false,
                synthesized_bytes_len: res.bytes_len,
            }),
            Err(_) => {
                let res = self
                    .fallback_tts
                    .synthesize(&cfg.fallback_voice_id, &req.text, cfg.speed)
                    .map_err(ServiceError::Internal)?;
                Ok(SpeakTextRes {
                    provider_used: res.provider,
                    voice_id_used: res.voice_id,
                    used_fallback: true,
                    synthesized_bytes_len: res.bytes_len,
                })
            }
        }
    }

    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError> {
        let map = self
            .studios
            .lock()
            .map_err(|_| ServiceError::Internal("studios lock poisoned".to_owned()))?;
        Ok(map
            .get(persona_id)
            .cloned()
            .unwrap_or_else(|| Self::default_studio(persona_id)))
    }

    async fn save_studio_config(
        &self,
        cfg: VoiceStudioDto,
    ) -> Result<VoiceStudioDto, ServiceError> {
        validate_studio_config(&cfg)?;
        let mut map = self
            .studios
            .lock()
            .map_err(|_| ServiceError::Internal("studios lock poisoned".to_owned()))?;
        map.insert(cfg.persona_id.clone(), cfg.clone());
        Ok(cfg)
    }
}
