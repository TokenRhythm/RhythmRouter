use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtocolKind {
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai_chat", alias = "open_ai_chat")]
    OpenAiChat,
    #[serde(rename = "openai_responses", alias = "open_ai_responses")]
    OpenAiResponses,
}

impl ProtocolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "anthropic" => Self::Anthropic,
            "openai_responses" => Self::OpenAiResponses,
            _ => Self::OpenAiChat,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    TokenPlan,
    PayAsYouGo,
    Local,
}

impl PlanKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TokenPlan => "token_plan",
            Self::PayAsYouGo => "pay_as_you_go",
            Self::Local => "local",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "pay_as_you_go" => Self::PayAsYouGo,
            "local" => Self::Local,
            _ => Self::TokenPlan,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingPolicy {
    /// Automatic 3-layer resolution: provider metadata -> learned 400 fallback -> built-in vendor rules.
    #[default]
    Auto,
    /// Force pass-through of `reasoning_effort` (and `thinking: enabled` when applicable).
    EffortPassthrough,
    /// Binary thinking toggle only (`thinking: enabled/disabled` or `enable_thinking`), never send `reasoning_effort`.
    ToggleOnly,
    /// Never inject or forward thinking / effort parameters.
    Off,
}

/// Token limits published by the provider; `None` means unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimits {
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanThinkingCapabilities {
    /// Discovered from provider `/v1/models` (e.g. `supports_reasoning`, OpenRouter `supported_parameters`).
    #[serde(default)]
    pub supports_reasoning: Option<bool>,
    /// Discovered from provider `/v1/models` (e.g. `supports_reasoning_effort` or non-empty `supported_efforts`).
    #[serde(default)]
    pub supports_effort: Option<bool>,
    /// Optional explicit effort levels reported by provider (e.g. `["low", "medium", "high"]`).
    #[serde(default)]
    pub supported_efforts: Vec<String>,
    /// Learned automatically when upstream rejects `reasoning_effort` / `output_config.effort` with HTTP 400/422.
    #[serde(default)]
    pub learned_no_effort: bool,
    /// Learned automatically when upstream rejects `thinking` / `enable_thinking` with HTTP 400/422.
    #[serde(default)]
    pub learned_no_thinking_param: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub protocol: ProtocolKind,
    pub base_url: String,
    pub api_key: String,
    pub model_id: String,
    pub kind: PlanKind,
    /// Relative scarcity weight (e.g., 1.0 for flagship plan, 0.15 for abundant coding plan).
    pub weight: f64,
    /// Optional explicit USD per 1M input tokens override (falls back to built-in model catalog).
    #[serde(default)]
    pub input_price_per_mtok: Option<f64>,
    /// Optional explicit USD per 1M output tokens override (falls back to built-in model catalog).
    #[serde(default)]
    pub output_price_per_mtok: Option<f64>,
    /// Vendor prompt cache TTL in seconds (e.g., 300 for Anthropic 5m, 3600 for DeepSeek/Codex 1h).
    pub cache_ttl_sec: i64,
    pub enabled: bool,
    pub sort_order: i32,
    #[serde(default)]
    pub cooldown_until: Option<i64>,
    #[serde(default)]
    pub last_latency_ms: Option<i64>,
    /// Per-plan manual override for thinking / reasoning_effort behavior (Layer 3).
    #[serde(default)]
    pub thinking_policy: ThinkingPolicy,
    /// Provider-discovered metadata (Layer 1) + runtime 400 self-learned flags (Layer 2).
    #[serde(default)]
    pub thinking_caps: PlanThinkingCapabilities,
    /// Real context / output limits of the upstream model, when the provider publishes them.
    #[serde(default)]
    pub limits: PlanLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingMode {
    Pinned,
    Failover,
    Smart,
}

impl RoutingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Failover => "failover",
            Self::Smart => "smart",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "pinned" => Self::Pinned,
            "smart" => Self::Smart,
            _ => Self::Failover,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Tier {
    C0,
    C1,
    C2,
    C3,
}

impl Tier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::C0 => "C0",
            Self::C1 => "C1",
            Self::C2 => "C2",
            Self::C3 => "C3",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "C0" => Some(Self::C0),
            "C1" => Some(Self::C1),
            "C2" => Some(Self::C2),
            "C3" => Some(Self::C3),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::C0 => 0,
            Self::C1 => 1,
            Self::C2 => 2,
            Self::C3 => 3,
        }
    }

    pub fn step_up(self) -> Self {
        match self {
            Self::C0 => Self::C1,
            Self::C1 => Self::C2,
            Self::C2 | Self::C3 => Self::C3,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TierSlot {
    pub primary_plan_id: Option<String>,
    pub fallback_plan_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CachePolicy {
    Off,
    Conservative,
    Economic,
}

impl CachePolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Conservative => "conservative",
            Self::Economic => "economic",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "conservative" => Self::Conservative,
            _ => Self::Economic,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FastPathConfig {
    pub enable_explicit_tags: bool,
    pub enable_trivial_ack: bool,
    pub enable_redo_upgrade: bool,
    pub enable_tool_loop_sticky: bool,
    pub large_context_c2_floor_tokens: usize,
}

impl Default for FastPathConfig {
    fn default() -> Self {
        Self {
            enable_explicit_tags: true,
            enable_trivial_ack: true,
            enable_redo_upgrade: true,
            enable_tool_loop_sticky: true,
            large_context_c2_floor_tokens: 0,
        }
    }
}

fn default_true() -> bool {
    true
}

pub const DEFAULT_INTENT_NEW_TASK_THRESHOLD: f64 = 0.06;
pub const DEFAULT_INTENT_REDO_THRESHOLD: f64 = 0.85;

fn default_intent_new_task_threshold() -> f64 {
    DEFAULT_INTENT_NEW_TASK_THRESHOLD
}

fn default_intent_redo_threshold() -> f64 {
    DEFAULT_INTENT_REDO_THRESHOLD
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    pub active_mode: RoutingMode,
    pub pinned_plan_id: Option<String>,
    pub shadow_mode: bool,
    /// When true, 429/5xx errors automatically fail over down the `#1 -> #2 -> #3` pool list.
    /// When false, strictly stays on the selected/primary model without spilling over to other plans.
    #[serde(default = "default_true")]
    pub failover_on_error: bool,
    pub tier_map: HashMap<String, TierSlot>,
    pub fastpath: FastPathConfig,
    pub cache_policy: CachePolicy,
    /// Minimum net savings ratio (0.0..1.0) required to break a warm cache on downgrade.
    pub cache_margin: f64,
    /// BERT-60 `p_new` threshold to switch from `continue` to `new_task` (0.01..0.95).
    /// Tuned to 0.06 (vs OpenSquilla's 0.01) so short follow-up replies (e.g. "python") keep context tier.
    #[serde(default = "default_intent_new_task_threshold")]
    pub intent_new_task_threshold: f64,
    /// BERT-60 `p_redo` threshold (with `p_redo > p_new`) to trigger `+1` tier redo upgrade (0.10..0.99).
    /// Tuned to 0.85 (vs OpenSquilla's 0.25) so symptom answers (e.g. "彻底卡死不恢复") don't falsely escalate.
    #[serde(default = "default_intent_redo_threshold")]
    pub intent_redo_threshold: f64,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        let mut tier_map = HashMap::new();
        for tier in ["C0", "C1", "C2", "C3"] {
            tier_map.insert(
                tier.to_string(),
                TierSlot {
                    primary_plan_id: None,
                    fallback_plan_id: None,
                },
            );
        }
        Self {
            active_mode: RoutingMode::Failover,
            pinned_plan_id: None,
            shadow_mode: false,
            failover_on_error: true,
            tier_map,
            fastpath: FastPathConfig::default(),
            cache_policy: CachePolicy::Economic,
            cache_margin: 0.15,
            intent_new_task_threshold: DEFAULT_INTENT_NEW_TASK_THRESHOLD,
            intent_redo_threshold: DEFAULT_INTENT_REDO_THRESHOLD,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBinding {
    pub agent_id: String,
    pub bound: bool,
    pub stash_json: Option<String>,
    pub follow_global: bool,
    pub override_plan_id: Option<String>,
    /// Per-agent semantic routing override:
    /// - `None`: follow global routing mode (or `override_plan_id` when `!follow_global`)
    /// - `Some(true)`: force Smart Semantic Routing (C0–C3) for this agent
    /// - `Some(false)`: disable Smart Semantic Routing for this agent
    #[serde(default)]
    pub smart_routing: Option<bool>,
    pub updated_at: i64,
}

impl AgentBinding {
    pub fn effective_smart_routing(&self, cfg: &RoutingConfig) -> bool {
        if let Some(explicit) = self.smart_routing {
            return explicit;
        }
        if !self.follow_global && self.override_plan_id.is_some() {
            return false;
        }
        cfg.active_mode == RoutingMode::Smart
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedRouteEntry {
    pub ts: i64,
    pub tier: String,
    #[serde(default)]
    pub difficulty: f32,
    #[serde(default)]
    pub margin: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionAffinity {
    pub session_key: String,
    pub agent_id: String,
    pub last_plan_id: String,
    pub last_tier: Option<String>,
    pub last_ts: i64,
    pub cached_tokens: i64,
    pub cache_ttl_sec: i64,
    pub task_anchor: String,
    #[serde(default)]
    pub route_history: Vec<PersistedRouteEntry>,
    #[serde(default)]
    pub last_usage: PersistedUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XrayLog {
    pub id: String,
    pub ts: i64,
    pub agent_id: String,
    pub session_key: String,
    pub query_excerpt: String,
    pub engine: String,
    pub latency_ms: f64,
    pub intent: String,
    pub raw_tier: String,
    pub final_tier: String,
    pub cache_action: String,
    pub cost_stay: f64,
    pub cost_switch: f64,
    pub final_plan_id: String,
    pub final_model: String,
    pub ttft_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub baseline_cost_usd: f64,
    #[serde(default)]
    pub usage_estimated: bool,
    #[serde(default)]
    pub inbound_thinking: Option<String>,
    #[serde(default)]
    pub outbound_thinking: Option<String>,
    pub shadow: bool,
    pub feedback: Option<String>,
    pub reason: String,
}
