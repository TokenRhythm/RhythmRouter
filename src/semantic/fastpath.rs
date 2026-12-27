use super::{ClassifierOutput, Intent, RouteEngine, RouteFlags, RouterInput, SemanticClassifier};
use crate::models::{FastPathConfig, Tier};

pub struct FastPathHit {
    pub intent: Intent,
    pub tier: Tier,
    pub probs: [f32; 4],
    pub confidence: f32,
    pub reason: String,
    pub bypass_guards: bool,
}

const TRIVIAL_ACKS: &[&str] = &[
    "ok",
    "okay",
    "thanks",
    "thank you",
    "thx",
    "got it",
    "yes",
    "no",
    "yep",
    "sure",
    "nice",
    "cool",
    "lgtm",
    "收到",
    "好的",
    "好",
    "谢谢",
    "多谢",
    "明白",
    "明白了",
    "行的",
    "行",
    "是的",
    "不用了",
    "没问题",
    "可以",
];

const CONTINUE_CUES: &[&str] = &[
    "继续",
    "接着",
    "下一步",
    "继续吧",
    "好的继续",
    "go on",
    "continue",
    "next",
    "keep going",
    "proceed",
    "do it",
];

const REDO_COMPLAINT_TERMS: &[&str] = &[
    "不对",
    "改错了",
    "写错了",
    "还是报",
    "依然报",
    "还是错",
    "没解决",
    "重来",
    "重新改",
    "不行",
    "报错了",
    "编不过",
    "编译失败",
    "panic",
    "still failing",
    "still broken",
    "doesn't work",
    "does not work",
    "wrong",
    "try again",
    "didn't fix",
    "not fixed",
];

const HIGH_RISK_TERMS: &[&str] = &[
    "生产",
    "部署",
    "回滚",
    "迁移",
    "删除",
    "客户",
    "法务",
    "财务",
    "生产环境",
    "数据库迁移",
    "安全漏洞",
    "鉴权",
    "加密",
    "并发",
    "死锁",
    "内存泄漏",
    "deploy",
    "rollback",
    "migration",
    "delete",
    "overwrite",
    "production",
    "customer-facing",
    "security",
    "vulnerability",
    "auth",
    "concurrency",
    "deadlock",
    "race condition",
    "memory leak",
];

const DEBUG_TERMS: &[&str] = &[
    "error",
    "bug",
    "exception",
    "traceback",
    "failed",
    "root cause",
    "报错",
    "根因",
    "修复",
    "排查",
    "异常",
    "崩溃",
    "卡死",
    "定位",
    "栈",
    "stack trace",
    "segfault",
    "debug",
    "stderr:",
];

const ARCH_TERMS: &[&str] = &[
    "repo",
    "codebase",
    "monorepo",
    "architecture",
    "重构",
    "架构",
    "module",
    "dependency",
    "设计方案",
    "系统设计",
    "分布式",
    "性能优化",
    "多租户",
    "跨文件",
    "算法",
    "refactor",
    "system design",
    "distributed",
    "performance optimization",
    "multi-tenant",
    "algorithm",
];

const STRICT_FORMAT_TERMS: &[&str] = &[
    "json",
    "yaml",
    "csv",
    "schema",
    "只返回",
    "不要解释",
    "按格式",
    "严格按",
    "只输出 json",
    "strictly",
    "exact format",
    "valid json only",
];

const SIMPLE_EDIT_TERMS: &[&str] = &[
    "注释",
    "翻译",
    "格式化",
    "重命名",
    "改个名",
    "摘要",
    "总结一下",
    "解释一下",
    "是什么意思",
    "commit message",
    "comment",
    "translate",
    "format",
    "rename",
    "summarize",
    "what is",
];

const CODE_WORK_TERMS: &[&str] = &[
    "实现",
    "编写",
    "接口",
    "函数",
    "单测",
    "单元测试",
    "修复",
    "sql",
    "api",
    "rust",
    "golang",
    "typescript",
    "python",
    "react",
    "implement",
    "unit test",
    "endpoint",
    "fix bug",
    "patch",
];

pub fn extract_flags(text: &str, context_tokens_est: usize) -> RouteFlags {
    let lowered = text.to_lowercase();
    let has_any = |terms: &[&str]| terms.iter().any(|t| lowered.contains(t));
    let code_blocks = text.matches("```").count() / 2;
    let file_refs = text
        .split_whitespace()
        .filter(|tok| {
            let clean = tok.trim_matches(|c: char| "\"'`(),;:".contains(c));
            clean.contains('/') && clean.contains('.') && clean.len() > 4
        })
        .count();

    RouteFlags {
        high_risk: has_any(HIGH_RISK_TERMS),
        debug: has_any(DEBUG_TERMS) || text.contains("panic:") || text.contains("at line "),
        repo_arch: has_any(ARCH_TERMS) || file_refs >= 3,
        strict_format: has_any(STRICT_FORMAT_TERMS),
        long_context: text.chars().count() >= 4_000
            || code_blocks >= 2
            || file_refs >= 2
            || context_tokens_est >= 24_000,
    }
}

/// Exact `_TRIVIAL_ACKS` check from OpenSquilla `model_policy.py` (`_controller`).
pub fn is_opensquilla_trivial_ack(text: &str) -> bool {
    const OSQ_ACKS: &[&str] = &[
        "thanks",
        "thank you",
        "ok",
        "okay",
        "yes",
        "no",
        "收到",
        "好的",
        "谢谢",
        "是的",
        "不用了",
    ];
    let ack = text
        .trim()
        .to_lowercase()
        .trim_matches(|c: char| " \t\r\n.!?。！？,，;；:：".contains(c))
        .to_string();
    OSQ_ACKS.contains(&ack.as_str())
}

/// Detects background auxiliary session-title generation requests sent automatically
/// by coding agents (Codex, Claude Code / Desktop, WorkBuddy, OpenCode, ZCode).
/// Intentionally strict so normal user prompts asking to write a title are never misclassified.
pub fn is_auxiliary_title_prompt(system: &[String], current_request: &str) -> bool {
    let req_lower = current_request.trim().to_ascii_lowercase();
    let req_starts_meta = req_lower.starts_with("you are a helpful assistant")
        || req_lower.starts_with("please write a 5-10 word title")
        || req_lower.starts_with("write a 5-10 word title")
        || req_lower.starts_with("generate a concise title")
        || req_lower.starts_with("generate a short title")
        || req_lower.starts_with("generate a brief title")
        || req_lower.starts_with("summarize this conversation into a short title");

    if req_starts_meta
        && (req_lower.contains("short title")
            || req_lower.contains("brief title")
            || req_lower.contains("concise title")
            || req_lower.contains("word title"))
    {
        return true;
    }

    // Dedicated title-generator system prompt (used by WorkBuddy / Claude / OpenCode / ZCode)
    // Only check compact system prompts so huge coding-agent instructions cannot accidentally match.
    for sys in system {
        let trimmed = sys.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 1200 {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let en_hit = lower.contains("title generator")
            || lower.contains("provide a short title for a task")
            || lower.contains("write a 5-10 word title")
            || lower.contains("generate a short title")
            || lower.contains("generate a brief title")
            || lower.contains("generate a concise title")
            || lower.contains("concise title for this conversation")
            || lower.contains("short title for this conversation");
        let zh_hit = (trimmed.contains("会话标题")
            || trimmed.contains("对话标题")
            || trimmed.contains("简短标题"))
            && (trimmed.contains("生成") || trimmed.contains("总结") || trimmed.contains("起一个"));
        if en_hit || zh_hit {
            return true;
        }
    }
    false
}

/// Protocol and explicit user control overrides that apply before BOTH OpenSquilla Dual-Head
/// and Heuristic classifiers (tool_result loop sticky/escalation + explicit `@c0..@c3` tags).
pub fn try_control_fast_path(input: &RouterInput, cfg: &FastPathConfig) -> Option<FastPathHit> {
    // L0: Tool result continuation inside an agent turn
    if cfg.enable_tool_loop_sticky && input.is_tool_result_turn {
        if input.recent_tool_errors >= 2 {
            let prev = input.active_tier.unwrap_or(Tier::C1);
            let next = prev.step_up();
            return Some(FastPathHit {
                intent: Intent::Redo,
                tier: next,
                probs: one_hot(next, 0.95),
                confidence: 0.95,
                reason: format!(
                    "连续 {} 次工具报错，从 {} 自动升档至 {}",
                    input.recent_tool_errors,
                    prev.as_str(),
                    next.as_str()
                ),
                bypass_guards: false,
            });
        }
        let keep = input.active_tier.unwrap_or(Tier::C2);
        return Some(FastPathHit {
            intent: Intent::ToolLoop,
            tier: keep,
            probs: one_hot(keep, 1.0),
            confidence: 1.0,
            reason: "Agent tool_result 续跑轮，强制粘性不切模型".into(),
            bypass_guards: true,
        });
    }

    let raw = input.current_request.trim();
    if raw.is_empty() {
        return None;
    }
    let lowered = raw.to_lowercase();

    // 1. Explicit @c0..@c3 tag override
    if cfg.enable_explicit_tags {
        for (tag, tier) in [
            ("@c0", Tier::C0),
            ("@c1", Tier::C1),
            ("@c2", Tier::C2),
            ("@c3", Tier::C3),
        ] {
            if lowered.contains(tag) {
                return Some(FastPathHit {
                    intent: Intent::NewTask,
                    tier,
                    probs: one_hot(tier, 1.0),
                    confidence: 1.0,
                    reason: format!("命中显式标签 {tag}"),
                    bypass_guards: true,
                });
            }
        }
    }

    // 2. Background auxiliary session-title generation -> always route to cheapest C0
    if input.is_auxiliary_title_request || is_auxiliary_title_prompt(&[], raw) {
        return Some(FastPathHit {
            intent: Intent::NewTask,
            tier: Tier::C0,
            probs: one_hot(Tier::C0, 1.0),
            confidence: 1.0,
            reason: "后台会话标题生成任务，FastPath 直接走 C0".into(),
            bypass_guards: true,
        });
    }

    None
}

/// Heuristic text shortcuts used ONLY when ONNX Dual-Head is inactive (fallback mode).
/// When OpenSquilla Dual-Head (`BERT-60 INT8` + `LightGBM`) is active, semantic intent & tier
/// are owned by the neural/GBDT heads rather than keyword shortcuts.
pub fn try_fast_path(input: &RouterInput, cfg: &FastPathConfig) -> Option<FastPathHit> {
    if let Some(hit) = try_control_fast_path(input, cfg) {
        return Some(hit);
    }

    let raw = input.current_request.trim();
    if raw.is_empty() {
        return None;
    }
    let lowered = raw.to_lowercase();

    // 2. Trivial acknowledgement -> C0 (handles multi-token combos like "收到，谢谢！" or "ok, thanks")
    if cfg.enable_trivial_ack && raw.chars().count() <= 16 {
        let tokens: Vec<&str> = lowered
            .split(|c: char| " \t\r\n.!?。！？,，、;；:：~～".contains(c))
            .filter(|s| !s.is_empty())
            .collect();
        if !tokens.is_empty() && tokens.iter().all(|tok| TRIVIAL_ACKS.contains(tok)) {
            return Some(FastPathHit {
                intent: Intent::NewTask,
                tier: Tier::C0,
                probs: one_hot(Tier::C0, 0.99),
                confidence: 0.99,
                reason: format!("命中极简确认/寒暄词「{}」", tokens.join(" ")),
                bypass_guards: true,
            });
        }
    }

    // 3. Short complaint / redo -> step up +1 from active tier
    if cfg.enable_redo_upgrade && raw.chars().count() <= 100 {
        if let Some(term) = REDO_COMPLAINT_TERMS.iter().find(|t| lowered.contains(**t)) {
            let prev = input.active_tier.unwrap_or(Tier::C1);
            let next = prev.step_up();
            return Some(FastPathHit {
                intent: Intent::Redo,
                tier: next,
                probs: one_hot(next, 0.96),
                confidence: 0.96,
                reason: format!(
                    "命中纠错/报错词「{term}」，从 {} 升档至 {}",
                    prev.as_str(),
                    next.as_str()
                ),
                bypass_guards: false,
            });
        }
    }

    // 4. Short continuation cue -> inherit active tier (prevent mis-downgrade)
    if let Some(prev) = input.active_tier {
        let stripped = lowered.trim_matches(|c: char| " \t\r\n.!?。！？,，;；".contains(c));
        if stripped.chars().count() <= 16 && CONTINUE_CUES.contains(&stripped) {
            return Some(FastPathHit {
                intent: Intent::Continue,
                tier: prev,
                probs: one_hot(prev, 0.92),
                confidence: 0.92,
                reason: format!("命中短追问延续词「{stripped}」，继承上轮 {}", prev.as_str()),
                bypass_guards: false,
            });
        }
    }

    None
}

/// Multi-dimensional bilingual heuristic complexity classifier (Phase 2 default,
/// seamlessly replaceable by Phase 3 ONNX Dual-Head classifier).
pub struct HeuristicComplexityClassifier;

impl SemanticClassifier for HeuristicComplexityClassifier {
    fn name(&self) -> &'static str {
        "heuristic_complexity_v1"
    }

    fn classify(&self, input: &RouterInput, flags: &RouteFlags) -> ClassifierOutput {
        let text = input.current_request.trim();
        let lowered = text.to_lowercase();
        let char_len = text.chars().count();
        let has_any = |terms: &[&str]| terms.iter().any(|t| lowered.contains(t));

        let mut score: f32 = 0.0;
        let mut signals: Vec<&'static str> = Vec::new();

        if flags.high_risk {
            score += 2.2;
            signals.push("high_risk");
        }
        if flags.repo_arch {
            score += 2.1;
            signals.push("repo_arch");
        }
        if flags.debug {
            score += 1.5;
            signals.push("debug");
        }
        if flags.long_context {
            score += 1.1;
            signals.push("long_context");
        }
        if flags.strict_format {
            score += 0.6;
            signals.push("strict_format");
        }
        if has_any(CODE_WORK_TERMS) {
            score += 1.1;
            signals.push("code_work");
        }
        if text.contains("```") {
            score += 0.8;
            signals.push("code_block");
        }
        if char_len > 240 {
            score += 0.9;
            signals.push("long_prompt");
        } else if char_len > 80 {
            score += 0.4;
        }
        if has_any(SIMPLE_EDIT_TERMS) && !flags.high_risk && !flags.repo_arch {
            score -= 1.0;
            signals.push("simple_edit");
        }
        if char_len <= 18
            && !has_any(CODE_WORK_TERMS)
            && !flags.debug
            && !flags.high_risk
            && !flags.repo_arch
        {
            score -= 0.7;
            signals.push("very_short");
        }

        let (tier, probs, confidence) = if score >= 3.2 {
            (Tier::C3, [0.02, 0.05, 0.12, 0.81], 0.81)
        } else if score >= 1.5 {
            (Tier::C2, [0.04, 0.12, 0.74, 0.10], 0.74)
        } else if score <= -0.4 {
            (Tier::C0, [0.78, 0.17, 0.04, 0.01], 0.78)
        } else {
            (Tier::C1, [0.10, 0.76, 0.11, 0.03], 0.76)
        };

        let reason = if signals.is_empty() {
            format!("多维启发式评分 {score:.1} -> {}", tier.as_str())
        } else {
            format!(
                "命中特征 [{}] (score={score:.1}) -> {}",
                signals.join(", "),
                tier.as_str()
            )
        };

        ClassifierOutput {
            intent: Intent::NewTask,
            tier,
            probs,
            intent_probs: None,
            confidence,
            tier_classified: true,
            engine: RouteEngine::Heuristic,
            reason,
        }
    }
}

pub fn one_hot(tier: Tier, dominant: f32) -> [f32; 4] {
    let rest = (1.0 - dominant) / 3.0;
    let mut probs = [rest; 4];
    probs[tier_idx(tier)] = dominant;
    probs
}

pub fn tier_idx(tier: Tier) -> usize {
    match tier {
        Tier::C0 => 0,
        Tier::C1 => 1,
        Tier::C2 => 2,
        Tier::C3 => 3,
    }
}
