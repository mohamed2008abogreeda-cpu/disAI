use axum::http::{header::RETRY_AFTER, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use core_types::BotId;
use llm_router::{
    ChainTarget, ChatMessage, ChatRole, Clock, LlmError, LlmRequest, LlmRouter, ModelSlot,
    OpenAiCompatProvider, ProviderQuota, RequestPriority,
};
use serde_json::json;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;

struct ManualClock {
    now: AtomicU64,
}

impl ManualClock {
    fn new(start: u64) -> Self {
        Self {
            now: AtomicU64::new(start),
        }
    }

    fn advance(&self, secs: u64) {
        self.now.fetch_add(secs, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_unix(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

async fn spawn_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

fn sample_request(bot_id: &str) -> LlmRequest {
    LlmRequest {
        bot_id: BotId::new(bot_id),
        guild_id: None,
        slot: ModelSlot::Chat,
        priority: RequestPriority::Interactive,
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "عامل إيه؟".to_owned(),
        }],
        max_tokens: 64,
        temperature: 0.3,
        estimated_prompt_tokens: 10,
    }
}

#[tokio::test]
async fn router_honours_429_retry_after_falls_through_and_enforces_quota() {
    let primary_hits = Arc::new(AtomicUsize::new(0));
    let primary_hits_srv = Arc::clone(&primary_hits);
    let primary_app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let hits = primary_hits_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                if hits == 0 {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(RETRY_AFTER, "30")],
                        Json(json!({"error": "rate_limited"})),
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "model": "primary-model",
                            "choices": [{"message": {"content": "from-primary"}}],
                            "usage": {"prompt_tokens": 5, "completion_tokens": 3}
                        })),
                    )
                        .into_response()
                }
            }
        }),
    );

    let fallback_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::OK,
                Json(json!({
                    "model": "fallback-model",
                    "choices": [{"message": {"content": "from-fallback"}}],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 4}
                })),
            )
        }),
    );

    let primary_url = spawn_server(primary_app).await;
    let fallback_url = spawn_server(fallback_app).await;
    let clock = Arc::new(ManualClock::new(1_700_000_000));
    let router = LlmRouter::new(clock.clone());

    let primary = Arc::new(
        OpenAiCompatProvider::new("primary", primary_url, "fake-key-1").unwrap(),
    );
    let fallback = Arc::new(
        OpenAiCompatProvider::new("fallback", fallback_url, "fake-key-2").unwrap(),
    );

    router
        .register_provider(
            primary,
            ProviderQuota {
                rpm_limit: 5,
                rpd_limit: 5,
                tpm_limit: 1_000,
            },
        )
        .unwrap();
    router
        .register_provider(
            fallback,
            ProviderQuota {
                rpm_limit: 2,
                rpd_limit: 2,
                tpm_limit: 1_000,
            },
        )
        .unwrap();
    router
        .set_default_chain(
            ModelSlot::Chat,
            vec![
                ChainTarget {
                    provider_id: "primary".to_owned(),
                    model: "primary-model".to_owned(),
                },
                ChainTarget {
                    provider_id: "fallback".to_owned(),
                    model: "fallback-model".to_owned(),
                },
            ],
        )
        .unwrap();

    // Call 1: primary returns 429 + Retry-After: 30 -> falls through to fallback.
    let r1 = router.route(&sample_request("bot-1")).await.unwrap();
    assert_eq!(r1.provider_id, "fallback");
    assert_eq!(r1.content, "from-fallback");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);

    let snap = router.quota_snapshot("primary").unwrap().unwrap();
    assert_eq!(snap.cooldown_until_unix, 1_700_000_030);

    // Call 2 (still inside 30s cooldown): primary is skipped without an HTTP hit!
    let r2 = router.route(&sample_request("bot-1")).await.unwrap();
    assert_eq!(r2.provider_id, "fallback");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);

    // Call 3 (still inside cooldown, fallback RPD=2 exhausted): blocked by quota ceiling!
    let r3 = router.route(&sample_request("bot-1")).await;
    assert!(matches!(r3, Err(LlmError::AllProvidersFailed(_))));

    // Advance past 30s Retry-After window: primary recovers and handles Call 4.
    clock.advance(31);
    let r4 = router.route(&sample_request("bot-1")).await.unwrap();
    assert_eq!(r4.provider_id, "primary");
    assert_eq!(r4.content, "from-primary");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 2);
}
