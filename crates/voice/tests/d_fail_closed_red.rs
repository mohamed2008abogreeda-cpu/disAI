//! Task D integration tests for voice consent & notice guards (PRD I-8, section 7.8).
//!
//! All `Mutex` fields on `VoiceService` are private, so lock-poisoning Red
//! tests live in `crates/voice/src/lib.rs` (`#[cfg(test)] mod fail_closed_red_tests`)
//! to avoid weakening encapsulation.

use service_api::{AudioSegmentReq, JoinVoiceReq, VoiceBackend};
use voice::{VoiceService, JOIN_SPOKEN_NOTICE, JOIN_TEXT_NOTICE};

#[tokio::test]
async fn voice_notices_deaf_me_and_explicit_consent_unpoisoned() {
    let svc = VoiceService::with_fakes(3, false);
    let join = svc
        .join_channel(JoinVoiceReq {
            bot_id: "b1".to_owned(),
            guild_id: "g-ar".to_owned(),
            channel_id: "vc-ar".to_owned(),
            trigger: "command".to_owned(),
            require_explicit_consent: true,
            initial_human_members: vec!["u1".to_owned()],
        })
        .await
        .expect("join should succeed under unpoisoned lock");

    assert!(join.joined);
    assert_eq!(join.text_notice, JOIN_TEXT_NOTICE);
    assert_eq!(join.spoken_notice, JOIN_SPOKEN_NOTICE);
    assert_eq!(
        svc.on_member_joined("b1", "g-ar", "u2"),
        Some(JOIN_SPOKEN_NOTICE)
    );

    let seg = |speaker_id: &str, transcript: &str, now_unix: u64| AudioSegmentReq {
        bot_id: "b1".to_owned(),
        guild_id: "g-ar".to_owned(),
        speaker_id: speaker_id.to_owned(),
        speaker_is_bot: false,
        pcm_samples: vec![2_000; 16],
        transcript: transcript.to_owned(),
        bot_names: vec!["سالم".to_owned()],
        now_unix,
    };

    let unconsented = svc
        .submit_audio_segment(seg("u2", "يا سالم، هل تسمعني؟", 1_000))
        .await
        .expect("unconsented check should succeed");
    assert!(unconsented.ignored);
    assert_eq!(unconsented.ignore_reason, "explicit_consent_required");

    assert!(svc.grant_explicit_consent("b1", "g-ar", "u2"));
    let allowed = svc
        .submit_audio_segment(seg("u2", "يا سالم، هل تسمعني؟", 1_001))
        .await
        .expect("consented Arabic speech should succeed");
    assert!(!allowed.ignored);
    assert!(allowed.should_reply);

    assert!(svc
        .set_deaf_me("g-ar", "u2", true)
        .await
        .expect("set_deaf_me should succeed"));
    let deafened = svc
        .submit_audio_segment(seg("u2", "يا سالم، هل تسمعني؟", 1_002))
        .await
        .expect("deafened check should succeed");
    assert!(deafened.ignored);
    assert_eq!(deafened.ignore_reason, "deaf_me");
}
