use llm_router::playground::{
    PlaygroundCandidate, PlaygroundCandidateResult, PlaygroundError, PlaygroundRunRequest,
    PlaygroundService,
};

#[test]
fn playground_compares_models_warns_and_enforces_daily_cap() {
    let svc = PlaygroundService::new(2, 500);
    let req = PlaygroundRunRequest {
        bot_id: "bot-1".to_owned(),
        persona_system_prompt: "أنت مساعد مصري مرح.".to_owned(),
        user_message: "عامل إيه؟".to_owned(),
        candidates: vec![
            PlaygroundCandidate {
                provider_id: "groq".to_owned(),
                model: "llama-3.3-70b".to_owned(),
            },
            PlaygroundCandidate {
                provider_id: "xai".to_owned(),
                model: "grok-2".to_owned(),
            },
        ],
        now_unix: 10_000,
    };

    let res = svc
        .run_comparison(&req, |cand, persona, msg| PlaygroundCandidateResult {
            provider_id: cand.provider_id.clone(),
            model: cand.model.clone(),
            reply: format!("[{} | {}] {}", cand.model, persona.len(), msg),
            latency_ms: 120,
            estimated_tokens: 45,
            estimated_quota_requests: 1,
        })
        .unwrap();

    assert_eq!(res.results.len(), 2);
    assert!(res.warning.contains("2 طلبات"));
    assert_eq!(res.daily_runs_used, 1);

    let res2 = svc
        .run_comparison(&req, |cand, _, msg| PlaygroundCandidateResult {
            provider_id: cand.provider_id.clone(),
            model: cand.model.clone(),
            reply: msg.to_owned(),
            latency_ms: 90,
            estimated_tokens: 30,
            estimated_quota_requests: 1,
        })
        .unwrap();
    assert_eq!(res2.daily_runs_used, 2);

    let err = svc
        .run_comparison(&req, |cand, _, msg| PlaygroundCandidateResult {
            provider_id: cand.provider_id.clone(),
            model: cand.model.clone(),
            reply: msg.to_owned(),
            latency_ms: 90,
            estimated_tokens: 30,
            estimated_quota_requests: 1,
        })
        .unwrap_err();
    assert_eq!(err, PlaygroundError::DailyCapReached(2));
}
