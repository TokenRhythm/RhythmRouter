pub mod ir;
pub mod responses;

pub use responses::{
    anthropic_sse_to_responses_sse, decode_responses_request, encode_responses_response,
    openai_sse_to_responses_sse,
};

use crate::models::{PlanThinkingCapabilities, ThinkingPolicy};
use anyhow::{Context, Result};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use ir::{
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalRole, CanonicalTool,
    CanonicalUsage, ContentBlock,
};
use serde_json::{json, Map, Value};
use std::pin::Pin;
use std::time::Duration;
use uuid::Uuid;

// ==================== DECODE REQUESTS ====================

pub fn decode_anthropic_request(body: &Value) -> Result<CanonicalRequest> {
    let obj = body
        .as_object()
        .context("Anthropic request body must be a JSON object")?;
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("rhythm/auto")
        .to_string();

    let mut system = Vec::new();
    match obj.get("system") {
        Some(Value::String(s)) if !s.trim().is_empty() => system.push(s.clone()),
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        system.push(t.to_string());
                    }
                }
            }
        }
        _ => {}
    }

    let mut messages = Vec::new();
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for m in arr {
            let role = match m.get("role").and_then(Value::as_str) {
                Some("assistant") => CanonicalRole::Assistant,
                _ => CanonicalRole::User,
            };
            let mut blocks = Vec::new();
            match m.get("content") {
                Some(Value::String(s)) => blocks.push(ContentBlock::Text { text: s.clone() }),
                Some(Value::Array(items)) => {
                    for b in items {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    blocks.push(ContentBlock::Text {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            Some("thinking") => {
                                let thinking = b
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let signature = b
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                blocks.push(ContentBlock::Thinking {
                                    thinking,
                                    signature,
                                });
                            }
                            Some("tool_use") => {
                                blocks.push(ContentBlock::ToolUse {
                                    id: b
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("call_0")
                                        .to_string(),
                                    name: b
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    input: b.get("input").cloned().unwrap_or_else(|| json!({})),
                                });
                            }
                            Some("tool_result") => {
                                let content = match b.get("content") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(Value::Array(parts)) => parts
                                        .iter()
                                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                    Some(other) => other.to_string(),
                                    None => String::new(),
                                };
                                blocks.push(ContentBlock::ToolResult {
                                    tool_use_id: b
                                        .get("tool_use_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("call_0")
                                        .to_string(),
                                    content,
                                    is_error: b
                                        .get("is_error")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                });
                            }
                            Some("image") => {
                                if let Some(src) = b.get("source").and_then(Value::as_object) {
                                    let media_type = src
                                        .get("media_type")
                                        .and_then(Value::as_str)
                                        .unwrap_or("image/png")
                                        .to_string();
                                    let data = src
                                        .get("data")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    blocks.push(ContentBlock::Image { media_type, data });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            messages.push(CanonicalMessage { role, blocks });
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if let Some(name) = t.get("name").and_then(Value::as_str) {
                tools.push(CanonicalTool {
                    name: name.to_string(),
                    description: t
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    input_schema: t
                        .get("input_schema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                });
            }
        }
    }

    let (thinking_enabled, reasoning_effort) = extract_anthropic_thinking(obj);

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        stream: obj.get("stream").and_then(Value::as_bool).unwrap_or(false),
        max_tokens: obj
            .get("max_tokens")
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        temperature: obj.get("temperature").and_then(Value::as_f64),
        top_p: obj.get("top_p").and_then(Value::as_f64),
        thinking_enabled,
        reasoning_effort,
    })
}

fn extract_anthropic_thinking(obj: &Map<String, Value>) -> (Option<bool>, Option<String>) {
    let thinking_type = obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str);
    // Never forward reasoning_effort when thinking is explicitly disabled;
    // DeepSeek and other relays reject disabled + reasoning_effort with HTTP 400.
    if thinking_type == Some("disabled") {
        return (Some(false), None);
    }
    let explicit_effort = obj
        .get("output_config")
        .and_then(|c| c.get("effort"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|norm| {
            matches!(
                norm.as_str(),
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        });
    match thinking_type {
        Some("adaptive") => (
            Some(true),
            explicit_effort.or_else(|| Some("high".to_string())),
        ),
        Some("enabled") => {
            let effort = explicit_effort.or_else(|| {
                let budget = obj
                    .get("thinking")
                    .and_then(|t| t.get("budget_tokens"))
                    .and_then(Value::as_u64);
                let tier = match budget {
                    Some(b) if b < 4_000 => "low",
                    Some(b) if b < 16_000 => "medium",
                    _ => "high",
                };
                Some(tier.to_string())
            });
            (Some(true), effort)
        }
        _ => {
            if let Some(effort) = explicit_effort {
                (Some(true), Some(effort))
            } else {
                (None, None)
            }
        }
    }
}

/// Summarizes thinking/effort parameters actually present in a raw JSON request body
/// (used by X-Ray to display exact inbound vs outbound wire parameters).
pub fn summarize_thinking_params(body: &Value) -> Option<String> {
    let obj = body.as_object()?;
    let mut parts: Vec<String> = Vec::new();

    if let Some(thinking) = obj.get("thinking").and_then(Value::as_object) {
        if let Some(t) = thinking.get("type").and_then(Value::as_str) {
            if let Some(budget) = thinking.get("budget_tokens").and_then(Value::as_u64) {
                parts.push(format!("thinking={t}(budget={budget})"));
            } else {
                parts.push(format!("thinking={t}"));
            }
        }
    }
    if let Some(b) = obj.get("enable_thinking").and_then(Value::as_bool) {
        parts.push(format!("enable_thinking={b}"));
    }
    if let Some(e) = obj
        .get("output_config")
        .and_then(|c| c.get("effort"))
        .and_then(Value::as_str)
    {
        parts.push(format!("output_config.effort={e}"));
    }
    if let Some(e) = obj.get("reasoning_effort").and_then(Value::as_str) {
        parts.push(format!("reasoning_effort={e}"));
    }
    if let Some(e) = obj
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
    {
        parts.push(format!("reasoning.effort={e}"));
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingParamErrorKind {
    EffortRejected,
    ThinkingParamRejected,
    /// Opaque upstream relay rejection (e.g. `UPSTREAM_CHAT_PARAMETER_REJECTED`) where the
    /// exact rejected field name is hidden by the relay.
    GenericParameterRejected,
}

/// Inspects an upstream HTTP 400/422 error body to detect whether the upstream rejected
/// `reasoning_effort`/`output_config.effort` or `thinking`/`enable_thinking` parameters.
pub fn classify_thinking_param_error(status: u16, body: &str) -> Option<ThinkingParamErrorKind> {
    if status != 400 && status != 422 {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let mentions_rejection = [
        "unknown",
        "unsupported",
        "unrecognized",
        "not supported",
        "not allowed",
        "invalid",
        "unexpected",
        "extra inputs",
        "extra_forbidden",
        "cannot be",
        "mutually exclusive",
        "does not support",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    if mentions_rejection {
        if lower.contains("reasoning_effort")
            || lower.contains("output_config")
            || lower.contains("effort")
        {
            return Some(ThinkingParamErrorKind::EffortRejected);
        }
        if lower.contains("enable_thinking") || lower.contains("thinking") {
            return Some(ThinkingParamErrorKind::ThinkingParamRejected);
        }
    }
    if lower.contains("upstream_chat_parameter_rejected")
        || lower.contains("parameter_rejected")
        || body.contains("拒绝了请求参数")
    {
        return Some(ThinkingParamErrorKind::GenericParameterRejected);
    }
    None
}

/// Strips effort-specific fields (`reasoning_effort`, `output_config.effort`) from a JSON payload.
pub fn strip_effort_from_body(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut removed = obj.remove("reasoning_effort").is_some();
    if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
        if oc.remove("effort").is_some() {
            removed = true;
        }
        if oc.is_empty() {
            obj.remove("output_config");
        }
    }
    removed
}

/// Strips binary thinking toggle fields (`thinking`, `enable_thinking`) from a JSON payload.
pub fn strip_thinking_from_body(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let r1 = obj.remove("thinking").is_some();
    let r2 = obj.remove("enable_thinking").is_some();
    r1 || r2
}

/// Applies per-plan Layer 2 (learned flags) and Layer 3 (manual override) policies to an
/// already-built Anthropic Messages request body.
pub fn apply_anthropic_thinking_policy(
    body: &mut Value,
    policy: ThinkingPolicy,
    caps: &PlanThinkingCapabilities,
) {
    match policy {
        ThinkingPolicy::Off => {
            strip_effort_from_body(body);
            strip_thinking_from_body(body);
        }
        ThinkingPolicy::ToggleOnly => {
            strip_effort_from_body(body);
        }
        ThinkingPolicy::EffortPassthrough => {}
        ThinkingPolicy::Auto => {
            if caps.supports_reasoning == Some(false) {
                strip_effort_from_body(body);
                strip_thinking_from_body(body);
                return;
            }
            if caps.learned_no_effort || caps.supports_effort == Some(false) {
                strip_effort_from_body(body);
            }
            if caps.learned_no_thinking_param {
                strip_thinking_from_body(body);
            }
        }
    }
}

/// Applies our 3-layer ThinkingPolicy to an already-built OpenAI Chat request body
/// (used for same-protocol OpenAI→OpenAI passthrough, e.g. ZCode / DSH / OpenCode / WorkBuddy
/// forwarding to NeoHorse / GLM / Qwen / DeepSeek / OpenAI).
/// Strips raw vendor-specific thinking fields from the inbound client and re-applies
/// the target model's dialect so incompatible params (like `reasoning_effort` on NeoHorse/GLM/Qwen)
/// are never leaked upstream.
pub fn apply_openai_thinking_policy(
    body: &mut Value,
    target_model: &str,
    thinking_enabled: Option<bool>,
    reasoning_effort: Option<&str>,
    policy: ThinkingPolicy,
    caps: &PlanThinkingCapabilities,
) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    obj.remove("reasoning_effort");
    obj.remove("thinking");
    obj.remove("enable_thinking");

    apply_openai_thinking_params(
        obj,
        target_model,
        thinking_enabled,
        reasoning_effort,
        policy,
        caps,
    );
}

fn is_openai_native_model(target_model: &str) -> bool {
    let name = target_model
        .rsplit('/')
        .next()
        .unwrap_or(target_model)
        .trim()
        .to_ascii_lowercase();
    name.starts_with("gpt-")
        || name.starts_with("chatgpt-")
        || name.starts_with("o1")
        || name.starts_with("o3")
        || name.starts_with("o4")
}

fn is_openai_reasoning_family(target_model: &str) -> bool {
    let name = target_model
        .rsplit('/')
        .next()
        .unwrap_or(target_model)
        .trim()
        .to_ascii_lowercase();
    let is_o_series = name.starts_with("o1") || name.starts_with("o3") || name.starts_with("o4");
    let is_gpt5_plus = name
        .strip_prefix("gpt-")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit() && c >= '5');
    is_o_series || is_gpt5_plus
}

/// Normalizes OpenAI-specific request fields that non-OpenAI OpenAI-compatible vendors
/// (DeepSeek, Qwen, GLM, NeoHorse, Kimi, MiniMax, etc.) reject with HTTP 400:
/// - Rewrites `role: "developer"` messages to `role: "system"` for non-OpenAI models.
pub fn apply_openai_passthrough_compat(body: &mut Value, target_model: &str) {
    if is_openai_native_model(target_model) {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages {
            if msg.get("role").and_then(Value::as_str) == Some("developer") {
                if let Some(m_obj) = msg.as_object_mut() {
                    m_obj.insert("role".into(), Value::String("system".into()));
                }
            }
        }
    }
}

/// Extracts an explicit max-tokens upper bound from an upstream HTTP 400/422 error message
/// (e.g. `"max_tokens must be <= 32768"`, `"range [1, 8192]"`, `"maximum is 65536"`).
fn extract_max_tokens_hint(err_body: &str) -> Option<u64> {
    static HINT_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = HINT_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:<=|less than or equal to|at most|maximum(?:\s+is|\s+of)?|max(?:imum)?\s+(?:value|limit|allowed|tokens)?\s*(?:is|:|=)?|\[1\s*,\s*|exceeds?\s+)(\d{3,6})",
        )
        .unwrap()
    });
    re.captures(err_body)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .filter(|&n| (256..=262_144).contains(&n))
}

/// Attempts to recover from an upstream HTTP 400/422 caused by `max_completion_tokens`
/// or oversized `max_tokens` (including opaque relay `UPSTREAM_CHAT_PARAMETER_REJECTED`
/// errors after thinking/effort parameters have already been handled).
/// Returns `true` if `outbound_body` was mutated and should be retried.
pub fn recover_max_tokens_error(
    status: u16,
    err_body: &str,
    outbound_body: &mut Value,
    is_anthropic: bool,
) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let Some(obj) = outbound_body.as_object_mut() else {
        return false;
    };
    let lower = err_body.to_ascii_lowercase();
    let mentions_mct = lower.contains("max_completion_tokens");
    let mentions_mt = lower.contains("max_tokens");
    let is_opaque = lower.contains("upstream_chat_parameter_rejected")
        || lower.contains("parameter_rejected")
        || err_body.contains("拒绝了请求参数");

    if !mentions_mct && !mentions_mt && !is_opaque {
        return false;
    }

    // Case 1: Upstream explicitly rejected `max_completion_tokens` -> move to `max_tokens`
    if mentions_mct && obj.contains_key("max_completion_tokens") {
        if let Some(val) = obj.remove("max_completion_tokens") {
            let clamped = match (val.as_u64(), extract_max_tokens_hint(err_body)) {
                (Some(cur), Some(limit)) => Some(cur.min(limit)),
                (Some(cur), None) if cur > 32_768 => Some(32_768),
                (Some(cur), None) => Some(cur),
                _ => None,
            };
            if let Some(n) = clamped {
                obj.entry("max_tokens".to_string())
                    .or_insert_with(|| json!(n));
            }
            return true;
        }
    }

    // Case 2: Explicit `max_tokens` / `max_completion_tokens` range error
    if mentions_mt || mentions_mct {
        let key = if obj.contains_key("max_tokens") {
            "max_tokens"
        } else if obj.contains_key("max_completion_tokens") {
            "max_completion_tokens"
        } else {
            return false;
        };
        let cur = obj.get(key).and_then(Value::as_u64).unwrap_or(0);
        if let Some(limit) = extract_max_tokens_hint(err_body) {
            if cur == 0 || cur > limit {
                obj.insert(key.into(), json!(limit));
                return true;
            }
        }
        if cur > 16_384 {
            obj.insert(key.into(), json!(16_384));
            return true;
        }
        if cur > 8_192 {
            obj.insert(key.into(), json!(8_192));
            return true;
        }
        if !is_anthropic {
            obj.remove(key);
            return true;
        }
        return false;
    }

    // Case 3: Opaque relay error (e.g. UPSTREAM_CHAT_PARAMETER_REJECTED) after thinking params
    // are already clean: try converting `max_completion_tokens` or dropping oversized `max_tokens`.
    if is_opaque {
        if let Some(val) = obj.remove("max_completion_tokens") {
            let cur = val.as_u64().unwrap_or(0);
            if cur > 32_768 {
                obj.insert("max_tokens".into(), json!(32_768));
            } else if cur > 0 {
                obj.insert("max_tokens".into(), json!(cur));
            }
            return true;
        }
        if let Some(cur) = obj.get("max_tokens").and_then(Value::as_u64) {
            if cur > 32_768 {
                obj.insert("max_tokens".into(), json!(32_768));
                return true;
            }
            if !is_anthropic && cur > 8_192 {
                obj.remove("max_tokens");
                return true;
            }
        }
    }
    false
}

fn clamp_effort_to_supported(effort: &str, supported: &[String]) -> Option<String> {
    if supported.is_empty() {
        return None;
    }
    let e = effort.trim().to_ascii_lowercase();
    if let Some(exact) = supported.iter().find(|s| s.eq_ignore_ascii_case(&e)) {
        return Some(exact.clone());
    }
    // Nearest fallback order
    let fallback_order: &[&str] = match e.as_str() {
        "minimal" | "low" => &["low", "minimal", "medium", "high"],
        "medium" => &["medium", "high", "low"],
        "xhigh" | "max" | "ultra" => &["max", "xhigh", "high", "medium", "low"],
        _ => &["high", "medium", "max", "low"],
    };
    for cand in fallback_order {
        if let Some(hit) = supported.iter().find(|s| s.eq_ignore_ascii_case(cand)) {
            return Some(hit.clone());
        }
    }
    None
}

fn apply_openai_thinking_params(
    body: &mut Map<String, Value>,
    target_model: &str,
    thinking_enabled: Option<bool>,
    reasoning_effort: Option<&str>,
    policy: ThinkingPolicy,
    caps: &PlanThinkingCapabilities,
) {
    // Layer 3: Manual override — Off
    if policy == ThinkingPolicy::Off {
        return;
    }

    let name = target_model
        .rsplit('/')
        .next()
        .unwrap_or(target_model)
        .trim()
        .to_ascii_lowercase();

    let is_deepseek = name.contains("deepseek");
    let is_qwen = name.contains("qwen");
    let is_binary_thinking_vendor = name.contains("glm")
        || name.contains("kimi")
        || name.contains("moonshot")
        || name.contains("mimo");

    // Layer 3: Manual override — ToggleOnly (never send reasoning_effort)
    if policy == ThinkingPolicy::ToggleOnly {
        if let Some(enabled) = thinking_enabled {
            if is_qwen {
                body.insert("enable_thinking".into(), json!(enabled));
            } else {
                body.insert(
                    "thinking".into(),
                    json!({ "type": if enabled { "enabled" } else { "disabled" } }),
                );
            }
        }
        return;
    }

    // Layer 3: Manual override — EffortPassthrough (force reasoning_effort even for models usually omitted)
    if policy == ThinkingPolicy::EffortPassthrough {
        if thinking_enabled == Some(false) {
            if is_qwen {
                body.insert("enable_thinking".into(), json!(false));
            } else if is_deepseek || is_binary_thinking_vendor {
                body.insert("thinking".into(), json!({ "type": "disabled" }));
            }
            return;
        }
        if is_deepseek && (thinking_enabled == Some(true) || reasoning_effort.is_some()) {
            body.insert("thinking".into(), json!({ "type": "enabled" }));
        }
        if let Some(raw_eff) = reasoning_effort {
            let eff =
                clamp_effort_to_supported(raw_eff, &caps.supported_efforts).unwrap_or_else(|| {
                    let norm = raw_eff.trim().to_ascii_lowercase();
                    match norm.as_str() {
                        "minimal" | "low" => "low".to_string(),
                        "medium" => "medium".to_string(),
                        "xhigh" => "xhigh".to_string(),
                        "max" | "ultra" => "max".to_string(),
                        _ => "high".to_string(),
                    }
                });
            body.insert("reasoning_effort".into(), json!(eff));
        }
        return;
    }

    // ===== Layer 1 + Layer 2 + Built-in Vendor Rules (ThinkingPolicy::Auto) =====

    // Layer 1: Provider metadata explicitly reports model does NOT support reasoning
    if caps.supports_reasoning == Some(false) {
        return;
    }

    // Layer 2: Learned flags from prior HTTP 400/422 responses
    let allow_thinking_param = !caps.learned_no_thinking_param;
    let allow_effort_by_learned = !caps.learned_no_effort && caps.supports_effort != Some(false);

    // Helper to resolve effort respecting Layer 1 `supported_efforts` first, then built-in rules
    let resolve_effort = |raw_eff: &str| -> Option<String> {
        if !allow_effort_by_learned {
            return None;
        }
        if let Some(clamped) = clamp_effort_to_supported(raw_eff, &caps.supported_efforts) {
            return Some(clamped);
        }
        if caps.supports_effort == Some(true) {
            let norm = raw_eff.trim().to_ascii_lowercase();
            return match norm.as_str() {
                "minimal" | "low" => Some("low".into()),
                "medium" => Some("medium".into()),
                "xhigh" => Some("xhigh".into()),
                "max" | "ultra" => Some("max".into()),
                _ => Some("high".into()),
            };
        }
        normalize_openai_reasoning_effort(target_model, raw_eff).map(str::to_string)
    };

    // DeepSeek OpenAI Chat: supports both `thinking: { type: enabled|disabled }` AND `reasoning_effort`
    if is_deepseek {
        match thinking_enabled {
            Some(false) => {
                if allow_thinking_param {
                    body.insert("thinking".into(), json!({ "type": "disabled" }));
                }
            }
            Some(true) => {
                if allow_thinking_param {
                    body.insert("thinking".into(), json!({ "type": "enabled" }));
                }
                if let Some(eff) = reasoning_effort.and_then(resolve_effort) {
                    body.insert("reasoning_effort".into(), json!(eff));
                }
            }
            None => {
                if let Some(eff) = reasoning_effort.and_then(resolve_effort) {
                    if allow_thinking_param {
                        body.insert("thinking".into(), json!({ "type": "enabled" }));
                    }
                    body.insert("reasoning_effort".into(), json!(eff));
                }
            }
        }
        return;
    }

    // Qwen: when probed/declared as supporting graded `reasoning_effort`, emit `reasoning_effort`
    // cleanly when enabled with an effort level; otherwise use binary `enable_thinking`.
    if is_qwen {
        if thinking_enabled == Some(false) {
            if allow_thinking_param {
                body.insert("enable_thinking".into(), json!(false));
            }
            return;
        }
        if caps.supports_effort == Some(true) {
            if let Some(eff) = reasoning_effort.and_then(resolve_effort) {
                body.insert("reasoning_effort".into(), json!(eff));
                return;
            }
        }
        if allow_thinking_param {
            if let Some(enabled) = thinking_enabled {
                body.insert("enable_thinking".into(), json!(enabled));
            }
        }
        return;
    }

    // GLM / Kimi / Moonshot / MiMo: when probed/declared as supporting graded `reasoning_effort`
    // (e.g. GLM-5.3 / GLM-5.4), send `reasoning_effort` directly without mixing `thinking: enabled`
    // (mixing both suppresses reasoning on GLM-5.4). Disabling always uses `thinking: disabled`.
    if is_binary_thinking_vendor {
        if thinking_enabled == Some(false) {
            if allow_thinking_param {
                body.insert("thinking".into(), json!({ "type": "disabled" }));
            }
            return;
        }
        if caps.supports_effort == Some(true) {
            if let Some(eff) = reasoning_effort.and_then(resolve_effort) {
                body.insert("reasoning_effort".into(), json!(eff));
                return;
            }
        }
        if allow_thinking_param {
            if let Some(enabled) = thinking_enabled {
                body.insert(
                    "thinking".into(),
                    json!({ "type": if enabled { "enabled" } else { "disabled" } }),
                );
            }
        }
        return;
    }

    // Other models: only send `reasoning_effort` when thinking is not explicitly disabled
    if thinking_enabled != Some(false) {
        if let Some(eff) = reasoning_effort.and_then(resolve_effort) {
            body.insert("reasoning_effort".into(), json!(eff));
        }
    }
}

fn normalize_openai_reasoning_effort(target_model: &str, effort: &str) -> Option<&'static str> {
    let e = effort.trim().to_ascii_lowercase();
    if matches!(e.as_str(), "" | "none" | "off" | "disabled") {
        return None;
    }
    let name = target_model
        .rsplit('/')
        .next()
        .unwrap_or(target_model)
        .trim()
        .to_ascii_lowercase();

    // Models known not to accept `reasoning_effort` (sending it risks HTTP 400 or is ignored).
    let gpt_legacy = name
        .strip_prefix("gpt-")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit() && c < '5');
    let no_effort_family = gpt_legacy
        || name.starts_with("chatgpt-4")
        || name.starts_with("llama")
        || name.contains("mistral")
        || name.contains("mixtral")
        || name.contains("neohorse")
        || name.contains("kimi")
        || name.contains("moonshot")
        || name.contains("glm")
        || name.contains("qwen")
        || name.contains("minimax")
        || name.contains("mimo");
    if no_effort_family {
        return None;
    }

    // DeepSeek V4 / V4.1 Flash supports controllable reasoning_effort (low / medium / high / max)
    if name.contains("deepseek") {
        return match e.as_str() {
            "minimal" | "low" => Some("low"),
            "medium" => Some("medium"),
            "max" | "ultra" => Some("max"),
            _ => Some("high"),
        };
    }

    // OpenAI o-series, GPT-5+, Grok 4.5+
    let is_o_series = name.starts_with("o1") || name.starts_with("o3") || name.starts_with("o4");
    let is_gpt5_plus = name
        .strip_prefix("gpt-")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_digit() && c >= '5');
    if is_o_series || is_gpt5_plus || name.starts_with("grok-4.") || name.starts_with("grok-build-")
    {
        return match e.as_str() {
            "minimal" | "low" => Some("low"),
            "medium" => Some("medium"),
            "xhigh" => Some("xhigh"),
            _ => Some("high"),
        };
    }

    // Standard OpenAI 3-tier conservative fallback
    match e.as_str() {
        "minimal" | "low" => Some("low"),
        "medium" => Some("medium"),
        _ => Some("high"),
    }
}

pub fn decode_openai_request(body: &Value) -> Result<CanonicalRequest> {
    let obj = body
        .as_object()
        .context("OpenAI request body must be a JSON object")?;
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("rhythm/auto")
        .to_string();

    let mut system = Vec::new();
    let mut messages = Vec::new();

    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for m in arr {
            let role_str = m.get("role").and_then(Value::as_str).unwrap_or("user");
            if role_str == "system" || role_str == "developer" {
                if let Some(text) = extract_openai_text(m.get("content")) {
                    if !text.trim().is_empty() {
                        system.push(text);
                    }
                }
                continue;
            }
            if role_str == "tool" {
                let id = m
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("call_0")
                    .to_string();
                let content = extract_openai_text(m.get("content")).unwrap_or_default();
                messages.push(CanonicalMessage {
                    role: CanonicalRole::Tool,
                    blocks: vec![ContentBlock::ToolResult {
                        tool_use_id: id,
                        content,
                        is_error: false,
                    }],
                });
                continue;
            }

            let role = if role_str == "assistant" {
                CanonicalRole::Assistant
            } else {
                CanonicalRole::User
            };
            let mut blocks = Vec::new();

            if let Some(reasoning) = m.get("reasoning_content").and_then(Value::as_str) {
                if !reasoning.is_empty() {
                    blocks.push(ContentBlock::Thinking {
                        thinking: reasoning.to_string(),
                        signature: None,
                    });
                }
            }

            match m.get("content") {
                Some(Value::String(s)) if !s.is_empty() => {
                    blocks.push(ContentBlock::Text { text: s.clone() });
                }
                Some(Value::Array(parts)) => {
                    for part in parts {
                        match part.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = part.get("text").and_then(Value::as_str) {
                                    blocks.push(ContentBlock::Text {
                                        text: t.to_string(),
                                    });
                                }
                            }
                            Some("image_url") => {
                                if let Some(url) = part
                                    .get("image_url")
                                    .and_then(|u| u.get("url"))
                                    .and_then(Value::as_str)
                                {
                                    let (media_type, data) = parse_data_url(url);
                                    blocks.push(ContentBlock::Image { media_type, data });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }

            if let Some(calls) = m.get("tool_calls").and_then(Value::as_array) {
                for c in calls {
                    let id = c
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    let func = c.get("function").and_then(Value::as_object);
                    let name = func
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let raw_args = func
                        .and_then(|f| f.get("arguments"))
                        .and_then(Value::as_str)
                        .unwrap_or("{}");
                    let input = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                    blocks.push(ContentBlock::ToolUse { id, name, input });
                }
            }

            messages.push(CanonicalMessage { role, blocks });
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if let Some(func) = t.get("function").and_then(Value::as_object) {
                if let Some(name) = func.get("name").and_then(Value::as_str) {
                    tools.push(CanonicalTool {
                        name: name.to_string(),
                        description: func
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        input_schema: func
                            .get("parameters")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    });
                }
            }
        }
    }

    let raw_effort = obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut thinking_enabled = obj
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        .and_then(|t| match t {
            "enabled" | "adaptive" => Some(true),
            "disabled" => Some(false),
            _ => None,
        })
        .or_else(|| obj.get("enable_thinking").and_then(Value::as_bool));
    let reasoning_effort = match raw_effort {
        Some(e) if matches!(e.to_ascii_lowercase().as_str(), "none" | "off" | "disabled") => {
            thinking_enabled = Some(false);
            None
        }
        Some(e) => {
            if thinking_enabled.is_none() {
                thinking_enabled = Some(true);
            }
            Some(e)
        }
        None => None,
    };

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        stream: obj.get("stream").and_then(Value::as_bool).unwrap_or(false),
        max_tokens: obj
            .get("max_completion_tokens")
            .or_else(|| obj.get("max_tokens"))
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        temperature: obj.get("temperature").and_then(Value::as_f64),
        top_p: obj.get("top_p").and_then(Value::as_f64),
        thinking_enabled,
        reasoning_effort,
    })
}

fn extract_openai_text(val: Option<&Value>) -> Option<String> {
    match val {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(arr)) => {
            let texts: Vec<&str> = arr
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            Some(texts.join("\n"))
        }
        _ => None,
    }
}

fn parse_data_url(url: &str) -> (String, String) {
    if let Some(rest) = url.strip_prefix("data:") {
        if let Some((meta, data)) = rest.split_once(',') {
            let media = meta.split(';').next().unwrap_or("image/png").to_string();
            return (media, data.to_string());
        }
    }
    ("image/png".into(), url.to_string())
}

// ==================== ENCODE REQUESTS (WITH HISTORY SANITIZATION) ====================

pub fn encode_openai_request(req: &CanonicalRequest, target_model: &str) -> Value {
    encode_openai_request_with_policy(
        req,
        target_model,
        ThinkingPolicy::Auto,
        &PlanThinkingCapabilities::default(),
    )
}

pub fn encode_openai_request_with_policy(
    req: &CanonicalRequest,
    target_model: &str,
    policy: ThinkingPolicy,
    caps: &PlanThinkingCapabilities,
) -> Value {
    let mut out_messages = Vec::new();
    if !req.system.is_empty() {
        out_messages.push(json!({
            "role": "system",
            "content": req.system.join("\n\n")
        }));
    }

    for msg in &req.messages {
        // Split out tool_results as OpenAI "tool" role messages (sanitized from Anthropic user blocks).
        let mut tool_results = Vec::new();
        let mut text_parts = Vec::new();
        let mut content_parts = Vec::new();
        let mut tool_calls = Vec::new();
        let mut has_image = false;

        for b in &msg.blocks {
            match b {
                ContentBlock::Text { text } => {
                    text_parts.push(text.clone());
                    content_parts.push(json!({"type": "text", "text": text}));
                }
                ContentBlock::Thinking { .. } => {
                    // History Sanitization: strip Anthropic thinking + signature when crossing to OpenAI Chat.
                }
                ContentBlock::ToolUse { id, name, input } => {
                    tool_calls.push(json!({
                        "id": sanitize_tool_call_id(id),
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": serde_json::to_string(input).unwrap_or_else(|_| "{}".into())
                        }
                    }));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    tool_results.push(json!({
                        "role": "tool",
                        "tool_call_id": sanitize_tool_call_id(tool_use_id),
                        "content": content
                    }));
                }
                ContentBlock::Image { media_type, data } => {
                    has_image = true;
                    let url = if data.starts_with("http://") || data.starts_with("https://") {
                        data.clone()
                    } else {
                        format!("data:{media_type};base64,{data}")
                    };
                    content_parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": url }
                    }));
                }
            }
        }

        for tr in tool_results {
            out_messages.push(tr);
        }

        if msg.role == CanonicalRole::Tool {
            continue;
        }

        let role = match msg.role {
            CanonicalRole::Assistant => "assistant",
            _ => "user",
        };
        if !text_parts.is_empty() || has_image || !tool_calls.is_empty() {
            let mut m = Map::new();
            m.insert("role".into(), Value::String(role.into()));
            if has_image {
                m.insert("content".into(), Value::Array(content_parts));
            } else if !text_parts.is_empty() {
                m.insert("content".into(), Value::String(text_parts.join("\n")));
            } else {
                m.insert("content".into(), Value::Null);
            }
            if !tool_calls.is_empty() {
                m.insert("tool_calls".into(), Value::Array(tool_calls));
            }
            out_messages.push(Value::Object(m));
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(target_model.into()));
    body.insert("messages".into(), Value::Array(out_messages));
    body.insert("stream".into(), Value::Bool(req.stream));
    if req.stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if let Some(mt) = req.max_tokens {
        if is_openai_reasoning_family(target_model) {
            body.insert("max_completion_tokens".into(), json!(mt));
        } else {
            body.insert("max_tokens".into(), json!(mt));
        }
    }
    if let Some(temp) = req.temperature {
        body.insert("temperature".into(), json!(temp));
    }
    if let Some(tp) = req.top_p {
        body.insert("top_p".into(), json!(tp));
    }
    apply_openai_thinking_params(
        &mut body,
        target_model,
        req.thinking_enabled,
        req.reasoning_effort.as_deref(),
        policy,
        caps,
    );
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description.clone().unwrap_or_default(),
                        "parameters": t.input_schema
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

pub fn encode_anthropic_request(
    req: &CanonicalRequest,
    target_model: &str,
    sanitize_foreign_thinking: bool,
) -> Value {
    let mut out_messages: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let role = match msg.role {
            CanonicalRole::Assistant => "assistant",
            CanonicalRole::User | CanonicalRole::Tool => "user",
        };
        let mut blocks = Vec::new();
        for b in &msg.blocks {
            match b {
                ContentBlock::Text { text } => {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                ContentBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    if !sanitize_foreign_thinking {
                        if let Some(sig) = signature {
                            blocks.push(json!({
                                "type": "thinking",
                                "thinking": thinking,
                                "signature": sig
                            }));
                        }
                    }
                }
                ContentBlock::ToolUse { id, name, input } => {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": sanitize_tool_call_id(id),
                        "name": name,
                        "input": input
                    }));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": sanitize_tool_call_id(tool_use_id),
                        "content": content,
                        "is_error": is_error
                    }));
                }
                ContentBlock::Image { media_type, data } => {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": media_type,
                            "data": data
                        }
                    }));
                }
            }
        }
        if blocks.is_empty() {
            continue;
        }
        // Merge consecutive user messages (e.g., multiple OpenAI tool role messages).
        if role == "user" {
            if let Some(last) = out_messages.last_mut() {
                if last.get("role").and_then(Value::as_str) == Some("user") {
                    if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) {
                        arr.extend(blocks);
                        continue;
                    }
                }
            }
        }
        out_messages.push(json!({"role": role, "content": blocks}));
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(target_model.into()));
    // Clamp max_tokens to Anthropic's 64K ceiling so OpenAI clients requesting 128K/131K
    // (ZCode / DSH / OpenCode) never trigger an upstream HTTP 400 max_tokens overflow.
    body.insert(
        "max_tokens".into(),
        json!(req.max_tokens.unwrap_or(8192).clamp(1, 64_000)),
    );
    body.insert("messages".into(), Value::Array(out_messages));
    body.insert("stream".into(), Value::Bool(req.stream));
    if !req.system.is_empty() {
        body.insert("system".into(), Value::String(req.system.join("\n\n")));
    }
    if let Some(temp) = req.temperature {
        body.insert("temperature".into(), json!(temp));
    }
    if let Some(tp) = req.top_p {
        body.insert("top_p".into(), json!(tp));
    }
    if req.thinking_enabled == Some(false) {
        body.insert("thinking".into(), json!({ "type": "disabled" }));
    } else if let Some(effort) = &req.reasoning_effort {
        body.insert("thinking".into(), json!({ "type": "adaptive" }));
        body.insert("output_config".into(), json!({ "effort": effort }));
    } else if req.thinking_enabled == Some(true) {
        body.insert("thinking".into(), json!({ "type": "adaptive" }));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description.clone().unwrap_or_default(),
                    "input_schema": t.input_schema
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

fn sanitize_tool_call_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "call_0".into()
    } else {
        cleaned
    }
}

// ==================== NON-STREAMING RESPONSE TRANSLATION ====================

pub fn decode_openai_response(body: &Value) -> Result<CanonicalResponse> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("msg_rhythm")
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .context("OpenAI response missing choices[0]")?;
    let msg = choice
        .get("message")
        .context("OpenAI response missing choice.message")?;

    let mut blocks = Vec::new();
    if let Some(reasoning) = msg.get("reasoning_content").and_then(Value::as_str) {
        if !reasoning.is_empty() {
            blocks.push(ContentBlock::Thinking {
                thinking: reasoning.to_string(),
                signature: None,
            });
        }
    }
    if let Some(text) = msg.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            blocks.push(ContentBlock::Text {
                text: text.to_string(),
            });
        }
    }
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for c in calls {
            let call_id = c
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call_0")
                .to_string();
            let func = c.get("function").and_then(Value::as_object);
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args_str = func
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let input = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
            blocks.push(ContentBlock::ToolUse {
                id: call_id,
                name,
                input,
            });
        }
    }

    let stop_reason = match choice.get("finish_reason").and_then(Value::as_str) {
        Some("tool_calls") => "tool_use",
        Some("length") => "max_tokens",
        _ => "end_turn",
    }
    .to_string();

    let usage = extract_openai_usage(body.get("usage"));

    Ok(CanonicalResponse {
        id,
        model,
        blocks,
        stop_reason,
        usage,
    })
}

pub fn decode_anthropic_response(body: &Value) -> Result<CanonicalResponse> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("msg_rhythm")
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut blocks = Vec::new();
    if let Some(arr) = body.get("content").and_then(Value::as_array) {
        for b in arr {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        blocks.push(ContentBlock::Text {
                            text: t.to_string(),
                        });
                    }
                }
                Some("thinking") => {
                    if let Some(t) = b.get("thinking").and_then(Value::as_str) {
                        blocks.push(ContentBlock::Thinking {
                            thinking: t.to_string(),
                            signature: b
                                .get("signature")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        });
                    }
                }
                Some("tool_use") => {
                    blocks.push(ContentBlock::ToolUse {
                        id: b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string(),
                        name: b
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        input: b.get("input").cloned().unwrap_or_else(|| json!({})),
                    });
                }
                _ => {}
            }
        }
    }

    let stop_reason = body
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn")
        .to_string();

    let usage = extract_anthropic_usage(body.get("usage"));
    Ok(CanonicalResponse {
        id,
        model,
        blocks,
        stop_reason,
        usage,
    })
}

pub fn encode_anthropic_response(resp: &CanonicalResponse, client_model: &str) -> Value {
    let mut content = Vec::new();
    for b in &resp.blocks {
        match b {
            ContentBlock::Text { text } => content.push(json!({"type": "text", "text": text})),
            ContentBlock::Thinking {
                thinking,
                signature,
            } => {
                let mut o = json!({"type": "thinking", "thinking": thinking});
                if let Some(sig) = signature {
                    o["signature"] = json!(sig);
                }
                content.push(o);
            }
            ContentBlock::ToolUse { id, name, input } => {
                content.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input
                }));
            }
            _ => {}
        }
    }
    json!({
        "id": resp.id,
        "type": "message",
        "role": "assistant",
        "model": client_model,
        "content": content,
        "stop_reason": resp.stop_reason,
        "stop_sequence": null,
        "usage": {
            "input_tokens": resp.usage.input_tokens,
            "output_tokens": resp.usage.output_tokens,
            "cache_read_input_tokens": resp.usage.cache_read_tokens,
            "cache_creation_input_tokens": resp.usage.cache_write_tokens
        }
    })
}

pub fn encode_openai_response(resp: &CanonicalResponse, client_model: &str) -> Value {
    let mut texts = Vec::new();
    let mut reasoning = Vec::new();
    let mut tool_calls = Vec::new();

    for b in &resp.blocks {
        match b {
            ContentBlock::Text { text } => texts.push(text.clone()),
            ContentBlock::Thinking { thinking, .. } => reasoning.push(thinking.clone()),
            ContentBlock::ToolUse { id, name, input } => {
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": serde_json::to_string(input).unwrap_or_else(|_| "{}".into())
                    }
                }));
            }
            _ => {}
        }
    }

    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    if texts.is_empty() && !tool_calls.is_empty() {
        message.insert("content".into(), Value::Null);
    } else {
        message.insert("content".into(), json!(texts.join("\n")));
    }
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), json!(reasoning.join("\n")));
    }
    if !tool_calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(tool_calls));
    }

    let finish_reason = match resp.stop_reason.as_str() {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        _ => "stop",
    };

    json!({
        "id": resp.id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": client_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason
        }],
        "usage": {
            "prompt_tokens": resp.usage.input_tokens,
            "completion_tokens": resp.usage.output_tokens,
            "total_tokens": resp.usage.input_tokens + resp.usage.output_tokens,
            "prompt_tokens_details": {
                "cached_tokens": resp.usage.cache_read_tokens
            }
        }
    })
}

pub fn extract_openai_usage(u: Option<&Value>) -> CanonicalUsage {
    let Some(u) = u else {
        return CanonicalUsage::default();
    };
    let input = u.get("prompt_tokens").and_then(Value::as_i64).unwrap_or(0);
    let output = u
        .get("completion_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_i64)
        .or_else(|| u.get("prompt_cache_hit_tokens").and_then(Value::as_i64))
        .unwrap_or(0);
    let reasoning = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    CanonicalUsage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: reasoning,
        cache_read_tokens: cached,
        cache_write_tokens: 0,
    }
}

pub fn extract_anthropic_usage(u: Option<&Value>) -> CanonicalUsage {
    let Some(u) = u else {
        return CanonicalUsage::default();
    };
    CanonicalUsage {
        input_tokens: u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0),
        reasoning_tokens: 0,
        cache_read_tokens: u
            .get("cache_read_input_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cache_write_tokens: u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
    }
}

/// Zero-buffering SSE pass-through observer that captures Anthropic (`message_start` / `message_delta`)
/// and OpenAI (`usage` chunk) token metrics plus streamed output character count as bytes stream to the client.
pub fn observe_sse_usage_stream<F>(mut inner: ByteStream, on_finish: F) -> ByteStream
where
    F: FnOnce(CanonicalUsage, usize) + Send + 'static,
{
    let stream = async_stream::stream! {
        let mut buf = String::new();
        let mut usage = CanonicalUsage::default();
        let mut streamed_output_chars: usize = 0;
        while let Some(item) = inner.next().await {
            if let Ok(ref bytes) = item {
                buf.push_str(&String::from_utf8_lossy(bytes));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim_end_matches('\r');
                    if let Some(raw_data) = line.strip_prefix("data:") {
                        let trimmed = raw_data.trim();
                        if trimmed.starts_with('{') {
                            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                                // Count streamed output chars (fallback when upstream omits SSE usage)
                                if let Some(choices) = val.get("choices").and_then(Value::as_array) {
                                    for ch in choices {
                                        if let Some(d) = ch.get("delta") {
                                            if let Some(s) = d.get("content").and_then(Value::as_str) {
                                                streamed_output_chars += s.chars().count();
                                            }
                                            if let Some(s) = d.get("reasoning_content").and_then(Value::as_str) {
                                                streamed_output_chars += s.chars().count();
                                            }
                                            if let Some(tcs) = d.get("tool_calls").and_then(Value::as_array) {
                                                for tc in tcs {
                                                    if let Some(a) = tc.get("function").and_then(|f| f.get("arguments")).and_then(Value::as_str) {
                                                        streamed_output_chars += a.chars().count();
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(d) = val.get("delta") {
                                    if let Some(s) = d.as_str() {
                                        // OpenAI Responses API: `response.output_text.delta` / `reasoning_summary_text.delta` / `function_call_arguments.delta`
                                        streamed_output_chars += s.chars().count();
                                    } else {
                                        for key in ["text", "thinking", "partial_json"] {
                                            if let Some(s) = d.get(key).and_then(Value::as_str) {
                                                streamed_output_chars += s.chars().count();
                                            }
                                        }
                                    }
                                }

                                // OpenAI Responses API `response.completed`: `{"type":"response.completed","response":{"usage":{...}}}`
                                if let Some(ru) = val.get("response").and_then(|r| r.get("usage")) {
                                    let inp = ru.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                                    let out = ru.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                                    let cached = ru
                                        .get("input_tokens_details")
                                        .and_then(|d| d.get("cached_tokens"))
                                        .and_then(Value::as_i64)
                                        .unwrap_or(0);
                                    let reas = ru
                                        .get("output_tokens_details")
                                        .and_then(|d| d.get("reasoning_tokens"))
                                        .and_then(Value::as_i64)
                                        .unwrap_or(0);
                                    if inp > 0 {
                                        usage.input_tokens = inp;
                                    }
                                    if out > 0 {
                                        usage.output_tokens = out;
                                    }
                                    if cached > 0 {
                                        usage.cache_read_tokens = cached;
                                    }
                                    if reas > 0 {
                                        usage.reasoning_tokens = reas;
                                    }
                                }

                                // Anthropic `message_start`: `{"type":"message_start","message":{"usage":{...}}}`
                                if let Some(mu) = val.get("message").and_then(|m| m.get("usage")) {
                                    let u = extract_anthropic_usage(Some(mu));
                                    if u.input_tokens > 0 {
                                        usage.input_tokens = u.input_tokens;
                                    }
                                    if u.output_tokens > 0 {
                                        usage.output_tokens = u.output_tokens;
                                    }
                                    if u.cache_read_tokens > 0 {
                                        usage.cache_read_tokens = u.cache_read_tokens;
                                    }
                                    if u.cache_write_tokens > 0 {
                                        usage.cache_write_tokens = u.cache_write_tokens;
                                    }
                                }
                                // Top-level `usage` (Anthropic `message_delta` or OpenAI final chunk)
                                if let Some(u_val) = val.get("usage") {
                                    if u_val.get("prompt_tokens").is_some() || u_val.get("completion_tokens").is_some() {
                                        let u = extract_openai_usage(Some(u_val));
                                        if u.input_tokens > 0 {
                                            usage.input_tokens = u.input_tokens;
                                        }
                                        if u.output_tokens > 0 {
                                            usage.output_tokens = u.output_tokens;
                                        }
                                        if u.reasoning_tokens > 0 {
                                            usage.reasoning_tokens = u.reasoning_tokens;
                                        }
                                        if u.cache_read_tokens > 0 {
                                            usage.cache_read_tokens = u.cache_read_tokens;
                                        }
                                    } else {
                                        let u = extract_anthropic_usage(Some(u_val));
                                        if u.input_tokens > 0 {
                                            usage.input_tokens = u.input_tokens;
                                        }
                                        if u.output_tokens > 0 {
                                            usage.output_tokens = u.output_tokens;
                                        }
                                        if u.cache_read_tokens > 0 {
                                            usage.cache_read_tokens = u.cache_read_tokens;
                                        }
                                        if u.cache_write_tokens > 0 {
                                            usage.cache_write_tokens = u.cache_write_tokens;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    buf.drain(..=pos);
                }
            }
            yield item;
        }
        on_finish(usage, streamed_output_chars);
    };
    Box::pin(stream)
}

// ==================== STREAMING SSE BRIDGE ====================

pub type ByteStream =
    Pin<Box<dyn Stream<Item = std::result::Result<Bytes, std::io::Error>> + Send>>;

/// Interval between gateway-synthesized SSE `event: ping` keep-alives. Anthropic clients
/// (Claude Code) treat a long byte-silent stream as a dead gateway, so anything well under a
/// minute keeps the connection demonstrably alive.
pub const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// Anthropic SSE keep-alive frame. `ping` events are valid at any point in a Messages stream
/// (before `message_start` included) and are ignored by clients.
pub const SSE_PING_FRAME: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";

/// Wraps an SSE byte stream so an `event: ping` keep-alive is emitted whenever the inner stream
/// has been silent for `interval`. Pings are only injected at SSE frame boundaries (right after
/// a blank line) so an in-flight event that was split across chunks is never corrupted.
pub fn with_sse_keepalive(inner: ByteStream, interval: Duration) -> ByteStream {
    let stream = async_stream::stream! {
        let mut inner = inner;
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await; // consume the immediate first tick
        let mut tail: Vec<u8> = Vec::with_capacity(8);
        let mut at_boundary = true;
        loop {
            tokio::select! {
                biased;
                item = inner.next() => {
                    match item {
                        Some(Ok(bytes)) => {
                            at_boundary = sse_ends_at_boundary(&mut tail, &bytes);
                            yield Ok(bytes);
                        }
                        Some(Err(e)) => {
                            yield Err(e);
                            return;
                        }
                        None => return,
                    }
                }
                _ = ticker.tick() => {
                    if at_boundary {
                        yield Ok(Bytes::from_static(SSE_PING_FRAME));
                    }
                }
            }
        }
    };
    Box::pin(stream)
}

/// Tracks the last few bytes of the SSE stream and reports whether the stream currently ends
/// on a frame boundary (`\n\n` or `\r\n\r\n`).
fn sse_ends_at_boundary(tail: &mut Vec<u8>, chunk: &[u8]) -> bool {
    tail.extend_from_slice(chunk);
    if tail.len() > 4 {
        let cut = tail.len() - 4;
        tail.drain(..cut);
    }
    let n = tail.len();
    (n >= 2 && tail[n - 1] == b'\n' && tail[n - 2] == b'\n')
        || (n >= 4 && tail[n - 4..] == *b"\r\n\r\n")
}

/// Translates an upstream OpenAI SSE byte stream into an Anthropic Messages SSE byte stream.
pub fn openai_sse_to_anthropic_sse<S>(upstream: S, client_model: String) -> ByteStream
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let mut upstream = Box::pin(upstream);
    let msg_id = format!("msg_{}", Uuid::new_v4().simple());
    let stream = async_stream::stream! {
        let mut buf = String::new();
        let mut started = false;
        let mut thinking_block_open = false;
        let mut text_block_open = false;
        let mut next_block_idx: usize = 0;
        let mut open_tool_blocks: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        let mut stop_reason = "end_turn".to_string();
        let mut usage = CanonicalUsage::default();

        while let Some(chunk) = upstream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    yield Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
                    return;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data:") else {
                    // SSE comment line from the upstream (e.g. `: ping`, `: OPENROUTER PROCESSING`)
                    // is an upstream keep-alive. Re-emit it as an Anthropic `ping` event so the
                    // client still sees liveness through the translation layer.
                    if line.starts_with(':') {
                        yield Ok(Bytes::from_static(SSE_PING_FRAME));
                    }
                    continue;
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(data) else { continue };

                // Some relays answer HTTP 200 with `data: {"error": {...}}` and no `choices`.
                // Surface it as an Anthropic `error` event instead of silently dropping it.
                if val.get("choices").is_none() {
                    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
                        let err_obj = if err.is_object() {
                            err.clone()
                        } else {
                            json!({
                                "type": "api_error",
                                "message": err.as_str().unwrap_or("upstream error")
                            })
                        };
                        let ev = json!({ "type": "error", "error": err_obj });
                        yield Ok(Bytes::from(format!("event: error\ndata: {ev}\n\n")));
                        return;
                    }
                }

                if let Some(u) = val.get("usage") {
                    usage = extract_openai_usage(Some(u));
                }

                if !started {
                    started = true;
                    let ev = json!({
                        "type": "message_start",
                        "message": {
                            "id": msg_id,
                            "type": "message",
                            "role": "assistant",
                            "model": client_model,
                            "content": [],
                            "stop_reason": null,
                            "stop_sequence": null,
                            "usage": { "input_tokens": 0, "output_tokens": 0 }
                        }
                    });
                    yield Ok(Bytes::from(format!("event: message_start\ndata: {ev}\n\n")));
                }

                if let Some(choice) = val.get("choices").and_then(Value::as_array).and_then(|c| c.first()) {
                    if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                        stop_reason = match fr {
                            "tool_calls" => "tool_use",
                            "length" => "max_tokens",
                            _ => "end_turn",
                        }.to_string();
                    }
                    if let Some(delta) = choice.get("delta") {
                        let reasoning_chunk = delta
                            .get("reasoning_content")
                            .or_else(|| delta.get("reasoning"))
                            .and_then(Value::as_str);
                        if let Some(reasoning) = reasoning_chunk {
                            if !reasoning.is_empty() {
                                if text_block_open {
                                    text_block_open = false;
                                    let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
                                    yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
                                    next_block_idx += 1;
                                }
                                if !thinking_block_open {
                                    thinking_block_open = true;
                                    let idx = next_block_idx;
                                    let start_ev = json!({
                                        "type": "content_block_start",
                                        "index": idx,
                                        "content_block": { "type": "thinking", "thinking": "" }
                                    });
                                    yield Ok(Bytes::from(format!("event: content_block_start\ndata: {start_ev}\n\n")));
                                }
                                let delta_ev = json!({
                                    "type": "content_block_delta",
                                    "index": next_block_idx,
                                    "delta": { "type": "thinking_delta", "thinking": reasoning }
                                });
                                yield Ok(Bytes::from(format!("event: content_block_delta\ndata: {delta_ev}\n\n")));
                            }
                        }
                        if let Some(text) = delta.get("content").and_then(Value::as_str) {
                            if !text.is_empty() {
                                if thinking_block_open {
                                    thinking_block_open = false;
                                    let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
                                    yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
                                    next_block_idx += 1;
                                }
                                if !text_block_open {
                                    text_block_open = true;
                                    let idx = next_block_idx;
                                    let start_ev = json!({
                                        "type": "content_block_start",
                                        "index": idx,
                                        "content_block": { "type": "text", "text": "" }
                                    });
                                    yield Ok(Bytes::from(format!("event: content_block_start\ndata: {start_ev}\n\n")));
                                }
                                let delta_ev = json!({
                                    "type": "content_block_delta",
                                    "index": next_block_idx,
                                    "delta": { "type": "text_delta", "text": text }
                                });
                                yield Ok(Bytes::from(format!("event: content_block_delta\ndata: {delta_ev}\n\n")));
                            }
                        }
                        if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                            if thinking_block_open {
                                thinking_block_open = false;
                                let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
                                yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
                                next_block_idx += 1;
                            }
                            if text_block_open {
                                text_block_open = false;
                                let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
                                yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
                                next_block_idx += 1;
                            }
                            for tc in tcs {
                                let oai_idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let anth_idx = if let Some(&idx) = open_tool_blocks.get(&oai_idx) {
                                    idx
                                } else {
                                    let idx = next_block_idx;
                                    next_block_idx += 1;
                                    open_tool_blocks.insert(oai_idx, idx);
                                    let call_id = tc.get("id").and_then(Value::as_str).unwrap_or("call_0");
                                    let name = tc.get("function").and_then(|f| f.get("name")).and_then(Value::as_str).unwrap_or("");
                                    let start_ev = json!({
                                        "type": "content_block_start",
                                        "index": idx,
                                        "content_block": {
                                            "type": "tool_use",
                                            "id": call_id,
                                            "name": name,
                                            "input": {}
                                        }
                                    });
                                    yield Ok(Bytes::from(format!("event: content_block_start\ndata: {start_ev}\n\n")));
                                    idx
                                };
                                if let Some(args) = tc.get("function").and_then(|f| f.get("arguments")).and_then(Value::as_str) {
                                    if !args.is_empty() {
                                        let delta_ev = json!({
                                            "type": "content_block_delta",
                                            "index": anth_idx,
                                            "delta": { "type": "input_json_delta", "partial_json": args }
                                        });
                                        yield Ok(Bytes::from(format!("event: content_block_delta\ndata: {delta_ev}\n\n")));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !started {
            // Upstream closed the stream without a single usable `data:` chunk (empty body,
            // non-SSE payload, or an error relayed without `choices`). A `message_delta` +
            // `message_stop` pair with no preceding `message_start` is not a valid Anthropic
            // stream, so surface an `error` event instead.
            let ev = json!({
                "type": "error",
                "error": {
                    "type": "api_error",
                    "message": "upstream stream ended before any response data was received"
                }
            });
            yield Ok(Bytes::from(format!("event: error\ndata: {ev}\n\n")));
            return;
        }

        if thinking_block_open {
            let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
            yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
            next_block_idx += 1;
        }
        if text_block_open {
            let stop_ev = json!({"type": "content_block_stop", "index": next_block_idx});
            yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
        }
        for (_, idx) in open_tool_blocks {
            let stop_ev = json!({"type": "content_block_stop", "index": idx});
            yield Ok(Bytes::from(format!("event: content_block_stop\ndata: {stop_ev}\n\n")));
        }
        let msg_delta = json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason, "stop_sequence": null },
            "usage": {
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "cache_read_input_tokens": usage.cache_read_tokens
            }
        });
        yield Ok(Bytes::from(format!("event: message_delta\ndata: {msg_delta}\n\n")));
        yield Ok(Bytes::from("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"));
    };
    Box::pin(stream)
}

/// Translates an upstream Anthropic SSE byte stream into an OpenAI Chat Completions SSE byte stream.
pub fn anthropic_sse_to_openai_sse<S>(upstream: S, client_model: String) -> ByteStream
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let mut upstream = Box::pin(upstream);
    let chunk_id = format!("chatcmpl_{}", Uuid::new_v4().simple());
    let created = chrono::Utc::now().timestamp();
    let stream = async_stream::stream! {
        let mut buf = String::new();
        let mut next_tool_idx: usize = 0;
        let mut active_tool_idx: Option<usize> = None;
        let mut sent_role = false;
        let mut finish_reason = "stop".to_string();
        let mut input_tokens: i64 = 0;
        let mut output_tokens: i64 = 0;
        let mut cache_read_tokens: i64 = 0;
        let mut cache_write_tokens: i64 = 0;

        while let Some(chunk) = upstream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    yield Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
                    return;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                let Ok(val) = serde_json::from_str::<Value>(data) else { continue };
                match val.get("type").and_then(Value::as_str) {
                    Some("message_start") => {
                        if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                            let parsed = extract_anthropic_usage(Some(u));
                            if parsed.input_tokens > 0 {
                                input_tokens = parsed.input_tokens;
                            }
                            if parsed.output_tokens > 0 {
                                output_tokens = parsed.output_tokens;
                            }
                            if parsed.cache_read_tokens > 0 {
                                cache_read_tokens = parsed.cache_read_tokens;
                            }
                            if parsed.cache_write_tokens > 0 {
                                cache_write_tokens = parsed.cache_write_tokens;
                            }
                        }
                    }
                    Some("content_block_start") => {
                        active_tool_idx = None;
                        if let Some(cb) = val.get("content_block") {
                            if cb.get("type").and_then(Value::as_str) == Some("tool_use") {
                                let idx = next_tool_idx;
                                next_tool_idx += 1;
                                active_tool_idx = Some(idx);
                                let id = cb.get("id").and_then(Value::as_str).unwrap_or("call_0");
                                let name = cb.get("name").and_then(Value::as_str).unwrap_or("");
                                let mut delta = Map::new();
                                if !sent_role {
                                    delta.insert("role".into(), Value::String("assistant".into()));
                                    sent_role = true;
                                }
                                delta.insert(
                                    "tool_calls".into(),
                                    json!([{
                                        "index": idx,
                                        "id": id,
                                        "type": "function",
                                        "function": { "name": name, "arguments": "" }
                                    }]),
                                );
                                let out = json!({
                                    "id": chunk_id,
                                    "object": "chat.completion.chunk",
                                    "created": created,
                                    "model": client_model,
                                    "choices": [{
                                        "index": 0,
                                        "delta": Value::Object(delta),
                                        "finish_reason": null
                                    }]
                                });
                                yield Ok(Bytes::from(format!("data: {out}\n\n")));
                            }
                        }
                    }
                    Some("content_block_delta") => {
                        if let Some(delta_in) = val.get("delta") {
                            match delta_in.get("type").and_then(Value::as_str) {
                                Some("thinking_delta") => {
                                    let thinking = delta_in.get("thinking").and_then(Value::as_str).unwrap_or("");
                                    if !thinking.is_empty() {
                                        let mut delta = Map::new();
                                        if !sent_role {
                                            delta.insert("role".into(), Value::String("assistant".into()));
                                            sent_role = true;
                                        }
                                        delta.insert("reasoning_content".into(), Value::String(thinking.into()));
                                        let out = json!({
                                            "id": chunk_id,
                                            "object": "chat.completion.chunk",
                                            "created": created,
                                            "model": client_model,
                                            "choices": [{
                                                "index": 0,
                                                "delta": Value::Object(delta),
                                                "finish_reason": null
                                            }]
                                        });
                                        yield Ok(Bytes::from(format!("data: {out}\n\n")));
                                    }
                                }
                                Some("text_delta") => {
                                    let text = delta_in.get("text").and_then(Value::as_str).unwrap_or("");
                                    let mut delta = Map::new();
                                    if !sent_role {
                                        delta.insert("role".into(), Value::String("assistant".into()));
                                        sent_role = true;
                                    }
                                    delta.insert("content".into(), Value::String(text.into()));
                                    let out = json!({
                                        "id": chunk_id,
                                        "object": "chat.completion.chunk",
                                        "created": created,
                                        "model": client_model,
                                        "choices": [{
                                            "index": 0,
                                            "delta": Value::Object(delta),
                                            "finish_reason": null
                                        }]
                                    });
                                    yield Ok(Bytes::from(format!("data: {out}\n\n")));
                                }
                                Some("input_json_delta") => {
                                    let part = delta_in.get("partial_json").and_then(Value::as_str).unwrap_or("");
                                    let idx = active_tool_idx.unwrap_or_else(|| next_tool_idx.saturating_sub(1));
                                    let out = json!({
                                        "id": chunk_id,
                                        "object": "chat.completion.chunk",
                                        "created": created,
                                        "model": client_model,
                                        "choices": [{
                                            "index": 0,
                                            "delta": {
                                                "tool_calls": [{
                                                    "index": idx,
                                                    "function": { "arguments": part }
                                                }]
                                            },
                                            "finish_reason": null
                                        }]
                                    });
                                    yield Ok(Bytes::from(format!("data: {out}\n\n")));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("content_block_stop") => {
                        active_tool_idx = None;
                    }
                    Some("message_delta") => {
                        if let Some(sr) = val.get("delta").and_then(|d| d.get("stop_reason")).and_then(Value::as_str) {
                            finish_reason = match sr {
                                "tool_use" => "tool_calls",
                                "max_tokens" => "length",
                                _ => "stop",
                            }.to_string();
                        }
                        if let Some(u) = val.get("usage") {
                            let parsed = extract_anthropic_usage(Some(u));
                            if parsed.input_tokens > 0 {
                                input_tokens = parsed.input_tokens;
                            }
                            if parsed.output_tokens > 0 {
                                output_tokens = parsed.output_tokens;
                            }
                            if parsed.cache_read_tokens > 0 {
                                cache_read_tokens = parsed.cache_read_tokens;
                            }
                            if parsed.cache_write_tokens > 0 {
                                cache_write_tokens = parsed.cache_write_tokens;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let end = json!({
            "id": chunk_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": client_model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": finish_reason }]
        });
        yield Ok(Bytes::from(format!("data: {end}\n\n")));
        let total_prompt = input_tokens + cache_read_tokens + cache_write_tokens;
        if total_prompt > 0 || output_tokens > 0 {
            let usage_chunk = json!({
                "id": chunk_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": client_model,
                "choices": [],
                "usage": {
                    "prompt_tokens": total_prompt,
                    "completion_tokens": output_tokens,
                    "total_tokens": total_prompt + output_tokens,
                    "prompt_tokens_details": {
                        "cached_tokens": cache_read_tokens
                    }
                }
            });
            yield Ok(Bytes::from(format!("data: {usage_chunk}\n\n")));
        }
        yield Ok(Bytes::from("data: [DONE]\n\n"));
    };
    Box::pin(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_to_openai_sanitizes_thinking_and_preserves_tools() {
        let anth = json!({
            "model": "claude-opus-4-6",
            "system": [{ "type": "text", "text": "You are a coder.", "cache_control": { "type": "ephemeral" } }],
            "messages": [
                { "role": "user", "content": "<system-reminder>noise</system-reminder>Fix deadlock" },
                {
                    "role": "assistant",
                    "content": [
                        { "type": "thinking", "thinking": "secret", "signature": "sig_123" },
                        { "type": "tool_use", "id": "toolu_01", "name": "read_file", "input": { "path": "a.rs" } }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "tool_result", "tool_use_id": "toolu_01", "content": "fn main() {}" }
                    ]
                }
            ],
            "tools": [{ "name": "read_file", "description": "read", "input_schema": { "type": "object" } }]
        });

        let ir = decode_anthropic_request(&anth).unwrap();
        assert_eq!(ir.latest_user_query(), "Fix deadlock");
        assert!(ir.is_tool_result_turn());

        let oai = encode_openai_request(&ir, "deepseek-v4-pro");
        assert_eq!(oai["model"], "deepseek-v4-pro");
        let serialized = oai.to_string();
        assert!(!serialized.contains("sig_123"));
        assert!(!serialized.contains("cache_control"));
        assert_eq!(oai["messages"][3]["role"], "tool");
        assert_eq!(oai["messages"][3]["tool_call_id"], "toolu_01");
    }

    #[test]
    fn openai_response_converts_to_anthropic() {
        let oai_resp = json!({
            "id": "chatcmpl_1",
            "model": "deepseek-v4-pro",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Done!" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 15, "prompt_tokens_details": { "cached_tokens": 80 } }
        });
        let ir = decode_openai_response(&oai_resp).unwrap();
        assert_eq!(ir.usage.cache_read_tokens, 80);
        let anth = encode_anthropic_response(&ir, "claude-opus-4-6");
        assert_eq!(anth["model"], "claude-opus-4-6");
        assert_eq!(anth["content"][0]["text"], "Done!");
        assert_eq!(anth["usage"]["cache_read_input_tokens"], 80);
    }

    #[test]
    fn anthropic_effort_maps_to_openai_reasoning_effort_per_model() {
        for (effort, expected) in [
            ("low", "low"),
            ("medium", "medium"),
            ("high", "high"),
            ("max", "max"),
        ] {
            let anth = json!({
                "model": "claude-fable-rr-123456",
                "thinking": { "type": "adaptive" },
                "output_config": { "effort": effort },
                "messages": [{ "role": "user", "content": "Solve this" }]
            });
            let ir = decode_anthropic_request(&anth).unwrap();
            assert_eq!(ir.reasoning_effort.as_deref(), Some(effort));

            let ds = encode_openai_request(&ir, "deepseek-v4-1-flash-1017");
            assert_eq!(ds["thinking"]["type"], "enabled");
            assert_eq!(ds["reasoning_effort"], expected);
            assert!(ds.get("output_config").is_none());
            assert_eq!(
                summarize_thinking_params(&anth).as_deref(),
                Some(format!("thinking=adaptive · output_config.effort={effort}").as_str())
            );
            assert_eq!(
                summarize_thinking_params(&ds).as_deref(),
                Some(format!("thinking=enabled · reasoning_effort={expected}").as_str())
            );

            // Qwen uses binary enable_thinking toggle without reasoning_effort
            let qwen = encode_openai_request(&ir, "qwen3-8-flash");
            assert_eq!(qwen["enable_thinking"], true);
            assert!(qwen.get("reasoning_effort").is_none());

            // GLM / Kimi use binary thinking toggle without reasoning_effort
            for bin_model in ["glm-5-4", "kimi-k3"] {
                let out = encode_openai_request(&ir, bin_model);
                assert_eq!(out["thinking"]["type"], "enabled");
                assert!(out.get("reasoning_effort").is_none());
            }

            // NeoHorse / GPT-4o omit reasoning_effort to avoid upstream 400
            for no_effort in ["neohorse-1-5-flash-preview", "gpt-4o"] {
                let out = encode_openai_request(&ir, no_effort);
                assert!(
                    out.get("reasoning_effort").is_none(),
                    "{no_effort} should not receive reasoning_effort"
                );
            }
        }

        // Explicitly disabled thinking must NOT forward reasoning_effort and explicitly sends thinking=disabled for DeepSeek
        let disabled = json!({
            "model": "claude-fable-rr-123456",
            "thinking": { "type": "disabled" },
            "output_config": { "effort": "high" },
            "messages": [{ "role": "user", "content": "Hi" }]
        });
        let ir_disabled = decode_anthropic_request(&disabled).unwrap();
        assert_eq!(ir_disabled.thinking_enabled, Some(false));
        assert_eq!(ir_disabled.reasoning_effort, None);
        let ds_off = encode_openai_request(&ir_disabled, "deepseek-v4-1-flash-1017");
        assert_eq!(ds_off["thinking"]["type"], "disabled");
        assert!(ds_off.get("reasoning_effort").is_none());
        assert_eq!(
            summarize_thinking_params(&ds_off).as_deref(),
            Some("thinking=disabled")
        );
        assert_eq!(
            encode_openai_request(&ir_disabled, "qwen3-8-flash")["enable_thinking"],
            false
        );

        // Legacy budget_tokens fallback when output_config.effort is absent
        let budgeted = json!({
            "model": "claude-fable-rr-123456",
            "thinking": { "type": "enabled", "budget_tokens": 2048 },
            "messages": [{ "role": "user", "content": "Hi" }]
        });
        let ir_budgeted = decode_anthropic_request(&budgeted).unwrap();
        assert_eq!(ir_budgeted.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(
            encode_openai_request(&ir_budgeted, "deepseek-v4-1-flash-1017")["reasoning_effort"],
            "low"
        );

        // Layer 1 (Provider metadata): provider reports supported_efforts=["low","high"] -> medium clamps to high
        let provider_caps = PlanThinkingCapabilities {
            supports_reasoning: Some(true),
            supports_effort: Some(true),
            supported_efforts: vec!["low".into(), "high".into()],
            learned_no_effort: false,
            learned_no_thinking_param: false,
        };
        let med_anth = json!({
            "model": "claude-fable-rr-123456",
            "thinking": { "type": "adaptive" },
            "output_config": { "effort": "medium" },
            "messages": [{ "role": "user", "content": "Hi" }]
        });
        let ir_med = decode_anthropic_request(&med_anth).unwrap();
        let out_l1 = encode_openai_request_with_policy(
            &ir_med,
            "qwen4-max",
            ThinkingPolicy::Auto,
            &provider_caps,
        );
        assert_eq!(out_l1["reasoning_effort"], "high");

        // Layer 2 (Self-learned 400 fallback): learned_no_effort omits reasoning_effort while preserving thinking toggle
        let learned_caps = PlanThinkingCapabilities {
            learned_no_effort: true,
            ..Default::default()
        };
        let out_l2 = encode_openai_request_with_policy(
            &ir_med,
            "deepseek-v4-1-flash-1017",
            ThinkingPolicy::Auto,
            &learned_caps,
        );
        assert_eq!(out_l2["thinking"]["type"], "enabled");
        assert!(out_l2.get("reasoning_effort").is_none());

        // Layer 3 (Manual override): EffortPassthrough overrides vendor rules & learned flags; Off strips all
        let out_l3_force = encode_openai_request_with_policy(
            &ir_med,
            "neohorse-1-5-flash-preview",
            ThinkingPolicy::EffortPassthrough,
            &learned_caps,
        );
        assert_eq!(out_l3_force["reasoning_effort"], "medium");

        let out_l3_off = encode_openai_request_with_policy(
            &ir_med,
            "deepseek-v4-1-flash-1017",
            ThinkingPolicy::Off,
            &PlanThinkingCapabilities::default(),
        );
        assert!(out_l3_off.get("thinking").is_none());
        assert!(out_l3_off.get("reasoning_effort").is_none());

        // Layer 2 error classifier detects upstream 400/422 rejections accurately
        assert_eq!(
            classify_thinking_param_error(
                400,
                r#"{"error":"Unknown parameter: reasoning_effort"}"#
            ),
            Some(ThinkingParamErrorKind::EffortRejected)
        );
        assert_eq!(
            classify_thinking_param_error(422, r#"{"message":"extra_forbidden: thinking"}"#),
            Some(ThinkingParamErrorKind::ThinkingParamRejected)
        );
        assert_eq!(
            classify_thinking_param_error(400, r#"{"error":"context length exceeded"}"#),
            None
        );
    }

    #[tokio::test]
    async fn openai_sse_translates_reasoning_content_to_anthropic_thinking_blocks() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Step 1. \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Step 2.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Final answer.\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":8}}\n\n",
            "data: [DONE]\n\n"
        );
        let input = futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(sse))]);
        let mut out = openai_sse_to_anthropic_sse(input, "claude-fable-rr-123456".into());
        let mut combined = String::new();
        while let Some(chunk) = out.next().await {
            combined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        let events: Vec<Value> = combined
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .collect();
        assert!(events.iter().any(|e| {
            e["type"] == "content_block_start"
                && e["index"] == 0
                && e["content_block"]["type"] == "thinking"
        }));
        assert!(events.iter().any(|e| {
            e["type"] == "content_block_delta"
                && e["index"] == 0
                && e["delta"]["type"] == "thinking_delta"
                && e["delta"]["thinking"] == "Step 1. "
        }));
        assert!(events.iter().any(|e| {
            e["type"] == "content_block_delta"
                && e["index"] == 0
                && e["delta"]["type"] == "thinking_delta"
                && e["delta"]["thinking"] == "Step 2."
        }));
        assert!(events
            .iter()
            .any(|e| e["type"] == "content_block_stop" && e["index"] == 0));
        assert!(events.iter().any(|e| {
            e["type"] == "content_block_start"
                && e["index"] == 1
                && e["content_block"]["type"] == "text"
        }));
        assert!(events.iter().any(|e| {
            e["type"] == "content_block_delta"
                && e["index"] == 1
                && e["delta"]["type"] == "text_delta"
                && e["delta"]["text"] == "Final answer."
        }));
    }

    #[tokio::test]
    async fn openai_sse_comment_lines_become_anthropic_ping_events() {
        let sse = concat!(
            ": ping\n\n",
            ": OPENROUTER PROCESSING\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let input = futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(sse))]);
        let mut out = openai_sse_to_anthropic_sse(input, "claude-fable-rr-123456".into());
        let mut combined = String::new();
        while let Some(chunk) = out.next().await {
            combined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        // Each upstream keep-alive comment becomes one Anthropic ping event, before message_start.
        let ping = std::str::from_utf8(SSE_PING_FRAME).unwrap();
        assert_eq!(combined.matches(ping).count(), 2, "{combined}");
        assert!(
            combined.find(ping).unwrap() < combined.find("event: message_start").unwrap(),
            "{combined}"
        );
        // The stream is still translated normally afterwards.
        assert!(combined.contains("\"text\":\"hi\""), "{combined}");
        assert!(combined.contains("event: message_stop"), "{combined}");
    }

    #[tokio::test]
    async fn openai_sse_empty_stream_emits_error_event_instead_of_bare_stop() {
        // Upstream answered HTTP 200 with a comment-only body and closed the stream.
        let input =
            futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(": ping\n\n"))]);
        let mut out = openai_sse_to_anthropic_sse(input, "claude-fable-rr-123456".into());
        let mut combined = String::new();
        while let Some(chunk) = out.next().await {
            combined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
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
        assert_eq!(ev["error"]["type"], "api_error");
        // No message_delta / message_stop without a preceding message_start.
        assert!(!combined.contains("message_start"), "{combined}");
        assert!(!combined.contains("message_delta"), "{combined}");
        assert!(!combined.contains("message_stop"), "{combined}");
    }

    #[tokio::test]
    async fn openai_sse_error_payload_becomes_anthropic_error_event() {
        let sse = "data: {\"error\":{\"message\":\"context length exceeded\",\"type\":\"invalid_request_error\"}}\n\n";
        let input = futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(sse))]);
        let mut out = openai_sse_to_anthropic_sse(input, "claude-fable-rr-123456".into());
        let mut combined = String::new();
        while let Some(chunk) = out.next().await {
            combined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert!(combined.starts_with("event: error\ndata: "), "{combined}");
        let ev: Value = serde_json::from_str(
            combined
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ev["type"], "error");
        assert_eq!(ev["error"]["type"], "invalid_request_error");
        assert_eq!(ev["error"]["message"], "context length exceeded");
        assert!(!combined.contains("message_start"), "{combined}");
        assert!(!combined.contains("message_stop"), "{combined}");
    }

    #[tokio::test]
    async fn sse_keepalive_pings_only_at_frame_boundaries() {
        // Complete frames with a silent gap: a ping must be injected during the gap.
        let inner: ByteStream = Box::pin(async_stream::stream! {
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
            ));
            tokio::time::sleep(std::time::Duration::from_millis(70)).await;
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            ));
        });
        let mut out = with_sse_keepalive(inner, std::time::Duration::from_millis(15));
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        while let Some(chunk) = out.next().await {
            chunks.push(chunk.unwrap().to_vec());
        }
        assert_eq!(
            chunks.first().unwrap().as_slice(),
            b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n"
        );
        assert_eq!(
            chunks.last().unwrap().as_slice(),
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let pings = chunks
            .iter()
            .filter(|c| c.as_slice() == SSE_PING_FRAME)
            .count();
        assert!(pings >= 1, "expected a keep-alive ping, got {chunks:?}");

        // Silence in the middle of an event (no blank line yet): no ping may be injected, or the
        // event would be split and corrupted.
        let inner: ByteStream = Box::pin(async_stream::stream! {
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"event: content_block_delta\ndata: {\"type\":",
            ));
            tokio::time::sleep(std::time::Duration::from_millis(70)).await;
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"\"content_block_delta\"}\n\n",
            ));
        });
        let mut out = with_sse_keepalive(inner, std::time::Duration::from_millis(15));
        let mut combined = Vec::new();
        while let Some(chunk) = out.next().await {
            combined.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(
            String::from_utf8(combined).unwrap(),
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\"}\n\n"
        );
    }

    #[test]
    fn openai_same_protocol_passthrough_rewrites_thinking_and_handles_opaque_400() {
        let caps = PlanThinkingCapabilities::default();
        let zcode_raw = json!({
            "model": "rhythm/auto",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning_effort": "high",
            "max_completion_tokens": 128000,
            "stream": true
        });
        let canonical = decode_openai_request(&zcode_raw).unwrap();
        assert_eq!(canonical.thinking_enabled, Some(true));
        assert_eq!(canonical.reasoning_effort.as_deref(), Some("high"));

        // NeoHorse: strips reasoning_effort completely so upstream never rejects it
        let mut neo = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut neo,
            "neohorse-1.5-flash-preview",
            canonical.thinking_enabled,
            canonical.reasoning_effort.as_deref(),
            ThinkingPolicy::Auto,
            &caps,
        );
        assert!(neo.get("reasoning_effort").is_none());
        assert!(neo.get("thinking").is_none());
        assert!(neo.get("enable_thinking").is_none());

        // GLM: translates reasoning_effort -> thinking: { type: "enabled" } when unprobed
        let mut glm = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut glm,
            "glm-5.4",
            canonical.thinking_enabled,
            canonical.reasoning_effort.as_deref(),
            ThinkingPolicy::Auto,
            &caps,
        );
        assert!(glm.get("reasoning_effort").is_none());
        assert_eq!(glm["thinking"]["type"], "enabled");

        // GLM once probed with supported_efforts=[low, high, max]: sends pure reasoning_effort
        // without mixing `thinking: enabled` (which suppresses reasoning on GLM-5.4), and clamps medium -> high
        let glm_probed = PlanThinkingCapabilities {
            supports_reasoning: Some(true),
            supports_effort: Some(true),
            supported_efforts: vec!["low".into(), "high".into(), "max".into()],
            learned_no_effort: false,
            learned_no_thinking_param: false,
        };
        let mut glm_eff = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut glm_eff,
            "glm-5.4",
            Some(true),
            Some("medium"),
            ThinkingPolicy::Auto,
            &glm_probed,
        );
        assert_eq!(glm_eff["reasoning_effort"], "high");
        assert!(glm_eff.get("thinking").is_none());

        // GLM disabled still uses thinking: disabled (never reasoning_effort: none)
        let mut glm_off = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut glm_off,
            "glm-5.4",
            Some(false),
            None,
            ThinkingPolicy::Auto,
            &glm_probed,
        );
        assert!(glm_off.get("reasoning_effort").is_none());
        assert_eq!(glm_off["thinking"]["type"], "disabled");

        // Qwen: translates reasoning_effort -> enable_thinking: true
        let mut qwen = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut qwen,
            "qwen3.8-flash",
            canonical.thinking_enabled,
            canonical.reasoning_effort.as_deref(),
            ThinkingPolicy::Auto,
            &caps,
        );
        assert!(qwen.get("reasoning_effort").is_none());
        assert_eq!(qwen["enable_thinking"], json!(true));

        // DeepSeek: sends both thinking: enabled and reasoning_effort: high
        let mut ds = zcode_raw.clone();
        apply_openai_thinking_policy(
            &mut ds,
            "deepseek-v4.1-flash-1017",
            canonical.thinking_enabled,
            canonical.reasoning_effort.as_deref(),
            ThinkingPolicy::Auto,
            &caps,
        );
        assert_eq!(ds["thinking"]["type"], "enabled");
        assert_eq!(ds["reasoning_effort"], "high");

        // Opaque TokenRhythm relay error triggers GenericParameterRejected retry
        let opaque_err = r#"{"error":{"code":"UPSTREAM_CHAT_PARAMETER_REJECTED","message":"厂商拒绝了请求参数，请提供 traceId 联系管理员核查","type":"invalid_request_error"}}"#;
        assert_eq!(
            classify_thinking_param_error(400, opaque_err),
            Some(ThinkingParamErrorKind::GenericParameterRejected)
        );
    }

    #[test]
    fn openai_passthrough_compat_and_max_tokens_recovery() {
        // developer role rewritten for non-OpenAI models, kept for gpt-5/o3
        let mut ds_body = json!({
            "model": "deepseek-v4.1-flash-1017",
            "messages": [
                {"role": "developer", "content": "Be strict."},
                {"role": "user", "content": "hi"}
            ]
        });
        apply_openai_passthrough_compat(&mut ds_body, "deepseek-v4.1-flash-1017");
        assert_eq!(ds_body["messages"][0]["role"], "system");

        let mut gpt5_body = json!({
            "model": "gpt-5",
            "messages": [{"role": "developer", "content": "Be strict."}]
        });
        apply_openai_passthrough_compat(&mut gpt5_body, "gpt-5");
        assert_eq!(gpt5_body["messages"][0]["role"], "developer");

        // max_completion_tokens rejected -> converted to max_tokens
        let mut b1 = json!({"model": "glm-5.4", "max_completion_tokens": 128000});
        assert!(recover_max_tokens_error(
            400,
            "Unrecognized request argument supplied: max_completion_tokens",
            &mut b1,
            false
        ));
        assert!(b1.get("max_completion_tokens").is_none());
        assert_eq!(b1["max_tokens"], 32768);

        // Explicit max_tokens range error -> clamped to exact reported ceiling
        let mut b2 = json!({"model": "qwen3.8-flash", "max_tokens": 65536});
        assert!(recover_max_tokens_error(
            400,
            "Range of max_tokens should be [1, 16384]",
            &mut b2,
            false
        ));
        assert_eq!(b2["max_tokens"], 16384);

        // Opaque relay error -> converts oversized max_completion_tokens -> max_tokens 32768
        let mut b3 = json!({"model": "qwen3.8-flash", "max_completion_tokens": 128000});
        assert!(recover_max_tokens_error(
            400,
            r#"{"error":{"code":"UPSTREAM_CHAT_PARAMETER_REJECTED","message":"厂商拒绝了请求参数"}}"#,
            &mut b3,
            false
        ));
        assert!(b3.get("max_completion_tokens").is_none());
        assert_eq!(b3["max_tokens"], 32768);

        // OpenAI -> Anthropic encoding clamps 128K -> 64K and emits adaptive thinking + effort
        let req = decode_openai_request(&json!({
            "model": "rhythm/auto",
            "messages": [{"role": "user", "content": "hi"}],
            "max_completion_tokens": 128000,
            "reasoning_effort": "high"
        }))
        .unwrap();
        let anth = encode_anthropic_request(&req, "claude-opus-5-5", false);
        assert_eq!(anth["max_tokens"], 64000);
        assert_eq!(anth["thinking"]["type"], "adaptive");
        assert_eq!(anth["output_config"]["effort"], "high");
    }

    #[tokio::test]
    async fn anthropic_sse_to_openai_sse_preserves_thinking_zero_based_tool_indices_and_usage() {
        let sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":400,\"cache_creation_input_tokens\":50}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Let me check.\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Calling tools.\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"read\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"p\\\":\\\"a\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_b\",\"name\":\"grep\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\\\"b\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":77}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let upstream = futures::stream::iter(vec![Ok::<Bytes, reqwest::Error>(Bytes::from(sse))]);
        let mut out_stream = anthropic_sse_to_openai_sse(upstream, "rhythm/auto".into());
        let mut combined = String::new();
        while let Some(chunk) = out_stream.next().await {
            combined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }

        let events: Vec<Value> = combined
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|d| *d != "[DONE]")
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .collect();

        // First delta carries role=assistant and reasoning_content from thinking_delta
        assert_eq!(events[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(
            events[0]["choices"][0]["delta"]["reasoning_content"],
            "Let me check."
        );
        // Tool calls are strictly 0-based (0 and 1), NOT 2 and 3!
        let tool_starts: Vec<(u64, &str)> = events
            .iter()
            .filter_map(|e| e["choices"][0]["delta"]["tool_calls"][0].as_object())
            .filter(|tc| tc.contains_key("id"))
            .map(|tc| (tc["index"].as_u64().unwrap(), tc["id"].as_str().unwrap()))
            .collect();
        assert_eq!(tool_starts, vec![(0, "toolu_a"), (1, "toolu_b")]);

        // Tool argument deltas match 0 and 1 too
        let tool_arg_indices: Vec<u64> = events
            .iter()
            .filter_map(|e| e["choices"][0]["delta"]["tool_calls"][0].as_object())
            .filter(|tc| !tc.contains_key("id"))
            .map(|tc| tc["index"].as_u64().unwrap())
            .collect();
        assert_eq!(tool_arg_indices, vec![0, 1]);

        // Usage chunk is emitted with accurate prompt_tokens (100+400+50=550), completion=77, cached=400
        let usage_ev = events
            .iter()
            .find(|e| e.get("usage").is_some())
            .expect("missing usage chunk");
        assert_eq!(usage_ev["usage"]["prompt_tokens"], 550);
        assert_eq!(usage_ev["usage"]["completion_tokens"], 77);
        assert_eq!(
            usage_ev["usage"]["prompt_tokens_details"]["cached_tokens"],
            400
        );
    }
}
