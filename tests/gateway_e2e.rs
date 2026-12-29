use axum::http::Request;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use rhythm_router::adapter::AgentRegistry;
use rhythm_router::build_app;
use rhythm_router::gateway::AppState;
use rhythm_router::models::{
    CachePolicy, Plan, PlanKind, ProtocolKind, RoutingConfig, RoutingMode, TierSlot,
};
use rhythm_router::store::Store;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

async fn spawn_mock_upstream(fail_429: bool, cached_tokens: i64) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let app = Router::new()
        .route(
            "/chat/completions",
            post(
                move |State(counter): State<Arc<AtomicUsize>>, Json(body): Json<Value>| async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    if fail_429 {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({ "error": { "message": "rate limited" } })),
                        );
                    }
                    let model = body["model"].as_str().unwrap_or("mock-model");
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "chatcmpl_mock",
                            "object": "chat.completion",
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": format!("ok from {model}") },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": cached_tokens.max(50),
                                "completion_tokens": 10,
                                "prompt_tokens_details": { "cached_tokens": cached_tokens }
                            }
                        })),
                    )
                },
            ),
        )
        // The mock stands in for a real upstream; don't let axum's 2 MB default reject the
        // large-body regression requests before they reach the handler.
        .layer(DefaultBodyLimit::disable())
        .with_state(hits_clone);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), hits)
}

fn test_temp_home() -> tempfile::TempDir {
    let tmp_base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    let _ = std::fs::create_dir_all(&tmp_base);
    tempfile::tempdir_in(tmp_base).unwrap()
}

fn make_plan(id: &str, url: String, model: &str, weight: f64, order: i32) -> Plan {
    Plan {
        id: id.into(),
        name: id.into(),
        vendor: "mock".into(),
        protocol: ProtocolKind::OpenAiChat,
        base_url: url,
        api_key: "sk-test".into(),
        model_id: model.into(),
        kind: PlanKind::TokenPlan,
        weight,
        cache_ttl_sec: 300,
        enabled: true,
        sort_order: order,
        cooldown_until: None,
        last_latency_ms: None,
        limits: Default::default(),
        input_price_per_mtok: None,
        output_price_per_mtok: None,
        thinking_policy: Default::default(),
        thinking_caps: Default::default(),
    }
}

#[tokio::test]
async fn anthropic_inbound_fails_over_429_to_openai_plan_and_logs_xray() {
    let (url_429, hits_429) = spawn_mock_upstream(true, 0).await;
    let (url_ok, hits_ok) = spawn_mock_upstream(false, 30).await;

    let tmp_home = test_temp_home();
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_plan(&make_plan("plan-rate-limited", url_429, "model-a", 0.2, 0))
        .unwrap();
    store
        .upsert_plan(&make_plan("plan-backup", url_ok, "deepseek-v4-pro", 0.3, 1))
        .unwrap();

    let state = AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    let req_body = json!({
        "model": "claude-opus-4-6",
        "max_tokens": 256,
        "messages": [{ "role": "user", "content": "hello from claude code" }]
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a/claude-code/v1/messages")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(req_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-rhythm-plan").unwrap(), "plan-backup");
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json_resp: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(json_resp["type"], "message");
    assert_eq!(json_resp["content"][0]["text"], "ok from deepseek-v4-pro");
    assert_eq!(json_resp["usage"]["cache_read_input_tokens"], 30);

    assert_eq!(hits_429.load(Ordering::SeqCst), 1);
    assert_eq!(hits_ok.load(Ordering::SeqCst), 1);

    let logs = store.list_xray_logs(Some("claude-code"), 10).unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].final_plan_id, "plan-backup");
    assert_eq!(logs[0].cached_tokens, 30);
    let limited = store.get_plan("plan-rate-limited").unwrap().unwrap();
    assert!(limited.cooldown_until.is_some());
}

#[tokio::test]
async fn smart_routing_cache_aware_shadow_mode_and_playground() {
    let (url_c0, _hits_c0) = spawn_mock_upstream(false, 500).await;
    let (url_c1, _hits_c1) = spawn_mock_upstream(false, 500).await;
    let (url_c3, _hits_c3) = spawn_mock_upstream(false, 50_000).await;

    let tmp_home = test_temp_home();
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_plan(&make_plan("plan-c0", url_c0, "glm-5-flash", 0.12, 0))
        .unwrap();
    store
        .upsert_plan(&make_plan("plan-c1", url_c1, "kimi-k3-pro", 0.25, 1))
        .unwrap();
    store
        .upsert_plan(&make_plan("plan-c3", url_c3, "claude-opus-4-6", 1.00, 2))
        .unwrap();

    let mut cfg = RoutingConfig::default();
    cfg.active_mode = RoutingMode::Smart;
    cfg.pinned_plan_id = Some("plan-c3".into());
    cfg.cache_policy = CachePolicy::Economic;
    cfg.cache_margin = 0.25;
    cfg.tier_map.insert(
        "C0".into(),
        TierSlot {
            primary_plan_id: Some("plan-c0".into()),
            fallback_plan_id: Some("plan-c1".into()),
        },
    );
    cfg.tier_map.insert(
        "C1".into(),
        TierSlot {
            primary_plan_id: Some("plan-c1".into()),
            fallback_plan_id: Some("plan-c0".into()),
        },
    );
    cfg.tier_map.insert(
        "C2".into(),
        TierSlot {
            primary_plan_id: Some("plan-c1".into()),
            fallback_plan_id: Some("plan-c3".into()),
        },
    );
    cfg.tier_map.insert(
        "C3".into(),
        TierSlot {
            primary_plan_id: Some("plan-c3".into()),
            fallback_plan_id: Some("plan-c1".into()),
        },
    );
    store.save_routing_config(&cfg).unwrap();

    let state = AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    // 1. Turn 1 in sess-1: hard deadlock + architecture query -> routes to C3 (plan-c3, builds 50K cache)
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a/claude-code/v1/messages")
                .header("content-type", "application/json")
                .header("x-claude-code-session-id", "sess-smart-1")
                .body(axum::body::Body::from(
                    json!({
                        "model": "rhythm/auto",
                        "max_tokens": 256,
                        "messages": [{ "role": "user", "content": "帮我排查 Go 高并发连接池死锁并给出重构架构方案" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get("x-rhythm-plan").unwrap(), "plan-c3");
    assert_eq!(r1.headers().get("x-rhythm-tier").unwrap(), "C3");

    // 2. Turn 2 in SAME session (warm 50K cache!): simple comment edit (C1, weight 0.25) -> Cache-Aware stays on plan-c3!
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a/claude-code/v1/messages")
                .header("content-type", "application/json")
                .header("x-claude-code-session-id", "sess-smart-1")
                .body(axum::body::Body::from(
                    json!({
                        "model": "rhythm/auto",
                        "max_tokens": 256,
                        "messages": [{ "role": "user", "content": "把刚才那个函数加个英文注释" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers().get("x-rhythm-plan").unwrap(), "plan-c3");
    assert_eq!(
        r2.headers().get("x-rhythm-cache-action").unwrap(),
        "cache_stay_economic"
    );

    // 3. Brand new session (no cache): trivial ack -> fast-path directly to C0 (plan-c0)
    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a/workbuddy/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-conversation-id", "conv-new-1")
                .body(axum::body::Body::from(
                    json!({
                        "model": "rhythm/auto",
                        "messages": [{ "role": "user", "content": "收到，谢谢" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(r3.headers().get("x-rhythm-plan").unwrap(), "plan-c0");
    assert_eq!(r3.headers().get("x-rhythm-tier").unwrap(), "C0");

    // 4. Shadow Mode: forwards to pinned plan-c3, but X-Ray records simulated C0 + shadow=true
    cfg.shadow_mode = true;
    store.save_routing_config(&cfg).unwrap();
    let r4 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a/dsh/v1/chat/completions")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "rhythm/auto",
                        "messages": [{ "role": "user", "content": "好的" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    assert_eq!(r4.headers().get("x-rhythm-plan").unwrap(), "plan-c3");
    let dsh_logs = store.list_xray_logs(Some("dsh"), 5).unwrap();
    assert_eq!(dsh_logs[0].raw_tier, "C0");
    assert!(dsh_logs[0].shadow);

    // 5. Playground API check
    let pg = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/routing/playground")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "query": "把刚才那个函数加个英文注释",
                        "prev_tier": "C3",
                        "warm_cache": true,
                        "cached_tokens": 50000
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pg.status(), StatusCode::OK);
    let pg_bytes = axum::body::to_bytes(pg.into_body(), usize::MAX)
        .await
        .unwrap();
    let pg_json: Value = serde_json::from_slice(&pg_bytes).unwrap();
    assert_eq!(pg_json["verdict"]["raw_tier"], "C1");
    assert_eq!(pg_json["cache_gate"]["action"], "cache_stay_economic");
}

#[tokio::test]
async fn routing_models_api_reports_assets_and_reloads_gracefully() {
    let store = Store::open_in_memory().unwrap();
    let tmp_home = test_temp_home();
    let state = AppState::with_models_dir(
        store,
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/routing/models")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let overview: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(overview["active_engine"], "heuristic");
    assert_eq!(overview["all_ready"], false);
    assert_eq!(overview["assets"].as_array().unwrap().len(), 3);

    let reload = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/routing/models/reload")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reload.status(), StatusCode::OK);
    let r_body = axum::body::to_bytes(reload.into_body(), usize::MAX)
        .await
        .unwrap();
    let r_json: Value = serde_json::from_slice(&r_body).unwrap();
    assert_eq!(r_json["ok"], true);
    assert_eq!(r_json["active_engine"], "heuristic");
}

#[tokio::test]
async fn embedded_web_console_serves_html_and_preserves_api_404() {
    let store = Store::open_in_memory().unwrap();
    let tmp_home = test_temp_home();
    let state = AppState::with_models_dir(
        store,
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    let root_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(root_resp.status(), StatusCode::OK);
    let ct = root_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/html"));

    let missing_api = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/does-not-exist")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_api.status(), StatusCode::NOT_FOUND);
}

fn gateway_state_with_mock(url: String) -> (AppState, Store, tempfile::TempDir) {
    let tmp_home = test_temp_home();
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_plan(&make_plan("plan-big", url, "big-model", 0.3, 0))
        .unwrap();
    let state = AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    (state, store, tmp_home)
}

fn json_post(uri: &str, body: String) -> Request<axum::body::Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("content-length", body.len().to_string())
        .body(axum::body::Body::from(body))
        .unwrap()
}

/// Regression for the 413 整改单: an Agent turn carrying a few base64 screenshots easily
/// exceeds axum's 2 MB default. The gateway must accept multi-MiB bodies and forward them.
#[tokio::test]
async fn large_request_body_is_forwarded_not_413() {
    let (url, hits) = spawn_mock_upstream(false, 0).await;
    let (state, store, _tmp) = gateway_state_with_mock(url);
    assert!(state.max_body_bytes >= 3 * 1024 * 1024);
    let app = build_app(state);

    for (uri, size) in [
        ("/a/dsh/v1/chat/completions", 3 * 1024 * 1024),
        ("/v1/chat/completions", 10 * 1024 * 1024),
    ] {
        let body = json!({
            "model": "probe",
            "messages": [{ "role": "user", "content": "x".repeat(size) }]
        })
        .to_string();
        assert!(body.len() > size);
        let resp = app.clone().oneshot(json_post(uri, body)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri} with {size} bytes");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(store.list_xray_logs(Some("dsh"), 10).unwrap().len(), 1);
}

#[tokio::test]
async fn oversized_request_body_returns_protocol_shaped_413_and_xray() {
    let (url, hits) = spawn_mock_upstream(false, 0).await;
    let (state, store, _tmp) = gateway_state_with_mock(url);
    let app = build_app(state.with_max_body_bytes(1024 * 1024));
    let big = "x".repeat(2 * 1024 * 1024 + 1000);

    // OpenAI Chat inbound -> OpenAI error shape
    let body =
        json!({ "model": "probe", "messages": [{ "role": "user", "content": big }] }).to_string();
    let resp = app
        .clone()
        .oneshot(json_post("/a/dsh/v1/chat/completions", body))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["error"]["type"], "request_too_large");
    assert_eq!(v["error"]["code"], "request_body_too_large");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("1 MiB"), "{msg}");
    assert!(msg.contains("RHYTHM_MAX_BODY_MB"), "{msg}");
    assert!(msg.contains("2.00 MiB"), "{msg}");

    // Anthropic inbound -> Anthropic error shape
    let body = json!({
        "model": "claude-opus-4-6",
        "max_tokens": 16,
        "messages": [{ "role": "user", "content": big }]
    })
    .to_string();
    let resp = app
        .clone()
        .oneshot(json_post("/v1/messages", body))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(v["error"]["type"], "request_too_large");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("1 MiB") && msg.contains("RHYTHM_MAX_BODY_MB"),
        "{msg}"
    );

    // Responses inbound without Content-Length (chunked) is still caught by the streaming limit.
    let body = json!({ "model": "probe", "input": big }).to_string();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .body(axum::body::Body::from_stream(futures::stream::iter(vec![
                    Ok::<_, std::io::Error>(body.into_bytes()),
                ])))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["error"]["type"], "request_too_large");

    // Nothing reached the upstream, but every rejection is visible in xray.
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let logs = store.list_xray_logs(None, 10).unwrap();
    assert_eq!(logs.len(), 3);
    assert!(logs
        .iter()
        .all(|l| l.cache_action == "rejected_body_too_large" && l.engine == "gateway_reject"));
    assert!(logs.iter().any(|l| l.agent_id == "dsh"));

    // Small requests still go through under the same (tight) limit.
    let resp = app
        .oneshot(json_post(
            "/a/dsh/v1/chat/completions",
            json!({ "model": "probe", "messages": [{ "role": "user", "content": "hi" }] })
                .to_string(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// Regression: NeoHorse 1.6 / Qwen 3.8 accept low / medium / xhigh but reject high / max. The probe
/// must discover `xhigh`, and a re-probe must refresh the effort menu already synced into DSH.
#[tokio::test]
async fn probe_discovers_xhigh_and_resyncs_dsh_effort_menu() {
    let upstream = Router::new().route(
        "/chat/completions",
        post(|Json(body): Json<Value>| async move {
            match body["reasoning_effort"].as_str() {
                Some("high") | Some("max") => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "message": "unsupported reasoning_effort" } })),
                ),
                _ => (
                    StatusCode::OK,
                    Json(json!({
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "2" },
                            "finish_reason": "stop"
                        }]
                    })),
                ),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });

    let tmp_home = test_temp_home();
    let patch = tmp_home
        .path()
        .join(".dsh/profiles/desktop/cordis.patch.yml");
    std::fs::create_dir_all(patch.parent().unwrap()).unwrap();
    std::fs::write(&patch, "- id: ui-chat\n  config: {}\n").unwrap();

    // Plan as persisted by the old probe, which never tried `xhigh`.
    let mut plan = make_plan("plan-neo", url, "neohorse-1.6-flash", 0.3, 0);
    plan.thinking_caps.supports_effort = Some(true);
    plan.thinking_caps.supported_efforts = vec!["low".into(), "medium".into()];
    let store = Store::open_in_memory().unwrap();
    store.upsert_plan(&plan).unwrap();
    let app = build_app(AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    ));

    let resp = app
        .clone()
        .oneshot(json_post("/api/agents/dsh/bind", "{}".into()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let before = std::fs::read_to_string(&patch).unwrap();
    assert!(
        before.contains("medium: medium") && !before.contains("xhigh"),
        "{before}"
    );

    let resp = app
        .oneshot(json_post("/api/plans/plan-neo/probe", "{}".into()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let saved = store.get_plan("plan-neo").unwrap().unwrap();
    assert_eq!(
        saved.thinking_caps.supported_efforts,
        ["low", "medium", "xhigh"]
    );
    let after = std::fs::read_to_string(&patch).unwrap();
    assert!(after.contains("xhigh: xhigh"), "{after}");
}

#[tokio::test]
async fn antigravity_bind_writes_gateway_config_and_unbind_restores_it() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_plan(&make_plan(
            "plan-agy",
            "http://127.0.0.1:9/v1".into(),
            "neohorse-1.6-flash",
            0.3,
            0,
        ))
        .unwrap();
    let tmp_home = test_temp_home();
    let cfg_path = tmp_home.path().join(".gemini/config/config.json");
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    let initial = json!({ "userSettings": { "themeMode": "THEME_MODE_LIGHT" } });
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

    let state = AppState::with_models_dir(
        store,
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    let resp = app
        .clone()
        .oneshot(json_post("/api/agents/antigravity/bind", "{}".into()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bound: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        bound["gateway"]["url"],
        "http://127.0.0.1:3425/a/antigravity"
    );
    assert_eq!(bound["userSettings"]["themeMode"], "THEME_MODE_LIGHT");
    let ids: Vec<&str> = bound["models"]["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["modelId"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"rhythm/plan-agy@medium"), "{ids:?}");

    let resp = app
        .clone()
        .oneshot(json_post("/api/agents/antigravity/unbind", "{}".into()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let restored: Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(restored, initial);
}

/// Antigravity publishes thinking levels as model variants (`<id>@<level>`). The gateway must
/// strip the suffix for plan lookup and apply the chosen level, overriding any default effort
/// the client sends.
#[tokio::test]
async fn antigravity_effort_variant_suffix_routes_to_plan_and_sets_effort() {
    let seen: Arc<std::sync::Mutex<Vec<Value>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let upstream = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let seen = seen_clone.clone();
            async move {
                seen.lock().unwrap().push(body);
                (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl_mock",
                        "object": "chat.completion",
                        "model": "neohorse-1.6-flash",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 2 }
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });

    let store = Store::open_in_memory().unwrap();
    let mut plan = make_plan("plan-neo", url, "neohorse-1.6-flash", 0.3, 0);
    plan.thinking_caps.supports_effort = Some(true);
    plan.thinking_caps.supported_efforts = vec!["low".into(), "medium".into(), "xhigh".into()];
    store.upsert_plan(&plan).unwrap();

    let tmp_home = test_temp_home();
    let state = AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(tmp_home.path().to_path_buf()),
        tmp_home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state);

    let body = json!({
        "model": "rhythm/plan-neo@xhigh",
        "messages": [{ "role": "user", "content": "hi" }],
        // A default effort the client may send; the variant suffix must win.
        "reasoning_effort": "low"
    })
    .to_string();
    let resp = app
        .clone()
        .oneshot(json_post("/a/antigravity/v1/chat/completions", body))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["model"], "neohorse-1.6-flash");
        assert_eq!(seen[0]["reasoning_effort"], "xhigh");
    }
    let logs = store.list_xray_logs(Some("antigravity"), 10).unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].final_plan_id, "plan-neo");
    assert_eq!(
        logs[0].inbound_thinking.as_deref(),
        Some("reasoning_effort=xhigh")
    );
}

#[test]
fn effort_variant_suffix_only_matches_known_levels() {
    use rhythm_router::gateway::split_effort_variant;
    assert_eq!(
        split_effort_variant("rhythm/plan-1@xhigh"),
        Some(("rhythm/plan-1".to_string(), "xhigh".to_string()))
    );
    assert_eq!(split_effort_variant("rhythm/plan-1"), None);
    assert_eq!(split_effort_variant("rhythm/plan@1"), None);
    assert_eq!(split_effort_variant("@high"), None);
}

async fn spawn_upstream(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    url
}

fn sse_response(sse: &'static str) -> axum::response::Response {
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(axum::body::Body::from(sse))
        .unwrap()
}

fn anthropic_stream_request() -> String {
    json!({
        "model": "claude-opus-4-6",
        "max_tokens": 256,
        "stream": true,
        "messages": [{ "role": "user", "content": "hello from claude code" }]
    })
    .to_string()
}

/// Regression for Claude Code's "No response from the gateway": a long-context streaming request
/// whose upstream takes longer than the grace period to produce headers must be answered with an
/// HTTP 200 SSE response that emits `event: ping` keep-alives until the upstream stream starts.
#[tokio::test]
async fn anthropic_stream_gets_ping_keepalives_while_waiting_for_slow_upstream_headers() {
    let upstream = Router::new().route(
        "/chat/completions",
        post(|Json(_body): Json<Value>| async move {
            // Long-context prefill: upstream headers / first byte only after 3s.
            tokio::time::sleep(std::time::Duration::from_millis(3000)).await;
            sse_response(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
                "data: [DONE]\n\n"
            ))
        }),
    );
    let url = spawn_upstream(upstream).await;
    let (state, _store, _tmp) = gateway_state_with_mock(url);
    let app = build_app(state);

    let t0 = std::time::Instant::now();
    let resp = app
        .clone()
        .oneshot(json_post(
            "/a/claude-code/v1/messages",
            anthropic_stream_request(),
        ))
        .await
        .unwrap();
    let resp_at = t0.elapsed();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream; charset=utf-8"
    );
    // The 200 SSE response is committed after the grace period (~1.5s), not when the upstream
    // finally answers (~3s).
    assert!(
        resp_at < std::time::Duration::from_millis(2500),
        "response committed too late: {resp_at:?}"
    );

    use futures::StreamExt;
    let mut data = resp.into_body().into_data_stream();
    let mut combined = String::new();
    let mut first_chunk_at = None;
    while let Some(chunk) = data.next().await {
        let bytes = chunk.unwrap();
        if first_chunk_at.is_none() {
            first_chunk_at = Some(t0.elapsed());
        }
        combined.push_str(&String::from_utf8_lossy(&bytes));
    }
    let total = t0.elapsed();
    // First bytes (a keep-alive ping) reach the client right after the grace period...
    assert!(
        first_chunk_at.unwrap() < std::time::Duration::from_millis(2500),
        "first keep-alive too late: {first_chunk_at:?}"
    );
    assert!(
        combined.starts_with("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
        "{combined}"
    );
    // ...and the translated stream arrives once the upstream answers.
    assert!(
        total >= std::time::Duration::from_millis(2800),
        "finished too early: {total:?}"
    );
    assert!(combined.contains("event: message_start"), "{combined}");
    assert!(combined.contains("\"text\":\"hello\""), "{combined}");
    assert!(combined.contains("event: message_stop"), "{combined}");
}

/// A failure that arrives after the 200 SSE status line was already committed is reported as an
/// Anthropic `error` event that keeps the upstream status and message.
#[tokio::test]
async fn anthropic_stream_reports_late_upstream_failure_as_sse_error_event() {
    let upstream = Router::new().route(
        "/chat/completions",
        post(|Json(_body): Json<Value>| async move {
            tokio::time::sleep(std::time::Duration::from_millis(3000)).await;
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": { "message": "context_length_exceeded: too many tokens" } })),
            )
        }),
    );
    let url = spawn_upstream(upstream).await;
    let (state, _store, _tmp) = gateway_state_with_mock(url);
    let app = build_app(state);

    let t0 = std::time::Instant::now();
    let resp = app
        .clone()
        .oneshot(json_post(
            "/a/claude-code/v1/messages",
            anthropic_stream_request(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream; charset=utf-8"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let combined = String::from_utf8_lossy(&bytes);
    assert!(combined.contains("event: ping"), "{combined}");
    assert!(combined.contains("event: error\ndata: "), "{combined}");
    let ev: Value = serde_json::from_str(
        combined
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .find(|d| d.contains("\"error\""))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ev["type"], "error");
    assert_eq!(ev["error"]["type"], "invalid_request_error");
    assert!(
        ev["error"]["message"]
            .as_str()
            .unwrap()
            .contains("context_length_exceeded"),
        "{ev}"
    );
    assert!(t0.elapsed() >= std::time::Duration::from_millis(2800));
}

/// Fast failures (inside the grace period) keep their real HTTP status code and JSON body.
#[tokio::test]
async fn anthropic_stream_fast_upstream_failure_keeps_http_status() {
    let upstream = Router::new().route(
        "/chat/completions",
        post(|Json(_body): Json<Value>| async move {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": { "message": "invalid model" } })),
            )
        }),
    );
    let url = spawn_upstream(upstream).await;
    let (state, _store, _tmp) = gateway_state_with_mock(url);
    let app = build_app(state);

    let resp = app
        .clone()
        .oneshot(json_post(
            "/a/claude-code/v1/messages",
            anthropic_stream_request(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("invalid model"));
}

/// Fast streaming answers on the normal path: real plan headers, translated events, no pings.
#[tokio::test]
async fn anthropic_stream_fast_upstream_streams_without_keepalive_noise() {
    let upstream = Router::new().route(
        "/chat/completions",
        post(|Json(_body): Json<Value>| async move {
            sse_response(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"fast\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            ))
        }),
    );
    let url = spawn_upstream(upstream).await;
    let (state, _store, _tmp) = gateway_state_with_mock(url);
    let app = build_app(state);

    let resp = app
        .clone()
        .oneshot(json_post(
            "/a/claude-code/v1/messages",
            anthropic_stream_request(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-rhythm-plan").unwrap(), "plan-big");
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let combined = String::from_utf8_lossy(&bytes);
    assert!(combined.contains("event: message_start"), "{combined}");
    assert!(combined.contains("\"text\":\"fast\""), "{combined}");
    assert!(combined.contains("event: message_stop"), "{combined}");
    assert!(!combined.contains("event: ping"), "{combined}");
}
