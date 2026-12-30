use async_trait::async_trait;
use core_types::{Scope, ScopeKind, ServiceHealth, ServiceState};
use service_api::proto::fleet::common::v1::HealthCheckRequest;
use service_api::proto::fleet::memory::v1::memory_service_client::MemoryServiceClient;
use service_api::proto::fleet::memory::v1::{
    DeleteProfileRequest, ForgetMeRequest, GetGuildIsolationRequest, GetProfileRequest,
    RecallRequest, RememberRequest, SetGuildIsolationRequest,
};
use service_api::proto::fleet::settings::v1::settings_service_client::SettingsServiceClient;
use service_api::proto::fleet::settings::v1::{GetSettingRequest, ListSettingsRequest};
use service_api::proto::fleet::voice::v1::voice_service_client::VoiceServiceClient;
use service_api::proto::fleet::voice::v1::{GetStudioConfigRequest, JoinVoiceRequest};
use service_api::{
    AudioSegmentReq, AudioSegmentRes, CallerIdentity, ForgetMeRes, GetSettingReq, GetSettingRes,
    GrpcAuthPolicy, GrpcMemoryClient, GrpcMemoryServer, GrpcSettingsClient, GrpcSettingsServer,
    GrpcTransportConfig, GrpcVoiceClient, GrpcVoiceServer, GuildIsolationRes, HealthBackend,
    JoinVoiceReq, JoinVoiceRes, MemoryBackend, MemoryDto, ProfileDto, RecallReq, RememberReq,
    ServiceError, SetSettingReq, SetSettingRes, SettingMeta, SettingsBackend, SettingsClient,
    SpeakTextReq, SpeakTextRes, VoiceBackend, VoiceStudioDto, MIN_SERVICE_TOKEN_LEN,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::{Code, Request};

const GLOBAL_TOKEN: &str = "global-service-bearer-token-0123456789abcdef";
const GUILD_A_TOKEN: &str = "guild-a-service-bearer-token-0123456789abcde";

fn global_identity() -> CallerIdentity {
    CallerIdentity {
        service_id: "dashboard-api".to_owned(),
        actor_id: "verified-owner".to_owned(),
        guild_scope: None,
    }
}

fn guild_a_identity() -> CallerIdentity {
    CallerIdentity {
        service_id: "discord-bot-a".to_owned(),
        actor_id: "verified-bot-a".to_owned(),
        guild_scope: Some("guild-a".to_owned()),
    }
}

fn auth_policy() -> Arc<GrpcAuthPolicy> {
    Arc::new(
        GrpcAuthPolicy::new(vec![
            (GLOBAL_TOKEN.to_owned(), global_identity()),
            (GUILD_A_TOKEN.to_owned(), guild_a_identity()),
        ])
        .unwrap(),
    )
}

fn dev_config() -> GrpcTransportConfig {
    GrpcTransportConfig {
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    }
}

fn authed_request<T>(payload: T, token: &str) -> Request<T> {
    let mut req = Request::new(payload);
    let val = MetadataValue::try_from(format!("Bearer {token}")).unwrap();
    req.metadata_mut().insert("authorization", val);
    req
}

struct RecordingSettingsBackend {
    last_updated_by: Mutex<Option<String>>,
    last_health_caller: Mutex<Option<String>>,
    delay: Duration,
}

#[async_trait]
impl HealthBackend for RecordingSettingsBackend {
    async fn health_check(&self, caller: &str) -> Result<ServiceHealth, ServiceError> {
        *self.last_health_caller.lock().unwrap() = Some(caller.to_owned());
        Ok(ServiceHealth {
            service_name: "settings".to_owned(),
            state: ServiceState::Healthy,
            message: format!("ok for {caller}"),
            version: "0.1.0".to_owned(),
        })
    }
}

#[async_trait]
impl SettingsBackend for RecordingSettingsBackend {
    async fn get_setting(&self, req: GetSettingReq) -> Result<GetSettingRes, ServiceError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Ok(GetSettingRes {
            key: req.key,
            value_json: "true".to_owned(),
            resolved_scope: Some(ScopeKind::Server),
        })
    }

    async fn set_setting(&self, req: SetSettingReq) -> Result<SetSettingRes, ServiceError> {
        *self.last_updated_by.lock().unwrap() = Some(req.updated_by);
        Ok(SetSettingRes {
            updated: true,
            value_json: req.value_json,
        })
    }

    async fn list_settings(&self, _prefix: &str) -> Result<Vec<SettingMeta>, ServiceError> {
        Ok(Vec::new())
    }
}

struct RecordingMemoryBackend {
    last_actor_id: Mutex<Option<String>>,
}

#[async_trait]
impl HealthBackend for RecordingMemoryBackend {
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
impl MemoryBackend for RecordingMemoryBackend {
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
        actor_id: &str,
    ) -> Result<ProfileDto, ServiceError> {
        *self.last_actor_id.lock().unwrap() = Some(actor_id.to_owned());
        Ok(profile)
    }

    async fn delete_profile(&self, _user_id: &str, actor_id: &str) -> Result<bool, ServiceError> {
        *self.last_actor_id.lock().unwrap() = Some(actor_id.to_owned());
        Ok(true)
    }

    async fn forget_me(&self, _user_id: &str, actor_id: &str) -> Result<ForgetMeRes, ServiceError> {
        *self.last_actor_id.lock().unwrap() = Some(actor_id.to_owned());
        Ok(ForgetMeRes {
            deleted_memories: 0,
            deleted_profile: true,
            purged_conversation_rows: 0,
            backup_purge_queued: true,
        })
    }

    async fn set_guild_isolation(
        &self,
        guild_id: &str,
        isolated: bool,
        _keep_local: bool,
        actor_id: &str,
    ) -> Result<GuildIsolationRes, ServiceError> {
        *self.last_actor_id.lock().unwrap() = Some(actor_id.to_owned());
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

struct StubVoiceBackend;

#[async_trait]
impl HealthBackend for StubVoiceBackend {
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
impl VoiceBackend for StubVoiceBackend {
    async fn join_channel(&self, _req: JoinVoiceReq) -> Result<JoinVoiceRes, ServiceError> {
        Ok(JoinVoiceRes {
            joined: true,
            text_notice: "تم الانضمام".to_owned(),
            spoken_notice: "تم الانضمام".to_owned(),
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

#[test]
fn policy_validation_and_debug_redaction() {
    assert!(GrpcAuthPolicy::new(Vec::new()).is_err());
    assert!(GrpcAuthPolicy::new(vec![("short".to_owned(), global_identity())]).is_err());
    assert!(GrpcAuthPolicy::new(vec![(
        format!("{} ", "a".repeat(MIN_SERVICE_TOKEN_LEN)),
        global_identity()
    )])
    .is_err());
    assert!(GrpcAuthPolicy::new(vec![(
        format!("{}س", "a".repeat(MIN_SERVICE_TOKEN_LEN)),
        global_identity()
    )])
    .is_err());
    assert!(GrpcAuthPolicy::new(vec![(
        GLOBAL_TOKEN.to_owned(),
        CallerIdentity {
            service_id: "   ".to_owned(),
            actor_id: "a".to_owned(),
            guild_scope: None,
        }
    )])
    .is_err());
    assert!(GrpcAuthPolicy::new(vec![(
        GLOBAL_TOKEN.to_owned(),
        CallerIdentity {
            service_id: "svc".to_owned(),
            actor_id: "a".to_owned(),
            guild_scope: Some("   ".to_owned()),
        }
    )])
    .is_err());
    assert!(GrpcAuthPolicy::new(vec![
        (GLOBAL_TOKEN.to_owned(), global_identity()),
        (GLOBAL_TOKEN.to_owned(), guild_a_identity()),
    ])
    .is_err());

    let policy = auth_policy();
    let dbg = format!("{policy:?}");
    assert!(!dbg.contains(GLOBAL_TOKEN));
    assert!(!dbg.contains(GUILD_A_TOKEN));
    assert!(dbg.contains("<redacted>"));
}

#[test]
fn verify_metadata_rejects_missing_wrong_and_duplicate_headers() {
    let policy = auth_policy();
    let empty = MetadataMap::new();
    assert!(matches!(
        policy.verify_metadata(&empty),
        Err(ServiceError::Unauthenticated(_))
    ));

    let mut wrong_scheme = MetadataMap::new();
    wrong_scheme.insert("authorization", MetadataValue::from_static("Basic abc"));
    assert!(matches!(
        policy.verify_metadata(&wrong_scheme),
        Err(ServiceError::Unauthenticated(_))
    ));

    let mut dup = MetadataMap::new();
    dup.append(
        "authorization",
        MetadataValue::try_from(format!("Bearer {GLOBAL_TOKEN}")).unwrap(),
    );
    dup.append(
        "authorization",
        MetadataValue::try_from(format!("Bearer {GUILD_A_TOKEN}")).unwrap(),
    );
    assert!(matches!(
        policy.verify_metadata(&dup),
        Err(ServiceError::Unauthenticated(_))
    ));

    let mut valid = MetadataMap::new();
    valid.insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {GUILD_A_TOKEN}")).unwrap(),
    );
    assert_eq!(policy.verify_metadata(&valid).unwrap(), guild_a_identity());
}

#[test]
fn transport_config_validation_and_scheme_enforcement() {
    let default_cfg = GrpcTransportConfig::default();
    assert!(default_cfg.validate().is_ok());
    assert!(default_cfg
        .validate_endpoint("https://svc.internal:443")
        .is_ok());
    assert!(default_cfg
        .validate_endpoint("http://127.0.0.1:50051")
        .is_err());
    assert!(default_cfg.validate_endpoint("ftp://host:21").is_err());
    assert!(default_cfg.validate_endpoint("   ").is_err());

    let bad = GrpcTransportConfig {
        rpc_timeout: Duration::ZERO,
        ..GrpcTransportConfig::default()
    };
    assert!(bad.validate().is_err());
    assert!(bad.server_builder().is_err());

    let bad_size = GrpcTransportConfig {
        max_decoding_message_size: 0,
        ..GrpcTransportConfig::default()
    };
    assert!(bad_size.validate().is_err());

    assert!(dev_config()
        .validate_endpoint("http://127.0.0.1:50051")
        .is_ok());
}

#[test]
fn constant_time_eq_behaves_correctly() {
    assert!(service_api::grpc_security::constant_time_eq(
        GLOBAL_TOKEN.as_bytes(),
        GLOBAL_TOKEN.as_bytes()
    ));
    assert!(!service_api::grpc_security::constant_time_eq(
        GLOBAL_TOKEN.as_bytes(),
        GUILD_A_TOKEN.as_bytes()
    ));
    assert!(!service_api::grpc_security::constant_time_eq(
        b"abc", b"abcd"
    ));
}

#[tokio::test]
async fn settings_guild_scope_and_actor_override_enforced() {
    let backend = Arc::new(RecordingSettingsBackend {
        last_updated_by: Mutex::new(None),
        last_health_caller: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    let cfg = dev_config();
    let svc = GrpcSettingsServer::new(backend.clone())
        .into_service_with_auth(auth_policy(), &cfg)
        .unwrap();
    let server = tokio::spawn(async move {
        cfg.server_builder()
            .unwrap()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut raw_client = SettingsServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    // Cross-guild get_setting denied.
    let res = raw_client
        .get_setting(authed_request(
            GetSettingRequest {
                key: "logs.retention_days".to_owned(),
                user_id: String::new(),
                server_id: "guild-b".to_owned(),
                bot_id: String::new(),
            },
            GUILD_A_TOKEN,
        ))
        .await;
    assert_eq!(res.unwrap_err().code(), Code::PermissionDenied);

    // Cross-user get_setting under matching guild denied.
    let res = raw_client
        .get_setting(authed_request(
            GetSettingRequest {
                key: "logs.retention_days".to_owned(),
                user_id: "victim".to_owned(),
                server_id: "guild-a".to_owned(),
                bot_id: String::new(),
            },
            GUILD_A_TOKEN,
        ))
        .await;
    assert_eq!(res.unwrap_err().code(), Code::PermissionDenied);

    // Missing server_id denied for guild-scoped caller.
    let res = raw_client
        .get_setting(authed_request(
            GetSettingRequest {
                key: "logs.retention_days".to_owned(),
                user_id: String::new(),
                server_id: String::new(),
                bot_id: String::new(),
            },
            GUILD_A_TOKEN,
        ))
        .await;
    assert_eq!(res.unwrap_err().code(), Code::PermissionDenied);

    // list_settings denied for guild-scoped caller.
    let res = raw_client
        .list_settings(authed_request(
            ListSettingsRequest {
                prefix: String::new(),
            },
            GUILD_A_TOKEN,
        ))
        .await;
    assert_eq!(res.unwrap_err().code(), Code::PermissionDenied);

    // health_check uses verified service_id, ignoring spoofed caller field.
    raw_client
        .health_check(authed_request(
            HealthCheckRequest {
                caller: "spoofed".to_owned(),
            },
            GUILD_A_TOKEN,
        ))
        .await
        .unwrap();
    assert_eq!(
        backend.last_health_caller.lock().unwrap().as_deref(),
        Some("discord-bot-a")
    );

    // Matching guild-scoped set_setting overrides spoofed updated_by.
    let client = GrpcSettingsClient::connect_with_config(
        format!("http://{addr}"),
        dev_config(),
        Some(GUILD_A_TOKEN.to_owned()),
    )
    .await
    .unwrap();
    assert!(!format!("{client:?}").contains(GUILD_A_TOKEN));
    client
        .set_setting(SetSettingReq {
            key: "logs.retention_days".to_owned(),
            scope: Scope::Server("guild-a".to_owned()),
            value_json: "14".to_owned(),
            updated_by: "spoofed-owner".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        backend.last_updated_by.lock().unwrap().as_deref(),
        Some("verified-bot-a")
    );

    // Global set_setting denied for guild-scoped caller.
    let res = client
        .set_setting(SetSettingReq {
            key: "logs.retention_days".to_owned(),
            scope: Scope::Global,
            value_json: "14".to_owned(),
            updated_by: "ignored".to_owned(),
        })
        .await;
    assert!(matches!(res, Err(ServiceError::PermissionDenied(_))));

    let _ = tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn memory_and_voice_scope_enforcement_and_actor_override() {
    let mem_backend = Arc::new(RecordingMemoryBackend {
        last_actor_id: Mutex::new(None),
    });
    let mem_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mem_addr = mem_listener.local_addr().unwrap();
    let (mem_tx, mem_rx) = oneshot::channel::<()>();
    let cfg = dev_config();
    let mem_svc = GrpcMemoryServer::new(mem_backend.clone())
        .into_service_with_auth(auth_policy(), &cfg)
        .unwrap();
    let mut mem_builder = cfg.server_builder().unwrap();
    let mem_server = tokio::spawn(async move {
        mem_builder
            .add_service(mem_svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(mem_listener), async {
                let _ = mem_rx.await;
            })
            .await
            .unwrap();
    });

    let mut mem_client = MemoryServiceClient::connect(format!("http://{mem_addr}"))
        .await
        .unwrap();
    assert_eq!(
        mem_client
            .get_profile(authed_request(
                GetProfileRequest {
                    user_id: "u1".to_owned()
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        mem_client
            .delete_profile(authed_request(
                DeleteProfileRequest {
                    user_id: "u1".to_owned(),
                    actor_id: "spoof".to_owned(),
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        mem_client
            .forget_me(authed_request(
                ForgetMeRequest {
                    user_id: "u1".to_owned(),
                    actor_id: "spoof".to_owned(),
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        mem_client
            .recall(authed_request(
                RecallRequest {
                    guild_id: "guild-b".to_owned(),
                    user_id: String::new(),
                    bot_id: String::new(),
                    query: "قهوة".to_owned(),
                    limit: 5,
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        mem_client
            .get_guild_isolation(authed_request(
                GetGuildIsolationRequest {
                    guild_id: "guild-b".to_owned()
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );

    // Matching guild set_guild_isolation overrides spoofed actor_id.
    mem_client
        .set_guild_isolation(authed_request(
            SetGuildIsolationRequest {
                guild_id: "guild-a".to_owned(),
                isolated: true,
                keep_local: true,
                actor_id: "spoofed-owner".to_owned(),
            },
            GUILD_A_TOKEN,
        ))
        .await
        .unwrap();
    assert_eq!(
        mem_backend.last_actor_id.lock().unwrap().as_deref(),
        Some("verified-bot-a")
    );

    // Global forget_me overrides spoofed actor_id.
    mem_client
        .forget_me(authed_request(
            ForgetMeRequest {
                user_id: "u1".to_owned(),
                actor_id: "spoofed-user".to_owned(),
            },
            GLOBAL_TOKEN,
        ))
        .await
        .unwrap();
    assert_eq!(
        mem_backend.last_actor_id.lock().unwrap().as_deref(),
        Some("verified-owner")
    );

    // Redacted Debug on GrpcMemoryClient.
    let typed_mem = GrpcMemoryClient::connect_with_config(
        format!("http://{mem_addr}"),
        dev_config(),
        Some(GLOBAL_TOKEN.to_owned()),
    )
    .await
    .unwrap();
    assert!(!format!("{typed_mem:?}").contains(GLOBAL_TOKEN));

    let _ = mem_tx.send(());
    mem_server.await.unwrap();

    // Voice checks.
    let voice_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let voice_addr = voice_listener.local_addr().unwrap();
    let (v_tx, v_rx) = oneshot::channel::<()>();
    let voice_svc = GrpcVoiceServer::new(Arc::new(StubVoiceBackend))
        .into_service_with_auth(auth_policy(), &cfg)
        .unwrap();
    let mut voice_builder = cfg.server_builder().unwrap();
    let voice_server = tokio::spawn(async move {
        voice_builder
            .add_service(voice_svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(voice_listener), async {
                let _ = v_rx.await;
            })
            .await
            .unwrap();
    });

    let mut voice_client = VoiceServiceClient::connect(format!("http://{voice_addr}"))
        .await
        .unwrap();
    assert_eq!(
        voice_client
            .join_channel(authed_request(
                JoinVoiceRequest {
                    bot_id: "b1".to_owned(),
                    guild_id: "guild-b".to_owned(),
                    channel_id: "vc-1".to_owned(),
                    trigger: "manual".to_owned(),
                    require_explicit_consent: true,
                    initial_human_members: vec![],
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        voice_client
            .get_studio_config(authed_request(
                GetStudioConfigRequest {
                    persona_id: "p1".to_owned()
                },
                GUILD_A_TOKEN
            ))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    let typed_voice = GrpcVoiceClient::connect_with_config(
        format!("http://{voice_addr}"),
        dev_config(),
        Some(GLOBAL_TOKEN.to_owned()),
    )
    .await
    .unwrap();
    assert!(!format!("{typed_voice:?}").contains(GLOBAL_TOKEN));

    let _ = v_tx.send(());
    voice_server.await.unwrap();
}

#[tokio::test]
async fn oversized_payload_returns_resource_exhausted_and_slow_rpc_times_out() {
    let backend = Arc::new(RecordingMemoryBackend {
        last_actor_id: Mutex::new(None),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    let tiny_cfg = GrpcTransportConfig {
        max_decoding_message_size: 128,
        max_encoding_message_size: 128,
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    };
    let svc = GrpcMemoryServer::new(backend)
        .into_service_with_auth(auth_policy(), &tiny_cfg)
        .unwrap();
    let server = tokio::spawn(async move {
        tiny_cfg
            .server_builder()
            .unwrap()
            .add_service(svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut client = MemoryServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let status = client
        .remember(authed_request(
            RememberRequest {
                bot_id: "bot-1".to_owned(),
                guild_id: "guild-a".to_owned(),
                user_id: "u1".to_owned(),
                kind: "fact".to_owned(),
                text: "محتوى عربي طويل جداً لتجاوز الحد ".repeat(20),
                pinned: false,
            },
            GUILD_A_TOKEN,
        ))
        .await
        .unwrap_err();
    // `tonic` returns `OUT_OF_RANGE` when a decoded gRPC frame exceeds `max_decoding_message_size`.
    assert_eq!(status.code(), Code::OutOfRange);
    assert!(matches!(
        ServiceError::from(status),
        ServiceError::ResourceExhausted(_)
    ));

    let _ = tx.send(());
    server.await.unwrap();

    // Slow RPC timeout test.
    let slow_backend = Arc::new(RecordingSettingsBackend {
        last_updated_by: Mutex::new(None),
        last_health_caller: Mutex::new(None),
        delay: Duration::from_millis(250),
    });
    let s_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s_addr = s_listener.local_addr().unwrap();
    let (s_tx, s_rx) = oneshot::channel::<()>();
    let fast_cfg = GrpcTransportConfig {
        rpc_timeout: Duration::from_millis(50),
        connect_timeout: Duration::from_secs(2),
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    };
    let s_svc = GrpcSettingsServer::new(slow_backend)
        .into_service_with_auth(auth_policy(), &fast_cfg)
        .unwrap();
    let mut s_builder = fast_cfg.server_builder().unwrap();
    let s_server = tokio::spawn(async move {
        s_builder
            .add_service(s_svc)
            .serve_with_incoming_shutdown(TcpListenerStream::new(s_listener), async {
                let _ = s_rx.await;
            })
            .await
            .unwrap();
    });

    let typed_settings = GrpcSettingsClient::connect_with_config(
        format!("http://{s_addr}"),
        fast_cfg,
        Some(GLOBAL_TOKEN.to_owned()),
    )
    .await
    .unwrap();
    let err = typed_settings
        .get_setting(GetSettingReq {
            key: "logs.retention_days".to_owned(),
            user_id: None,
            server_id: Some("guild-a".to_owned()),
            bot_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ServiceError::Transport(_)), "got {err:?}");

    let _ = s_tx.send(());
    s_server.await.unwrap();
}
