//! Transport-agnostic contract types, traits, and gRPC/in-process adapters
//! for the `voice` service (`fleet.voice.v1`).

use crate::{
    grpc_security, health_from_proto, health_to_proto, proto, GrpcAuthInterceptor, GrpcAuthPolicy,
    GrpcTransportConfig, HealthBackend, ServiceClient, ServiceError,
};
use async_trait::async_trait;
use core_types::ServiceHealth;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;

/// Request to join a guild voice channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinVoiceReq {
    pub bot_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub trigger: String,
    pub require_explicit_consent: bool,
    pub initial_human_members: Vec<String>,
}

/// Response after joining a guild voice channel (includes mandatory I-8 notices).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinVoiceRes {
    pub joined: bool,
    pub text_notice: String,
    pub spoken_notice: String,
    pub replaced_existing: bool,
}

/// Request to submit an ephemeral audio segment (never persisted to disk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSegmentReq {
    pub bot_id: String,
    pub guild_id: String,
    pub speaker_id: String,
    pub speaker_is_bot: bool,
    pub pcm_samples: Vec<i32>,
    pub transcript: String,
    pub bot_names: Vec<String>,
    pub now_unix: u64,
}

/// Outcome of VAD, bot-ignore, `/deaf-me`, pre-filter, and gated decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSegmentRes {
    pub ignored: bool,
    pub ignore_reason: String,
    pub vad_speech_detected: bool,
    pub should_reply: bool,
    pub daily_decisions_used: u32,
}

/// Request to synthesize text using the persona's voice (+ fallback chain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakTextReq {
    pub bot_id: String,
    pub guild_id: String,
    pub text: String,
    pub persona_id: String,
}

/// Result of synthesizing speech for playback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakTextRes {
    pub provider_used: String,
    pub voice_id_used: String,
    pub used_fallback: bool,
    pub synthesized_bytes_len: u32,
}

/// Voice studio configuration per persona (PRD section 7.8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceStudioDto {
    pub persona_id: String,
    pub primary_voice_id: String,
    pub fallback_voice_id: String,
    pub speed: f64,
    pub pitch_semitones: f64,
    pub preview_text: String,
}

/// Backend contract implemented by the `voice` service.
#[async_trait]
pub trait VoiceBackend: HealthBackend {
    async fn join_channel(&self, req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError>;
    async fn leave_channel(
        &self,
        bot_id: &str,
        guild_id: &str,
        reason: &str,
    ) -> Result<bool, ServiceError>;
    async fn set_deaf_me(
        &self,
        guild_id: &str,
        user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError>;
    async fn submit_audio_segment(
        &self,
        req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError>;
    async fn speak_text(&self, req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError>;
    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError>;
    async fn save_studio_config(&self, cfg: VoiceStudioDto)
        -> Result<VoiceStudioDto, ServiceError>;
}

/// Transport-agnostic client contract for the `voice` service.
#[async_trait]
pub trait VoiceClient: ServiceClient {
    async fn join_channel(&self, req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError>;
    async fn leave_channel(
        &self,
        bot_id: &str,
        guild_id: &str,
        reason: &str,
    ) -> Result<bool, ServiceError>;
    async fn set_deaf_me(
        &self,
        guild_id: &str,
        user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError>;
    async fn submit_audio_segment(
        &self,
        req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError>;
    async fn speak_text(&self, req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError>;
    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError>;
    async fn save_studio_config(&self, cfg: VoiceStudioDto)
        -> Result<VoiceStudioDto, ServiceError>;
}

/// In-process [`VoiceClient`] implementation.
#[derive(Clone)]
pub struct InProcessVoiceClient {
    backend: Arc<dyn VoiceBackend>,
}

impl InProcessVoiceClient {
    #[must_use]
    pub fn new(backend: Arc<dyn VoiceBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ServiceClient for InProcessVoiceClient {
    fn transport_name(&self) -> &'static str {
        "in_process"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        self.backend.health_check(caller).await
    }
}

#[async_trait]
impl VoiceClient for InProcessVoiceClient {
    async fn join_channel(&self, req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError> {
        self.backend.join_channel(req).await
    }

    async fn leave_channel(
        &self,
        bot_id: &str,
        guild_id: &str,
        reason: &str,
    ) -> Result<bool, ServiceError> {
        self.backend.leave_channel(bot_id, guild_id, reason).await
    }

    async fn set_deaf_me(
        &self,
        guild_id: &str,
        user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError> {
        self.backend.set_deaf_me(guild_id, user_id, deafened).await
    }

    async fn submit_audio_segment(
        &self,
        req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError> {
        self.backend.submit_audio_segment(req).await
    }

    async fn speak_text(&self, req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError> {
        self.backend.speak_text(req).await
    }

    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError> {
        self.backend.get_studio_config(persona_id).await
    }

    async fn save_studio_config(
        &self,
        cfg: VoiceStudioDto,
    ) -> Result<VoiceStudioDto, ServiceError> {
        self.backend.save_studio_config(cfg).await
    }
}

/// gRPC [`VoiceClient`] implementation backed by `tonic`.
#[derive(Clone)]
pub struct GrpcVoiceClient {
    inner: proto::fleet::voice::v1::voice_service_client::VoiceServiceClient<Channel>,
    bearer_token: Option<String>,
}

impl fmt::Debug for GrpcVoiceClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrpcVoiceClient")
            .field("has_bearer_token", &self.bearer_token.is_some())
            .finish()
    }
}

impl GrpcVoiceClient {
    /// Connects to a remote gRPC `VoiceService` endpoint with default hardened transport settings.
    pub async fn connect(endpoint: impl Into<String>) -> Result<Self, ServiceError> {
        Self::connect_with_config(endpoint, GrpcTransportConfig::default(), None).await
    }

    /// Connects with explicit transport limits, timeouts, plaintext policy, and optional bearer token.
    pub async fn connect_with_config(
        endpoint: impl Into<String>,
        config: GrpcTransportConfig,
        bearer_token: Option<String>,
    ) -> Result<Self, ServiceError> {
        if let Some(ref token) = bearer_token {
            grpc_security::validate_bearer_token(token)?;
        }
        let endpoint = endpoint.into();
        let channel = grpc_security::connect_endpoint(&endpoint, &config).await?;
        let inner = proto::fleet::voice::v1::voice_service_client::VoiceServiceClient::new(channel)
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size);
        Ok(Self {
            inner,
            bearer_token,
        })
    }

    /// Wraps an existing `tonic` channel with default message-size limits.
    #[must_use]
    pub fn from_channel(channel: Channel) -> Self {
        let config = GrpcTransportConfig::default();
        Self {
            inner: proto::fleet::voice::v1::voice_service_client::VoiceServiceClient::new(channel)
                .max_decoding_message_size(config.max_decoding_message_size)
                .max_encoding_message_size(config.max_encoding_message_size),
            bearer_token: None,
        }
    }
}

#[async_trait]
impl ServiceClient for GrpcVoiceClient {
    fn transport_name(&self) -> &'static str {
        "grpc"
    }

    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        let mut client = self.inner.clone();
        let req = grpc_security::prepare_request(
            proto::fleet::common::v1::HealthCheckRequest {
                caller: caller.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.health_check(req).await?.into_inner();
        Ok(health_from_proto(resp))
    }
}

#[async_trait]
impl VoiceClient for GrpcVoiceClient {
    async fn join_channel(&self, req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::JoinVoiceRequest {
                bot_id: req.bot_id,
                guild_id: req.guild_id,
                channel_id: req.channel_id,
                trigger: req.trigger,
                require_explicit_consent: req.require_explicit_consent,
                initial_human_members: req.initial_human_members,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.join_channel(rpc_req).await?.into_inner();
        Ok(JoinVoiceRes {
            joined: resp.joined,
            text_notice: resp.text_notice,
            spoken_notice: resp.spoken_notice,
            replaced_existing: resp.replaced_existing,
        })
    }

    async fn leave_channel(
        &self,
        bot_id: &str,
        guild_id: &str,
        reason: &str,
    ) -> Result<bool, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::LeaveVoiceRequest {
                bot_id: bot_id.to_owned(),
                guild_id: guild_id.to_owned(),
                reason: reason.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.leave_channel(rpc_req).await?.into_inner();
        Ok(resp.left)
    }

    async fn set_deaf_me(
        &self,
        guild_id: &str,
        user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::SetDeafMeRequest {
                guild_id: guild_id.to_owned(),
                user_id: user_id.to_owned(),
                deafened,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.set_deaf_me(rpc_req).await?.into_inner();
        Ok(resp.deafened)
    }

    async fn submit_audio_segment(
        &self,
        req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::AudioSegmentRequest {
                bot_id: req.bot_id,
                guild_id: req.guild_id,
                speaker_id: req.speaker_id,
                speaker_is_bot: req.speaker_is_bot,
                pcm_samples: req.pcm_samples,
                transcript: req.transcript,
                bot_names: req.bot_names,
                now_unix: req.now_unix,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.submit_audio_segment(rpc_req).await?.into_inner();
        Ok(AudioSegmentRes {
            ignored: resp.ignored,
            ignore_reason: resp.ignore_reason,
            vad_speech_detected: resp.vad_speech_detected,
            should_reply: resp.should_reply,
            daily_decisions_used: resp.daily_decisions_used,
        })
    }

    async fn speak_text(&self, req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::SpeakTextRequest {
                bot_id: req.bot_id,
                guild_id: req.guild_id,
                text: req.text,
                persona_id: req.persona_id,
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.speak_text(rpc_req).await?.into_inner();
        Ok(SpeakTextRes {
            provider_used: resp.provider_used,
            voice_id_used: resp.voice_id_used,
            used_fallback: resp.used_fallback,
            synthesized_bytes_len: resp.synthesized_bytes_len,
        })
    }

    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req = grpc_security::prepare_request(
            proto::fleet::voice::v1::GetStudioConfigRequest {
                persona_id: persona_id.to_owned(),
            },
            self.bearer_token.as_deref(),
        )?;
        let resp = client.get_studio_config(rpc_req).await?.into_inner();
        Ok(studio_from_proto(resp))
    }

    async fn save_studio_config(
        &self,
        cfg: VoiceStudioDto,
    ) -> Result<VoiceStudioDto, ServiceError> {
        let mut client = self.inner.clone();
        let rpc_req =
            grpc_security::prepare_request(studio_to_proto(cfg), self.bearer_token.as_deref())?;
        let resp = client.save_studio_config(rpc_req).await?.into_inner();
        Ok(studio_from_proto(resp))
    }
}

/// gRPC server adapter exposing any [`VoiceBackend`] over `tonic`.
pub struct GrpcVoiceServer {
    backend: Arc<dyn VoiceBackend>,
}

impl GrpcVoiceServer {
    #[must_use]
    pub fn new(backend: Arc<dyn VoiceBackend>) -> Self {
        Self { backend }
    }

    /// Wraps this adapter in a `tonic` generated service ready for `Server::builder()`.
    ///
    /// Note: every handler fails closed with `UNAUTHENTICATED` unless paired with
    /// [`Self::into_service_with_auth`] / [`GrpcAuthInterceptor`].
    #[must_use]
    pub fn into_service(
        self,
    ) -> proto::fleet::voice::v1::voice_service_server::VoiceServiceServer<Self> {
        let config = GrpcTransportConfig::default();
        proto::fleet::voice::v1::voice_service_server::VoiceServiceServer::new(self)
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size)
    }

    /// Wraps this adapter with bearer-token authentication and message-size limits.
    #[must_use]
    pub fn into_service_with_auth(
        self,
        policy: Arc<GrpcAuthPolicy>,
        config: &GrpcTransportConfig,
    ) -> InterceptedService<
        proto::fleet::voice::v1::voice_service_server::VoiceServiceServer<Self>,
        GrpcAuthInterceptor,
    > {
        let svc = proto::fleet::voice::v1::voice_service_server::VoiceServiceServer::new(self)
            .max_decoding_message_size(config.max_decoding_message_size)
            .max_encoding_message_size(config.max_encoding_message_size);
        InterceptedService::new(svc, GrpcAuthInterceptor::new(policy))
    }
}

#[async_trait]
impl proto::fleet::voice::v1::voice_service_server::VoiceService for GrpcVoiceServer {
    async fn health_check(
        &self,
        request: tonic::Request<proto::fleet::common::v1::HealthCheckRequest>,
    ) -> Result<tonic::Response<proto::fleet::common::v1::HealthCheckResponse>, tonic::Status> {
        let _identity =
            grpc_security::extract_caller_identity(&request).map_err(tonic::Status::from)?;
        let health = self
            .backend
            .health_check(&request.into_inner().caller)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(health_to_proto(&health)))
    }

    async fn join_channel(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::JoinVoiceRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::JoinVoiceResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let inner = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &inner.guild_id)
            .map_err(tonic::Status::from)?;
        let res = self
            .backend
            .join_channel(JoinVoiceReq {
                bot_id: inner.bot_id,
                guild_id: inner.guild_id,
                channel_id: inner.channel_id,
                trigger: inner.trigger,
                require_explicit_consent: inner.require_explicit_consent,
                initial_human_members: inner.initial_human_members,
            })
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::voice::v1::JoinVoiceResponse {
                joined: res.joined,
                text_notice: res.text_notice,
                spoken_notice: res.spoken_notice,
                replaced_existing: res.replaced_existing,
            },
        ))
    }

    async fn leave_channel(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::LeaveVoiceRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::LeaveVoiceResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let inner = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &inner.guild_id)
            .map_err(tonic::Status::from)?;
        let left = self
            .backend
            .leave_channel(&inner.bot_id, &inner.guild_id, &inner.reason)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::voice::v1::LeaveVoiceResponse { left },
        ))
    }

    async fn set_deaf_me(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::SetDeafMeRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::SetDeafMeResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let inner = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &inner.guild_id)
            .map_err(tonic::Status::from)?;
        let deafened = self
            .backend
            .set_deaf_me(&inner.guild_id, &inner.user_id, inner.deafened)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::voice::v1::SetDeafMeResponse {
                user_id: inner.user_id,
                deafened,
            },
        ))
    }

    async fn submit_audio_segment(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::AudioSegmentRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::AudioSegmentResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let inner = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &inner.guild_id)
            .map_err(tonic::Status::from)?;
        let res = self
            .backend
            .submit_audio_segment(AudioSegmentReq {
                bot_id: inner.bot_id,
                guild_id: inner.guild_id,
                speaker_id: inner.speaker_id,
                speaker_is_bot: inner.speaker_is_bot,
                pcm_samples: inner.pcm_samples,
                transcript: inner.transcript,
                bot_names: inner.bot_names,
                now_unix: inner.now_unix,
            })
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::voice::v1::AudioSegmentResponse {
                ignored: res.ignored,
                ignore_reason: res.ignore_reason,
                vad_speech_detected: res.vad_speech_detected,
                should_reply: res.should_reply,
                daily_decisions_used: res.daily_decisions_used,
            },
        ))
    }

    async fn speak_text(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::SpeakTextRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::SpeakTextResponse>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        let inner = request.into_inner();
        grpc_security::verify_guild_scope(&identity, &inner.guild_id)
            .map_err(tonic::Status::from)?;
        let res = self
            .backend
            .speak_text(SpeakTextReq {
                bot_id: inner.bot_id,
                guild_id: inner.guild_id,
                text: inner.text,
                persona_id: inner.persona_id,
            })
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(
            proto::fleet::voice::v1::SpeakTextResponse {
                provider_used: res.provider_used,
                voice_id_used: res.voice_id_used,
                used_fallback: res.used_fallback,
                synthesized_bytes_len: res.synthesized_bytes_len,
            },
        ))
    }

    async fn get_studio_config(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::GetStudioConfigRequest>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::StudioConfigMessage>, tonic::Status> {
        let _identity =
            grpc_security::extract_caller_identity(&request).map_err(tonic::Status::from)?;
        let cfg = self
            .backend
            .get_studio_config(&request.into_inner().persona_id)
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(studio_to_proto(cfg)))
    }

    async fn save_studio_config(
        &self,
        request: tonic::Request<proto::fleet::voice::v1::StudioConfigMessage>,
    ) -> Result<tonic::Response<proto::fleet::voice::v1::StudioConfigMessage>, tonic::Status> {
        let identity = grpc_security::extract_caller_identity(&request)
            .map_err(tonic::Status::from)?
            .clone();
        grpc_security::require_global_scope(&identity).map_err(tonic::Status::from)?;
        let saved = self
            .backend
            .save_studio_config(studio_from_proto(request.into_inner()))
            .await
            .map_err(tonic::Status::from)?;
        Ok(tonic::Response::new(studio_to_proto(saved)))
    }
}

fn studio_to_proto(cfg: VoiceStudioDto) -> proto::fleet::voice::v1::StudioConfigMessage {
    proto::fleet::voice::v1::StudioConfigMessage {
        persona_id: cfg.persona_id,
        primary_voice_id: cfg.primary_voice_id,
        fallback_voice_id: cfg.fallback_voice_id,
        speed: cfg.speed,
        pitch_semitones: cfg.pitch_semitones,
        preview_text: cfg.preview_text,
    }
}

fn studio_from_proto(msg: proto::fleet::voice::v1::StudioConfigMessage) -> VoiceStudioDto {
    VoiceStudioDto {
        persona_id: msg.persona_id,
        primary_voice_id: msg.primary_voice_id,
        fallback_voice_id: msg.fallback_voice_id,
        speed: msg.speed,
        pitch_semitones: msg.pitch_semitones,
        preview_text: msg.preview_text,
    }
}
