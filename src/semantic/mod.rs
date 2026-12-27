pub mod fastpath;
pub mod guards;
pub mod model_manager;
pub mod onnx;
pub mod opensquilla;
pub mod tokenizer;

use crate::models::{RoutingConfig, Tier};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    NewTask,
    Continue,
    Redo,
    ToolLoop,
}

impl Intent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NewTask => "new_task",
            Self::Continue => "continue",
            Self::Redo => "redo",
            Self::ToolLoop => "tool_loop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingMode {
    T0,
    T1,
    T2,
    T3,
}

impl ThinkingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::T0 => "T0",
            Self::T1 => "T1",
            Self::T2 => "T2",
            Self::T3 => "T3",
        }
    }

    pub fn as_reasoning_effort(&self) -> Option<&'static str> {
        match self {
            Self::T0 => None,
            Self::T1 => Some("low"),
            Self::T2 => Some("medium"),
            Self::T3 => Some("high"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteEngine {
    FastPath,
    Heuristic,
    OpensquillaDualHead,
    OnnxDualHead,
    Fallback,
}

impl RouteEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FastPath => "fast_path",
            Self::Heuristic => "heuristic",
            Self::OpensquillaDualHead => "opensquilla_dual_head",
            Self::OnnxDualHead => "onnx_dual_head",
            Self::Fallback => "fallback",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteFlags {
    pub high_risk: bool,
    pub debug: bool,
    pub repo_arch: bool,
    pub strict_format: bool,
    pub long_context: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreviousUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cached_tokens: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteHistoryEntry {
    pub tier: Tier,
    pub difficulty: f32,
    pub margin: f32,
}

/// Faithful to OpenSquilla's frozen `RouterInput` contract.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouterInput {
    pub current_request: String,
    pub task_anchor: String,
    pub history_user: Vec<String>,
    pub previous_answer: String,
    #[serde(default)]
    pub previous_usage: PreviousUsage,
    #[serde(default)]
    pub route_history: Vec<RouteHistoryEntry>,
    pub active_tier: Option<Tier>,
    /// Full request context estimate (system + tools + messages) for capacity / floor guards.
    pub context_tokens_est: usize,
    /// Optional explicit override for BERT-60 `numeric88` `context_tokens_est`.
    /// When `None`, `extract_context5` computes OpenSquilla's exact `(current + history_user + prev_answer) / 4`.
    #[serde(default)]
    pub intent_context_tokens_est: Option<usize>,
    pub has_images: bool,
    pub is_tool_result_turn: bool,
    pub recent_tool_errors: u8,
    /// True when the agent sent a background auxiliary title-generation request
    /// (e.g. Codex / Claude Code / WorkBuddy / OpenCode session title naming).
    #[serde(default)]
    pub is_auxiliary_title_request: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifierOutput {
    pub intent: Intent,
    pub tier: Tier,
    pub probs: [f32; 4],
    #[serde(default)]
    pub intent_probs: Option<[f32; 3]>,
    pub confidence: f32,
    #[serde(default)]
    pub tier_classified: bool,
    pub engine: RouteEngine,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteVerdict {
    pub intent: Intent,
    pub raw_tier: Tier,
    pub final_tier: Tier,
    pub probs: [f32; 4],
    #[serde(default)]
    pub intent_probs: Option<[f32; 3]>,
    pub confidence: f32,
    #[serde(default)]
    pub tier_classified: bool,
    pub thinking_mode: ThinkingMode,
    pub engine: RouteEngine,
    pub flags: RouteFlags,
    pub reason: String,
    pub latency_ms: f64,
}

/// Pluggable classifier interface: Phase 2 ships `HeuristicComplexityClassifier`;
/// Phase 3 plugs in `OnnxDualHeadClassifier` (bge-small-zh + multilingual-complexity-small)
/// without touching any caller or policy guard.
pub trait SemanticClassifier: Send + Sync {
    fn name(&self) -> &'static str;
    fn classify(&self, input: &RouterInput, flags: &RouteFlags) -> ClassifierOutput;
    fn classify_with_config(
        &self,
        input: &RouterInput,
        flags: &RouteFlags,
        _cfg: &RoutingConfig,
    ) -> ClassifierOutput {
        self.classify(input, flags)
    }
}

pub struct SemanticRouter {
    classifier: Arc<dyn SemanticClassifier>,
}

impl Default for SemanticRouter {
    fn default() -> Self {
        Self::new(Arc::new(fastpath::HeuristicComplexityClassifier))
    }
}

impl SemanticRouter {
    pub fn new(classifier: Arc<dyn SemanticClassifier>) -> Self {
        Self { classifier }
    }

    pub fn with_onnx_models(models_dir: PathBuf) -> (Self, Arc<onnx::OnnxDualHeadClassifier>) {
        let manager = model_manager::ModelManager::new(models_dir);
        let onnx = Arc::new(onnx::OnnxDualHeadClassifier::new(manager));
        let classifier: Arc<dyn SemanticClassifier> = onnx.clone();
        (Self::new(classifier), onnx)
    }

    pub fn active_classifier_name(&self) -> &'static str {
        self.classifier.name()
    }

    pub fn route(&self, input: &RouterInput, cfg: &RoutingConfig) -> RouteVerdict {
        let start = Instant::now();
        let flags = fastpath::extract_flags(&input.current_request, input.context_tokens_est);
        let is_opensquilla = self.classifier.name() == "opensquilla_dual_head";

        // L0 + L1: When OpenSquilla Dual-Head is active, only run protocol/explicit-tag control fast-path
        // (`is_tool_result_turn` & `@c0..@c3`), letting BERT-60 + LightGBM own semantic intent & tier.
        // In heuristic fallback mode, run the full keyword fast-path.
        let fast_hit = if is_opensquilla {
            fastpath::try_control_fast_path(input, &cfg.fastpath)
        } else {
            fastpath::try_fast_path(input, &cfg.fastpath)
        };

        if let Some(fp) = fast_hit {
            let guarded_tier = if fp.bypass_guards {
                fp.tier
            } else {
                guards::apply_floor_guards(fp.tier, input, cfg)
            };
            let thinking = guards::derive_thinking_mode_with_text(
                guarded_tier,
                Some(&fp.probs),
                &flags,
                &input.current_request,
            );
            return RouteVerdict {
                intent: fp.intent,
                raw_tier: fp.tier,
                final_tier: guarded_tier,
                probs: fp.probs,
                intent_probs: None,
                confidence: fp.confidence,
                tier_classified: false,
                thinking_mode: thinking,
                engine: RouteEngine::FastPath,
                flags,
                reason: fp.reason,
                latency_ms: start.elapsed().as_secs_f64() * 1000.0,
            };
        }

        // L2: Pluggable Semantic Classifier (OpenSquilla Dual-Head or Heuristic Fallback)
        let out = self.classifier.classify_with_config(input, &flags, cfg);

        // Apply OpenSquilla intent-led tier transition (`four-tier-intent-policy.v1`):
        // - Continue retains active_tier
        // - Redo advances active_tier by +1 (capped at C3)
        // - NewTask uses classifier's predicted tier
        let transitioned = match out.intent {
            Intent::Continue => input.active_tier.unwrap_or(out.tier),
            Intent::Redo => input.active_tier.unwrap_or(Tier::C1).step_up(),
            Intent::NewTask | Intent::ToolLoop => out.tier,
        };

        // OpenSquilla `four-tier-intent-policy.v1`:
        // "Classification owns the tier: continue retains the last committed tier, redo
        // advances one tier, and new_task uses the tier head. Controller rules only derive
        // thinking/prompt heads."
        // Skip heuristic `confidence_gate` and `apply_floor_guards` when OpenSquilla Dual-Head
        // is active so online tier decisions match native OpenSquilla 1:1.
        let final_tier = if out.engine == RouteEngine::OpensquillaDualHead {
            transitioned
        } else {
            let after_conf = if out.intent == Intent::NewTask {
                guards::confidence_gate(transitioned, out.confidence, Tier::C1, 0.50, 0.05)
            } else {
                transitioned
            };
            guards::apply_floor_guards(after_conf, input, cfg)
        };
        let probs_for_thinking = if out.tier_classified {
            Some(&out.probs)
        } else {
            None
        };
        let thinking = guards::derive_thinking_mode_with_text(
            final_tier,
            probs_for_thinking,
            &flags,
            &input.current_request,
        );

        RouteVerdict {
            intent: out.intent,
            raw_tier: transitioned,
            final_tier,
            probs: out.probs,
            intent_probs: out.intent_probs,
            confidence: out.confidence,
            tier_classified: out.tier_classified,
            thinking_mode: thinking,
            engine: out.engine,
            flags,
            reason: out.reason,
            latency_ms: start.elapsed().as_secs_f64() * 1000.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_handles_tags_acks_redo_and_tool_loop() {
        let router = SemanticRouter::default();
        let cfg = RoutingConfig::default();

        // Explicit tag
        let v = router.route(
            &RouterInput {
                current_request: "@c3 redesign auth".into(),
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(v.engine, RouteEngine::FastPath);
        assert_eq!(v.final_tier, Tier::C3);

        // Trivial ack
        let v = router.route(
            &RouterInput {
                current_request: "收到，谢谢！".into(),
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(v.engine, RouteEngine::FastPath);
        assert_eq!(v.final_tier, Tier::C0);
        assert_eq!(v.thinking_mode, ThinkingMode::T0);

        // Redo complaint escalates C1 -> C2
        let v = router.route(
            &RouterInput {
                current_request: "改错了，还是报 500".into(),
                active_tier: Some(Tier::C1),
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(v.intent, Intent::Redo);
        assert_eq!(v.final_tier, Tier::C2);

        // Tool loop sticky vs repeated tool error escalation
        let v = router.route(
            &RouterInput {
                is_tool_result_turn: true,
                active_tier: Some(Tier::C1),
                recent_tool_errors: 0,
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(v.intent, Intent::ToolLoop);
        assert_eq!(v.final_tier, Tier::C1);

        let v_err = router.route(
            &RouterInput {
                is_tool_result_turn: true,
                active_tier: Some(Tier::C1),
                recent_tool_errors: 2,
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(v_err.intent, Intent::Redo);
        assert_eq!(v_err.final_tier, Tier::C2);
    }

    #[test]
    fn heuristic_classifier_separates_simple_comment_from_deadlock_refactor() {
        let router = SemanticRouter::default();
        let cfg = RoutingConfig::default();

        let simple = router.route(
            &RouterInput {
                current_request: "帮我把这个函数加个英文注释".into(),
                ..Default::default()
            },
            &cfg,
        );
        assert!(simple.final_tier <= Tier::C1);

        let hard = router.route(
            &RouterInput {
                current_request: "帮我排查 Go 代理层高并发下的连接池死锁，并给出重构架构方案"
                    .into(),
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(hard.final_tier, Tier::C3);
        assert_eq!(hard.thinking_mode, ThinkingMode::T3);
    }

    #[test]
    fn auxiliary_title_generation_routes_directly_to_c0_without_false_positives() {
        let router = SemanticRouter::default();
        let cfg = RoutingConfig::default();

        // Codex background title-gen request (long English prompt + 6476 context tokens)
        let codex_title = router.route(
            &RouterInput {
                current_request: "You are a helpful assistant. You will be presented with a user prompt, and your job is to provide a short title for a task that will be created from it.".into(),
                context_tokens_est: 6476,
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(codex_title.engine, RouteEngine::FastPath);
        assert_eq!(codex_title.final_tier, Tier::C0);

        // Claude Code / OpenCode title-gen request
        let claude_title = router.route(
            &RouterInput {
                current_request:
                    "Please write a 5-10 word title for the following conversation: Fix deadlock"
                        .into(),
                ..Default::default()
            },
            &cfg,
        );
        assert_eq!(claude_title.engine, RouteEngine::FastPath);
        assert_eq!(claude_title.final_tier, Tier::C0);

        // System-prompt driven title-gen (e.g. WorkBuddy)
        assert!(fastpath::is_auxiliary_title_prompt(
            &["请根据以下对话生成一个简短的会话标题，不超过15个字。".into()],
            "帮我排查高并发死锁"
        ));

        // Real user prompt mentioning "title" inside normal coding system prompt must NOT trigger
        assert!(!fastpath::is_auxiliary_title_prompt(
            &["You are Codex, a coding agent.".into()],
            "帮我给这个微服务架构重构方案起个标题并写出完整代码实现"
        ));
    }
}
