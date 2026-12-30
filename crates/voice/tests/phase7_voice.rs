use service_api::{
    AudioSegmentReq, CallerIdentity, GrpcAuthPolicy, GrpcTransportConfig, GrpcVoiceClient,
    GrpcVoiceServer, InProcessVoiceClient, JoinVoiceReq, SpeakTextReq, VoiceClient, VoiceStudioDto,
};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use voice::{DaveProtocolCapability, VoiceService};

async fn run_voice_contract_suite(client: &dyn VoiceClient, expected_transport: &str) {
    assert_eq!(client.transport_name(), expected_transport);
    let health = client.health_check("phase7-test").await.unwrap();
    assert_eq!(health.service_name, "voice");

    let join = client
        .join_channel(JoinVoiceReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            channel_id: "vc-1".to_owned(),
            trigger: "command".to_owned(),
            require_explicit_consent: false,
            initial_human_members: vec!["u1".to_owned()],
        })
        .await
        .unwrap();
    assert!(join.joined);
    assert!(!join.replaced_existing);
    assert!(join.text_notice.contains("/deaf-me"));
    assert!(join.spoken_notice.contains("الصوت الخام"));

    // One connection per bot per server replaces the previous channel.
    let rejoin = client
        .join_channel(JoinVoiceReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            channel_id: "vc-2".to_owned(),
            trigger: "auto_room".to_owned(),
            require_explicit_consent: false,
            initial_human_members: vec!["u1".to_owned()],
        })
        .await
        .unwrap();
    assert!(rejoin.replaced_existing);

    // Bots ignore other bots' audio.
    let bot_audio = client
        .submit_audio_segment(AudioSegmentReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            speaker_id: "bot-2".to_owned(),
            speaker_is_bot: true,
            pcm_samples: vec![1500; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        })
        .await
        .unwrap();
    assert!(bot_audio.ignored);
    assert_eq!(bot_audio.ignore_reason, "speaker_is_bot");

    // Silence is dropped by VAD.
    let silence = client
        .submit_audio_segment(AudioSegmentReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            speaker_id: "u1".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![5; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        })
        .await
        .unwrap();
    assert!(silence.ignored);
    assert_eq!(silence.ignore_reason, "silence_vad");

    // /deaf-me immediately ignores that user's audio.
    assert!(client.set_deaf_me("guild-1", "u1", true).await.unwrap());
    let deaf = client
        .submit_audio_segment(AudioSegmentReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            speaker_id: "u1".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![2000; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        })
        .await
        .unwrap();
    assert!(deaf.ignored);
    assert_eq!(deaf.ignore_reason, "deaf_me");
    assert!(!client.set_deaf_me("guild-1", "u1", false).await.unwrap());

    // Valid speech segment triggers decision gate and counts against daily cap (2).
    let hit = client
        .submit_audio_segment(AudioSegmentReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            speaker_id: "u1".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![2000; 16],
            transcript: "يا سالم إيه الأخبار".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        })
        .await
        .unwrap();
    assert!(!hit.ignored);
    assert!(hit.vad_speech_detected);
    assert!(hit.should_reply);
    assert_eq!(hit.daily_decisions_used, 1);

    // Voice studio saves & TTS uses fallback voice when primary fails.
    let saved = client
        .save_studio_config(VoiceStudioDto {
            persona_id: "p1".to_owned(),
            primary_voice_id: "ar-egy-1".to_owned(),
            fallback_voice_id: "ar-egy-backup".to_owned(),
            speed: 1.1,
            pitch_semitones: -1.0,
            preview_text: "أهلاً!".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(saved.primary_voice_id, "ar-egy-1");

    let spoken = client
        .speak_text(SpeakTextReq {
            bot_id: "bot-1".to_owned(),
            guild_id: "guild-1".to_owned(),
            text: "مرحباً بك".to_owned(),
            persona_id: "p1".to_owned(),
        })
        .await
        .unwrap();
    assert!(spoken.used_fallback);
    assert_eq!(spoken.voice_id_used, "ar-egy-backup");

    assert!(client
        .leave_channel("bot-1", "guild-1", "manual")
        .await
        .unwrap());
}

#[tokio::test]
async fn voice_contract_passes_in_process_and_over_grpc() {
    let dave = DaveProtocolCapability::default();
    assert!(dave.dave_e2ee_required && dave.port_ready);

    // 1. In-process transport.
    let in_proc_svc = Arc::new(VoiceService::with_fakes(2, true));
    let in_proc = InProcessVoiceClient::new(in_proc_svc);
    run_voice_contract_suite(&in_proc, "in_process").await;

    // 2. Split-process gRPC transport over loopback.
    let grpc_svc = Arc::new(VoiceService::with_fakes(2, true));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "phase7-voice-test-bearer-token-0123456789abcdef";
    let policy = Arc::new(
        GrpcAuthPolicy::new(vec![(
            token.to_owned(),
            CallerIdentity {
                service_id: "phase7-test".to_owned(),
                actor_id: "owner".to_owned(),
                guild_scope: None,
            },
        )])
        .unwrap(),
    );
    let config = GrpcTransportConfig {
        allow_insecure_plaintext: true,
        ..GrpcTransportConfig::default()
    };
    let server = GrpcVoiceServer::new(grpc_svc)
        .into_service_with_auth(policy, &config)
        .unwrap();
    let handle = tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(server)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });

    let grpc_client = GrpcVoiceClient::connect_with_config(
        format!("http://{addr}"),
        config,
        Some(token.to_owned()),
    )
    .await
    .unwrap();
    run_voice_contract_suite(&grpc_client, "grpc").await;
    handle.abort();
}

#[tokio::test]
async fn voice_auto_leave_newcomer_notice_and_explicit_consent() {
    let svc = VoiceService::with_fakes(1, false);
    service_api::VoiceBackend::join_channel(
        &svc,
        JoinVoiceReq {
            bot_id: "b1".to_owned(),
            guild_id: "g1".to_owned(),
            channel_id: "vc".to_owned(),
            trigger: "called".to_owned(),
            require_explicit_consent: true,
            initial_human_members: vec!["u1".to_owned()],
        },
    )
    .await
    .unwrap();

    // Newcomer triggers spoken notice.
    assert!(svc.on_member_joined("b1", "g1", "u2").is_some());

    // Explicit consent required blocks audio until user clicks consent.
    let blocked = service_api::VoiceBackend::submit_audio_segment(
        &svc,
        AudioSegmentReq {
            bot_id: "b1".to_owned(),
            guild_id: "g1".to_owned(),
            speaker_id: "u2".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![2000; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        },
    )
    .await
    .unwrap();
    assert!(blocked.ignored);
    assert_eq!(blocked.ignore_reason, "explicit_consent_required");

    assert!(svc.grant_explicit_consent("b1", "g1", "u2"));
    let allowed = service_api::VoiceBackend::submit_audio_segment(
        &svc,
        AudioSegmentReq {
            bot_id: "b1".to_owned(),
            guild_id: "g1".to_owned(),
            speaker_id: "u2".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![2000; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_000,
        },
    )
    .await
    .unwrap();
    assert!(!allowed.ignored);

    // Daily cap (1) blocks second decision same day.
    let capped = service_api::VoiceBackend::submit_audio_segment(
        &svc,
        AudioSegmentReq {
            bot_id: "b1".to_owned(),
            guild_id: "g1".to_owned(),
            speaker_id: "u2".to_owned(),
            speaker_is_bot: false,
            pcm_samples: vec![2000; 16],
            transcript: "يا سالم".to_owned(),
            bot_names: vec!["سالم".to_owned()],
            now_unix: 1_200,
        },
    )
    .await
    .unwrap();
    assert!(capped.ignored);
    assert_eq!(capped.ignore_reason, "daily_decision_cap");

    // Room emptying disconnects automatically.
    assert!(!svc.on_member_left("b1", "g1", "u1"));
    assert!(svc.on_member_left("b1", "g1", "u2"));
    assert!(!svc.is_connected("b1", "g1"));
}
