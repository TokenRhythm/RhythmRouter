use crate::models::{
    CachePolicy, PersistedRouteEntry, PersistedUsage, Plan, RoutingConfig, SessionAffinity, Tier,
};
use crate::protocol::ir::{CanonicalRequest, CanonicalRole, CanonicalUsage, ContentBlock};
use crate::semantic::{guards, opensquilla::canonicalize_text, Intent, RouteVerdict, RouterInput};
use crate::store::Store;
use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const CACHE_WORTH_MIN_TOKENS: i64 = 4096;
pub const ROUTE_HISTORY_WINDOW_SEC: i64 = 30 * 60;
pub const ROUTE_HISTORY_MAX_ENTRIES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheAction {
    FirstTurn,
    SameTierReuse,
    ToolLoopSticky,
    ExplicitOverride,
    PolicyOffSwitch,
    UpgradeAllow,
    ColdSwitch,
    CacheStayConservative,
    CacheStayEconomic,
    EconomicDowngrade,
}

impl CacheAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FirstTurn => "first_turn",
            Self::SameTierReuse => "same_tier_reuse",
            Self::ToolLoopSticky => "tool_loop_sticky",
            Self::ExplicitOverride => "explicit_override",
            Self::PolicyOffSwitch => "policy_off_switch",
            Self::UpgradeAllow => "upgrade_allow",
            Self::ColdSwitch => "cold_switch",
            Self::CacheStayConservative => "cache_stay_conservative",
            Self::CacheStayEconomic => "cache_stay_economic",
            Self::EconomicDowngrade => "economic_downgrade",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheGateResult {
    pub final_tier: Tier,
    pub selected_plan: Plan,
    pub action: CacheAction,
    pub cost_stay: f64,
    pub cost_switch: f64,
    pub cached_tokens: i64,
    pub ttl_remaining_sec: i64,
    pub crossed_provider: bool,
    pub reason: String,
}

/// Extracts an OpenSquilla-compatible `RouterInput` from a `CanonicalRequest` + persisted session affinity.
pub fn build_router_input(req: &CanonicalRequest, prev: Option<&SessionAffinity>) -> RouterInput {
    let current_request = req.latest_user_query();

    // Collect user messages for task_anchor and history_user (last 4 prior turns),
    // and bind `previous_answer` strictly between the preceding user turn and current user turn
    // without arbitrary char truncation (preserving tail tokens for 1:1 truncation & clarify regex).
    let last_user_text_msg_idx = req
        .messages
        .iter()
        .rposition(|m| m.role == CanonicalRole::User && !m.visible_text().is_empty());

    let mut user_texts: Vec<String> = Vec::new();
    let mut previous_answer = String::new();
    for (idx, m) in req.messages.iter().enumerate() {
        match m.role {
            CanonicalRole::User => {
                let clean = m.visible_text();
                if !clean.is_empty() {
                    if last_user_text_msg_idx.is_some_and(|last_idx| idx < last_idx) {
                        // Starting a prior user turn resets any older assistant answer
                        // so interrupted user turns without a reply see `[EMPTY]`.
                        previous_answer.clear();
                    }
                    user_texts.push(clean);
                }
            }
            CanonicalRole::Assistant => {
                if last_user_text_msg_idx.is_none_or(|last_idx| idx < last_idx) {
                    let clean = m.visible_text();
                    if !clean.is_empty() {
                        previous_answer = clean;
                    }
                }
            }
            CanonicalRole::Tool => {}
        }
    }

    let task_anchor = prev
        .map(|p| p.task_anchor.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| user_texts.first().cloned())
        .unwrap_or_default()
        .chars()
        .take(512)
        .collect();

    let (history_user, all_prior_user_chars) = if user_texts.len() > 1 {
        let prior = &user_texts[..user_texts.len() - 1];
        let total_chars: usize = prior
            .iter()
            .map(|s| canonicalize_text(s).chars().count())
            .sum();
        (prior[prior.len().saturating_sub(4)..].to_vec(), total_chars)
    } else {
        (Vec::new(), 0usize)
    };

    // Count consecutive trailing tool_result error steps (grouped per assistant->tool step,
    // not per parallel tool message, and without matching arbitrary words inside large tool outputs).
    let recent_tool_errors = count_consecutive_tool_error_steps(&req.messages);

    let now = Utc::now().timestamp();
    let cutoff = now - ROUTE_HISTORY_WINDOW_SEC;
    let context_tokens_est = estimate_context_tokens(req);
    let active_tier = prev
        .and_then(|p| p.last_tier.as_deref())
        .and_then(Tier::from_str_lossy);

    // Match OpenSquilla `model_router_state.py`: last 5 admitted routes within 30 minutes
    let route_history = if let Some(p) = prev {
        if !p.route_history.is_empty() {
            let recent: Vec<crate::semantic::RouteHistoryEntry> = p
                .route_history
                .iter()
                .filter(|e| e.ts >= cutoff)
                .filter_map(|e| {
                    Tier::from_str_lossy(&e.tier).map(|tier| crate::semantic::RouteHistoryEntry {
                        tier,
                        difficulty: e.difficulty,
                        margin: e.margin,
                    })
                })
                .collect();
            recent[recent.len().saturating_sub(ROUTE_HISTORY_MAX_ENTRIES)..].to_vec()
        } else if p.last_ts >= cutoff {
            active_tier
                .map(|tier| {
                    vec![crate::semantic::RouteHistoryEntry {
                        tier,
                        difficulty: 0.0,
                        margin: 0.0,
                    }]
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    // Match OpenSquilla `canonical_previous_usage`: all-or-nothing usage bundle
    // (never pass `{input_tokens: 0, cached_tokens: >0}` which skews cache hit ratio to 1.0).
    let previous_usage = if let Some(p) = prev {
        let u = &p.last_usage;
        if u.input_tokens > 0 || u.output_tokens > 0 {
            crate::semantic::PreviousUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                reasoning_tokens: u.reasoning_tokens,
                cached_tokens: u.cached_tokens,
                duration_ms: u.duration_ms,
            }
        } else {
            crate::semantic::PreviousUsage::default()
        }
    } else {
        crate::semantic::PreviousUsage::default()
    };

    // Match OpenSquilla `prepare_model_router_metadata`:
    // `(len(current_request) + router_model_history_user_chars + len(previous_answer)) // 4`
    let intent_context_tokens_est = Some(
        (canonicalize_text(&current_request).chars().count()
            + all_prior_user_chars
            + canonicalize_text(&previous_answer).chars().count())
            / 4,
    );

    let is_auxiliary_title_request =
        crate::semantic::fastpath::is_auxiliary_title_prompt(&req.system, &current_request);

    RouterInput {
        current_request,
        task_anchor,
        history_user,
        previous_answer,
        previous_usage,
        route_history,
        active_tier,
        context_tokens_est,
        intent_context_tokens_est,
        has_images: req.has_images(),
        is_tool_result_turn: req.is_tool_result_turn(),
        recent_tool_errors,
        is_auxiliary_title_request,
    }
}

fn is_tool_result_error(is_error: bool, content: &str) -> bool {
    if is_error {
        return true;
    }
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Structured JSON tool results (e.g. web_search JSON payloads) are checked by explicit
    // error fields only, never by substring search across snippets or document text.
    if trimmed.starts_with('{') {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(trimmed)
        {
            if map.get("ok") == Some(&serde_json::Value::Bool(false))
                || map.get("is_error") == Some(&serde_json::Value::Bool(true))
                || map.get("isError") == Some(&serde_json::Value::Bool(true))
            {
                return true;
            }
            if matches!(
                map.get("status").and_then(serde_json::Value::as_str),
                Some("error" | "failed")
            ) {
                return true;
            }
            if let Some(err) = map.get("error") {
                return match err {
                    serde_json::Value::Null => false,
                    serde_json::Value::Bool(b) => *b,
                    serde_json::Value::String(s) => !s.trim().is_empty(),
                    _ => true,
                };
            }
            return false;
        }
    }
    // For plain-text tool output, inspect only the leading prefix (never arbitrary occurrences
    // of "failed" or "error:" buried inside 20KB of fetched web pages or source code).
    let head: String = trimmed
        .chars()
        .take(200)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("error:")
        || head.starts_with("tool error")
        || head.starts_with("fatal:")
        || head.starts_with("panic:")
        || head.starts_with("traceback (most recent call last)")
        || head.starts_with("command failed")
        || head.starts_with("execution failed")
        || head.starts_with("errno ")
    {
        return true;
    }
    if let Some(rest) = head.strip_prefix("exit code ") {
        if let Some(code_str) = rest.split(|c: char| !c.is_ascii_digit()).next() {
            if let Ok(code) = code_str.parse::<i32>() {
                return code != 0;
            }
        }
    }
    false
}

fn is_synthetic_empty_user_msg(m: &crate::protocol::ir::CanonicalMessage) -> bool {
    if m.role != CanonicalRole::User {
        return false;
    }
    if m.blocks
        .iter()
        .any(|b| !matches!(b, ContentBlock::Text { .. }))
    {
        return false;
    }
    m.visible_text().is_empty()
}

/// Counts consecutive trailing tool-execution steps where every tool call in the step failed.
/// Parallel tool results in a single step count as at most 1 step, and a step with any
/// successful tool result terminates the consecutive-error streak.
fn count_consecutive_tool_error_steps(messages: &[crate::protocol::ir::CanonicalMessage]) -> u8 {
    let mut error_steps: u8 = 0;
    let mut in_step = false;
    let mut step_has_error = false;
    let mut step_has_success = false;

    for m in messages.iter().rev() {
        let mut saw_tool_result = false;
        for b in &m.blocks {
            if let ContentBlock::ToolResult {
                is_error, content, ..
            } = b
            {
                saw_tool_result = true;
                if is_tool_result_error(*is_error, content) {
                    step_has_error = true;
                } else {
                    step_has_success = true;
                }
            }
        }
        if saw_tool_result {
            in_step = true;
            continue;
        }
        if is_synthetic_empty_user_msg(m) {
            continue;
        }
        if m.role == CanonicalRole::Assistant {
            if in_step {
                if step_has_error && !step_has_success {
                    error_steps = error_steps.saturating_add(1);
                } else {
                    break;
                }
                in_step = false;
                step_has_error = false;
                step_has_success = false;
            }
            continue;
        }
        if m.role == CanonicalRole::User {
            break;
        }
    }
    if in_step && step_has_error && !step_has_success {
        error_steps = error_steps.saturating_add(1);
    }
    error_steps
}

pub fn estimate_context_tokens(req: &CanonicalRequest) -> usize {
    let mut chars: usize = req.system.iter().map(|s| s.len()).sum();
    for m in &req.messages {
        for b in &m.blocks {
            chars += match b {
                ContentBlock::Text { text } => text.len(),
                ContentBlock::Thinking { thinking, .. } => thinking.len(),
                ContentBlock::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
                ContentBlock::ToolResult { content, .. } => content.len(),
                ContentBlock::Image { .. } => 2000,
            };
        }
    }
    chars / 3
}

/// Core Cache-Aware decision gate combining OpenSquilla `anti_downgrade` and Magpie `stayCost` vs `switchCost`.
pub fn evaluate_cache_gate(
    verdict: &RouteVerdict,
    candidate_plan: &Plan,
    prev_affinity: Option<&SessionAffinity>,
    prev_plan: Option<&Plan>,
    new_tokens_est: usize,
    cfg: &RoutingConfig,
    now: i64,
) -> CacheGateResult {
    let Some(prev) = prev_affinity else {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::FirstTurn,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: 0,
            ttl_remaining_sec: 0,
            crossed_provider: false,
            reason: format!(
                "会话首轮，按语义档位 {} 路由至 {}",
                verdict.final_tier.as_str(),
                candidate_plan.name
            ),
        };
    };

    let Some(prev_p) = prev_plan else {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::ColdSwitch,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: 0,
            ttl_remaining_sec: 0,
            crossed_provider: true,
            reason: format!("上轮 Plan 已不可用，切至 {}", candidate_plan.name),
        };
    };

    // Check if previous plan is resting on 429 cooldown
    if prev_p.cooldown_until.is_some_and(|u| u > now) || !prev_p.enabled {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::ColdSwitch,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: 0,
            crossed_provider: prev_p.id != candidate_plan.id,
            reason: format!(
                "上轮 {} 处于冷却或已禁用，漂移至 {}",
                prev_p.name, candidate_plan.name
            ),
        };
    }

    let prev_tier = prev
        .last_tier
        .as_deref()
        .and_then(Tier::from_str_lossy)
        .unwrap_or(verdict.final_tier);
    let ttl = prev.cache_ttl_sec.max(prev_p.cache_ttl_sec).max(60);
    let elapsed = (now - prev.last_ts).max(0);
    let ttl_remaining = (ttl - elapsed).max(0);
    let is_warm = elapsed <= ttl && prev.cached_tokens >= CACHE_WORTH_MIN_TOKENS;

    // 1. Tool Loop continuation -> always stay sticky
    if verdict.intent == Intent::ToolLoop {
        return CacheGateResult {
            final_tier: prev_tier,
            selected_plan: prev_p.clone(),
            action: CacheAction::ToolLoopSticky,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: false,
            reason: format!("Tool Loop 续跑强制粘性留守 {}", prev_p.name),
        };
    }

    // 1.5 Explicit user control tag (@c0..@c3) -> always honor immediately
    if verdict.engine == crate::semantic::RouteEngine::FastPath
        && verdict.reason.contains("显式标签")
    {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::ExplicitOverride,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: prev_p.id != candidate_plan.id,
            reason: format!(
                "用户显式标签强制切至 {} ({})",
                verdict.final_tier.as_str(),
                candidate_plan.name
            ),
        };
    }

    // 2. Same tier -> reuse warm plan to preserve prefix cache
    if verdict.final_tier == prev_tier {
        return CacheGateResult {
            final_tier: prev_tier,
            selected_plan: prev_p.clone(),
            action: CacheAction::SameTierReuse,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: false,
            reason: format!(
                "档位保持 {}，继续复用 {} 热缓存",
                prev_tier.as_str(),
                prev_p.name
            ),
        };
    }

    let est_out_tokens = if prev.last_usage.output_tokens > 0 {
        prev.last_usage.output_tokens.clamp(400, 2500) as usize
    } else {
        800
    };
    let horizon_turns = if verdict.intent == Intent::NewTask {
        2.0
    } else {
        1.0
    };

    // 3. Upgrade or Redo -> quality first, allow breaking cache
    if verdict.final_tier > prev_tier || verdict.intent == Intent::Redo {
        let (cost_stay, cost_switch) = calc_equivalent_costs(
            prev.cached_tokens,
            new_tokens_est,
            est_out_tokens,
            horizon_turns,
            prev_p.weight,
            candidate_plan.weight,
        );
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::UpgradeAllow,
            cost_stay,
            cost_switch,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: prev_p.id != candidate_plan.id,
            reason: format!(
                "质量优先从 {} 升档至 {}（切至 {}）",
                prev_tier.as_str(),
                verdict.final_tier.as_str(),
                candidate_plan.name
            ),
        };
    }

    // 3.5 Cache-Aware disabled (`Off`) -> pure semantic routing
    if cfg.cache_policy == CachePolicy::Off {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::PolicyOffSwitch,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: prev_p.id != candidate_plan.id,
            reason: format!(
                "Cache-Aware 已关闭，按语义直接切至 {}（{}）",
                verdict.final_tier.as_str(),
                candidate_plan.name
            ),
        };
    }

    // 4. Downgrade candidate (verdict.final_tier < prev_tier)
    if !is_warm {
        return CacheGateResult {
            final_tier: verdict.final_tier,
            selected_plan: candidate_plan.clone(),
            action: CacheAction::ColdSwitch,
            cost_stay: 0.0,
            cost_switch: 0.0,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: 0,
            crossed_provider: prev_p.id != candidate_plan.id,
            reason: format!(
                "上轮缓存已冷（或 < 4K），无损降档 {} -> {}（{}）",
                prev_tier.as_str(),
                verdict.final_tier.as_str(),
                candidate_plan.name
            ),
        };
    }

    // Warm cache downgrade check (includes output token weight & NewTask multi-turn amortization)
    let (cost_stay, cost_switch) = calc_equivalent_costs(
        prev.cached_tokens,
        new_tokens_est,
        est_out_tokens,
        horizon_turns,
        prev_p.weight,
        candidate_plan.weight,
    );
    let save_ratio = (cost_stay - cost_switch) / cost_stay.max(1e-6);

    match cfg.cache_policy {
        CachePolicy::Off => unreachable!(),
        CachePolicy::Conservative => CacheGateResult {
            final_tier: prev_tier,
            selected_plan: prev_p.clone(),
            action: CacheAction::CacheStayConservative,
            cost_stay,
            cost_switch,
            cached_tokens: prev.cached_tokens,
            ttl_remaining_sec: ttl_remaining,
            crossed_provider: false,
            reason: format!(
                "Cache-Aware 保守拦截：{}K 热缓存剩余 {}s，留守 {} ({})",
                prev.cached_tokens / 1000,
                ttl_remaining,
                prev_p.name,
                prev_tier.as_str()
            ),
        },
        CachePolicy::Economic => {
            if save_ratio >= cfg.cache_margin {
                CacheGateResult {
                    final_tier: verdict.final_tier,
                    selected_plan: candidate_plan.clone(),
                    action: CacheAction::EconomicDowngrade,
                    cost_stay,
                    cost_switch,
                    cached_tokens: prev.cached_tokens,
                    ttl_remaining_sec: ttl_remaining,
                    crossed_provider: prev_p.id != candidate_plan.id,
                    reason: format!(
                        "Cache-Aware 经济放行降档：净省 {:.0}% >= 阈值 {:.0}%，切至 {}",
                        save_ratio * 100.0,
                        cfg.cache_margin * 100.0,
                        candidate_plan.name
                    ),
                }
            } else {
                CacheGateResult {
                    final_tier: prev_tier,
                    selected_plan: prev_p.clone(),
                    action: CacheAction::CacheStayEconomic,
                    cost_stay,
                    cost_switch,
                    cached_tokens: prev.cached_tokens,
                    ttl_remaining_sec: ttl_remaining,
                    crossed_provider: false,
                    reason: format!(
                        "Cache-Aware 经济拦截：留守等效成本 {:.2} 优于重算 {:.2}（净省 {:.0}% < {:.0}%），留守 {}",
                        cost_stay,
                        cost_switch,
                        save_ratio * 100.0,
                        cfg.cache_margin * 100.0,
                        prev_p.name
                    ),
                }
            }
        }
    }
}

/// Computes amortized equivalent token cost (input + 4x output) over `horizon_turns`:
/// - `cost_stay`: all `H` turns read warm cache at 10% + fresh input + 4x output on `prev_weight`.
/// - `cost_switch`: turn 1 pays full cold prefill on `cand_weight`, remaining `H - 1` turns read warm cache at 10%.
fn calc_equivalent_costs(
    cached_tokens: i64,
    new_tokens_est: usize,
    est_output_tokens: usize,
    horizon_turns: f64,
    prev_weight: f64,
    cand_weight: f64,
) -> (f64, f64) {
    let t_cache = (cached_tokens.max(0) as f64) / 1000.0;
    let t_new = (new_tokens_est.max(256) as f64) / 1000.0;
    let t_out_eq = ((est_output_tokens.max(256) as f64) / 1000.0) * 4.0;
    let h = horizon_turns.max(1.0);

    let cost_stay = h * (t_cache * 0.10 + t_new + t_out_eq) * prev_weight;
    let cost_switch = (t_cache * (1.0 + 0.10 * (h - 1.0)) + h * (t_new + t_out_eq)) * cand_weight;
    (cost_stay, cost_switch)
}

pub fn record_session_affinity(
    store: &Store,
    session_key: &str,
    agent_id: &str,
    plan: &Plan,
    tier: Option<Tier>,
    classified_tier_probs: Option<[f32; 4]>,
    usage: &CanonicalUsage,
    duration_ms: u64,
    context_tokens_est: usize,
    task_anchor: &str,
    now: i64,
) {
    // Use explicit vendor cache tokens when reported; if vendor reported `input_tokens > 0`
    // with 0 cache_read/cache_write, do NOT fabricate 100% warm cache; when streaming omits usage,
    // conservatively estimate 50% static prefix cache rather than 100%.
    let effective_cached = if usage.cache_read_tokens + usage.cache_write_tokens > 0 {
        usage.cache_read_tokens + usage.cache_write_tokens
    } else if usage.input_tokens > 0 {
        0
    } else {
        (context_tokens_est / 2) as i64
    };

    let cutoff = now - ROUTE_HISTORY_WINDOW_SEC;
    let mut route_history: Vec<PersistedRouteEntry> = store
        .get_session_affinity(session_key)
        .ok()
        .flatten()
        .map(|existing| {
            existing
                .route_history
                .into_iter()
                .filter(|e| e.ts >= cutoff)
                .collect()
        })
        .unwrap_or_default();

    if let Some(t) = tier {
        let (difficulty, margin) = match classified_tier_probs {
            Some(probs) => (
                guards::compute_difficulty(&probs),
                guards::compute_margin(&probs),
            ),
            None => (0.0, 0.0),
        };
        route_history.push(PersistedRouteEntry {
            ts: now,
            tier: t.as_str().to_string(),
            difficulty,
            margin,
        });
        if route_history.len() > ROUTE_HISTORY_MAX_ENTRIES {
            let drain = route_history.len() - ROUTE_HISTORY_MAX_ENTRIES;
            route_history.drain(0..drain);
        }
    }

    let last_usage = PersistedUsage {
        input_tokens: usage.input_tokens.max(0) as u64,
        output_tokens: usage.output_tokens.max(0) as u64,
        reasoning_tokens: usage.reasoning_tokens.max(0) as u64,
        cached_tokens: usage.cache_read_tokens.max(0) as u64,
        duration_ms,
    };

    let affinity = SessionAffinity {
        session_key: session_key.to_string(),
        agent_id: agent_id.to_string(),
        last_plan_id: plan.id.clone(),
        last_tier: tier.map(|t| t.as_str().to_string()),
        last_ts: now,
        cached_tokens: effective_cached,
        cache_ttl_sec: plan.cache_ttl_sec,
        task_anchor: task_anchor.to_string(),
        route_history,
        last_usage,
    };
    let _ = store.upsert_session_affinity(&affinity);
}

/// Updates `last_usage` and `cached_tokens` after a streaming SSE response finishes
/// without duplicating `route_history`.
pub fn update_session_stream_usage(
    store: &Store,
    session_key: &str,
    usage: &CanonicalUsage,
    duration_ms: u64,
) {
    if usage.input_tokens <= 0 && usage.output_tokens <= 0 {
        return;
    }
    let Ok(Some(mut existing)) = store.get_session_affinity(session_key) else {
        return;
    };
    existing.last_usage = PersistedUsage {
        input_tokens: usage.input_tokens.max(0) as u64,
        output_tokens: usage.output_tokens.max(0) as u64,
        reasoning_tokens: usage.reasoning_tokens.max(0) as u64,
        cached_tokens: usage.cache_read_tokens.max(0) as u64,
        duration_ms,
    };
    if usage.cache_read_tokens + usage.cache_write_tokens > 0 {
        existing.cached_tokens = usage.cache_read_tokens + usage.cache_write_tokens;
    } else if usage.input_tokens > 0 {
        existing.cached_tokens = 0;
    }
    let _ = store.upsert_session_affinity(&existing);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{PlanKind, ProtocolKind};
    use crate::semantic::{RouteEngine, RouteFlags, ThinkingMode};

    fn make_plan(id: &str, weight: f64, ttl: i64) -> Plan {
        Plan {
            id: id.into(),
            name: id.into(),
            vendor: "test".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "http://127.0.0.1:1".into(),
            api_key: "k".into(),
            model_id: id.into(),
            kind: PlanKind::TokenPlan,
            weight,
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            cache_ttl_sec: ttl,
            enabled: true,
            sort_order: 0,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            thinking_policy: Default::default(),
            thinking_caps: Default::default(),
        }
    }

    fn make_verdict(intent: Intent, tier: Tier) -> RouteVerdict {
        RouteVerdict {
            intent,
            raw_tier: tier,
            final_tier: tier,
            probs: [0.25; 4],
            intent_probs: None,
            confidence: 0.9,
            tier_classified: true,
            thinking_mode: ThinkingMode::T1,
            engine: RouteEngine::Heuristic,
            flags: RouteFlags::default(),
            reason: "test".into(),
            latency_ms: 0.5,
        }
    }

    #[test]
    fn economic_gate_blocks_unprofitable_downgrade_and_allows_big_savings() {
        let now = 1_700_000_100;
        let prev_plan = make_plan("claude-max", 1.0, 300);
        let c2_plan = make_plan("c2-pro", 0.45, 300);
        let c1_plan = make_plan("c1-flash", 0.15, 900);
        let cheap_plan = make_plan("glm-free", 0.04, 900);
        let prev_50k = SessionAffinity {
            session_key: "s1".into(),
            agent_id: "claude-code".into(),
            last_plan_id: "claude-max".into(),
            last_tier: Some("C3".into()),
            last_ts: now - 60, // 60s ago, well within 300s TTL
            cached_tokens: 50_000,
            cache_ttl_sec: 300,
            task_anchor: "refactor".into(),
            ..Default::default()
        };
        let mut cfg = RoutingConfig::default();
        cfg.cache_policy = CachePolicy::Economic; // opt-in Economic, 15% margin

        // 1. Massive 50K hot cache + small price gap (1.0 -> 0.45): reprefilling loses money -> stays!
        let r_block = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C2),
            &c2_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &cfg,
            now,
        );
        assert_eq!(r_block.action, CacheAction::CacheStayEconomic);
        assert_eq!(r_block.selected_plan.id, "claude-max");

        // 2. Moderate 10K hot cache + clear price gap (1.0 -> 0.15) on NewTask -> output + amortization saves >65% -> switches!
        let mut prev_10k = prev_50k.clone();
        prev_10k.cached_tokens = 10_000;
        let r_mid_switch = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C1),
            &c1_plan,
            Some(&prev_10k),
            Some(&prev_plan),
            500,
            &cfg,
            now,
        );
        assert_eq!(r_mid_switch.action, CacheAction::EconomicDowngrade);
        assert_eq!(r_mid_switch.selected_plan.id, "c1-flash");

        // 3. Massive 50K hot cache + huge price gap (1.0 -> 0.04) -> switches cleanly!
        let r_allow = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C0),
            &cheap_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &cfg,
            now,
        );
        assert_eq!(r_allow.action, CacheAction::EconomicDowngrade);
        assert_eq!(r_allow.selected_plan.id, "glm-free");

        // 4. CachePolicy::Off -> always switches purely by semantic tier!
        let mut off_cfg = cfg.clone();
        off_cfg.cache_policy = CachePolicy::Off;
        let r_off = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C2),
            &c2_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &off_cfg,
            now,
        );
        assert_eq!(r_off.action, CacheAction::PolicyOffSwitch);
        assert_eq!(r_off.selected_plan.id, "c2-pro");

        // 5. Same cheap plan under Conservative policy -> still stays!
        let mut cons_cfg = cfg.clone();
        cons_cfg.cache_policy = CachePolicy::Conservative;
        let r_cons = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C0),
            &cheap_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &cons_cfg,
            now,
        );
        assert_eq!(r_cons.action, CacheAction::CacheStayConservative);
        assert_eq!(r_cons.selected_plan.id, "claude-max");

        // 6. Explicit @c0 override tag -> bypasses even Conservative mode!
        let mut tag_verdict = make_verdict(Intent::NewTask, Tier::C0);
        tag_verdict.engine = RouteEngine::FastPath;
        tag_verdict.reason = "命中显式标签 @c0".into();
        let r_tag = evaluate_cache_gate(
            &tag_verdict,
            &cheap_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &cons_cfg,
            now,
        );
        assert_eq!(r_tag.action, CacheAction::ExplicitOverride);
        assert_eq!(r_tag.selected_plan.id, "glm-free");

        // 7. Once cache expires (> 300s), downgrade switches cleanly with ColdSwitch!
        let r_cold = evaluate_cache_gate(
            &make_verdict(Intent::NewTask, Tier::C2),
            &c2_plan,
            Some(&prev_50k),
            Some(&prev_plan),
            500,
            &cfg,
            now + 400,
        );
        assert_eq!(r_cold.action, CacheAction::ColdSwitch);
        assert_eq!(r_cold.selected_plan.id, "c2-pro");
    }

    #[test]
    fn session_affinity_persists_opensquilla_route_history_and_usage() {
        use crate::protocol::ir::CanonicalMessage;
        let store = Store::open_in_memory().unwrap();
        let plan = make_plan("p1", 1.0, 300);
        let now = Utc::now().timestamp();

        // Turn 1: classified C2 ([0.05, 0.15, 0.60, 0.20] -> difficulty = 1.95, margin = 0.40)
        record_session_affinity(
            &store,
            "s-hist",
            "claude-code",
            &plan,
            Some(Tier::C2),
            Some([0.05, 0.15, 0.60, 0.20]),
            &CanonicalUsage {
                input_tokens: 1200,
                output_tokens: 340,
                reasoning_tokens: 0,
                cache_read_tokens: 800,
                cache_write_tokens: 0,
            },
            850,
            1200,
            "implement router",
            now - 60,
        );

        // Turn 2: streaming initial record (0 usage), then SSE completion updates real usage
        record_session_affinity(
            &store,
            "s-hist",
            "claude-code",
            &plan,
            Some(Tier::C2),
            None,
            &CanonicalUsage::default(),
            80,
            1600,
            "implement router",
            now - 10,
        );

        // Before SSE completes, canonical_previous_usage must be all-zero (never `{input: 0, cached: >0}`)
        let pre_sse = store.get_session_affinity("s-hist").unwrap().unwrap();
        let empty_req = CanonicalRequest::default();
        let pre_in = build_router_input(&empty_req, Some(&pre_sse));
        assert_eq!(pre_in.previous_usage.input_tokens, 0);
        assert_eq!(pre_in.previous_usage.cached_tokens, 0);

        // SSE completes with real usage + reasoning tokens
        update_session_stream_usage(
            &store,
            "s-hist",
            &CanonicalUsage {
                input_tokens: 1600,
                output_tokens: 210,
                reasoning_tokens: 64,
                cache_read_tokens: 1200,
                cache_write_tokens: 0,
            },
            420,
        );

        let saved = store.get_session_affinity("s-hist").unwrap().unwrap();
        assert_eq!(saved.route_history.len(), 2);
        assert!((saved.route_history[0].difficulty - 1.95).abs() < 1e-5);
        assert!((saved.route_history[0].margin - 0.40).abs() < 1e-5);
        assert_eq!(saved.route_history[1].difficulty, 0.0);
        assert_eq!(saved.route_history[1].margin, 0.0);

        let long_body = "x".repeat(20_000) + "\n请问需要我继续补充单元测试吗？";
        let req = CanonicalRequest {
            model: "auto".into(),
            system: vec!["huge system prompt".repeat(2000)],
            messages: vec![
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: "[2026-12-03T20:00+08:00 Thu Asia/Shanghai]\n{\"text\":\"第一轮需求\",\"attachments\":[{\"type\":\"image\"}]}".into(),
                    }],
                },
                CanonicalMessage {
                    role: CanonicalRole::Assistant,
                    blocks: vec![ContentBlock::Text { text: long_body }],
                },
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: "<system-reminder>ide</system-reminder>好的，请继续".into(),
                    }],
                },
            ],
            tools: vec![],
            max_tokens: None,
            temperature: None,
            top_p: None,
            thinking_enabled: None,
            reasoning_effort: None,
            stream: true,
        };
        let r_in = build_router_input(&req, Some(&saved));
        assert_eq!(r_in.current_request, "好的，请继续");
        assert_eq!(r_in.history_user, vec!["第一轮需求".to_string()]);
        assert!(r_in
            .previous_answer
            .ends_with("请问需要我继续补充单元测试吗？"));
        assert!(r_in.previous_answer.chars().count() > 20_000);
        assert_eq!(r_in.route_history.len(), 2);
        assert_eq!(r_in.previous_usage.input_tokens, 1600);
        assert_eq!(r_in.previous_usage.output_tokens, 210);
        assert_eq!(r_in.previous_usage.reasoning_tokens, 64);
        assert_eq!(r_in.previous_usage.cached_tokens, 1200);
        assert_eq!(r_in.previous_usage.duration_ms, 420);
        assert_eq!(
            r_in.intent_context_tokens_est,
            Some((6 + 5 + r_in.previous_answer.chars().count()) / 4)
        );
    }

    #[test]
    fn tool_error_counter_ignores_search_snippets_and_counts_per_step() {
        use crate::protocol::ir::CanonicalMessage;

        // 1. Two parallel web_search JSON results containing "failed" and "error:" inside snippets -> 0 errors!
        let search_msgs = vec![
            CanonicalMessage {
                role: CanonicalRole::User,
                blocks: vec![ContentBlock::Text {
                    text: "你去核实一下hy4 flash许可证".into(),
                }],
            },
            CanonicalMessage {
                role: CanonicalRole::Assistant,
                blocks: vec![ContentBlock::Text { text: "".into() }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c1".into(),
                    content: r#"{"results":[{"title":"License FAQ","snippet":"download failed if error: 404"}]}"#.into(),
                    is_error: false,
                }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c2".into(),
                    content: "License text paragraph 1... If verification failed, contact support.".into(),
                    is_error: false,
                }],
            },
        ];
        assert_eq!(count_consecutive_tool_error_steps(&search_msgs), 0);

        // 2. Two parallel REAL tool errors in ONE single step -> counts as 1 step (not 2!)
        let one_step_parallel_fail = vec![
            CanonicalMessage {
                role: CanonicalRole::Assistant,
                blocks: vec![ContentBlock::Text { text: "".into() }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c1".into(),
                    content: "error: file not found".into(),
                    is_error: false,
                }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c2".into(),
                    content: r#"{"error":"permission denied"}"#.into(),
                    is_error: false,
                }],
            },
        ];
        assert_eq!(
            count_consecutive_tool_error_steps(&one_step_parallel_fail),
            1
        );

        // 3. Two genuinely consecutive failed steps separated by an Assistant turn -> counts as 2!
        let two_step_fail = vec![
            CanonicalMessage {
                role: CanonicalRole::Assistant,
                blocks: vec![ContentBlock::Text { text: "".into() }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c1".into(),
                    content: "command failed with exit code 1".into(),
                    is_error: false,
                }],
            },
            CanonicalMessage {
                role: CanonicalRole::Assistant,
                blocks: vec![ContentBlock::Text { text: "".into() }],
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                blocks: vec![ContentBlock::ToolResult {
                    tool_use_id: "c2".into(),
                    content: "exit code 2: syntax error".into(),
                    is_error: false,
                }],
            },
            // Trailing DSH synthetic time-context user message does not break counting
            CanonicalMessage {
                role: CanonicalRole::User,
                blocks: vec![ContentBlock::Text {
                    text: "Time sampled while preparing turn 2, step 3: 2026-12-08T22:10:00+08:00[Asia/Shanghai]\nBrowser time zone for this request: Asia/Shanghai.\nElapsed since the preceding step context: 2s.".into(),
                }],
            },
        ];
        assert_eq!(count_consecutive_tool_error_steps(&two_step_fail), 2);
    }
}
