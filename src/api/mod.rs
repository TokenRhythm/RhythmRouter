use crate::adapter::AgentStatusView;
use crate::gateway::AppState;
use crate::models::{
    AgentBinding, CachePolicy, Plan, RoutingConfig, RoutingMode, SessionAffinity, Tier,
};
use crate::pool::PlanPool;
use crate::semantic::RouterInput;
use crate::session::evaluate_cache_gate;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use chrono::Utc;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

pub async fn health() -> impl IntoResponse {
    Json(json!({ "status": "ok", "service": "rhythm-router" }))
}

// ==================== GLOBAL MODE ====================

#[derive(Debug, Serialize, Deserialize)]
pub struct ModePayload {
    pub active_mode: RoutingMode,
    pub pinned_plan_id: Option<String>,
    pub shadow_mode: bool,
}

pub async fn get_mode(State(state): State<AppState>) -> Response {
    match state.store.get_routing_config() {
        Ok(cfg) => Json(ModePayload {
            active_mode: cfg.active_mode,
            pinned_plan_id: cfg.pinned_plan_id,
            shadow_mode: cfg.shadow_mode,
        })
        .into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn put_mode(State(state): State<AppState>, Json(payload): Json<ModePayload>) -> Response {
    let mut cfg = match state.store.get_routing_config() {
        Ok(c) => c,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    cfg.active_mode = payload.active_mode;
    cfg.pinned_plan_id = payload.pinned_plan_id;
    cfg.shadow_mode = payload.shadow_mode;
    match state.store.save_routing_config(&cfg) {
        Ok(()) => {
            sync_bound_agents_with_plans(&state);
            Json(json!({ "ok": true, "mode": cfg.active_mode })).into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ==================== AGENTS ====================

fn effective_agent_smart(state: &AppState, agent_id: &str, cfg: &RoutingConfig) -> bool {
    match state.store.get_agent_binding(agent_id).ok().flatten() {
        Some(b) => b.effective_smart_routing(cfg),
        None => cfg.active_mode == RoutingMode::Smart,
    }
}

fn sync_bound_agents_with_plans(state: &AppState) {
    let plans = state.store.list_plans().unwrap_or_default();
    let cfg = state.store.get_routing_config().unwrap_or_default();
    for adapter in state.adapters.all() {
        if adapter.supports_model_list() && adapter.detect().wired {
            let include_auto = effective_agent_smart(state, adapter.id(), &cfg);
            if let Err(e) = adapter.bind_with_plans(&state.gateway_base, &plans, include_auto) {
                tracing::debug!(
                    agent = adapter.id(),
                    "auto-sync agent model list skipped: {e}"
                );
            }
        }
    }
}

/// Refreshes token limits and effort levels (official catalog first, then probing whatever is still unknown) and
/// re-syncs bound agents when anything changed. Returns `false` if the catalog was unreachable.
async fn refresh_efforts(state: &AppState) -> bool {
    let (catalog_ok, mut changed) = match PlanPool::refresh_official_models(
        &state.http,
        &state.store,
        state.tokenrhythm.origin(),
    )
    .await
    {
        Ok(r) => (true, r.changed),
        Err(e) => {
            tracing::warn!("official model catalog refresh failed: {e:#}");
            (false, false)
        }
    };
    let plans = state.store.list_plans().unwrap_or_default();
    changed |= PlanPool::probe_unprobed_plans(&state.http, &state.store, plans).await;
    if changed {
        sync_bound_agents_with_plans(state);
    }
    catalog_ok
}

fn spawn_effort_refresh(state: AppState) {
    tokio::spawn(async move {
        refresh_efforts(&state).await;
    });
}

/// Keeps token limits and effort levels current for the lifetime of the gateway: shortly after startup, then every
/// 6 hours (every 5 minutes while the catalog is unreachable).
pub fn spawn_effort_maintenance(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        loop {
            let wait = if refresh_efforts(&state).await {
                6 * 3600
            } else {
                300
            };
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        }
    });
}

/// Capabilities of a plan covered by the official catalog, or `None` if it must be probed.
async fn official_caps(
    state: &AppState,
    plan_id: &str,
) -> Option<crate::models::PlanThinkingCapabilities> {
    let refreshed =
        PlanPool::refresh_official_models(&state.http, &state.store, state.tokenrhythm.origin())
            .await
            .ok()?;
    if refreshed.changed {
        sync_bound_agents_with_plans(state);
    }
    if !refreshed.covered.iter().any(|id| id == plan_id) {
        return None;
    }
    Some(state.store.get_plan(plan_id).ok()??.thinking_caps)
}

pub async fn list_agents(State(state): State<AppState>) -> Response {
    let plans = state.store.list_plans().unwrap_or_default();
    let cfg = state.store.get_routing_config().unwrap_or_default();
    let mut views = Vec::new();
    for adapter in state.adapters.all() {
        let detect = adapter.detect();
        let drift = adapter.check_drift(&state.gateway_base);
        let binding = state.store.get_agent_binding(adapter.id()).ok().flatten();
        let supports_model_list = adapter.supports_model_list();
        let include_auto = match binding.as_ref() {
            Some(b) if supports_model_list => b
                .smart_routing
                .unwrap_or(cfg.active_mode == RoutingMode::Smart),
            Some(b) => b.effective_smart_routing(&cfg),
            None => cfg.active_mode == RoutingMode::Smart,
        };
        views.push(AgentStatusView {
            id: adapter.id().to_string(),
            display_name: adapter.display_name().to_string(),
            protocol: adapter.protocol(),
            supports_model_list,
            installed: detect.installed,
            config_path: detect.config_path,
            bound: detect.wired,
            drift,
            follow_global: if supports_model_list {
                true
            } else {
                binding.as_ref().is_none_or(|b| b.follow_global)
            },
            override_plan_id: if supports_model_list {
                None
            } else {
                binding.as_ref().and_then(|b| b.override_plan_id.clone())
            },
            smart_routing: binding.and_then(|b| b.smart_routing),
            preview_diff: adapter.preview_diff_with_plans(
                &state.gateway_base,
                &plans,
                include_auto,
            ),
        });
    }
    Json(views).into_response()
}

pub async fn bind_agent(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(adapter) = state.adapters.get(&id) else {
        return err_str(StatusCode::NOT_FOUND, format!("unknown agent: {id}"));
    };
    let existing = state.store.get_agent_binding(&id).ok().flatten();
    let plans = state.store.list_plans().unwrap_or_default();
    let cfg = state.store.get_routing_config().unwrap_or_default();
    let include_auto = match existing.as_ref() {
        Some(b) => b.effective_smart_routing(&cfg),
        None => cfg.active_mode == RoutingMode::Smart,
    };
    match adapter.bind_with_plans(&state.gateway_base, &plans, include_auto) {
        Ok(new_stash) => {
            let stash_json = existing
                .as_ref()
                .and_then(|b| b.stash_json.clone())
                .or(Some(new_stash));
            let binding = AgentBinding {
                agent_id: id.clone(),
                bound: true,
                stash_json,
                follow_global: existing.as_ref().is_none_or(|b| b.follow_global),
                override_plan_id: existing.as_ref().and_then(|b| b.override_plan_id.clone()),
                smart_routing: existing.and_then(|b| b.smart_routing),
                updated_at: Utc::now().timestamp(),
            };
            if let Err(e) = state.store.upsert_agent_binding(&binding) {
                return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
            }
            Json(json!({ "ok": true, "agent_id": id, "bound": true })).into_response()
        }
        Err(e) if is_permission_denied(&e) => {
            match adapter.prepare_bind_with_plans(&state.gateway_base, &plans, include_auto) {
                Ok(prepared) => Json(json!({
                    "ok": false,
                    "permission_denied": true,
                    "action": "bind",
                    "agent_id": id,
                    "stash_json": prepared.stash_json,
                    "files": prepared.files
                }))
                .into_response(),
                Err(prep_err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, prep_err),
            }
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn unbind_agent(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some(adapter) = state.adapters.get(&id) else {
        return err_str(StatusCode::NOT_FOUND, format!("unknown agent: {id}"));
    };
    let stash = state
        .store
        .get_agent_binding(&id)
        .ok()
        .flatten()
        .and_then(|b| b.stash_json);
    match adapter.unbind(stash.as_deref()) {
        Ok(()) => {
            let _ = state.store.clear_agent_stash(&id);
            Json(json!({ "ok": true, "agent_id": id, "bound": false })).into_response()
        }
        Err(e) if is_permission_denied(&e) => match adapter.prepare_unbind(stash.as_deref()) {
            Ok(files) => Json(json!({
                "ok": false,
                "permission_denied": true,
                "action": "unbind",
                "agent_id": id,
                "files": files
            }))
            .into_response(),
            Err(prep_err) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, prep_err),
        },
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ConfirmBindPayload {
    pub stash_json: Option<String>,
}

pub async fn confirm_manual_bind(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<ConfirmBindPayload>,
) -> Response {
    let Some(adapter) = state.adapters.get(&id) else {
        return err_str(StatusCode::NOT_FOUND, format!("unknown agent: {id}"));
    };
    let detect = adapter.detect();
    if !detect.wired {
        return err_str(
            StatusCode::BAD_REQUEST,
            format!(
                "尚未在目标文件 {} 检测到接管配置（可能误存到了「下载」等其他文件夹）。请在保存框文件名栏按 Ctrl+V 粘贴完整路径覆盖原文件！",
                detect.config_path
            ),
        );
    }
    let existing = state.store.get_agent_binding(&id).ok().flatten();
    let stash_json = existing
        .as_ref()
        .and_then(|b| b.stash_json.clone())
        .or(payload.stash_json);
    let binding = AgentBinding {
        agent_id: id.clone(),
        bound: true,
        stash_json,
        follow_global: existing.as_ref().is_none_or(|b| b.follow_global),
        override_plan_id: existing.as_ref().and_then(|b| b.override_plan_id.clone()),
        smart_routing: existing.and_then(|b| b.smart_routing),
        updated_at: Utc::now().timestamp(),
    };
    match state.store.upsert_agent_binding(&binding) {
        Ok(()) => Json(json!({ "ok": true, "agent_id": id, "bound": true })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn confirm_manual_unbind(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    if state.adapters.get(&id).is_none() {
        return err_str(StatusCode::NOT_FOUND, format!("unknown agent: {id}"));
    }
    let _ = state.store.clear_agent_stash(&id);
    Json(json!({ "ok": true, "agent_id": id, "bound": false })).into_response()
}

fn is_permission_denied(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|ioe| ioe.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

#[derive(Debug, Deserialize)]
pub struct AgentOverridePayload {
    pub follow_global: bool,
    pub override_plan_id: Option<String>,
    #[serde(default)]
    pub smart_routing: Option<bool>,
}

pub async fn put_agent_override(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<AgentOverridePayload>,
) -> Response {
    let Some(adapter) = state.adapters.get(&id) else {
        return err_str(StatusCode::NOT_FOUND, format!("unknown agent: {id}"));
    };
    let existing = state.store.get_agent_binding(&id).ok().flatten();
    let (follow_global, override_plan_id) = if adapter.supports_model_list() {
        (true, None)
    } else {
        (payload.follow_global, payload.override_plan_id)
    };
    let binding = AgentBinding {
        agent_id: id.clone(),
        bound: existing.as_ref().is_some_and(|b| b.bound),
        stash_json: existing.and_then(|b| b.stash_json),
        follow_global,
        override_plan_id,
        smart_routing: payload.smart_routing,
        updated_at: Utc::now().timestamp(),
    };
    match state.store.upsert_agent_binding(&binding) {
        Ok(()) => {
            sync_bound_agents_with_plans(&state);
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ==================== PLANS ====================

pub async fn list_plans(State(state): State<AppState>) -> Response {
    match state.store.list_plans() {
        Ok(plans) => Json(plans).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn create_plan(State(state): State<AppState>, Json(plan): Json<Plan>) -> Response {
    match state.store.upsert_plan(&plan) {
        Ok(()) => {
            sync_bound_agents_with_plans(&state);
            spawn_effort_refresh(state.clone());
            (StatusCode::CREATED, Json(plan)).into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Limits describe the upstream model, not user input: keep the stored ones while the plan still
/// points at the same model, drop them otherwise. Returns whether it is the same model.
fn carry_limits(prev: &Plan, incoming: &mut Plan) -> bool {
    let same = prev
        .model_id
        .trim()
        .eq_ignore_ascii_case(incoming.model_id.trim())
        && normalize_endpoint_url(&prev.base_url) == normalize_endpoint_url(&incoming.base_url);
    incoming.limits = if same {
        prev.limits
    } else {
        Default::default()
    };
    same
}

pub async fn update_plan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(mut plan): Json<Plan>,
) -> Response {
    plan.id = id;
    let same_model = match state.store.get_plan(&plan.id) {
        Ok(Some(prev)) => carry_limits(&prev, &mut plan),
        _ => false,
    };
    match state.store.upsert_plan(&plan) {
        Ok(()) => {
            sync_bound_agents_with_plans(&state);
            if !same_model {
                spawn_effort_refresh(state.clone());
            }
            Json(plan).into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn delete_plan(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.delete_plan(&id) {
        Ok(true) => {
            sync_bound_agents_with_plans(&state);
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => err_str(StatusCode::NOT_FOUND, format!("plan not found: {id}")),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn test_plan(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let plan = match state.store.get_plan(&id) {
        Ok(Some(p)) => p,
        Ok(None) => return err_str(StatusCode::NOT_FOUND, format!("plan not found: {id}")),
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    match PlanPool::test_connectivity(&state.http, &state.store, &plan).await {
        Ok(ms) => {
            let caps = if plan.thinking_caps.supports_effort.is_none() {
                PlanPool::probe_thinking_capabilities(&state.http, &state.store, &plan)
                    .await
                    .ok()
            } else {
                Some(plan.thinking_caps.clone())
            };
            Json(json!({ "ok": true, "latency_ms": ms, "thinking_caps": caps })).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn probe_plan(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let plan = match state.store.get_plan(&id) {
        Ok(Some(p)) => p,
        Ok(None) => return err_str(StatusCode::NOT_FOUND, format!("plan not found: {id}")),
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let probed = match official_caps(&state, &id).await {
        Some(caps) => Ok(caps),
        None => PlanPool::probe_thinking_capabilities(&state.http, &state.store, &plan).await,
    };
    match probed {
        Ok(caps) => {
            // Agents such as DSH render their effort menu from the synced model list.
            sync_bound_agents_with_plans(&state);
            Json(json!({ "ok": true, "thinking_caps": caps })).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Debug, Deserialize)]
pub struct BatchPlansPayload {
    pub plans: Vec<Plan>,
    #[serde(default)]
    pub remove_ids: Vec<String>,
    #[serde(default)]
    pub sync_endpoint_credentials: bool,
    #[serde(default)]
    pub auto_assign_tiers: bool,
}

fn normalize_endpoint_url(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .trim_end_matches("/chat/completions")
        .trim_end_matches("/messages")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

pub async fn batch_upsert_plans(
    State(state): State<AppState>,
    Json(mut payload): Json<BatchPlansPayload>,
) -> Response {
    // Auto-fill linked TokenRhythm account managed API key when user leaves api_key blank
    if let Some(tr_secret) = state.tokenrhythm.managed_key_secret().await {
        let origin_lower = state.tokenrhythm.origin().to_ascii_lowercase();
        for p in &mut payload.plans {
            if p.api_key.trim().is_empty()
                && p.base_url
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with(&origin_lower)
            {
                p.api_key = tr_secret.clone();
            }
        }
    }
    match apply_batch_plans(&state.store, payload) {
        Ok((saved_count, removed_count, final_plans, cfg)) => {
            sync_bound_agents_with_plans(&state);
            spawn_effort_refresh(state.clone());
            Json(json!({
                "ok": true,
                "saved_count": saved_count,
                "removed_count": removed_count,
                "plans": final_plans,
                "routing_config": cfg,
            }))
            .into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub fn apply_batch_plans(
    store: &crate::store::Store,
    payload: BatchPlansPayload,
) -> anyhow::Result<(usize, usize, Vec<Plan>, RoutingConfig)> {
    let removed_count = payload.remove_ids.len();
    for rid in &payload.remove_ids {
        let _ = store.delete_plan(rid);
    }

    let mut existing = store.list_plans()?;

    let mut next_sort = existing
        .iter()
        .map(|p| p.sort_order)
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);

    let mut saved_plans: Vec<Plan> = Vec::with_capacity(payload.plans.len());
    let mut shared_key_by_base: Option<(String, String)> = None;

    for mut incoming in payload.plans {
        let norm_in = normalize_endpoint_url(&incoming.base_url);
        if !incoming.api_key.trim().is_empty() && shared_key_by_base.is_none() {
            shared_key_by_base = Some((norm_in.clone(), incoming.api_key.clone()));
        }

        if let Some(prev) = existing.iter_mut().find(|e| {
            e.id == incoming.id
                || (normalize_endpoint_url(&e.base_url) == norm_in
                    && e.protocol == incoming.protocol
                    && e.model_id.eq_ignore_ascii_case(&incoming.model_id))
        }) {
            incoming.id = prev.id.clone();
            incoming.sort_order = prev.sort_order;
            incoming.cooldown_until = prev.cooldown_until;
            incoming.last_latency_ms = prev.last_latency_ms;
            carry_limits(prev, &mut incoming);
            if incoming.api_key.trim().is_empty() {
                incoming.api_key = prev.api_key.clone();
            }
            if incoming.thinking_caps.supports_reasoning.is_none() {
                incoming.thinking_caps.supports_reasoning = prev.thinking_caps.supports_reasoning;
            }
            if incoming.thinking_caps.supports_effort.is_none() {
                incoming.thinking_caps.supports_effort = prev.thinking_caps.supports_effort;
            }
            if incoming.thinking_caps.supported_efforts.is_empty() {
                incoming.thinking_caps.supported_efforts =
                    prev.thinking_caps.supported_efforts.clone();
            }
            incoming.thinking_caps.learned_no_effort |= prev.thinking_caps.learned_no_effort;
            incoming.thinking_caps.learned_no_thinking_param |=
                prev.thinking_caps.learned_no_thinking_param;
            *prev = incoming.clone();
        } else {
            incoming.sort_order = next_sort;
            next_sort += 1;
            existing.push(incoming.clone());
        }

        store.upsert_plan(&incoming)?;
        saved_plans.push(incoming);
    }

    if payload.sync_endpoint_credentials {
        if let Some((target_base, new_key)) = shared_key_by_base {
            for p in &mut existing {
                if normalize_endpoint_url(&p.base_url) == target_base && p.api_key != new_key {
                    p.api_key = new_key.clone();
                    let _ = store.upsert_plan(p);
                }
            }
        }
    }

    let final_plans = store.list_plans()?;
    let valid_ids: std::collections::HashSet<&str> =
        final_plans.iter().map(|p| p.id.as_str()).collect();

    let mut cfg = store.get_routing_config()?;
    let mut cfg_changed = false;

    if cfg
        .pinned_plan_id
        .as_deref()
        .is_none_or(|id| !valid_ids.contains(id))
    {
        if let Some(first) = final_plans.iter().find(|p| p.enabled) {
            cfg.pinned_plan_id = Some(first.id.clone());
            cfg_changed = true;
        }
    }

    if payload.auto_assign_tiers && !saved_plans.is_empty() {
        let mut by_weight: Vec<&Plan> = saved_plans.iter().filter(|p| p.enabled).collect();
        by_weight.sort_by(|a, b| a.weight.total_cmp(&b.weight));
        if !by_weight.is_empty() {
            let n = by_weight.len();
            for (tier_idx, tier_name) in ["C0", "C1", "C2", "C3"].iter().enumerate() {
                let slot = cfg.tier_map.entry((*tier_name).to_string()).or_default();
                let is_empty_or_stale = slot
                    .primary_plan_id
                    .as_deref()
                    .is_none_or(|id| !valid_ids.contains(id));
                if is_empty_or_stale {
                    let pick_idx = if n == 1 {
                        0
                    } else {
                        (tier_idx * (n - 1) + 1) / 3
                    };
                    slot.primary_plan_id = Some(by_weight[pick_idx.min(n - 1)].id.clone());
                    cfg_changed = true;
                }
            }
        }
    }

    if cfg_changed {
        let _ = store.save_routing_config(&cfg);
    }

    Ok((saved_plans.len(), removed_count, final_plans, cfg))
}

#[derive(Debug, Deserialize)]
pub struct DiscoverModelsPayload {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
}

pub async fn discover_provider_models(
    State(state): State<AppState>,
    Json(payload): Json<DiscoverModelsPayload>,
) -> Response {
    let raw_base = payload
        .base_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/chat/completions")
        .trim_end_matches("/messages")
        .trim_end_matches('/');
    if raw_base.is_empty() {
        return err_str(StatusCode::BAD_REQUEST, "Base URL 不能为空".into());
    }

    let mut urls = Vec::with_capacity(2);
    if raw_base.ends_with("/models") {
        urls.push(raw_base.to_string());
    } else if raw_base.ends_with("/v1") || raw_base.ends_with("/v3") || raw_base.ends_with("/v4") {
        urls.push(format!("{raw_base}/models"));
    } else {
        urls.push(format!("{raw_base}/v1/models"));
        urls.push(format!("{raw_base}/models"));
    }

    let mut key_owned = payload.api_key.trim().to_string();
    if key_owned.is_empty()
        && raw_base
            .to_ascii_lowercase()
            .starts_with(&state.tokenrhythm.origin().to_ascii_lowercase())
    {
        if let Some(tr_secret) = state.tokenrhythm.managed_key_secret().await {
            key_owned = tr_secret;
        }
    }
    let key = key_owned.as_str();
    let mut last_error = String::new();

    for url in urls {
        let mut req = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10));
        if !key.is_empty() {
            req = req
                .header("authorization", format!("Bearer {key}"))
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<serde_json::Value>().await {
                    Ok(val) => {
                        let models = extract_model_ids_from_json(&val);
                        let model_capabilities = extract_model_capabilities_from_json(&val);
                        return Json(json!({
                            "ok": true,
                            "url": url,
                            "models": models,
                            "model_capabilities": model_capabilities
                        }))
                        .into_response();
                    }
                    Err(e) => {
                        last_error = format!("{url} 返回了非 JSON 响应: {e}");
                    }
                }
            }
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                let snippet: String = body.chars().take(160).collect();
                last_error = if snippet.is_empty() {
                    format!("{url} 返回 HTTP {status}")
                } else {
                    format!("{url} 返回 HTTP {status}: {snippet}")
                };
            }
            Err(e) => {
                last_error = format!("请求 {url} 失败: {e}");
            }
        }
    }

    err_str(
        StatusCode::BAD_GATEWAY,
        format!("无法从上游端点拉取模型列表（{last_error}），你也可以直接在下方手动输入模型 ID"),
    )
}

// ==================== TOKENRHYTHM ACCOUNT (OAUTH PKCE) ====================

pub async fn get_tokenrhythm_account(State(state): State<AppState>) -> Response {
    let view = state.tokenrhythm.snapshot().await;
    if matches!(
        view.status.as_str(),
        "signed_in" | "verifying" | "unverified"
    ) {
        let tr = state.tokenrhythm.clone();
        tokio::spawn(async move {
            let _ = tr.verify_and_sync(false).await;
        });
    }
    Json(view).into_response()
}

pub async fn start_tokenrhythm_login(State(state): State<AppState>) -> Response {
    match state.tokenrhythm.start_login().await {
        Ok(view) => Json(view).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn cancel_tokenrhythm_login(State(state): State<AppState>) -> Response {
    Json(state.tokenrhythm.cancel_login().await).into_response()
}

pub async fn refresh_tokenrhythm_account(State(state): State<AppState>) -> Response {
    match state.tokenrhythm.verify_and_sync(true).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => {
            let mut view = state.tokenrhythm.snapshot().await;
            view.error = Some(e.to_string());
            (StatusCode::BAD_GATEWAY, Json(view)).into_response()
        }
    }
}

pub async fn logout_tokenrhythm_account(State(state): State<AppState>) -> Response {
    Json(state.tokenrhythm.logout().await).into_response()
}

#[derive(Debug, Deserialize)]
pub struct OpenUrlPayload {
    pub url: String,
}

pub async fn open_external_url(Json(payload): Json<OpenUrlPayload>) -> Response {
    match crate::open_external_url(&payload.url) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

fn extract_model_capabilities_from_json(
    val: &serde_json::Value,
) -> std::collections::HashMap<String, crate::models::PlanThinkingCapabilities> {
    let mut out = std::collections::HashMap::new();
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| val.get("models").and_then(|v| v.as_array()))
        .or_else(|| val.as_array());
    let Some(items) = arr else {
        return out;
    };

    for item in items {
        let Some(id) = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let mut supports_reasoning = item
            .get("supports_reasoning")
            .or_else(|| item.get("supports_thinking"))
            .or_else(|| item.pointer("/capabilities/reasoning"))
            .and_then(|v| v.as_bool());

        let supported_params: Vec<String> = item
            .get("supported_parameters")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        if supports_reasoning.is_none()
            && supported_params.iter().any(|p| {
                matches!(
                    p.as_str(),
                    "reasoning" | "include_reasoning" | "reasoning_effort" | "thinking"
                )
            })
        {
            supports_reasoning = Some(true);
        }

        let supported_efforts: Vec<String> = item
            .get("reasoning_efforts")
            .or_else(|| item.get("supported_efforts"))
            .or_else(|| item.get("effort_levels"))
            .or_else(|| item.pointer("/capabilities/reasoning_efforts"))
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let mut supports_effort = item
            .get("supports_reasoning_effort")
            .or_else(|| item.get("supports_effort"))
            .or_else(|| item.pointer("/capabilities/reasoning_effort"))
            .and_then(|v| v.as_bool());

        if supports_effort.is_none()
            && (!supported_efforts.is_empty()
                || supported_params.iter().any(|p| p == "reasoning_effort"))
        {
            supports_effort = Some(true);
        }

        if supports_reasoning.is_some()
            || supports_effort.is_some()
            || !supported_efforts.is_empty()
        {
            out.insert(
                id.to_string(),
                crate::models::PlanThinkingCapabilities {
                    supports_reasoning,
                    supports_effort,
                    supported_efforts,
                    learned_no_effort: false,
                    learned_no_thinking_param: false,
                },
            );
        }
    }
    out
}

fn extract_model_ids_from_json(val: &serde_json::Value) -> Vec<String> {
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| val.get("models").and_then(|v| v.as_array()))
        .or_else(|| val.as_array());

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    if let Some(items) = arr {
        for item in items {
            let candidate = item
                .as_str()
                .or_else(|| item.get("id").and_then(|v| v.as_str()))
                .or_else(|| item.get("name").and_then(|v| v.as_str()));
            if let Some(raw_id) = candidate {
                let id = raw_id
                    .trim()
                    .strip_prefix("models/")
                    .unwrap_or(raw_id.trim());
                if !id.is_empty() && seen.insert(id.to_string()) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

// ==================== ROUTING CONFIG ====================

pub async fn get_routing_config(State(state): State<AppState>) -> Response {
    match state.store.get_routing_config() {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn put_routing_config(
    State(state): State<AppState>,
    Json(cfg): Json<RoutingConfig>,
) -> Response {
    match state.store.save_routing_config(&cfg) {
        Ok(()) => {
            sync_bound_agents_with_plans(&state);
            Json(cfg).into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Debug, Deserialize)]
pub struct PlaygroundPayload {
    pub query: String,
    #[serde(default)]
    pub prev_tier: Option<String>,
    #[serde(default)]
    pub history_user: Vec<String>,
    #[serde(default)]
    pub previous_answer: String,
    #[serde(default)]
    pub warm_cache: bool,
    #[serde(default)]
    pub cached_tokens: i64,
    #[serde(default)]
    pub context_tokens: usize,
    #[serde(default)]
    pub has_images: bool,
    #[serde(default)]
    pub cache_policy: Option<CachePolicy>,
    #[serde(default)]
    pub cache_margin: Option<f64>,
    #[serde(default)]
    pub intent_new_task_threshold: Option<f64>,
    #[serde(default)]
    pub intent_redo_threshold: Option<f64>,
}

fn build_playground_router_input(payload: &PlaygroundPayload) -> (RouterInput, Option<Tier>) {
    use crate::protocol::ir::{visible_router_text, CanonicalRole};
    use crate::semantic::opensquilla::canonicalize_text;

    let prev_tier = payload
        .prev_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(Tier::from_str_lossy);

    let cleaned_query = visible_router_text(CanonicalRole::User, &payload.query);
    let cleaned_history_all: Vec<String> = payload
        .history_user
        .iter()
        .map(|h| visible_router_text(CanonicalRole::User, h))
        .filter(|s| !s.is_empty())
        .collect();
    let all_prior_user_chars: usize = cleaned_history_all
        .iter()
        .map(|s| canonicalize_text(s).chars().count())
        .sum();
    let history_user = cleaned_history_all[cleaned_history_all.len().saturating_sub(4)..].to_vec();
    let previous_answer = visible_router_text(CanonicalRole::Assistant, &payload.previous_answer);

    let task_anchor: String = cleaned_history_all
        .first()
        .cloned()
        .unwrap_or_else(|| cleaned_query.clone())
        .chars()
        .take(512)
        .collect();

    let intent_context_tokens_est = if payload.context_tokens > 0 {
        Some(payload.context_tokens)
    } else {
        Some(
            (canonicalize_text(&cleaned_query).chars().count()
                + all_prior_user_chars
                + canonicalize_text(&previous_answer).chars().count())
                / 4,
        )
    };

    let input = RouterInput {
        current_request: cleaned_query,
        task_anchor,
        history_user,
        previous_answer,
        active_tier: prev_tier,
        route_history: prev_tier
            .map(|tier| {
                vec![crate::semantic::RouteHistoryEntry {
                    tier,
                    difficulty: tier.index() as f32,
                    margin: 0.4,
                }]
            })
            .unwrap_or_default(),
        context_tokens_est: payload.context_tokens,
        intent_context_tokens_est,
        has_images: payload.has_images,
        ..Default::default()
    };
    (input, prev_tier)
}

pub async fn run_playground(
    State(state): State<AppState>,
    Json(payload): Json<PlaygroundPayload>,
) -> Response {
    let mut cfg = match state.store.get_routing_config() {
        Ok(c) => c,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(p) = payload.cache_policy {
        cfg.cache_policy = p;
    }
    if let Some(m) = payload.cache_margin {
        cfg.cache_margin = m.clamp(0.0, 0.95);
    }
    if let Some(t) = payload.intent_new_task_threshold {
        cfg.intent_new_task_threshold = t.clamp(0.01, 0.95);
    }
    if let Some(t) = payload.intent_redo_threshold {
        cfg.intent_redo_threshold = t.clamp(0.10, 0.99);
    }
    cfg.active_mode = RoutingMode::Smart;
    cfg.shadow_mode = false;

    let (input, prev_tier) = build_playground_router_input(&payload);
    let prompt_tokens_est = (input.current_request.len() / 3).max(256);

    let verdict = state.semantic.route(&input, &cfg);
    let candidates =
        PlanPool::select_candidates(&state.store, "playground", &cfg, Some(verdict.final_tier))
            .unwrap_or_default();

    if candidates.is_empty() {
        return Json(json!({
            "verdict": verdict,
            "cache_gate": null,
            "warning": "尚未配置任何可用 Plan"
        }))
        .into_response();
    }

    let now = Utc::now().timestamp();
    let prev_plan = prev_tier.and_then(|t| {
        PlanPool::select_candidates(&state.store, "playground", &cfg, Some(t))
            .ok()
            .and_then(|c| c.into_iter().next())
    });
    let prev_affinity = prev_plan.as_ref().map(|p| SessionAffinity {
        session_key: "playground".into(),
        agent_id: "playground".into(),
        last_plan_id: p.id.clone(),
        last_tier: prev_tier.map(|t| t.as_str().to_string()),
        last_ts: if payload.warm_cache {
            now - 30
        } else {
            now - 99999
        },
        cached_tokens: if payload.warm_cache {
            payload.cached_tokens.max(2048)
        } else {
            0
        },
        cache_ttl_sec: p.cache_ttl_sec,
        task_anchor: String::new(),
        ..Default::default()
    });

    let gate = evaluate_cache_gate(
        &verdict,
        &candidates[0],
        prev_affinity.as_ref(),
        prev_plan.as_ref(),
        prompt_tokens_est,
        &cfg,
        now,
    );

    Json(json!({
        "verdict": verdict,
        "cache_gate": gate
    }))
    .into_response()
}

// ==================== ONNX ROUTING MODELS ====================

pub async fn get_routing_models(State(state): State<AppState>) -> Response {
    Json(state.onnx.overview()).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct DownloadModelsPayload {
    #[serde(default)]
    pub mirror: Option<String>,
}

pub async fn download_routing_models(
    State(state): State<AppState>,
    payload: Option<Json<DownloadModelsPayload>>,
) -> Response {
    if state.onnx.manager().is_downloading() {
        return err_str(StatusCode::CONFLICT, "模型下载正在进行中".into());
    }
    let mirror = payload.and_then(|Json(p)| p.mirror);
    let onnx = state.onnx.clone();
    let http = state.http.clone();
    tokio::spawn(async move {
        match onnx.manager().download_all(&http, mirror.as_deref()).await {
            Ok(()) => {
                if let Err(e) = onnx.reload() {
                    tracing::error!("ONNX models downloaded but failed to reload: {e}");
                } else {
                    tracing::info!(
                        "ONNX models downloaded and hot-reloaded -> {}",
                        onnx.active_engine_name()
                    );
                }
            }
            Err(e) => {
                tracing::error!("ONNX model download failed: {e}");
            }
        }
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true,
            "status": "downloading",
            "overview": state.onnx.overview()
        })),
    )
        .into_response()
}

pub async fn reload_routing_models(State(state): State<AppState>) -> Response {
    match state.onnx.reload() {
        Ok(engine) => Json(json!({
            "ok": true,
            "active_engine": engine,
            "overview": state.onnx.overview()
        }))
        .into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ==================== X-RAY LOGS & SSE STREAM ====================

#[derive(Debug, Deserialize)]
pub struct XrayQuery {
    pub agent: Option<String>,
    pub limit: Option<usize>,
}

pub async fn list_xray_logs(State(state): State<AppState>, Query(q): Query<XrayQuery>) -> Response {
    let limit = q.limit.unwrap_or(100).min(500);
    match state.store.list_xray_logs(q.agent.as_deref(), limit) {
        Ok(logs) => Json(logs).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn stream_xray_logs(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.xray_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(log) => serde_json::to_string(&log)
            .ok()
            .map(|data| Ok(Event::default().event("xray").data(data))),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Debug, Deserialize)]
pub struct FeedbackPayload {
    pub feedback: String,
}

pub async fn submit_xray_feedback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<FeedbackPayload>,
) -> Response {
    match state.store.set_xray_feedback(&id, &payload.feedback) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => err_str(StatusCode::NOT_FOUND, format!("log not found: {id}")),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn err_resp(code: StatusCode, err: anyhow::Error) -> Response {
    err_str(code, format!("{err:#}"))
}

fn err_str(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;
    use crate::models::{PlanKind, ProtocolKind};
    use crate::store::Store;

    #[test]
    fn batch_upsert_shares_api_key_deduplicates_and_auto_assigns_tiers() {
        let dir = test_tempdir();
        let store = Store::open(&dir.path().join("test.redb")).unwrap();

        let make = |id: &str, model: &str, w: f64| Plan {
            id: id.into(),
            name: format!("TokenRhythm · {model}"),
            vendor: "TokenRhythm".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "https://tokenrhythm.studio/v1".into(),
            api_key: "sk-shared-key-v1".into(),
            model_id: model.into(),
            kind: PlanKind::PayAsYouGo,
            weight: w,
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            cache_ttl_sec: 1800,
            enabled: true,
            sort_order: 0,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            thinking_policy: Default::default(),
            thinking_caps: Default::default(),
        };

        let (saved, removed, stored, cfg) = apply_batch_plans(
            &store,
            BatchPlansPayload {
                plans: vec![
                    make("tr-flash", "qwen3.7-flash", 0.08),
                    make("tr-ds-flash", "deepseek-v4-flash-0731", 0.14),
                    make("tr-ds-pro", "deepseek-v4-pro-0813", 0.36),
                    make("tr-kimi", "kimi-k3", 0.85),
                ],
                remove_ids: vec![],
                sync_endpoint_credentials: true,
                auto_assign_tiers: true,
            },
        )
        .unwrap();

        assert_eq!(saved, 4);
        assert_eq!(removed, 0);
        assert_eq!(stored.len(), 4);
        assert!(stored.iter().all(|p| p.api_key == "sk-shared-key-v1"));
        assert_eq!(
            cfg.tier_map["C0"].primary_plan_id.as_deref(),
            Some("tr-flash")
        );
        assert_eq!(
            cfg.tier_map["C1"].primary_plan_id.as_deref(),
            Some("tr-ds-flash")
        );
        assert_eq!(
            cfg.tier_map["C2"].primary_plan_id.as_deref(),
            Some("tr-ds-pro")
        );
        assert_eq!(
            cfg.tier_map["C3"].primary_plan_id.as_deref(),
            Some("tr-kimi")
        );

        // Second call with rotated API key on 1 model + sync_endpoint_credentials updates all 4 without duplicates!
        let mut rotated = make("tr-new-id", "qwen3.7-flash", 0.08);
        rotated.api_key = "sk-rotated-key-v2".into();
        let (_, _, stored2, _) = apply_batch_plans(
            &store,
            BatchPlansPayload {
                plans: vec![rotated],
                remove_ids: vec![],
                sync_endpoint_credentials: true,
                auto_assign_tiers: false,
            },
        )
        .unwrap();

        assert_eq!(stored2.len(), 4);
        assert!(stored2.iter().all(|p| p.api_key == "sk-rotated-key-v2"));
    }

    #[test]
    fn extracts_model_ids_from_openai_and_generic_payloads() {
        let oa = json!({
            "object": "list",
            "data": [
                { "id": "qwen3.7-flash", "object": "model" },
                { "id": "deepseek-v4-pro-0813", "object": "model" },
                { "id": "qwen3.7-flash", "object": "model" }
            ]
        });
        assert_eq!(
            extract_model_ids_from_json(&oa),
            vec!["qwen3.7-flash", "deepseek-v4-pro-0813"]
        );

        let cap_shape = json!({
            "data": [
                {
                    "id": "deepseek-v4.1-flash-1017",
                    "supports_reasoning": true
                },
                {
                    "id": "openrouter/model-x",
                    "supported_parameters": ["reasoning", "reasoning_effort"],
                    "reasoning_efforts": ["low", "medium", "high"]
                }
            ]
        });
        let caps = extract_model_capabilities_from_json(&cap_shape);
        assert_eq!(
            caps["deepseek-v4.1-flash-1017"].supports_reasoning,
            Some(true)
        );
        assert_eq!(caps["deepseek-v4.1-flash-1017"].supports_effort, None);
        assert_eq!(caps["openrouter/model-x"].supports_reasoning, Some(true));
        assert_eq!(caps["openrouter/model-x"].supports_effort, Some(true));
        assert_eq!(
            caps["openrouter/model-x"].supported_efforts,
            vec!["low", "medium", "high"]
        );
    }

    #[test]
    fn playground_matches_opensquilla_multiturn_continue_redo_new_task() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let models_dir = root.join("assets/models");
        if !models_dir.join("runtime").exists() {
            return;
        }
        let (router, _) = crate::semantic::SemanticRouter::with_onnx_models(models_dir);
        assert_eq!(router.active_classifier_name(), "opensquilla_dual_head");
        let cfg = RoutingConfig::default();

        // 1. Cold-start WorkBuddy XML packet -> stripped to "你是什么模型" -> C0 new_task
        let (in_cold, _) = build_playground_router_input(&PlaygroundPayload {
            query: "<system-reminder data-role=\"user-context\">workspace info</system-reminder><user_query>你是什么模型</user_query>".into(),
            prev_tier: None,
            history_user: vec![],
            previous_answer: String::new(),
            warm_cache: false,
            cached_tokens: 0,
            context_tokens: 0,
            has_images: false,
            cache_policy: None,
            cache_margin: None,
            intent_new_task_threshold: None,
            intent_redo_threshold: None,
        });
        let v_cold = router.route(&in_cold, &cfg);
        assert_eq!(v_cold.intent, crate::semantic::Intent::NewTask);
        assert_eq!(v_cold.final_tier, Tier::C0);
        assert!(v_cold.tier_classified);

        // 2. Multi-turn continue -> keeps C1 and skips Tier Head
        let (in_cont, _) = build_playground_router_input(&PlaygroundPayload {
            query: "继续把淘汰逻辑补完整".into(),
            prev_tier: Some("C1".into()),
            history_user: vec!["请用 Rust 写一个 LRU 缓存的基本结构".into()],
            previous_answer: "好的，下面给出基于 HashMap 和双向链表索引的 Rust LRU 缓存核心结构体定义：\n```rust\nstruct LruCache<K, V> { cap: usize, map: HashMap<K, usize> }\n```\n接下来我可以继续补充 get/put 和淘汰逻辑。".into(),
            warm_cache: false,
            cached_tokens: 0,
            context_tokens: 0,
            has_images: false,
            cache_policy: None,
            cache_margin: None,
            intent_new_task_threshold: None,
            intent_redo_threshold: None,
        });
        let v_cont = router.route(&in_cont, &cfg);
        assert_eq!(v_cont.intent, crate::semantic::Intent::Continue);
        assert_eq!(v_cont.final_tier, Tier::C1);
        assert!(!v_cont.tier_classified);

        // 3. Multi-turn redo -> upgrades C1 -> C2 and skips Tier Head
        let (in_redo, _) = build_playground_router_input(&PlaygroundPayload {
            query: "不对，完全漏了 Upgrade 和 Connection 头，重新写一遍".into(),
            prev_tier: Some("C1".into()),
            history_user: vec!["帮我写一个 Nginx 反向代理配置，支持 WebSocket".into()],
            previous_answer: "可以在 location 里加上 proxy_pass http://127.0.0.1:8080; 即可。"
                .into(),
            warm_cache: false,
            cached_tokens: 0,
            context_tokens: 0,
            has_images: false,
            cache_policy: None,
            cache_margin: None,
            intent_new_task_threshold: None,
            intent_redo_threshold: None,
        });
        let v_redo = router.route(&in_redo, &cfg);
        assert_eq!(v_redo.intent, crate::semantic::Intent::Redo);
        assert_eq!(v_redo.final_tier, Tier::C2);
        assert!(!v_redo.tier_classified);

        // 4. Multi-turn new_task -> switches C0 -> C2 via Tier Head
        let (in_new, _) = build_playground_router_input(&PlaygroundPayload {
            query: "换个任务，请帮我设计一个支持多租户隔离的 SaaS 权限与分布式限流架构".into(),
            prev_tier: Some("C0".into()),
            history_user: vec!["你是什么模型".into()],
            previous_answer: "我是轻量助手模型，有什么可以帮你？".into(),
            warm_cache: false,
            cached_tokens: 0,
            context_tokens: 0,
            has_images: false,
            cache_policy: None,
            cache_margin: None,
            intent_new_task_threshold: None,
            intent_redo_threshold: None,
        });
        let v_new = router.route(&in_new, &cfg);
        assert_eq!(v_new.intent, crate::semantic::Intent::NewTask);
        assert_eq!(v_new.final_tier, Tier::C2);
        assert!(v_new.tier_classified);

        // 5. Tuned redo threshold (0.85) prevents symptom answers ("彻底卡死不恢复") from false redo
        let (in_symptom, _) = build_playground_router_input(&PlaygroundPayload {
            query: "彻底卡死不恢复".into(),
            prev_tier: Some("C1".into()),
            history_user: vec!["并发死锁排查怎么处理，好难啊".into()],
            previous_answer:
                "大部分号称死锁的 bug 其实不是死锁。先分清是哪一类：是偶发慢、还是彻底卡死不恢复？"
                    .into(),
            warm_cache: false,
            cached_tokens: 0,
            context_tokens: 0,
            has_images: false,
            cache_policy: None,
            cache_margin: None,
            intent_new_task_threshold: None,
            intent_redo_threshold: None,
        });
        let v_sym = router.route(&in_symptom, &cfg);
        assert_eq!(v_sym.intent, crate::semantic::Intent::Continue);
        assert_eq!(v_sym.final_tier, Tier::C1);
    }
}
