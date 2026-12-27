//! Own test binary: `TOKENRHYTHM_ORIGIN` is process-global.
use axum::{http::Request, http::StatusCode, routing::get, routing::post, Json, Router};
use rhythm_router::{
    adapter::AgentRegistry, api, build_app, gateway::AppState, models::Plan, store::Store,
};
use serde_json::{json, Value};
use tower::ServiceExt;

fn plan(id: &str, base_url: &str, model: &str, efforts: &[&str]) -> Plan {
    serde_json::from_value(json!({
        "id": id, "name": id, "vendor": "TokenRhythm", "protocol": "open_ai_chat",
        "base_url": base_url, "api_key": "sk-test", "model_id": model, "kind": "token_plan",
        "weight": 0.3, "cache_ttl_sec": 300, "enabled": true, "sort_order": 0,
        "thinking_caps": { "supports_effort": true, "supported_efforts": efforts }
    }))
    .unwrap()
}

/// Already-probed plans with stale levels must pick up the official ones on startup, without any
/// manual re-probe, and the DSH menu must follow.
#[tokio::test]
async fn startup_applies_official_levels_and_syncs_dsh() {
    let upstream = Router::new()
        .route(
            "/api/models",
            get(|| async {
                Json(json!({ "code": "OK", "data": [
                    { "id": "neohorse-1.6-flash", "contextWindow": 1048576, "maxOutputTokens": 1048576, "reasoningSupportedEfforts": ["low", "medium", "xhigh"] },
                    { "id": "qwen3.8-flash", "reasoningSupportedEfforts": ["low", "medium", "xhigh"] },
                    { "id": "glm-5.1", "contextWindow": 200000, "maxOutputTokens": 128000, "reasoningSupportedEfforts": [] }
                ]}))
            }),
        )
        // Accepts any effort, like the real gateway does for some models.
        .route("/v1/chat/completions", post(|| async { Json(json!({ "choices": [] })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    std::env::set_var("TOKENRHYTHM_ORIGIN", &origin);

    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp");
    std::fs::create_dir_all(&base).unwrap();
    let home = tempfile::tempdir_in(base).unwrap();
    let patch = home.path().join(".dsh/profiles/desktop/cordis.patch.yml");
    std::fs::create_dir_all(patch.parent().unwrap()).unwrap();
    std::fs::write(&patch, "- id: ui-chat\n  config: {}\n").unwrap();

    let v1 = format!("{origin}/v1");
    let store = Store::open_in_memory().unwrap();
    for p in [
        plan("neo", &v1, "neohorse-1.6-flash", &["low", "medium"]),
        plan(
            "qwen",
            &v1,
            "qwen3.8-flash",
            &["low", "medium", "high", "max"],
        ),
        plan("glm", &v1, "glm-5.1", &["low"]),
        plan("other", "http://127.0.0.1:9/v1", "qwen3.8-flash", &["high"]),
    ] {
        store.upsert_plan(&p).unwrap();
    }
    let state = AppState::with_models_dir(
        store.clone(),
        AgentRegistry::default_with_home(home.path().to_path_buf()),
        home.path().join("models"),
        "http://127.0.0.1:3425".into(),
    );
    let app = build_app(state.clone());
    let call = |uri: &str| {
        let req = Request::post(uri).body(axum::body::Body::empty()).unwrap();
        app.clone().oneshot(req)
    };
    assert_eq!(
        call("/api/agents/dsh/bind").await.unwrap().status(),
        StatusCode::OK
    );
    assert!(!std::fs::read_to_string(&patch).unwrap().contains("xhigh"));

    api::spawn_effort_maintenance(state);
    let mut synced = String::new();
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        synced = std::fs::read_to_string(&patch).unwrap_or_default();
        if synced.contains("xhigh") {
            break;
        }
    }
    assert_eq!(synced.matches("xhigh: xhigh").count(), 2, "{synced}");
    let levels = |id: &str| {
        store
            .get_plan(id)
            .unwrap()
            .unwrap()
            .thinking_caps
            .supported_efforts
    };
    assert_eq!(levels("neo"), ["low", "medium", "xhigh"]);
    assert_eq!(levels("qwen"), ["low", "medium", "xhigh"]);
    assert_eq!(
        levels("glm"),
        ["low"],
        "no official levels: keep probed ones"
    );
    assert_eq!(levels("other"), ["high"], "other origins are untouched");

    // Limits come from the catalog too, even for models without effort levels.
    let limits = |id: &str| store.get_plan(id).unwrap().unwrap().limits;
    assert_eq!(limits("neo").context_window, Some(1_048_576));
    assert_eq!(limits("glm").context_window, Some(200_000));
    assert_eq!(limits("other").context_window, None);
    assert!(synced.contains("contextWindow: 1048576"), "{synced}");
    assert!(synced.contains("contextWindow: 200000"), "{synced}");

    // Saving a plan from a client that does not send limits keeps them; switching model drops them.
    let put = |p: Plan| {
        let mut body = serde_json::to_value(&p).unwrap();
        body.as_object_mut().unwrap().remove("limits");
        let req = Request::put(format!("/api/plans/{}", p.id))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(req)
    };
    let mut glm = store.get_plan("glm").unwrap().unwrap();
    glm.name = "renamed".into();
    assert_eq!(put(glm.clone()).await.unwrap().status(), StatusCode::OK);
    assert_eq!(limits("glm").context_window, Some(200_000));
    glm.model_id = "not-in-catalog".into();
    assert_eq!(put(glm).await.unwrap().status(), StatusCode::OK);
    assert_eq!(limits("glm").context_window, None);

    // A manual probe must not replace official levels with whatever the upstream tolerates.
    let resp = call("/api/plans/qwen/probe").await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        v["thinking_caps"]["supported_efforts"],
        json!(["low", "medium", "xhigh"])
    );
}
