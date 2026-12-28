use crate::models::{Plan, PlanKind, RoutingConfig};
use crate::protocol::ir::CanonicalUsage;

/// Per-million-token pricing in USD.
#[derive(Debug, Clone, Copy)]
pub struct ModelPrice {
    pub input_per_mtok: f64,
    pub cache_read_per_mtok: f64,
    pub cache_write_per_mtok: f64,
    pub output_per_mtok: f64,
}

impl ModelPrice {
    pub const ZERO: Self = Self {
        input_per_mtok: 0.0,
        cache_read_per_mtok: 0.0,
        cache_write_per_mtok: 0.0,
        output_per_mtok: 0.0,
    };

    pub const fn new(input: f64, cache_read: f64, cache_write: f64, output: f64) -> Self {
        Self {
            input_per_mtok: input,
            cache_read_per_mtok: cache_read,
            cache_write_per_mtok: cache_write,
            output_per_mtok: output,
        }
    }
}

/// Looks up USD per-1M-token pricing for a Plan/model, aligned with OpenSquilla's
/// `catalog_overrides.toml` and public API list prices, falling back to `plan.weight`.
pub fn resolve_plan_price(plan: &Plan) -> ModelPrice {
    if plan.kind == PlanKind::Local {
        return ModelPrice::ZERO;
    }

    let base = lookup_model_price(&plan.model_id, plan.weight);
    let input = plan
        .input_price_per_mtok
        .unwrap_or(base.input_per_mtok)
        .max(0.0);
    let output = plan
        .output_price_per_mtok
        .unwrap_or(base.output_per_mtok)
        .max(0.0);
    let cache_read = if plan.input_price_per_mtok.is_some() {
        input * 0.10
    } else {
        base.cache_read_per_mtok
    };
    let cache_write = if plan.input_price_per_mtok.is_some() {
        input * 1.25
    } else {
        base.cache_write_per_mtok
    };
    ModelPrice::new(input, cache_read, cache_write, output)
}

pub fn lookup_model_price(model_id: &str, fallback_weight: f64) -> ModelPrice {
    let raw = model_id.trim().to_ascii_lowercase();
    let m = raw.rsplit('/').next().unwrap_or(&raw);

    // Anthropic Claude family (from OpenSquilla catalog_overrides.toml + cc-switch)
    if m.contains("claude-fable") {
        return ModelPrice::new(4.0, 0.20, 5.0, 20.0);
    }
    if m.contains("claude-opus-5")
        || m.contains("claude-opus-4-6")
        || m.contains("claude-opus-4.6")
        || m.contains("claude-opus-4-5")
        || m.contains("claude-opus-4.5")
    {
        return ModelPrice::new(5.0, 0.50, 6.25, 25.0);
    }
    if m.contains("claude-opus") || m.contains("opus-4") {
        return ModelPrice::new(15.0, 1.50, 18.75, 75.0);
    }
    if m.contains("claude-sonnet") || m.contains("sonnet-4") || m.contains("sonnet-3") {
        return ModelPrice::new(3.0, 0.30, 3.75, 15.0);
    }
    if m.contains("claude-haiku") || m.contains("haiku-4") || m.contains("haiku-3") {
        return ModelPrice::new(1.0, 0.10, 1.25, 5.0);
    }

    // Qwen family
    if m.contains("qwen3.8-max") || m.contains("qwen-max") || m.contains("qwen3-max") {
        return ModelPrice::new(2.0, 0.25, 2.50, 6.0);
    }
    if m.contains("qwen3.7-flash")
        || m.contains("qwen3.8-flash")
        || m.contains("qwen-flash")
        || m.contains("qwen-turbo")
        || m.contains("qwen3-8b")
    {
        return ModelPrice::new(0.15, 0.016, 0.20, 0.47);
    }
    if m.contains("qwen") && (m.contains("coder") || m.contains("plus")) {
        return ModelPrice::new(0.40, 0.04, 0.50, 1.60);
    }

    // DeepSeek family
    if m.contains("deepseek-v4") && m.contains("flash") {
        return ModelPrice::new(0.15, 0.015, 0.15, 0.60);
    }
    if m.contains("deepseek-v4") && m.contains("pro") {
        return ModelPrice::new(0.50, 0.05, 0.50, 2.00);
    }
    if m.contains("deepseek-r1") || m.contains("deepseek-reasoner") {
        return ModelPrice::new(0.55, 0.14, 0.55, 2.19);
    }
    if m.contains("deepseek") {
        return ModelPrice::new(0.28, 0.028, 0.28, 0.42);
    }

    // Kimi / Moonshot family
    if m.contains("kimi-k3") {
        return ModelPrice::new(1.50, 0.15, 1.50, 6.00);
    }
    if m.contains("kimi-k2") || m.contains("moonshot") {
        return ModelPrice::new(0.60, 0.10, 0.60, 2.50);
    }

    // GLM / Zhipu family
    if m.contains("glm") && (m.contains("flash") || m.contains("air")) {
        return ModelPrice::new(0.09, 0.018, 0.09, 0.30);
    }
    if m.contains("glm") {
        return ModelPrice::new(0.60, 0.12, 0.60, 2.20);
    }

    // OpenAI family — named sub-variants first; the generic gpt-5 / gpt-6 rule below
    // would otherwise swallow gpt-5.4-mini, gpt-5.4-nano, gpt-6-luna, gpt-6.1-sol, ...
    if m.contains("gpt-6-luna") {
        return ModelPrice::new(0.10, 0.01, 0.125, 0.50);
    }
    if m.contains("gpt-6.1-sol") || m.contains("gpt-6.2-sol") || m.contains("gpt-6-sol") {
        return ModelPrice::new(2.0, 0.10, 2.50, 10.0);
    }
    if m.contains("gpt-5.4-mini") {
        return ModelPrice::new(0.75, 0.075, 0.0, 4.50);
    }
    if m.contains("gpt-5.4-nano") {
        return ModelPrice::new(0.20, 0.02, 0.0, 1.25);
    }
    if m.contains("gpt-5.5") {
        return ModelPrice::new(5.0, 0.50, 0.0, 30.0);
    }
    if m.contains("gpt-5.4") {
        return ModelPrice::new(2.50, 0.25, 0.0, 15.0);
    }
    if m.contains("gpt-6") || m.contains("gpt-5") || m.contains("o3-pro") {
        return ModelPrice::new(5.0, 0.50, 5.0, 20.0);
    }
    if m.contains("gpt-4.1-mini")
        || m.contains("gpt-4o-mini")
        || m.contains("o4-mini")
        || m.contains("gpt-5-mini")
    {
        return ModelPrice::new(0.40, 0.10, 0.40, 1.60);
    }
    if m.contains("gpt-4.1-nano") || m.contains("nano") {
        return ModelPrice::new(0.10, 0.025, 0.10, 0.40);
    }
    if m.contains("gpt-4.1") || m.contains("gpt-4o") || m.contains("o3") {
        return ModelPrice::new(2.0, 0.50, 2.0, 8.0);
    }

    // Gemini family
    if m.contains("gemini") && m.contains("pro") {
        return ModelPrice::new(1.25, 0.31, 1.25, 10.0);
    }
    if m.contains("gemini") && (m.contains("flash") || m.contains("lite")) {
        return ModelPrice::new(0.15, 0.0375, 0.15, 0.60);
    }

    // MiniMax family (M3 / M3.1 Flash list prices; M2.x at the same M3 list price)
    if m.contains("minimax-m3.1-flash") || m.contains("minimax-m3.1") {
        return ModelPrice::new(0.15, 0.015, 0.0, 0.60);
    }
    if m.contains("minimax-m3") {
        return ModelPrice::new(0.30, 0.06, 0.0, 1.20);
    }
    if m.contains("minimax") {
        return ModelPrice::new(0.30, 0.06, 0.375, 1.20);
    }

    // Generic weight-scaled fallback (weight 1.0 ~= $3/M in, $12/M out)
    let w = fallback_weight.clamp(0.02, 5.0);
    let inp = 3.0 * w;
    ModelPrice::new(inp, inp * 0.10, inp * 1.25, inp * 4.0)
}

/// Computes USD cost from canonical token usage and model pricing.
pub fn compute_cost_usd(usage: &CanonicalUsage, price: ModelPrice) -> f64 {
    let input = usage.input_tokens.max(0) as f64;
    let output = usage.output_tokens.max(0) as f64;
    let cache_read = usage.cache_read_tokens.max(0) as f64;
    let cache_write = usage.cache_write_tokens.max(0) as f64;

    // Anthropic reports `input_tokens` excluding cache_read/write; OpenAI `prompt_tokens` includes `cached_tokens`.
    // When `cache_write == 0` and `cache_read <= input`, treat `cache_read` as part of `input` to avoid double counting.
    let uncached_input = if cache_write > 0.0 {
        input
    } else {
        (input - cache_read).max(0.0)
    };

    let usd = (uncached_input * price.input_per_mtok
        + cache_read * price.cache_read_per_mtok
        + cache_write * price.cache_write_per_mtok
        + output * price.output_per_mtok)
        / 1_000_000.0;

    if usd.is_finite() && usd > 0.0 {
        usd
    } else {
        0.0
    }
}

/// Resolves the flagship baseline price (C3 primary plan, or highest-priced enabled plan)
/// to measure how much smart routing saved compared to always calling the flagship model.
pub fn resolve_baseline_price(
    plans: &[Plan],
    cfg: &RoutingConfig,
    fallback_plan: &Plan,
) -> ModelPrice {
    if let Some(c3_id) = cfg
        .tier_map
        .get("C3")
        .and_then(|slot| slot.primary_plan_id.as_deref())
    {
        if let Some(p) = plans.iter().find(|p| p.id == c3_id && p.enabled) {
            return resolve_plan_price(p);
        }
    }
    plans
        .iter()
        .filter(|p| p.enabled)
        .map(resolve_plan_price)
        .max_by(|a, b| a.output_per_mtok.total_cmp(&b.output_per_mtok))
        .unwrap_or_else(|| resolve_plan_price(fallback_plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_realistic_cost_and_cache_discount() {
        let opus = lookup_model_price("claude-opus-4-6", 1.0);
        let flash = lookup_model_price("qwen3.7-flash", 0.08);
        let usage = CanonicalUsage {
            input_tokens: 10_000,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            cache_read_tokens: 8_000,
            cache_write_tokens: 0,
        };
        // Opus: 2K uncached ($0.01) + 8K cache read ($0.004) + 1K output ($0.025) = $0.039
        let opus_cost = compute_cost_usd(&usage, opus);
        assert!((opus_cost - 0.039).abs() < 1e-6, "got {opus_cost}");

        let flash_cost = compute_cost_usd(&usage, flash);
        assert!(flash_cost > 0.0 && flash_cost < opus_cost * 0.05);
    }

    #[test]
    fn prices_openai_and_minimax_variants_before_generic_families() {
        // gpt-5.4-mini / nano and gpt-6.x sub-variants must not fall into the generic gpt-5/gpt-6 bucket.
        let mini = lookup_model_price("gpt-5.4-mini", 0.5);
        assert!((mini.input_per_mtok - 0.75).abs() < 1e-9);
        assert!((mini.output_per_mtok - 4.50).abs() < 1e-9);

        let nano = lookup_model_price("gpt-5.4-nano", 0.5);
        assert!((nano.input_per_mtok - 0.20).abs() < 1e-9);

        let sol = lookup_model_price("gpt-6.1-sol", 0.5);
        assert!((sol.input_per_mtok - 2.0).abs() < 1e-9);
        assert!((sol.output_per_mtok - 10.0).abs() < 1e-9);

        let luna = lookup_model_price("gpt-6-luna", 0.5);
        assert!((luna.output_per_mtok - 0.50).abs() < 1e-9);

        // MiniMax M3 / M3.1 Flash and the M2.x family.
        let m3 = lookup_model_price("MiniMax-M3", 0.5);
        assert!((m3.input_per_mtok - 0.30).abs() < 1e-9);
        assert!((m3.output_per_mtok - 1.20).abs() < 1e-9);

        let m31 = lookup_model_price("minimax-m3.1-flash", 0.5);
        assert!((m31.input_per_mtok - 0.15).abs() < 1e-9);
        assert!((m31.output_per_mtok - 0.60).abs() < 1e-9);

        let m27 = lookup_model_price("minimax-m2.7", 0.5);
        assert!((m27.output_per_mtok - 1.20).abs() < 1e-9);
    }
}
