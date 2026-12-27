pub mod adapter;
pub mod api;
pub mod gateway;
pub mod models;
pub mod pool;
pub mod pricing;
pub mod protocol;
pub mod semantic;
pub mod session;
pub mod store;
pub mod tokenrhythm_auth;
pub mod ui;

use axum::{
    extract::DefaultBodyLimit,
    routing::{get, post, put},
    Router,
};
use gateway::AppState;
use tower_http::cors::{Any, CorsLayer};

pub fn build_app(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    // Agent sessions inline base64 images and resend the full history every turn, so axum's
    // 2 MB default body limit is far too small. Configurable via `RHYTHM_MAX_BODY_MB`
    // (default 32 MiB); oversized requests get a protocol-shaped 413 from the gateway handlers.
    let body_limit = DefaultBodyLimit::max(state.max_body_bytes);

    Router::new()
        // Embedded Web Console
        .route("/", get(ui::index_handler))
        // Health
        .route("/health", get(api::health))
        // Control plane API
        .route("/api/mode", get(api::get_mode).put(api::put_mode))
        .route("/api/agents", get(api::list_agents))
        .route("/api/agents/:id/bind", post(api::bind_agent))
        .route("/api/agents/:id/repair", post(api::bind_agent))
        .route("/api/agents/:id/unbind", post(api::unbind_agent))
        .route(
            "/api/agents/:id/confirm-bind",
            post(api::confirm_manual_bind),
        )
        .route(
            "/api/agents/:id/confirm-unbind",
            post(api::confirm_manual_unbind),
        )
        .route("/api/agents/:id/override", put(api::put_agent_override))
        .route("/api/plans", get(api::list_plans).post(api::create_plan))
        .route("/api/plans/batch", post(api::batch_upsert_plans))
        .route("/api/providers/models", post(api::discover_provider_models))
        .route(
            "/api/tokenrhythm/account",
            get(api::get_tokenrhythm_account),
        )
        .route(
            "/api/tokenrhythm/account/login",
            post(api::start_tokenrhythm_login),
        )
        .route(
            "/api/tokenrhythm/account/cancel",
            post(api::cancel_tokenrhythm_login),
        )
        .route(
            "/api/tokenrhythm/account/refresh",
            post(api::refresh_tokenrhythm_account),
        )
        .route(
            "/api/tokenrhythm/account/logout",
            post(api::logout_tokenrhythm_account),
        )
        .route("/api/system/open-url", post(api::open_external_url))
        .route(
            "/api/plans/:id",
            put(api::update_plan).delete(api::delete_plan),
        )
        .route("/api/plans/:id/test", post(api::test_plan))
        .route("/api/plans/:id/probe", post(api::probe_plan))
        .route(
            "/api/routing/config",
            get(api::get_routing_config).put(api::put_routing_config),
        )
        .route("/api/routing/playground", post(api::run_playground))
        .route("/api/routing/models", get(api::get_routing_models))
        .route(
            "/api/routing/models/download",
            post(api::download_routing_models),
        )
        .route(
            "/api/routing/models/reload",
            post(api::reload_routing_models),
        )
        .route("/api/xray/logs", get(api::list_xray_logs))
        .route("/api/xray/stream", get(api::stream_xray_logs))
        .route("/api/xray/:id/feedback", post(api::submit_xray_feedback))
        // LLM Gateway endpoints (per-agent prefixed + default)
        .route(
            "/a/:agent_id/v1/messages",
            post(gateway::handle_anthropic_with_agent),
        )
        .route(
            "/a/:agent_id/messages",
            post(gateway::handle_anthropic_with_agent),
        )
        .route("/v1/messages", post(gateway::handle_anthropic_default))
        .route("/messages", post(gateway::handle_anthropic_default))
        .route(
            "/a/:agent_id/v1/chat/completions",
            post(gateway::handle_openai_with_agent),
        )
        .route(
            "/a/:agent_id/chat/completions",
            post(gateway::handle_openai_with_agent),
        )
        .route("/v1/chat/completions", post(gateway::handle_openai_default))
        .route("/chat/completions", post(gateway::handle_openai_default))
        .route(
            "/a/:agent_id/v1/responses",
            post(gateway::handle_responses_with_agent),
        )
        .route(
            "/a/:agent_id/responses",
            post(gateway::handle_responses_with_agent),
        )
        .route("/v1/responses", post(gateway::handle_responses_default))
        .route("/responses", post(gateway::handle_responses_default))
        .route(
            "/a/:agent_id/v1/models",
            get(gateway::handle_list_models_with_agent),
        )
        .route(
            "/a/:agent_id/models",
            get(gateway::handle_list_models_with_agent),
        )
        .route("/v1/models", get(gateway::handle_list_models))
        .route("/models", get(gateway::handle_list_models))
        .fallback(ui::static_or_spa_handler)
        .layer(body_limit)
        .layer(cors)
        .with_state(state)
}

/// Opens an `https://` or local `http://127.0.0.1` / `http://localhost` URL in the OS default browser.
/// Uses `rundll32 url.dll,FileProtocolHandler` on Windows with `CREATE_NO_WINDOW` so query strings
/// containing `&` (such as OAuth PKCE authorize URLs) are never mangled by `cmd.exe`.
pub fn open_external_url(url: &str) -> anyhow::Result<()> {
    let trimmed = url.trim();
    let allowed = trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost");
    if !allowed
        || trimmed.len() > 4096
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        anyhow::bail!("unsupported external URL");
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(trimmed).spawn()?;
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()?;
    }
    Ok(())
}
