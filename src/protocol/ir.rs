use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
    Image {
        media_type: String,
        data: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalMessage {
    pub role: CanonicalRole,
    pub blocks: Vec<ContentBlock>,
}

impl CanonicalMessage {
    /// Cleans each `ContentBlock::Text` independently (so synthetic agent boilerplate blocks
    /// like Claude Desktop's `# Environment` or `# MCP Server Instructions` are dropped cleanly
    /// without touching the user's real text block) and joins the remaining visible text.
    pub fn visible_text(&self) -> String {
        let mut parts = Vec::new();
        for b in &self.blocks {
            if let ContentBlock::Text { text } = b {
                let cleaned = visible_router_text(self.role, text);
                if !cleaned.is_empty() {
                    parts.push(cleaned);
                }
            }
        }
        parts.join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalTool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CanonicalRequest {
    pub model: String,
    pub system: Vec<String>,
    pub messages: Vec<CanonicalMessage>,
    pub tools: Vec<CanonicalTool>,
    pub stream: bool,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    #[serde(default)]
    pub thinking_enabled: Option<bool>,
    pub reasoning_effort: Option<String>,
}

impl CanonicalRequest {
    pub fn has_images(&self) -> bool {
        self.messages.iter().any(|m| {
            m.blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. }))
        })
    }

    pub fn is_tool_result_turn(&self) -> bool {
        // Skip trailing purely-synthetic user messages (e.g., DSH time-context readings
        // appended after a `role: "tool"` message on step 2+).
        let Some(last) = self.messages.iter().rev().find(|m| {
            if m.role != CanonicalRole::User {
                return true;
            }
            let has_non_text = m
                .blocks
                .iter()
                .any(|b| !matches!(b, ContentBlock::Text { .. }));
            if has_non_text {
                return true;
            }
            !m.visible_text().is_empty()
        }) else {
            return false;
        };
        if last.role == CanonicalRole::Tool {
            return true;
        }
        if last.role != CanonicalRole::User || last.blocks.is_empty() {
            return false;
        }
        let has_tool_result = last
            .blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }));
        if !has_tool_result {
            return false;
        }
        // Treat tool_result + purely synthetic agent reminder/env-update text blocks as a tool turn
        last.blocks.iter().all(|b| match b {
            ContentBlock::ToolResult { .. } => true,
            ContentBlock::Text { text } => {
                visible_router_text(CanonicalRole::User, text).is_empty()
            }
            _ => false,
        })
    }

    /// Extracts the latest non-empty user query text, stripping common agent noise tags
    /// and OpenSquilla envelopes/time prefixes.
    pub fn latest_user_query(&self) -> String {
        for msg in self.messages.iter().rev() {
            if msg.role != CanonicalRole::User {
                continue;
            }
            let cleaned = msg.visible_text();
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        String::new()
    }
}

/// Exact port of OpenSquilla `model_router_state.py::visible_router_text` combined with
/// Coding Agent `<system-reminder>` stripping.
pub fn visible_router_text(role: CanonicalRole, input: &str) -> String {
    static TIME_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    let time_re = TIME_PREFIX_RE.get_or_init(|| {
        Regex::new(
            r"^\[\d{4}-\d{2}-\d{2}T\d{2}:\d{2}[+\-]\d{2}:\d{2} (?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) [A-Za-z0-9_+\-/]+\]\n",
        )
        .unwrap()
    });

    let mut text = strip_system_reminders(input);
    if role == CanonicalRole::User {
        text = time_re.replace(&text, "").into_owned();
    }
    if text.trim_start().starts_with('{') {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
            let is_envelope = (role == CanonicalRole::User && map.contains_key("attachments"))
                || (role == CanonicalRole::Assistant && map.contains_key("artifacts"));
            if is_envelope {
                if let Some(vis) = map.get("text").and_then(Value::as_str) {
                    text = strip_system_reminders(vis);
                }
            }
        }
    }
    if role == CanonicalRole::User {
        text = time_re.replace(&text, "").into_owned();
    }
    text.trim().to_string()
}

pub fn strip_system_reminders(input: &str) -> String {
    // Strip known external-agent injected metadata/context blocks (one regex per tag so opening
    // and closing tags always match strictly, supporting arbitrary attributes like WorkBuddy's
    // `<system-reminder data-role="user-context">...</system-reminder>`).
    static TAG_RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let tag_res = TAG_RES.get_or_init(|| {
        [
            "system-reminder",
            "ide_opened_file",
            "ide_selection",
            "local-command-caveat",
            "fast_mode_info",
            "available-deferred-tools",
            "environment_context",
            "collaboration_mode",
            "INSTRUCTIONS",
            "turn_aborted",
        ]
        .iter()
        .map(|tag| Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}>")).unwrap())
        .chain(std::iter::once(
            Regex::new(r"(?is)<permissions\s+instructions>.*?</permissions\s+instructions>")
                .unwrap(),
        ))
        .collect()
    });
    // Strip Claude Desktop synthetic `# Environment update` directory-change notices.
    static ENV_UPDATE_RE: OnceLock<Regex> = OnceLock::new();
    let env_re = ENV_UPDATE_RE.get_or_init(|| {
        Regex::new(r"(?m)^# Environment update\r?\n(?:[ \t]*-[^\r\n]*(?:\r?\n|$))+").unwrap()
    });
    // Strip Claude Desktop unwrapped `# Environment` invocation-context block.
    static CLAUDE_ENV_RE: OnceLock<Regex> = OnceLock::new();
    let claude_env_re = CLAUDE_ENV_RE.get_or_init(|| {
        Regex::new(
            r"(?m)^# Environment[ \t]*\r?\nYou have been invoked in the following environment:[^\r\n]*\r?\n(?:[ \t]*-[^\r\n]*(?:\r?\n|$))+",
        )
        .unwrap()
    });
    // Strip Claude Desktop unwrapped `# MCP Server Instructions` boilerplate block.
    static MCP_INSTR_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    let mcp_instr_re = MCP_INSTR_PREFIX_RE.get_or_init(|| {
        Regex::new(
            r"(?is)^\s*# MCP Server Instructions[ \t]*\r?\n+The following MCP servers have provided instructions for how to use their tools and resources:[\s\S]*$",
        )
        .unwrap()
    });
    // Strip DSH (`@deepseek-ai/dsh-time-context`) synthetic 3-line time-context readings.
    static DSH_TIME_CONTEXT_RE: OnceLock<Regex> = OnceLock::new();
    let dsh_time_re = DSH_TIME_CONTEXT_RE.get_or_init(|| {
        Regex::new(
            r"(?m)^Time sampled while preparing turn \d+, step \d+: [^\r\n]+\r?\nBrowser time zone for this request: [^\r\n]+(?:\r?\nElapsed since the preceding (?:model-visible message|step context): [^\r\n]+)?\r?\n?",
        )
        .unwrap()
    });
    // Strip DSH synthetic `[model changed: ...]` session handoff markers.
    static DSH_MODEL_CHANGED_RE: OnceLock<Regex> = OnceLock::new();
    let dsh_model_re = DSH_MODEL_CHANGED_RE
        .get_or_init(|| Regex::new(r"(?m)^\[model changed:[^\r\n\]]*\]\r?\n?").unwrap());
    // Unwrap WorkBuddy's `<user_query>...</user_query>` envelope when present.
    static USER_QUERY_RE: OnceLock<Regex> = OnceLock::new();
    let uq_re = USER_QUERY_RE
        .get_or_init(|| Regex::new(r"(?is)<user_query\b[^>]*>(.*?)</user_query>").unwrap());
    // Unwrap standalone `<session>...</session>` wrapper (WorkBuddy title-gen short request).
    static SESSION_WRAP_RE: OnceLock<Regex> = OnceLock::new();
    let sess_re = SESSION_WRAP_RE
        .get_or_init(|| Regex::new(r"(?is)^\s*<session\b[^>]*>(.*?)</session>\s*$").unwrap());

    let mut working = input.to_string();
    for re in tag_res {
        if working.contains('<') {
            working = re.replace_all(&working, "").into_owned();
        }
    }
    let stripped = env_re.replace_all(&working, "");
    let stripped = claude_env_re.replace_all(&stripped, "");
    let stripped = mcp_instr_re.replace_all(&stripped, "");
    let stripped = dsh_time_re.replace_all(&stripped, "");
    let stripped = dsh_model_re.replace_all(&stripped, "");
    let trimmed = stripped.trim();

    if uq_re.is_match(trimmed) {
        let extracted: Vec<&str> = uq_re
            .captures_iter(trimmed)
            .filter_map(|cap| cap.get(1).map(|m| m.as_str().trim()))
            .filter(|s| !s.is_empty())
            .collect();
        if !extracted.is_empty() {
            return extracted.join("\n");
        }
    }

    if let Some(cap) = sess_re.captures(trimmed) {
        if let Some(inner) = cap.get(1) {
            return inner.as_str().trim().to_string();
        }
    }

    trimmed.to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CanonicalUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(default)]
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalResponse {
    pub id: String,
    pub model: String,
    pub blocks: Vec<ContentBlock>,
    pub stop_reason: String,
    pub usage: CanonicalUsage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_workbuddy_attributed_reminders_and_unwraps_user_query() {
        let turn1 = concat!(
            "<system-reminder data-role=\"user-context\">\n",
            "<user_info>\nOS Version: win32\nWorkspace Folder: D:/code/playground\n</user_info>\n",
            "<identity_context>\n# SOUL.md - Who You Are\n</identity_context>\n",
            "</system-reminder>\n",
            "<system-reminder data-role=\"additional-data\">\n",
            "<current_time>\nMonday, December 7, 2026 at 17:22:27 GMT+8\n</current_time>\n",
            "</system-reminder>\n",
            "<user_query>你是什么模型</user_query>"
        );
        assert_eq!(
            visible_router_text(CanonicalRole::User, turn1),
            "你是什么模型"
        );

        let turn2 = concat!(
            "<system-reminder data-role=\"additional-data\">\n",
            "<current_time>\nMonday, December 7, 2026 at 17:22:56 GMT+8\n</current_time>\n",
            "</system-reminder>\n",
            "<user_query>你再确认一下是什么模型</user_query>"
        );
        assert_eq!(
            visible_router_text(CanonicalRole::User, turn2),
            "你再确认一下是什么模型"
        );

        let title_gen = "<session>\n你是什么模型\n</session>";
        assert_eq!(
            visible_router_text(CanonicalRole::User, title_gen),
            "你是什么模型"
        );
    }

    #[test]
    fn strips_claude_desktop_env_update_and_preserves_user_html() {
        let env_only =
            "# Environment update\n - Primary working directory: D:\\work\\app (was D:\\work)\n";
        assert_eq!(visible_router_text(CanonicalRole::User, env_only), "");

        let req = CanonicalRequest {
            messages: vec![CanonicalMessage {
                role: CanonicalRole::User,
                blocks: vec![
                    ContentBlock::ToolResult {
                        tool_use_id: "toolu_1".into(),
                        content: "ok".into(),
                        is_error: false,
                    },
                    ContentBlock::Text {
                        text: env_only.into(),
                    },
                ],
            }],
            ..Default::default()
        };
        assert!(req.is_tool_result_turn());

        let html_q = r#"请帮我修一下 <div class="box">hello</div> 的样式"#;
        assert_eq!(visible_router_text(CanonicalRole::User, html_q), html_q);
    }

    #[test]
    fn strips_dsh_time_context_and_model_changed_and_detects_tool_turn() {
        let time_ctx = concat!(
            "Time sampled while preparing turn 4, step 1: 2026-12-08T15:14:16+08:00[Asia/Shanghai]\n",
            "Browser time zone for this request: Asia/Shanghai. Interpret otherwise-unqualified dates and times in this zone.\n",
            "Elapsed since the preceding model-visible message: 28m 33s."
        );
        let model_changed = "[model changed: assistant turns above this point were generated by deepseek/deepseek-chat; the session continues with rhythm/rhythm/auto]";

        assert_eq!(visible_router_text(CanonicalRole::User, time_ctx), "");
        assert_eq!(visible_router_text(CanonicalRole::User, model_changed), "");

        // latest_user_query skips trailing DSH synthetic messages to reach the real user question
        let req = CanonicalRequest {
            messages: vec![
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: "我基于 Qwen Community License 1.0 做增训卖钱合法吗".into(),
                    }],
                },
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: model_changed.into(),
                    }],
                },
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: time_ctx.into(),
                    }],
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            req.latest_user_query(),
            "我基于 Qwen Community License 1.0 做增训卖钱合法吗"
        );
        assert!(!req.is_tool_result_turn());

        // Tool turn followed by DSH step-2 time-context synthetic user message stays a tool turn
        let step2_time = concat!(
            "Time sampled while preparing turn 4, step 2: 2026-12-08T15:46:38+08:00[Asia/Shanghai]\n",
            "Browser time zone for this request: Asia/Shanghai. Interpret otherwise-unqualified dates and times in this zone.\n",
            "Elapsed since the preceding step context: unavailable."
        );
        let tool_req = CanonicalRequest {
            messages: vec![
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: "帮我查一下备案流程".into(),
                    }],
                },
                CanonicalMessage {
                    role: CanonicalRole::Tool,
                    blocks: vec![ContentBlock::ToolResult {
                        tool_use_id: "call_1".into(),
                        content: "search results...".into(),
                        is_error: false,
                    }],
                },
                CanonicalMessage {
                    role: CanonicalRole::User,
                    blocks: vec![ContentBlock::Text {
                        text: step2_time.into(),
                    }],
                },
            ],
            ..Default::default()
        };
        assert!(tool_req.is_tool_result_turn());
    }

    #[test]
    fn strips_claude_desktop_unwrapped_environment_and_mcp_instructions_per_block() {
        let env_block = concat!(
            "# Environment\n",
            "You have been invoked in the following environment: \n",
            " - Primary working directory: D:\\work\\notes\n",
            " - Is a git repository: false\n",
            " - Platform: win32"
        );
        let mcp_block = concat!(
            "# MCP Server Instructions\n\n",
            "The following MCP servers have provided instructions for how to use their tools and resources:\n\n",
            "## alphaxiv\nalphaxiv instructions here..."
        );

        let req = CanonicalRequest {
            messages: vec![CanonicalMessage {
                role: CanonicalRole::User,
                blocks: vec![
                    ContentBlock::Text {
                        text: env_block.into(),
                    },
                    ContentBlock::Text {
                        text: mcp_block.into(),
                    },
                    ContentBlock::Text {
                        text: "你好，帮我查下这份财报".into(),
                    },
                ],
            }],
            ..Default::default()
        };
        assert_eq!(req.latest_user_query(), "你好，帮我查下这份财报");

        // Pure synthetic boilerplate message becomes empty
        assert_eq!(visible_router_text(CanonicalRole::User, env_block), "");
        assert_eq!(visible_router_text(CanonicalRole::User, mcp_block), "");
    }
}
