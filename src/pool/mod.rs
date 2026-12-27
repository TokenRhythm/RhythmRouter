use crate::models::{
    Plan, PlanLimits, PlanThinkingCapabilities, ProtocolKind, RoutingConfig, RoutingMode, Tier,
};
use crate::store::Store;
use anyhow::Result;
use chrono::Utc;
use futures::StreamExt;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct PlanPool;

impl PlanPool {
    /// Selects ordered upstream candidate plans for an agent request.
    /// Per-agent override takes highest priority, followed by global RoutingMode.
    pub fn select_candidates(
        store: &Store,
        agent_id: &str,
        cfg: &RoutingConfig,
        target_tier: Option<Tier>,
    ) -> Result<Vec<Plan>> {
        let all_plans = store.list_plans()?;
        let enabled: Vec<Plan> = all_plans.into_iter().filter(|p| p.enabled).collect();
        if enabled.is_empty() {
            return Ok(Vec::new());
        }

        let now = Utc::now().timestamp();
        let find_by_id = |id: &str| enabled.iter().find(|p| p.id == id).cloned();

        // 1. Per-agent explicit plan lock (skipped if agent explicitly enabled smart_routing)
        if let Some(binding) = store.get_agent_binding(agent_id)? {
            if !binding.follow_global && binding.smart_routing != Some(true) {
                if let Some(override_id) = &binding.override_plan_id {
                    if let Some(p) = find_by_id(override_id) {
                        return Ok(vec![p]);
                    }
                }
            }
        }

        // 2. Global mode
        match cfg.active_mode {
            RoutingMode::Pinned => {
                if let Some(id) = &cfg.pinned_plan_id {
                    if let Some(p) = find_by_id(id) {
                        return Ok(vec![p]);
                    }
                }
                Ok(vec![enabled[0].clone()])
            }
            RoutingMode::Failover => Ok(order_healthy_first(enabled, now)),
            RoutingMode::Smart => {
                if cfg.shadow_mode {
                    // Shadow mode forwards to primary/pinned plan while recording simulated verdict.
                    if let Some(id) = &cfg.pinned_plan_id {
                        if let Some(p) = find_by_id(id) {
                            return Ok(vec![p]);
                        }
                    }
                    return Ok(order_healthy_first(enabled, now));
                }

                let mut chosen = Vec::new();
                if let Some(tier) = target_tier {
                    if let Some(slot) = cfg.tier_map.get(tier.as_str()) {
                        if let Some(id) = &slot.primary_plan_id {
                            if let Some(p) = find_by_id(id) {
                                chosen.push(p);
                            }
                        }
                        if let Some(id) = &slot.fallback_plan_id {
                            if let Some(p) = find_by_id(id) {
                                if !chosen.iter().any(|x| x.id == p.id) {
                                    chosen.push(p);
                                }
                            }
                        }
                    }
                }
                // Append remaining enabled plans as last-resort failover.
                for p in enabled {
                    if !chosen.iter().any(|x| x.id == p.id) {
                        chosen.push(p);
                    }
                }
                Ok(order_healthy_first(chosen, now))
            }
        }
    }

    pub fn mark_cooldown(store: &Store, plan_id: &str, seconds: i64) {
        let until = Utc::now().timestamp() + seconds;
        let _ = store.set_plan_cooldown(plan_id, Some(until));
    }

    pub async fn test_connectivity(
        client: &reqwest::Client,
        store: &Store,
        plan: &Plan,
    ) -> Result<i64> {
        let start = Instant::now();
        let base = plan.base_url.trim_end_matches('/');
        let url = match plan.protocol {
            ProtocolKind::Anthropic => {
                if base.ends_with("/messages") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/messages")
                } else {
                    format!("{base}/v1/messages")
                }
            }
            ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => {
                if base.ends_with("/models") {
                    base.to_string()
                } else {
                    format!("{base}/models")
                }
            }
        };

        let mut req = match plan.protocol {
            ProtocolKind::Anthropic => {
                let mut r = client
                    .post(&url)
                    .header("x-api-key", &plan.api_key)
                    .header("anthropic-version", "2023-06-01");
                if !base.contains("api.anthropic.com") {
                    r = r.header("authorization", format!("Bearer {}", plan.api_key));
                }
                r.json(&serde_json::json!({
                    "model": plan.model_id,
                    "max_tokens": 1,
                    "messages": [{"role": "user", "content": "hi"}]
                }))
            }
            _ => client
                .get(&url)
                .header("authorization", format!("Bearer {}", plan.api_key)),
        };

        req = req.timeout(std::time::Duration::from_secs(10));
        let resp = req.send().await?;
        let ms = start.elapsed().as_millis() as i64;
        let status = resp.status();
        if status.is_success() || status.as_u16() == 400 {
            let _ = store.set_plan_latency(&plan.id, ms);
            let _ = store.set_plan_cooldown(&plan.id, None);
            Ok(ms)
        } else {
            let body = resp.text().await.unwrap_or_default();
            let snippet: String = body.chars().take(180).collect();
            if snippet.is_empty() {
                anyhow::bail!("upstream {} returned HTTP {}", url, status)
            } else {
                anyhow::bail!("upstream {} returned HTTP {}: {}", url, status, snippet)
            }
        }
    }

    /// Actively probes which `reasoning_effort` levels (`low` … `xhigh`, `max`) a plan's
    /// upstream model actually accepts by sending tiny parallel requests, then persists the
    /// verified `PlanThinkingCapabilities` into `store`.
    /// Transient errors (429 / 5xx / timeout / auth) leave existing capabilities intact rather
    /// than falsely marking `supports_effort = false`.
    pub async fn probe_thinking_capabilities(
        client: &reqwest::Client,
        store: &Store,
        plan: &Plan,
    ) -> Result<PlanThinkingCapabilities> {
        let mut caps = store
            .get_plan(&plan.id)
            .ok()
            .flatten()
            .map(|p| p.thinking_caps)
            .unwrap_or_else(|| plan.thinking_caps.clone());

        if plan.api_key.trim().is_empty() || plan.base_url.trim().is_empty() {
            return Ok(caps);
        }

        const CANDIDATE_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
        let base = plan.base_url.trim().trim_end_matches('/');
        let api_key = plan.api_key.trim();

        let (url, is_anthropic) = match plan.protocol {
            ProtocolKind::Anthropic => {
                let u = if base.ends_with("/messages") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/messages")
                } else {
                    format!("{base}/v1/messages")
                };
                (u, true)
            }
            _ => {
                let u = if base.ends_with("/chat/completions") {
                    base.to_string()
                } else {
                    format!("{base}/chat/completions")
                };
                (u, false)
            }
        };

        let futures = CANDIDATE_LEVELS.iter().map(|&level| {
            let client = client.clone();
            let url = url.clone();
            let model_id = plan.model_id.clone();
            let api_key = api_key.to_string();
            let is_official_anthropic = base.to_ascii_lowercase().contains("api.anthropic.com");
            async move {
                let mut req = client.post(&url).timeout(Duration::from_secs(12));
                if is_anthropic {
                    req = req
                        .header("x-api-key", &api_key)
                        .header("anthropic-version", "2023-06-01");
                    if !is_official_anthropic {
                        req = req.header("authorization", format!("Bearer {api_key}"));
                    }
                    req = req.json(&json!({
                        "model": model_id,
                        "max_tokens": 32,
                        "messages": [{"role": "user", "content": "1+1=?"}],
                        "thinking": { "type": "adaptive" },
                        "output_config": { "effort": level }
                    }));
                } else {
                    req = req
                        .header("authorization", format!("Bearer {api_key}"))
                        .json(&json!({
                            "model": model_id,
                            "max_tokens": 16,
                            "messages": [{"role": "user", "content": "1+1=?"}],
                            "reasoning_effort": level,
                            "stream": false
                        }));
                }

                match req.send().await {
                    Ok(resp) => {
                        let status = resp.status().as_u16();
                        let body_text = resp.text().await.unwrap_or_default();
                        if (200..300).contains(&status) {
                            let saw_reasoning = serde_json::from_str::<Value>(&body_text)
                                .ok()
                                .is_some_and(|v| response_shows_reasoning(&v, is_anthropic));
                            (level, ProbeOutcome::Accepted { saw_reasoning })
                        } else if status == 400 || status == 422 {
                            (level, ProbeOutcome::RejectedParam)
                        } else {
                            (level, ProbeOutcome::Inconclusive)
                        }
                    }
                    Err(_) => (level, ProbeOutcome::Inconclusive),
                }
            }
        });

        let outcomes = futures::future::join_all(futures).await;
        let mut accepted: Vec<String> = Vec::new();
        let mut rejected_400 = 0usize;
        let mut saw_reasoning = false;

        for (level, outcome) in outcomes {
            match outcome {
                ProbeOutcome::Accepted {
                    saw_reasoning: has_r,
                } => {
                    accepted.push(level.to_string());
                    saw_reasoning |= has_r;
                }
                ProbeOutcome::RejectedParam => {
                    rejected_400 += 1;
                }
                ProbeOutcome::Inconclusive => {}
            }
        }

        let mut changed = false;
        if !accepted.is_empty() {
            caps.supports_effort = Some(true);
            caps.supported_efforts = accepted;
            caps.learned_no_effort = false;
            if saw_reasoning || is_anthropic {
                caps.supports_reasoning = Some(true);
            }
            changed = true;
        } else if rejected_400 >= 2 {
            // Verify with a plain baseline request (no thinking/effort params).
            // Only mark `supports_effort = false` if the baseline succeeds (2xx); otherwise
            // the 400 was caused by client-fingerprint/policy/auth rejection (e.g. relays
            // restricting non-Claude-Code clients) and must stay inconclusive.
            let is_official_anthropic = base.to_ascii_lowercase().contains("api.anthropic.com");
            let mut base_req = client.post(&url).timeout(Duration::from_secs(12));
            if is_anthropic {
                base_req = base_req
                    .header("x-api-key", api_key)
                    .header("anthropic-version", "2023-06-01");
                if !is_official_anthropic {
                    base_req = base_req.header("authorization", format!("Bearer {api_key}"));
                }
                base_req = base_req.json(&json!({
                    "model": plan.model_id,
                    "max_tokens": 16,
                    "messages": [{"role": "user", "content": "1+1=?"}]
                }));
            } else {
                base_req = base_req
                    .header("authorization", format!("Bearer {api_key}"))
                    .json(&json!({
                        "model": plan.model_id,
                        "max_tokens": 16,
                        "messages": [{"role": "user", "content": "1+1=?"}],
                        "stream": false
                    }));
            }
            let baseline_ok = matches!(base_req.send().await, Ok(r) if r.status().is_success());
            if baseline_ok {
                caps.supports_effort = Some(false);
                caps.supported_efforts.clear();
                caps.learned_no_effort = true;
                changed = true;
            } else {
                tracing::info!(
                    plan = %plan.id,
                    model = %plan.model_id,
                    "effort probe got 400 but baseline request also failed; keeping capability unknown"
                );
            }
        }

        if changed {
            if let Ok(Some(mut fresh)) = store.get_plan(&plan.id) {
                fresh.thinking_caps = caps.clone();
                let _ = store.upsert_plan(&fresh);
            }
            tracing::info!(
                plan = %plan.id,
                model = %plan.model_id,
                supports_effort = ?caps.supports_effort,
                supported_efforts = ?caps.supported_efforts,
                "probed model reasoning_effort capabilities"
            );
        }

        Ok(caps)
    }

    /// Probes (bounded concurrency) any enabled plans whose `supports_effort` capability has not
    /// yet been verified. Returns `true` if at least one plan was probed.
    pub async fn probe_unprobed_plans(
        client: &reqwest::Client,
        store: &Store,
        plans: Vec<Plan>,
    ) -> bool {
        let targets: Vec<Plan> = plans
            .into_iter()
            .filter(|p| {
                p.enabled
                    && !p.api_key.trim().is_empty()
                    && !p.base_url.trim().is_empty()
                    && p.thinking_caps.supports_effort.is_none()
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        tracing::info!(
            count = targets.len(),
            "starting background reasoning_effort capability probe for unprobed models"
        );
        futures::stream::iter(targets)
            .map(|plan| async move {
                let _ = PlanPool::probe_thinking_capabilities(client, store, &plan).await;
            })
            .buffer_unordered(2)
            .collect::<Vec<()>>()
            .await;
        true
    }

    /// Applies what TokenRhythm's public model catalog publishes (token limits, effort levels) to
    /// every plan served by that origin. The catalog is authoritative for effort levels: probing is
    /// unreliable there because some models accept any `reasoning_effort` without honouring it.
    pub async fn refresh_official_models(
        client: &reqwest::Client,
        store: &Store,
        origin: &str,
    ) -> Result<OfficialRefresh> {
        let mut out = OfficialRefresh::default();
        let origin = origin.trim().trim_end_matches('/').to_ascii_lowercase();
        let on_origin = |p: &Plan| {
            p.base_url
                .trim()
                .to_ascii_lowercase()
                .strip_prefix(&origin)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let plans: Vec<Plan> = store.list_plans()?.into_iter().filter(on_origin).collect();
        if plans.is_empty() {
            return Ok(out);
        }

        let catalog: Value = client
            .get(format!("{origin}/api/models"))
            .timeout(Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let models = parse_official_models(&catalog);

        for plan in plans {
            // Re-read: the plan may have been edited while the catalog was loading.
            let Some(mut fresh) = store.get_plan(&plan.id)? else {
                continue;
            };
            if !on_origin(&fresh) {
                continue;
            }
            let Some(official) = models.get(&fresh.model_id.trim().to_ascii_lowercase()) else {
                continue;
            };
            let mut changed = false;
            if fresh.limits != official.limits {
                fresh.limits = official.limits;
                changed = true;
            }
            if fresh.protocol == ProtocolKind::OpenAiChat && !official.efforts.is_empty() {
                out.covered.push(fresh.id.clone());
                let caps = &mut fresh.thinking_caps;
                if caps.supports_effort != Some(true) || caps.supported_efforts != official.efforts
                {
                    caps.supports_reasoning = Some(true);
                    caps.supports_effort = Some(true);
                    caps.supported_efforts = official.efforts.clone();
                    caps.learned_no_effort = false;
                    changed = true;
                }
            }
            if changed {
                store.upsert_plan(&fresh)?;
                out.changed = true;
                tracing::info!(plan = %fresh.id, model = %fresh.model_id, ?official, "applied official model metadata");
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Default)]
pub struct OfficialRefresh {
    /// Plans whose effort levels come from the official catalog (and therefore need no probing).
    pub covered: Vec<String>,
    /// Whether any stored plan was updated.
    pub changed: bool,
}

#[derive(Debug)]
struct OfficialModel {
    limits: PlanLimits,
    /// Empty when the catalog lists no levels.
    efforts: Vec<String>,
}

/// Maps lowercase model id -> published metadata.
fn parse_official_models(catalog: &Value) -> std::collections::HashMap<String, OfficialModel> {
    let mut out = std::collections::HashMap::new();
    for item in catalog["data"].as_array().into_iter().flatten() {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let efforts: Vec<String> = item["reasoningSupportedEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| {
                matches!(
                    e.as_str(),
                    "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                )
            })
            .collect();
        let limit = |key: &str| item[key].as_u64().filter(|&n| n > 0);
        let limits = PlanLimits {
            context_window: limit("contextWindow"),
            max_output_tokens: limit("maxOutputTokens"),
        };
        out.insert(
            id.trim().to_ascii_lowercase(),
            OfficialModel { limits, efforts },
        );
    }
    out
}

enum ProbeOutcome {
    Accepted { saw_reasoning: bool },
    RejectedParam,
    Inconclusive,
}

fn response_shows_reasoning(val: &Value, is_anthropic: bool) -> bool {
    if is_anthropic {
        return val
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("thinking"))
            });
    }
    let has_msg_reasoning = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .is_some_and(|m| {
            m.get("reasoning_content")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || m.get("reasoning")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        });
    let has_usage_reasoning = val
        .get("usage")
        .and_then(|u| u.get("completion_tokens_details"))
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_i64)
        .is_some_and(|n| n > 0);
    has_msg_reasoning || has_usage_reasoning
}

fn order_healthy_first(plans: Vec<Plan>, now: i64) -> Vec<Plan> {
    let mut healthy = Vec::new();
    let mut resting = Vec::new();
    for p in plans {
        if p.cooldown_until.is_some_and(|until| until > now) {
            resting.push(p);
        } else {
            healthy.push(p);
        }
    }
    healthy.extend(resting);
    healthy
}
