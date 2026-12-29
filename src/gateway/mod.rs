use crate::adapter::AgentRegistry;
use crate::models::{Plan, PlanKind, ProtocolKind, RoutingMode, Tier, XrayLog};
use crate::pool::PlanPool;
use crate::pricing::{compute_cost_usd, resolve_baseline_price, resolve_plan_price, ModelPrice};
use crate::protocol::{
    anthropic_sse_to_openai_sse, anthropic_sse_to_responses_sse, apply_anthropic_thinking_policy,
    apply_openai_passthrough_compat, apply_openai_thinking_policy, classify_thinking_param_error,
    decode_anthropic_request, decode_anthropic_response, decode_openai_request,
    decode_openai_response, decode_responses_request, encode_anthropic_request,
    encode_anthropic_response, encode_openai_request_with_policy, encode_openai_response,
    encode_responses_response, extract_anthropic_usage, extract_openai_usage,
    observe_sse_usage_stream, openai_sse_to_anthropic_sse, openai_sse_to_responses_sse,
    recover_max_tokens_error, strip_effort_from_body, strip_thinking_from_body,
    summarize_thinking_params, with_sse_keepalive, ByteStream, ThinkingParamErrorKind,
    SSE_KEEPALIVE_INTERVAL, SSE_PING_FRAME,
};
use crate::semantic::{onnx::OnnxDualHeadClassifier, SemanticRouter};
use crate::session::{
    build_router_input, evaluate_cache_gate, record_session_affinity, update_session_stream_usage,
    CacheAction,
};
use crate::store::Store;
use crate::tokenrhythm_auth::TokenRhythmAccountManager;
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, Path, State},
    http::{header::CONTENT_LENGTH, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use bytes::Bytes;
use chrono::Utc;
use futures::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub adapters: Arc<AgentRegistry>,
    pub semantic: Arc<SemanticRouter>,
    pub onnx: Arc<OnnxDualHeadClassifier>,
    pub http: reqwest::Client,
    pub tokenrhythm: TokenRhythmAccountManager,
    pub gateway_base: String,
    pub xray_tx: broadcast::Sender<XrayLog>,
    /// Inbound request body limit (bytes) applied by `build_app` via `DefaultBodyLimit`.
    /// Defaults to `RHYTHM_MAX_BODY_MB` (32 MiB when unset).
    pub max_body_bytes: usize,
}

/// Env var that overrides the gateway request body limit, in MiB.
pub const MAX_BODY_ENV: &str = "RHYTHM_MAX_BODY_MB";
/// Default gateway request body limit in MiB. Agent sessions inline base64 images and resend
/// the full history every turn, so axum's 2 MB default is far too small.
pub const DEFAULT_MAX_BODY_MB: usize = 32;
const MIB: usize = 1024 * 1024;

fn parse_max_body_mb(raw: Option<&str>) -> usize {
    match raw.map(str::trim) {
        None | Some("") => DEFAULT_MAX_BODY_MB,
        Some(v) => match v.parse::<usize>() {
            Ok(mb) if mb > 0 => mb,
            _ => {
                tracing::warn!(
                    "{MAX_BODY_ENV}={v:?} is not a positive integer; using default {DEFAULT_MAX_BODY_MB} MiB"
                );
                DEFAULT_MAX_BODY_MB
            }
        },
    }
}

/// Gateway request body limit in bytes, read from `RHYTHM_MAX_BODY_MB` (default 32 MiB).
pub fn max_body_bytes_from_env() -> usize {
    parse_max_body_mb(std::env::var(MAX_BODY_ENV).ok().as_deref()).saturating_mul(MIB)
}

fn format_mib(bytes: u64) -> String {
    let mib = MIB as u64;
    if bytes % mib == 0 {
        format!("{} MiB", bytes / mib)
    } else {
        format!("{:.2} MiB", bytes as f64 / mib as f64)
    }
}

fn inbound_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Builds an error response in the inbound protocol's native error shape so that clients
/// (Claude Code, Codex, DSH, ...) can surface a meaningful message instead of plain text.
fn protocol_error_response(
    proto: ProtocolKind,
    status: StatusCode,
    error_type: &str,
    code: Option<&str>,
    message: &str,
) -> Response {
    let body = match proto {
        ProtocolKind::Anthropic => json!({
            "type": "error",
            "error": { "type": error_type, "message": message }
        }),
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => json!({
            "error": { "type": error_type, "code": code, "param": null, "message": message }
        }),
    };
    (status, Json(body)).into_response()
}
impl AppState {
    pub fn new(store: Store, adapters: AgentRegistry, gateway_base: String) -> Self {
        let default_models_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".rhythm-router")
            .join("models");
        Self::with_models_dir(store, adapters, default_models_dir, gateway_base)
    }

    pub fn with_models_dir(
        store: Store,
        adapters: AgentRegistry,
        models_dir: PathBuf,
        gateway_base: String,
    ) -> Self {
        let (semantic, onnx) = SemanticRouter::with_onnx_models(models_dir);
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("failed to build reqwest client");
        let (xray_tx, _) = broadcast::channel(256);
        let tokenrhythm =
            TokenRhythmAccountManager::new(store.clone(), http.clone(), gateway_base.clone());
        Self {
            store,
            adapters: Arc::new(adapters),
            semantic: Arc::new(semantic),
            onnx,
            http,
            tokenrhythm,
            gateway_base,
            xray_tx,
            max_body_bytes: max_body_bytes_from_env(),
        }
    }

    /// Overrides the inbound request body limit (bytes). Mainly for tests and embedders that
    /// want a limit other than `RHYTHM_MAX_BODY_MB`.
    pub fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes.max(1);
        self
    }
}

pub async fn handle_anthropic_with_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let proto = ProtocolKind::Anthropic;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

pub async fn handle_anthropic_default(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let agent_id = infer_agent_from_headers(&headers);
    let proto = ProtocolKind::Anthropic;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

pub async fn handle_openai_with_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let proto = ProtocolKind::OpenAiChat;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

pub async fn handle_openai_default(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let agent_id = infer_agent_from_headers(&headers);
    let proto = ProtocolKind::OpenAiChat;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

pub async fn handle_responses_with_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let proto = ProtocolKind::OpenAiResponses;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

pub async fn handle_responses_default(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let agent_id = infer_agent_from_headers(&headers);
    let proto = ProtocolKind::OpenAiResponses;
    match accept_body(&state, &agent_id, proto, &headers, &uri, body) {
        Ok(body) => proxy_request(state, agent_id, proto, headers, body).await,
        Err(resp) => resp,
    }
}

/// Unwraps the JSON body extractor result. Rejections (most importantly the body-size limit,
/// which axum reports as a 413 before the handler body runs) are converted into the inbound
/// protocol's error JSON, logged, and — for oversized bodies — recorded in xray.
fn accept_body(
    state: &AppState,
    agent_id: &str,
    proto: ProtocolKind,
    headers: &HeaderMap,
    uri: &Uri,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Value, Response> {
    let rejection = match body {
        Ok(Json(v)) => return Ok(v),
        Err(r) => r,
    };
    let status = rejection.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return Err(reject_body_too_large(state, agent_id, proto, headers, uri));
    }
    tracing::warn!(
        agent = %agent_id,
        path = %uri.path(),
        status = status.as_u16(),
        "gateway rejected request body: {}",
        rejection.body_text()
    );
    let (error_type, code) = match proto {
        ProtocolKind::Anthropic => ("invalid_request_error", None),
        _ => ("invalid_request_error", Some("invalid_request_body")),
    };
    Err(protocol_error_response(
        proto,
        status,
        error_type,
        code,
        &format!("RhythmRouter: {}", rejection.body_text()),
    ))
}

fn reject_body_too_large(
    state: &AppState,
    agent_id: &str,
    proto: ProtocolKind,
    headers: &HeaderMap,
    uri: &Uri,
) -> Response {
    let limit = state.max_body_bytes as u64;
    let content_length = inbound_content_length(headers);
    let size_desc = content_length
        .map(|n| format!("request body {}", format_mib(n)))
        .unwrap_or_else(|| "request body".to_string());
    let message = format!(
        "RhythmRouter: {size_desc} exceeds gateway limit {} (set {MAX_BODY_ENV} to raise)",
        format_mib(limit)
    );
    tracing::warn!(
        agent = %agent_id,
        path = %uri.path(),
        content_length = ?content_length,
        limit_bytes = limit,
        "gateway rejected request: body_too_large"
    );

    let session_key = [
        "x-claude-code-session-id",
        "x-conversation-id",
        "x-session-id",
        "session-id",
    ]
    .iter()
    .find_map(|h| {
        headers
            .get(*h)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| format!("{agent_id}:{v}"))
    })
    .unwrap_or_else(|| format!("{agent_id}:rejected"));
    let log_entry = XrayLog {
        id: Uuid::new_v4().to_string(),
        ts: Utc::now().timestamp(),
        agent_id: agent_id.to_string(),
        session_key,
        query_excerpt: format!("[请求被网关拒绝] {}", message),
        engine: "gateway_reject".into(),
        latency_ms: 0.0,
        intent: "rejected".into(),
        raw_tier: "-".into(),
        final_tier: "-".into(),
        cache_action: "rejected_body_too_large".into(),
        cost_stay: 0.0,
        cost_switch: 0.0,
        final_plan_id: "-".into(),
        final_model: "-".into(),
        ttft_ms: 0,
        input_tokens: 0,
        output_tokens: 0,
        cached_tokens: 0,
        cost_usd: 0.0,
        baseline_cost_usd: 0.0,
        usage_estimated: false,
        inbound_thinking: None,
        outbound_thinking: None,
        shadow: false,
        feedback: None,
        reason: format!(
            "rejected: body_too_large · {} · Content-Length={} · limit={} bytes",
            uri.path(),
            content_length
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into()),
            limit
        ),
    };
    let _ = state.store.insert_xray_log(&log_entry);
    let _ = state.xray_tx.send(log_entry);

    protocol_error_response(
        proto,
        StatusCode::PAYLOAD_TOO_LARGE,
        "request_too_large",
        Some("request_body_too_large"),
        &message,
    )
}

pub async fn handle_list_models(State(state): State<AppState>) -> Response {
    list_models_for_agent(&state, None)
}

pub async fn handle_list_models_with_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Response {
    list_models_for_agent(&state, Some(agent_id.as_str()))
}

fn list_models_for_agent(state: &AppState, agent_id: Option<&str>) -> Response {
    let plans = state.store.list_plans().unwrap_or_default();
    let cfg = state.store.get_routing_config().unwrap_or_default();
    let include_auto =
        match agent_id.and_then(|id| state.store.get_agent_binding(id).ok().flatten()) {
            Some(b) => b
                .smart_routing
                .unwrap_or(cfg.active_mode == RoutingMode::Smart),
            None => cfg.active_mode == RoutingMode::Smart,
        };
    let is_claude_desktop = agent_id == Some("claude-desktop");
    let mut data = Vec::new();
    if include_auto || plans.iter().all(|p| !p.enabled) {
        if is_claude_desktop {
            data.push(json!({
                "type": "model",
                "id": crate::adapter::claude_desktop::CLAUDE_DESKTOP_AUTO_MODEL,
                "display_name": "RhythmRouter Auto",
                "description": "RhythmRouter · OpenSquilla C0–C3 智能语义路由",
                "created_at": "2024-01-01T00:00:00Z",
                "supports1m": crate::adapter::auto_supports_1m(&plans),
                "prefer1m": crate::adapter::auto_supports_1m(&plans)
            }));
        } else {
            data.push(json!({
                "id": "rhythm/auto",
                "object": "model",
                "owned_by": "rhythm-router"
            }));
        }
    }
    for p in plans.into_iter().filter(|p| p.enabled) {
        if is_claude_desktop {
            let desc: String = format!("{} · {}", p.vendor, p.model_id)
                .chars()
                .take(100)
                .collect();
            data.push(json!({
                "type": "model",
                "id": crate::adapter::claude_desktop::claude_desktop_model_id(&p),
                "display_name": crate::adapter::pool_model_display_name(&p),
                "description": desc,
                "created_at": "2024-01-01T00:00:00Z",
                "supports1m": crate::adapter::plan_supports_1m(&p),
                "prefer1m": crate::adapter::plan_supports_1m(&p)
            }));
        } else {
            data.push(json!({
                "id": crate::adapter::pool_model_id(&p),
                "object": "model",
                "owned_by": p.vendor
            }));
        }
    }
    if is_claude_desktop {
        let first_id = data
            .first()
            .and_then(|item| item.get("id"))
            .and_then(Value::as_str)
            .map(String::from);
        let last_id = data
            .last()
            .and_then(|item| item.get("id"))
            .and_then(Value::as_str)
            .map(String::from);
        return Json(json!({
            "data": data,
            "has_more": false,
            "first_id": first_id,
            "last_id": last_id
        }))
        .into_response();
    }
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Antigravity 把思考档位做成模型变体（`<模型 ID>@<档位>`），返回去掉后缀的基础模型 ID
/// 和档位。只认 Antigravity 认得的档位词，其他 `@` 原样保留。
pub fn split_effort_variant(model: &str) -> Option<(String, String)> {
    let (base, level) = model.trim().rsplit_once('@')?;
    let level = level.trim().to_ascii_lowercase();
    let known = matches!(level.as_str(), "low" | "medium" | "high" | "xhigh" | "max");
    (known && !base.is_empty()).then(|| (base.to_string(), level))
}

fn resolve_explicit_pool_model<'a>(plans: &'a [Plan], requested_model: &str) -> Option<&'a Plan> {
    let mut trimmed = requested_model.trim();
    // Claude Desktop's embedded CLI may append "[1m]" when prefer1m is enabled
    if let Some(stripped) = trimmed
        .strip_suffix("[1m]")
        .or_else(|| trimmed.strip_suffix("[1M]"))
    {
        trimmed = stripped.trim();
    }
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("rhythm/auto")
        || crate::adapter::claude_desktop::is_claude_desktop_auto_model(trimmed)
    {
        return None;
    }
    if let Some(found) = crate::adapter::claude_desktop::resolve_claude_desktop_plan(plans, trimmed)
    {
        return Some(found);
    }
    if let Some(plan_id) = trimmed
        .strip_prefix("rhythm/")
        .or_else(|| trimmed.strip_prefix("Rhythm/"))
    {
        if let Some(found) = plans
            .iter()
            .find(|p| p.enabled && p.id.eq_ignore_ascii_case(plan_id))
        {
            return Some(found);
        }
    }
    // Also match legacy `<plan_id>/<model_id>` format
    plans
        .iter()
        .find(|p| p.enabled && trimmed.eq_ignore_ascii_case(&format!("{}/{}", p.id, p.model_id)))
}

fn infer_agent_from_headers(headers: &HeaderMap) -> String {
    let token = headers
        .get("x-api-key")
        .or_else(|| headers.get("authorization"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let cleaned = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    if let Some(rest) = cleaned.strip_prefix("rhythm-") {
        if !rest.is_empty() {
            return rest.to_string();
        }
    }
    "custom".to_string()
}

fn extract_session_key(
    agent_id: &str,
    headers: &HeaderMap,
    body: &Value,
    canonical: &crate::protocol::ir::CanonicalRequest,
) -> String {
    for h in [
        "x-claude-code-session-id",
        "x-conversation-id",
        "x-session-id",
        "session-id",
    ] {
        if let Some(v) = headers.get(h).and_then(|v| v.to_str().ok()) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return format!("{agent_id}:{trimmed}");
            }
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(agent_id.as_bytes());
    if let Some(sys) = canonical.system.first() {
        hasher.update(&sys.as_bytes()[..sys.len().min(256)]);
    } else if let Some(sys) = body.get("system") {
        let s = sys.to_string();
        hasher.update(&s.as_bytes()[..s.len().min(256)]);
    }
    // Hash the FIRST real (non-synthetic) user prompt rather than `messages[0]` (which in
    // OpenAI Chat format is a static `role: "system"` message identical across all sessions).
    let first_real_user = canonical.messages.iter().find_map(|m| {
        if m.role != crate::protocol::ir::CanonicalRole::User {
            return None;
        }
        let cleaned = m.visible_text();
        (!cleaned.is_empty()).then_some(cleaned)
    });
    if let Some(first_user) = first_real_user {
        hasher.update(&first_user.as_bytes()[..first_user.len().min(256)]);
    } else if let Some(first) = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|m| m.first())
    {
        let s = first.to_string();
        hasher.update(&s.as_bytes()[..s.len().min(256)]);
    }
    let digest = hasher.finalize();
    let hex = format!("{:x}", digest);
    format!("{agent_id}:{}", &hex[..16])
}

struct RouteMeta {
    engine: String,
    latency_ms: f64,
    intent: String,
    raw_tier: String,
    final_tier: Option<Tier>,
    classified_tier_probs: Option<[f32; 4]>,
    cache_action: String,
    cost_stay: f64,
    cost_switch: f64,
    crossed_provider: bool,
    reason: String,
}

async fn proxy_request(
    state: AppState,
    agent_id: String,
    inbound_proto: ProtocolKind,
    headers: HeaderMap,
    raw_body: Value,
) -> Response {
    let start = Instant::now();
    let now = Utc::now().timestamp();
    let canonical = match inbound_proto {
        ProtocolKind::Anthropic => decode_anthropic_request(&raw_body),
        ProtocolKind::OpenAiResponses => decode_responses_request(&raw_body),
        ProtocolKind::OpenAiChat => decode_openai_request(&raw_body),
    };
    let mut canonical = match canonical {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": { "message": format!("invalid request payload: {e}") } })),
            )
                .into_response();
        }
    };
    // Antigravity thinking-effort variants: `rhythm/<plan>@xhigh` -> plan `rhythm/<plan>` + effort `xhigh`.
    let variant_effort = match split_effort_variant(&canonical.model) {
        Some((base, level)) => {
            canonical.model = base;
            canonical.thinking_enabled = Some(true);
            canonical.reasoning_effort = Some(level.clone());
            Some(level)
        }
        None => None,
    };

    let cfg = match state.store.get_routing_config() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": { "message": format!("config load error: {e}") } })),
            )
                .into_response();
        }
    };

    let session_key = extract_session_key(&agent_id, &headers, &raw_body, &canonical);
    let prev_affinity = state
        .store
        .get_session_affinity(&session_key)
        .ok()
        .flatten();
    let router_input = build_router_input(&canonical, prev_affinity.as_ref());

    let all_plans = state.store.list_plans().unwrap_or_default();
    let explicit_pool_plan = resolve_explicit_pool_model(&all_plans, &canonical.model).cloned();

    let supports_model_list = state
        .adapters
        .get(&agent_id)
        .is_some_and(|a| a.supports_model_list());
    let agent_binding = state.store.get_agent_binding(&agent_id).ok().flatten();
    let has_agent_plan_lock = !supports_model_list
        && agent_binding
            .as_ref()
            .is_some_and(|b| !b.follow_global && b.override_plan_id.is_some());
    let use_smart = match agent_binding.as_ref() {
        Some(b) if supports_model_list => b
            .smart_routing
            .unwrap_or(cfg.active_mode == RoutingMode::Smart),
        Some(b) => b.effective_smart_routing(&cfg),
        None => cfg.active_mode == RoutingMode::Smart,
    };
    let effective_shadow = cfg.shadow_mode && cfg.active_mode == RoutingMode::Smart;

    // Decide candidate plans + semantic/cache metadata
    let (candidates, meta) = if let Some(chosen) = explicit_pool_plan {
        let mut ordered = vec![chosen.clone()];
        for p in all_plans.iter().filter(|p| p.enabled && p.id != chosen.id) {
            ordered.push(p.clone());
        }
        let meta = RouteMeta {
            engine: "agent_model_select".into(),
            latency_ms: 0.1,
            intent: if router_input.is_tool_result_turn {
                "tool_loop".into()
            } else {
                "direct".into()
            },
            raw_tier: "-".into(),
            final_tier: None,
            classified_tier_probs: None,
            cache_action: CacheAction::ExplicitOverride.as_str().into(),
            cost_stay: 0.0,
            cost_switch: 0.0,
            crossed_provider: false,
            reason: format!(
                "在 {} 模型列表直选 {} ({})",
                agent_id, chosen.name, chosen.model_id
            ),
        };
        (ordered, meta)
    } else if use_smart {
        let verdict = state.semantic.route(&router_input, &cfg);

        // Compute what Smart mode's candidate plan would be for this tier
        let mut eval_cfg = cfg.clone();
        eval_cfg.active_mode = RoutingMode::Smart;
        eval_cfg.shadow_mode = false;
        let tier_candidates = match PlanPool::select_candidates(
            &state.store,
            &agent_id,
            &eval_cfg,
            Some(verdict.final_tier),
        ) {
            Ok(c) if !c.is_empty() => c,
            Ok(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "RhythmRouter: no enabled Token Plan or API configured" } })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": { "message": e.to_string() } })),
                )
                    .into_response();
            }
        };

        let prev_plan = prev_affinity
            .as_ref()
            .and_then(|a| state.store.get_plan(&a.last_plan_id).ok().flatten());
        let new_tokens_est = (router_input.current_request.len() / 3).max(128);
        let gate = evaluate_cache_gate(
            &verdict,
            &tier_candidates[0],
            prev_affinity.as_ref(),
            prev_plan.as_ref(),
            new_tokens_est,
            &cfg,
            now,
        );

        let final_candidates = if effective_shadow {
            // Shadow mode: forward to baseline plan, but log simulated verdict + gate!
            PlanPool::select_candidates(&state.store, &agent_id, &cfg, None)
                .unwrap_or(tier_candidates)
        } else {
            // Active Smart mode: put Cache-Aware selected plan first, keep rest for 429 failover
            let mut ordered = vec![gate.selected_plan.clone()];
            for p in tier_candidates {
                if !ordered.iter().any(|x| x.id == p.id) {
                    ordered.push(p);
                }
            }
            ordered
        };

        let meta = RouteMeta {
            engine: verdict.engine.as_str().to_string(),
            latency_ms: verdict.latency_ms,
            intent: verdict.intent.as_str().to_string(),
            raw_tier: verdict.raw_tier.as_str().to_string(),
            final_tier: Some(gate.final_tier),
            classified_tier_probs: if verdict.tier_classified {
                Some(verdict.probs)
            } else {
                None
            },
            cache_action: gate.action.as_str().to_string(),
            cost_stay: gate.cost_stay,
            cost_switch: gate.cost_switch,
            crossed_provider: gate.crossed_provider && !effective_shadow,
            reason: format!("{} | {}", verdict.reason, gate.reason),
        };
        (final_candidates, meta)
    } else {
        let mut non_smart_cfg = cfg.clone();
        if non_smart_cfg.active_mode == RoutingMode::Smart {
            non_smart_cfg.active_mode = RoutingMode::Failover;
        }
        let candidates = match PlanPool::select_candidates(
            &state.store,
            &agent_id,
            &non_smart_cfg,
            None,
        ) {
            Ok(c) if !c.is_empty() => c,
            Ok(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "RhythmRouter: no enabled Token Plan or API configured" } })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": { "message": e.to_string() } })),
                )
                    .into_response();
            }
        };
        let meta = RouteMeta {
            engine: if has_agent_plan_lock {
                "agent_override".into()
            } else if agent_binding
                .as_ref()
                .is_some_and(|b| b.smart_routing == Some(false))
            {
                "agent_failover".into()
            } else {
                non_smart_cfg.active_mode.as_str().to_string()
            },
            latency_ms: 0.1,
            intent: if router_input.is_tool_result_turn {
                "tool_loop".into()
            } else {
                "direct".into()
            },
            raw_tier: "-".into(),
            final_tier: None,
            classified_tier_probs: None,
            cache_action: CacheAction::SameTierReuse.as_str().into(),
            cost_stay: 0.0,
            cost_switch: 0.0,
            crossed_provider: false,
            reason: if has_agent_plan_lock {
                "Agent 单独锁定指定模型".into()
            } else if agent_binding
                .as_ref()
                .is_some_and(|b| b.smart_routing == Some(false))
            {
                "该 Agent 已单独关闭语义路由，按池化顺位转发".into()
            } else {
                format!("模式 {}", non_smart_cfg.active_mode.as_str())
            },
        };
        (candidates, meta)
    };

    // Respect `failover_on_error`: when disabled, strictly stay on the #1 selected model without spilling over
    let candidates = if !cfg.failover_on_error && candidates.len() > 1 {
        vec![candidates.into_iter().next().unwrap()]
    } else {
        candidates
    };

    let inbound_thinking = variant_effort
        .clone()
        .map(|level| format!("reasoning_effort={level}"))
        .or_else(|| summarize_thinking_params(&raw_body));
    let ctx = DispatchCtx {
        state,
        agent_id,
        inbound_proto,
        headers,
        raw_body,
        canonical,
        candidates,
        meta,
        cfg,
        all_plans,
        session_key,
        router_input,
        start,
        now,
        effective_shadow,
        inbound_thinking,
    };
    if inbound_proto == ProtocolKind::Anthropic && ctx.canonical.stream {
        // Anthropic streaming clients (Claude Code) give up with "No response from the gateway"
        // after minutes of byte-silence (long-context prefill, buffering relays). Start pinging
        // early instead of waiting for the upstream headers first.
        return anthropic_stream_dispatch(ctx).await;
    }
    dispatch_to_plans(ctx).await
}

/// Everything the per-plan dispatch loop needs, owned so it can also run inside a stream body
/// (the Anthropic early-SSE path) after `proxy_request` has returned.
struct DispatchCtx {
    state: AppState,
    agent_id: String,
    inbound_proto: ProtocolKind,
    headers: HeaderMap,
    raw_body: Value,
    canonical: crate::protocol::ir::CanonicalRequest,
    candidates: Vec<Plan>,
    meta: RouteMeta,
    cfg: crate::models::RoutingConfig,
    all_plans: Vec<Plan>,
    session_key: String,
    router_input: crate::semantic::RouterInput,
    start: Instant,
    now: i64,
    effective_shadow: bool,
    inbound_thinking: Option<String>,
}

/// How long an Anthropic streaming request waits for upstream response headers before the
/// gateway commits to an HTTP 200 SSE response and starts emitting `event: ping` keep-alives.
/// Fast failures (4xx/5xx) inside this window keep their real HTTP status code.
const ANTHROPIC_STREAM_GRACE: Duration = Duration::from_millis(1500);

/// Anthropic SSE `error` event frame for the given Anthropic error type (e.g. `api_error`,
/// `invalid_request_error`, `rate_limit_error`).
fn sse_error_event(err_type: &str, message: &str) -> String {
    let ev = json!({ "type": "error", "error": { "type": err_type, "message": message } });
    format!("event: error\ndata: {ev}\n\n")
}

/// Maps an upstream HTTP status + body to an Anthropic SSE `error` event frame, keeping the
/// upstream error message when the body is a JSON error payload.
fn sse_error_event_for_status(status: u16, body: &str) -> String {
    let err_type = match status {
        400 | 422 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    };
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(Value::as_str)
                        .or_else(|| e.as_str())
                })
                .or_else(|| v.get("message").and_then(Value::as_str))
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().chars().take(2000).collect());
    if message.trim().is_empty() {
        sse_error_event(err_type, &format!("upstream returned HTTP {status}"))
    } else {
        sse_error_event(err_type, &format!("upstream HTTP {status}: {message}"))
    }
}

/// Serves an Anthropic streaming request with keep-alive pings from the start: if the upstream
/// answers (or fails) within [`ANTHROPIC_STREAM_GRACE`] the normal response is returned as-is;
/// otherwise an HTTP 200 SSE response is committed immediately and `event: ping` frames are
/// emitted every [`SSE_KEEPALIVE_INTERVAL`] while the dispatch future keeps running. Once the
/// upstream answers, its SSE body is piped through; a late failure is reported as an Anthropic
/// `error` event (the status line has already been sent as 200).
async fn anthropic_stream_dispatch(ctx: DispatchCtx) -> Response {
    let mut fut = Box::pin(dispatch_to_plans(ctx));
    match tokio::time::timeout(ANTHROPIC_STREAM_GRACE, &mut fut).await {
        Ok(resp) => resp,
        Err(_) => {
            let body_stream = async_stream::stream! {
                // The client has already waited through the grace period; answer with a ping
                // right away so it sees bytes as soon as the 200 SSE response is committed.
                yield Ok::<Bytes, std::io::Error>(Bytes::from_static(SSE_PING_FRAME));
                let mut ticker = tokio::time::interval(SSE_KEEPALIVE_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await; // consume the immediate first tick
                loop {
                    tokio::select! {
                        biased;
                        resp = &mut fut => {
                            let (parts, body) = resp.into_parts();
                            if parts.status == StatusCode::OK {
                                // Upstream answered: pipe its SSE body through. The body already
                                // carries its own keep-alive wrapper from forward_to_plan.
                                let mut data = body.into_data_stream();
                                while let Some(chunk) = data.next().await {
                                    match chunk {
                                        Ok(bytes) => yield Ok::<Bytes, std::io::Error>(bytes),
                                        Err(e) => {
                                            yield Ok::<Bytes, std::io::Error>(Bytes::from(sse_error_event(
                                                "api_error",
                                                &format!("upstream stream error: {e}"),
                                            )));
                                            return;
                                        }
                                    }
                                }
                            } else {
                                // Fatal upstream error or all plans failed, after the 200 status
                                // line was already committed: report it as an Anthropic `error`
                                // event that carries the upstream status and message.
                                let text = axum::body::to_bytes(body, 1024 * 1024)
                                    .await
                                    .map(|b| String::from_utf8_lossy(&b).to_string())
                                    .unwrap_or_default();
                                yield Ok::<Bytes, std::io::Error>(Bytes::from(sse_error_event_for_status(
                                    parts.status.as_u16(),
                                    &text,
                                )));
                            }
                            return;
                        }
                        _ = ticker.tick() => {
                            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(SSE_PING_FRAME));
                        }
                    }
                }
            };
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream; charset=utf-8")
                .header("cache-control", "no-cache")
                .body(Body::from_stream(body_stream))
                .unwrap()
        }
    }
}

async fn dispatch_to_plans(ctx: DispatchCtx) -> Response {
    let DispatchCtx {
        state,
        agent_id,
        inbound_proto,
        headers,
        raw_body,
        canonical,
        candidates,
        meta,
        cfg,
        all_plans,
        session_key,
        router_input,
        start,
        now,
        effective_shadow,
        inbound_thinking,
    } = ctx;
    let mut last_err = String::new();
    for (idx, plan) in candidates.iter().enumerate() {
        let sanitize = meta.crossed_provider || idx > 0;
        let log_id = Uuid::new_v4().to_string();
        let plan_price = resolve_plan_price(plan);
        let baseline_price = resolve_baseline_price(&all_plans, &cfg, plan);
        match forward_to_plan(
            &state,
            &session_key,
            &log_id,
            plan_price,
            baseline_price,
            router_input.context_tokens_est,
            start,
            inbound_proto,
            &headers,
            &raw_body,
            &canonical,
            plan,
            sanitize,
            &meta,
        )
        .await
        {
            Ok((resp, usage, outbound_thinking)) => {
                let ttft_ms = start.elapsed().as_millis() as i64;

                // Persist updated session affinity & OpenSquilla route_history for next turn
                record_session_affinity(
                    &state.store,
                    &session_key,
                    &agent_id,
                    plan,
                    meta.final_tier,
                    meta.classified_tier_probs,
                    &usage,
                    ttft_ms.max(0) as u64,
                    router_input.context_tokens_est,
                    &router_input.task_anchor,
                    now,
                );

                let excerpt = if router_input.is_tool_result_turn {
                    "[tool_result 续跑]".to_string()
                } else if router_input.current_request.chars().count() > 140 {
                    router_input
                        .current_request
                        .chars()
                        .take(140)
                        .collect::<String>()
                        + "…"
                } else {
                    router_input.current_request.clone()
                };

                let cost_usd = compute_cost_usd(&usage, plan_price);
                let baseline_cost_usd = compute_cost_usd(&usage, baseline_price);

                let log_entry = XrayLog {
                    id: log_id,
                    ts: now,
                    agent_id: agent_id.clone(),
                    session_key: session_key.clone(),
                    query_excerpt: excerpt,
                    engine: meta.engine.clone(),
                    latency_ms: meta.latency_ms,
                    intent: meta.intent.clone(),
                    raw_tier: meta.raw_tier.clone(),
                    final_tier: meta
                        .final_tier
                        .map(|t| t.as_str().to_string())
                        .unwrap_or_else(|| "-".into()),
                    cache_action: meta.cache_action.clone(),
                    cost_stay: meta.cost_stay,
                    cost_switch: meta.cost_switch,
                    final_plan_id: plan.id.clone(),
                    final_model: plan.model_id.clone(),
                    ttft_ms,
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cached_tokens: usage.cache_read_tokens,
                    cost_usd,
                    baseline_cost_usd,
                    usage_estimated: false,
                    inbound_thinking: inbound_thinking.clone(),
                    outbound_thinking,
                    shadow: effective_shadow,
                    feedback: None,
                    reason: meta.reason.clone(),
                };
                let _ = state.store.insert_xray_log(&log_entry);
                let _ = state.xray_tx.send(log_entry);
                return resp;
            }
            Err(ForwardErr::Retryable { status, message }) => {
                tracing::warn!(plan = %plan.id, status, "upstream retryable failure, failing over: {message}");
                let cooldown = if status == 429 { 60 } else { 20 };
                PlanPool::mark_cooldown(&state.store, &plan.id, cooldown);
                last_err = format!("{} (HTTP {status}): {message}", plan.name);
            }
            Err(ForwardErr::Fatal { status, body }) => {
                tracing::warn!(
                    agent = %agent_id,
                    plan = %plan.id,
                    model = %plan.model_id,
                    base_url = %plan.base_url,
                    status,
                    "upstream fatal error: {}",
                    body.chars().take(240).collect::<String>()
                );
                let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                if body.trim_start().starts_with('{') {
                    return (
                        code,
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        body,
                    )
                        .into_response();
                }
                return (code, body).into_response();
            }
        }
    }

    (
        StatusCode::BAD_GATEWAY,
        Json(json!({ "error": { "message": format!("all upstream plans failed: {last_err}") } })),
    )
        .into_response()
}

enum ForwardErr {
    Retryable { status: u16, message: String },
    Fatal { status: u16, body: String },
}

#[allow(clippy::too_many_arguments)]
async fn forward_to_plan(
    state: &AppState,
    session_key: &str,
    log_id: &str,
    plan_price: ModelPrice,
    baseline_price: ModelPrice,
    context_tokens_est: usize,
    turn_start: Instant,
    inbound_proto: ProtocolKind,
    inbound_headers: &HeaderMap,
    raw_body: &Value,
    canonical: &crate::protocol::ir::CanonicalRequest,
    plan: &Plan,
    sanitize_foreign: bool,
    meta: &RouteMeta,
) -> std::result::Result<
    (
        Response,
        crate::protocol::ir::CanonicalUsage,
        Option<String>,
    ),
    ForwardErr,
> {
    let same_proto = inbound_proto == plan.protocol;

    let mut outbound_body = if same_proto && !sanitize_foreign {
        let mut cloned = raw_body.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert("model".into(), Value::String(plan.model_id.clone()));
        }
        match plan.protocol {
            ProtocolKind::Anthropic => {
                apply_anthropic_thinking_policy(
                    &mut cloned,
                    plan.thinking_policy,
                    &plan.thinking_caps,
                );
            }
            ProtocolKind::OpenAiChat => {
                apply_openai_passthrough_compat(&mut cloned, &plan.model_id);
                apply_openai_thinking_policy(
                    &mut cloned,
                    &plan.model_id,
                    canonical.thinking_enabled,
                    canonical.reasoning_effort.as_deref(),
                    plan.thinking_policy,
                    &plan.thinking_caps,
                );
            }
            _ => {}
        }
        cloned
    } else {
        match plan.protocol {
            ProtocolKind::Anthropic => {
                let mut body =
                    encode_anthropic_request(canonical, &plan.model_id, sanitize_foreign);
                apply_anthropic_thinking_policy(
                    &mut body,
                    plan.thinking_policy,
                    &plan.thinking_caps,
                );
                body
            }
            _ => encode_openai_request_with_policy(
                canonical,
                &plan.model_id,
                plan.thinking_policy,
                &plan.thinking_caps,
            ),
        }
    };

    // Request exact SSE usage chunk from OpenAI-compatible cloud providers so X-Ray records exact spend
    if canonical.stream && plan.protocol == ProtocolKind::OpenAiChat && plan.kind != PlanKind::Local
    {
        if let Some(obj) = outbound_body.as_object_mut() {
            if !obj.contains_key("stream_options") {
                obj.insert("stream_options".into(), json!({ "include_usage": true }));
            }
        }
    }

    let url = match plan.protocol {
        ProtocolKind::Anthropic => {
            let base = plan.base_url.trim().trim_end_matches('/');
            if base.ends_with("/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
        ProtocolKind::OpenAiResponses => {
            let base = plan.base_url.trim().trim_end_matches('/');
            if base.ends_with("/responses") {
                base.to_string()
            } else {
                format!("{base}/responses")
            }
        }
        ProtocolKind::OpenAiChat => {
            let base = plan.base_url.trim().trim_end_matches('/');
            if base.ends_with("/chat/completions") {
                base.to_string()
            } else {
                format!("{base}/chat/completions")
            }
        }
    };

    let api_key = plan.api_key.trim();
    let build_req = |body: &Value| {
        let mut req = state.http.post(&url).json(body);
        match plan.protocol {
            ProtocolKind::Anthropic => {
                let anthropic_version = inbound_headers
                    .get("anthropic-version")
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("2023-06-01");
                req = req
                    .header("x-api-key", api_key)
                    .header("anthropic-version", anthropic_version);
                if !plan
                    .base_url
                    .to_ascii_lowercase()
                    .contains("api.anthropic.com")
                {
                    req = req.header("authorization", format!("Bearer {api_key}"));
                }
                if same_proto {
                    if let Some(beta) = inbound_headers
                        .get("anthropic-beta")
                        .and_then(|v| v.to_str().ok())
                        .filter(|s| !s.trim().is_empty())
                    {
                        req = req.header("anthropic-beta", beta);
                    }
                }
            }
            _ => {
                req = req.header("authorization", format!("Bearer {api_key}"));
            }
        }
        req
    };

    let mut auto_downgraded = false;
    let mut pending_generic_learned: Option<(bool, bool)> = None;
    let upstream = {
        let mut attempt = 0u8;
        loop {
            let resp =
                build_req(&outbound_body)
                    .send()
                    .await
                    .map_err(|e| ForwardErr::Retryable {
                        status: 502,
                        message: e.to_string(),
                    })?;

            let status = resp.status().as_u16();
            if status == 429 || status >= 500 {
                let txt = resp.text().await.unwrap_or_default();
                return Err(ForwardErr::Retryable {
                    status,
                    message: txt,
                });
            }
            if resp.status().is_success() {
                if let Some((no_effort, no_thinking)) = pending_generic_learned {
                    persist_learned_thinking_limit(&state.store, &plan.id, no_effort, no_thinking);
                }
                break resp;
            }

            let txt = resp.text().await.unwrap_or_default();
            // Layer 2: HTTP 400/422 auto-downgrade + persistent self-learning when upstream rejects
            // `reasoning_effort` / `output_config.effort`, `thinking` / `enable_thinking`, or
            // `max_completion_tokens` / oversized `max_tokens` (including opaque relay rejections).
            if attempt < 3 {
                let mut retried = false;
                if let Some(err_kind) = classify_thinking_param_error(status, &txt) {
                    let stripped = match err_kind {
                        ThinkingParamErrorKind::EffortRejected => {
                            if strip_effort_from_body(&mut outbound_body) {
                                persist_learned_thinking_limit(&state.store, &plan.id, true, false);
                                true
                            } else if strip_thinking_from_body(&mut outbound_body) {
                                persist_learned_thinking_limit(&state.store, &plan.id, false, true);
                                true
                            } else {
                                false
                            }
                        }
                        ThinkingParamErrorKind::ThinkingParamRejected => {
                            if strip_thinking_from_body(&mut outbound_body) {
                                persist_learned_thinking_limit(&state.store, &plan.id, false, true);
                                true
                            } else if strip_effort_from_body(&mut outbound_body) {
                                persist_learned_thinking_limit(&state.store, &plan.id, true, false);
                                true
                            } else {
                                false
                            }
                        }
                        ThinkingParamErrorKind::GenericParameterRejected => {
                            if strip_effort_from_body(&mut outbound_body) {
                                let (_, t) = pending_generic_learned.unwrap_or((false, false));
                                pending_generic_learned = Some((true, t));
                                true
                            } else if strip_thinking_from_body(&mut outbound_body) {
                                let (e, _) = pending_generic_learned.unwrap_or((false, false));
                                pending_generic_learned = Some((e, true));
                                true
                            } else {
                                false
                            }
                        }
                    };
                    if stripped {
                        tracing::info!(
                            plan = %plan.id,
                            model = %plan.model_id,
                            ?err_kind,
                            "upstream rejected thinking/effort param with HTTP {status}; auto-downgraded and retrying"
                        );
                        auto_downgraded = true;
                        retried = true;
                    }
                }
                if !retried
                    && recover_max_tokens_error(
                        status,
                        &txt,
                        &mut outbound_body,
                        plan.protocol == ProtocolKind::Anthropic,
                    )
                {
                    tracing::info!(
                        plan = %plan.id,
                        model = %plan.model_id,
                        "upstream rejected max_tokens/max_completion_tokens with HTTP {status}; adjusted and retrying"
                    );
                    retried = true;
                }
                if retried {
                    attempt += 1;
                    continue;
                }
            }
            return Err(ForwardErr::Fatal { status, body: txt });
        }
    };

    let outbound_thinking = match (summarize_thinking_params(&outbound_body), auto_downgraded) {
        (Some(s), true) => Some(format!("{s} · (400 自动降级已记住)")),
        (None, true) => Some("已自动降级省略思考参数 (400 自学习)".into()),
        (other, false) => other,
    };

    let tier_header = meta.final_tier.map(|t| t.as_str()).unwrap_or("-");

    if canonical.stream {
        let raw_stream: ByteStream = if same_proto {
            let byte_stream = upstream.bytes_stream().map(|r| {
                r.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
            });
            Box::pin(byte_stream)
        } else {
            match (inbound_proto, plan.protocol) {
                (ProtocolKind::Anthropic, _) => {
                    openai_sse_to_anthropic_sse(upstream.bytes_stream(), canonical.model.clone())
                }
                (ProtocolKind::OpenAiResponses, ProtocolKind::Anthropic) => {
                    anthropic_sse_to_responses_sse(upstream.bytes_stream(), canonical.model.clone())
                }
                (ProtocolKind::OpenAiResponses, ProtocolKind::OpenAiChat) => {
                    openai_sse_to_responses_sse(upstream.bytes_stream(), canonical.model.clone())
                }
                (_, ProtocolKind::Anthropic) => {
                    anthropic_sse_to_openai_sse(upstream.bytes_stream(), canonical.model.clone())
                }
                _ => {
                    let byte_stream = upstream.bytes_stream().map(|r| {
                        r.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
                    });
                    Box::pin(byte_stream)
                }
            }
        };

        let store_clone = state.store.clone();
        let xray_tx_clone = state.xray_tx.clone();
        let sk_clone = session_key.to_string();
        let log_id_clone = log_id.to_string();
        let observed = observe_sse_usage_stream(raw_stream, move |stream_usage, streamed_chars| {
            let total_ms = turn_start.elapsed().as_millis() as u64;
            update_session_stream_usage(&store_clone, &sk_clone, &stream_usage, total_ms);

            let usage_estimated = stream_usage.input_tokens == 0 && stream_usage.output_tokens == 0;
            let eff_usage = if usage_estimated {
                crate::protocol::ir::CanonicalUsage {
                    input_tokens: context_tokens_est as i64,
                    output_tokens: ((streamed_chars as i64) / 3).max(if streamed_chars > 0 {
                        1
                    } else {
                        0
                    }),
                    reasoning_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                }
            } else {
                stream_usage
            };

            let cost_usd = compute_cost_usd(&eff_usage, plan_price);
            let baseline_cost_usd = compute_cost_usd(&eff_usage, baseline_price);
            if let Ok(Some(updated)) = store_clone.update_xray_log_usage(
                &log_id_clone,
                eff_usage.input_tokens,
                eff_usage.output_tokens,
                eff_usage.cache_read_tokens,
                cost_usd,
                baseline_cost_usd,
                usage_estimated,
            ) {
                let _ = xray_tx_clone.send(updated);
            }
        });
        let body = Body::from_stream(if inbound_proto == ProtocolKind::Anthropic {
            // Anthropic clients (Claude Code) treat a long byte-silent SSE stream as a dead
            // gateway. Inject `event: ping` keep-alives whenever the upstream/translator is
            // silent (long prefill, buffering relays, slow reasoning models).
            with_sse_keepalive(observed, SSE_KEEPALIVE_INTERVAL)
        } else {
            observed
        });

        let resp = Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream; charset=utf-8")
            .header("cache-control", "no-cache")
            .header("x-rhythm-plan", &plan.id)
            .header("x-rhythm-model", &plan.model_id)
            .header("x-rhythm-tier", tier_header)
            .header("x-rhythm-cache-action", &meta.cache_action)
            .body(body)
            .unwrap();
        return Ok((
            resp,
            crate::protocol::ir::CanonicalUsage::default(),
            outbound_thinking,
        ));
    }

    let resp_json: Value = upstream.json().await.map_err(|e| ForwardErr::Retryable {
        status: 502,
        message: format!("failed to decode upstream JSON: {e}"),
    })?;

    let (client_json, usage) = if same_proto {
        let usage = match plan.protocol {
            ProtocolKind::Anthropic => extract_anthropic_usage(resp_json.get("usage")),
            _ => extract_openai_usage(resp_json.get("usage")),
        };
        (resp_json, usage)
    } else {
        let ir_resp = match plan.protocol {
            ProtocolKind::Anthropic => decode_anthropic_response(&resp_json),
            _ => decode_openai_response(&resp_json),
        }
        .map_err(|e| ForwardErr::Fatal {
            status: 502,
            body: e.to_string(),
        })?;
        let usage = ir_resp.usage.clone();
        let encoded = match inbound_proto {
            ProtocolKind::Anthropic => encode_anthropic_response(&ir_resp, &canonical.model),
            ProtocolKind::OpenAiResponses => encode_responses_response(&ir_resp, &canonical.model),
            ProtocolKind::OpenAiChat => encode_openai_response(&ir_resp, &canonical.model),
        };
        (encoded, usage)
    };

    let resp = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .header("x-rhythm-plan", &plan.id)
        .header("x-rhythm-model", &plan.model_id)
        .header("x-rhythm-tier", tier_header)
        .header("x-rhythm-cache-action", &meta.cache_action)
        .body(Body::from(client_json.to_string()))
        .unwrap();
    Ok((resp, usage, outbound_thinking))
}

fn persist_learned_thinking_limit(
    store: &Store,
    plan_id: &str,
    no_effort: bool,
    no_thinking_param: bool,
) {
    if let Ok(Some(mut stored)) = store.get_plan(plan_id) {
        let mut changed = false;
        if no_effort && !stored.thinking_caps.learned_no_effort {
            stored.thinking_caps.learned_no_effort = true;
            changed = true;
        }
        if no_thinking_param && !stored.thinking_caps.learned_no_thinking_param {
            stored.thinking_caps.learned_no_thinking_param = true;
            changed = true;
        }
        if changed {
            let _ = store.upsert_plan(&stored);
        }
    }
}

#[cfg(test)]
mod body_limit_tests {
    use super::*;

    #[test]
    fn parse_max_body_mb_defaults_and_overrides() {
        assert_eq!(parse_max_body_mb(None), DEFAULT_MAX_BODY_MB);
        assert_eq!(parse_max_body_mb(Some("")), DEFAULT_MAX_BODY_MB);
        assert_eq!(parse_max_body_mb(Some("0")), DEFAULT_MAX_BODY_MB);
        assert_eq!(parse_max_body_mb(Some("-3")), DEFAULT_MAX_BODY_MB);
        assert_eq!(parse_max_body_mb(Some("abc")), DEFAULT_MAX_BODY_MB);
        assert_eq!(parse_max_body_mb(Some(" 128 ")), 128);
        assert_eq!(parse_max_body_mb(Some("1")), 1);
    }

    #[test]
    fn format_mib_is_human_readable() {
        assert_eq!(format_mib(64 * MIB as u64), "64 MiB");
        assert_eq!(format_mib(1024 * 1024), "1 MiB");
        assert_eq!(format_mib(2_233_466), "2.13 MiB");
    }
}
