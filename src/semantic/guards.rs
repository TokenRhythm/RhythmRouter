use super::{RouteFlags, RouterInput, ThinkingMode};
use crate::models::{RoutingConfig, Tier};

/// OpenSquilla `confidence_gate`: falls back to `default_tier` when classifier confidence
/// is below threshold (with a small margin discount for tiers above default).
pub fn confidence_gate(
    tier: Tier,
    confidence: f32,
    default_tier: Tier,
    base_threshold: f32,
    high_tier_margin: f32,
) -> Tier {
    let cutoff = if tier > default_tier {
        base_threshold - high_tier_margin
    } else {
        base_threshold
    };
    if confidence < cutoff && tier != default_tier {
        default_tier
    } else {
        tier
    }
}

/// Applies capability_gate (images) and large_context_floor (C2 / C3 floors).
pub fn apply_floor_guards(tier: Tier, input: &RouterInput, cfg: &RoutingConfig) -> Tier {
    let mut out = tier;

    // Capability gate: image turns shouldn't drop to ultra-minimal text-only C0
    if input.has_images && out < Tier::C1 {
        out = Tier::C1;
    }

    // Large context floor (0 disables floor override to match OpenSquilla native policy)
    if cfg.fastpath.large_context_c2_floor_tokens > 0 {
        let floor_c2 = cfg.fastpath.large_context_c2_floor_tokens.max(8_000);
        let floor_c3 = floor_c2.saturating_mul(3);
        if input.context_tokens_est >= floor_c3 && out < Tier::C3 {
            out = Tier::C3;
        } else if input.context_tokens_est >= floor_c2 && out < Tier::C2 {
            out = Tier::C2;
        }
    }

    out
}

pub fn compute_difficulty(probs: &[f32; 4]) -> f32 {
    0.0 * probs[0] + 1.0 * probs[1] + 2.0 * probs[2] + 3.0 * probs[3]
}

pub fn compute_margin(probs: &[f32; 4]) -> f32 {
    let mut sorted = *probs;
    sorted.sort_by(|a, b| b.total_cmp(a));
    (sorted[0] - sorted[1]).max(0.0)
}

/// Faithful to OpenSquilla's `model_policy.py::_controller` + `controller.py::derive_thinking_mode`.
/// Note: when `probs` was not run (`Continue` / `Redo` reuse), `margin` is `0.0`, so C0/C1 default to `T2`
/// (unless C0 matches `_TRIVIAL_ACKS`, which forces `T0`).
pub fn derive_thinking_mode_with_text(
    tier: Tier,
    probs: Option<&[f32; 4]>,
    flags: &RouteFlags,
    text: &str,
) -> ThinkingMode {
    if tier == Tier::C0 && super::fastpath::is_opensquilla_trivial_ack(text) {
        return ThinkingMode::T0;
    }
    let margin = probs.map(compute_margin).unwrap_or(0.0);
    let deep_flag = flags.high_risk || flags.debug || flags.long_context;
    match tier {
        Tier::C3 => ThinkingMode::T3,
        Tier::C2 if deep_flag => ThinkingMode::T3,
        Tier::C0 if margin >= 0.50 => ThinkingMode::T0,
        Tier::C1 if margin >= 0.40 => ThinkingMode::T1,
        _ => ThinkingMode::T2,
    }
}

pub fn derive_thinking_mode(tier: Tier, probs: &[f32; 4], flags: &RouteFlags) -> ThinkingMode {
    derive_thinking_mode_with_text(tier, Some(probs), flags, "")
}
