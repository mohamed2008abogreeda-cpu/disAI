use async_trait::async_trait;
use core_types::{Scope, ScopeKind, ServiceHealth, ServiceState};
use service_api::proto::fleet::common::v1::HealthCheckRequest;
use service_api::proto::fleet::memory::v1::memory_service_client::MemoryServiceClient;
use service_api::proto::fleet::memory::v1::RememberRequest;
use service_api::proto::fleet::settings::v1::settings_service_client::SettingsServiceClient;
use service_api::proto::fleet::settings::v1::GetSettingRequest;
use service_api::proto::fleet::voice::v1::voice_service_client::VoiceServiceClient;
use service_api::proto::fleet::voice::v1::JoinVoiceRequest;
use service_api::{
    AudioSegmentReq, AudioSegmentRes, ForgetMeRes, GetSettingReq, GetSettingRes, GrpcMemoryServer,
    GrpcSettingsServer, GrpcVoiceServer, GuildIsolationRes, HealthBackend, JoinVoiceReq,
    JoinVoiceRes, MemoryBackend, MemoryDto, ProfileDto, RecallReq, RememberReq, ServiceError,
    SetSettingReq, SetSettingRes, SettingMeta, SettingsBackend, SpeakTextReq, SpeakTextRes,
    VoiceBackend, VoiceStudioDto,
};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::metadata::MetadataValue;
use tonic::transport::Server;
use tonic::{Code, Request};

struct DummySettingsBackend;

#[async_trait]
impl HealthBackend for DummySettingsBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: "settings".to_owned(),
            state: ServiceState::Healthy,
            message: format!("ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl SettingsBackend for DummySettingsBackend {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        Ok(GetSettingRes {
            key: req.key,
            value_json: "true".to_owned(),
            resolved_scope: Some(ScopeKind::Global),
        })
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        let _ = req.scope == Scope::Global;
        Ok(SetSettingRes {
            updated: true,
            value_json: req.value_json,
        })
    }

    async fn list_settings(&self, _prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        Ok(Vec::new())
    }
}

struct DummyMemoryBackend;

#[async_trait]
impl HealthBackend for DummyMemoryBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: "memory".to_owned(),
            state: ServiceState::Healthy,
            message: format!("ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl MemoryBackend for DummyMemoryBackend {
    async fn remember(&self, req: RememberReq) -> Result<MemoryDto, ServiceError> {
        Ok(MemoryDto {
            id: "mem-1".to_owned(),
            scope: "guild_local".to_owned(),
            bot_id: req.bot_id,
            kind: req.kind,
            text: req.text,
            pinned: req.pinned,
            source_guild_id: req.guild_id,
            source_user_id: req.user_id,
            review_status: "approved".to_owned(),
            created_at_unix: 1,
            last_recalled_at_unix: None,
        })
    }

    async fn recall(&self, _req: RecallReq) -> Result<Vec<MemoryDto>, ServiceError> {
        Ok(Vec::new())
    }

    async fn get_profile(&self, _user_id: &str) -> Result<Option<ProfileDto>, ServiceError> {
        Ok(None)
    }

    async fn upsert_profile(
        &self,
        profile: ProfileDto,
        _actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        Ok(profile)
    }

    async fn delete_profile(&self, _user_id: &str, _actor_id: &str) -> Result<bool, ServiceError> {
        Ok(false)
    }

    async fn forget_me(
        &self,
        _user_id: &str,
        _actor_id: &str,
    ) -> Result<ForgetMeRes, ServiceError> {
        Ok(ForgetMeRes {
            deleted_memories: 0,
            deleted_profile: false,
            purged_conversation_rows: 0,
            backup_purge_queued: true,
        })
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        _keep_local: bool,
        _actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        Ok(GuildIsolationRes {
            guild_id: guild_id.to_owned(),
            shared_memory_enabled: !isolated,
            affected_entries: 0,
        })
    }

    async fn get_guild_isolation(&self, guild_id: &str) -> Result<GuildIsolationRes, ServiceError> {
        Ok(GuildIsolationRes {
            guild_id: guild_id.to_owned(),
            shared_memory_enabled: true,
            affected_entries: 0,
        })
    }
}

struct DummyVoiceBackend;

#[async_trait]
impl HealthBackend for DummyVoiceBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        Ok(ServiceHealth {
            service_name: "voice".to_owned(),
            state: ServiceState::Healthy,
            message: format!("ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl VoiceBackend for DummyVoiceBackend {
    async fn join_channel(&self, _req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError> {
        Ok(JoinVoiceRes {
            joined: true,
            text_notice: "joined".to_owned(),
            spoken_notice: "joined".to_owned(),
            replaced_existing: false,
        })
    }

    async fn leave_channel(
        &self,
        _bot_id: &str,
        _guild_id: &str,
        _reason: &str,
    ) -> Result<bool, ServiceError> {
        Ok(true)
    }

    async fn set_deaf_me(
        &self,
        _guild_id: &str,
        _user_id: &str,
        deafened: bool,
    ) -> Result<bool, ServiceError> {
        Ok(deafened)
    }

    async fn submit_audio_segment(
        &self,
        _req: AudioSegmentReq,
    ) -> Result<AudioSegmentRes, ServiceError> {
        Ok(AudioSegmentRes {
            ignored: true,
            ignore_reason: "test".to_owned(),
            vad_speech_detected: false,
            should_reply: false,
            daily_decisions_used: 0,
        })
    }

    async fn speak_text(&self, _req: SpeakTextReq) -> Result<SpeakTextRes, ServiceError> {
        Ok(SpeakTextRes {
            provider_used: "fake".to_owned(),
            voice_id_used: "v1".to_owned(),
            used_fallback: false,
            synthesized_bytes_len: 0,
        })
    }

    async fn get_studio_config(&self, persona_id: &str) -> Result<VoiceStudioDto, ServiceError> {
        Ok(VoiceStudioDto {
            persona_id: persona_id.to_owned(),
            primary_voice_id: "v1".to_owned(),
            fallback_voice_id: "v2".to_owned(),
            speed: 1.0,
            pitch_semitones: 0.0,
            preview_text: "مرحبا".to_owned(),
        })
    }

    async fn save_studio_config(
        &self,
        cfg: VoiceStudioDto,
    ) -> Result<VoiceStudioDto, ServiceError> {
        Ok(cfg)
    }
}

#[tokio::test]
async fn settings_grpc_server_rejects_unauthenticated_rpc_by_default() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = TcpListenerStream::new(listener);
    let (tx, rx) = oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        Server::builder()
            .add_service(GrpcSettingsServer::new(Arc::new(DummySettingsBackend)).into_service())
            .serve_with_incoming_shutdown(incoming, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut client = SettingsServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let res = client
        .get_setting(GetSettingRequest {
            key: "logs.retention_days".to_owned(),
            user_id: String::new(),
            server_id: "guild-1".to_owned(),
            bot_id: String::new(),
        })
        .await;

    let _ = tx.send(());
    server_handle.await.unwrap();

    assert!(
        matches!(&res, Err(status) if status.code() == Code::Unauthenticated),
        "expected UNAUTHENTICATED for unauthenticated settings RPC, got {res:?}"
    );
}

#[tokio::test]
async fn memory_grpc_server_rejects_unauthenticated_arabic_remember_and_forged_bearer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = TcpListenerStream::new(listener);
    let (tx, rx) = oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        Server::builder()
            .add_service(GrpcMemoryServer::new(Arc::new(DummyMemoryBackend)).into_service())
            .serve_with_incoming_shutdown(incoming, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut client = MemoryServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let mut forged = Request::new(RememberRequest {
        bot_id: "bot-1".to_owned(),
        guild_id: "guild-1".to_owned(),
        user_id: "user-1".to_owned(),
        kind: "fact".to_owned(),
        text: "يفضل القهوة العربية في الصباح".to_owned(),
        pinned: false,
    });
    forged.metadata_mut().insert(
        "authorization",
        MetadataValue::from_static("Bearer forged-token-value-12345678901234567890"),
    );

    let res = client.remember(forged).await;
    let health_res = client
        .health_check(HealthCheckRequest {
            caller: "anon".to_owned(),
        })
        .await;

    let _ = tx.send(());
    server_handle.await.unwrap();

    assert!(
        matches!(&res, Err(status) if status.code() == Code::Unauthenticated),
        "expected UNAUTHENTICATED for unverified memory remember RPC, got {res:?}"
    );
    assert!(
        matches!(&health_res, Err(status) if status.code() == Code::Unauthenticated),
        "expected UNAUTHENTICATED for unverified memory health_check RPC, got {health_res:?}"
    );
}

#[tokio::test]
async fn voice_grpc_server_rejects_unauthenticated_join_channel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = TcpListenerStream::new(listener);
    let (tx, rx) = oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        Server::builder()
            .add_service(GrpcVoiceServer::new(Arc::new(DummyVoiceBackend)).into_service())
            .serve_with_incoming_shutdown(incoming, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut client = VoiceServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let res = client
        .join_channel(JoinVoiceRequest {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            channel_id: "vc-1".to_owned(),
            trigger: "manual".to_owned(),
            require_explicit_consent: true,
            initial_human_members: vec!["user-1".to_owned()],
        })
        .await;

    let _ = tx.send(());
    server_handle.await.unwrap();

    assert!(
        matches!(&res, Err(status) if status.code() == Code::Unauthenticated),
        "expected UNAUTHENTICATED for unauthenticated voice join_channel RPC, got {res:?}"
    );
}
