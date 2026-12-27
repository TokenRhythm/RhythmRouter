use super::{
    atomic_write, auto_limits, plan_limits, pool_model_display_name, pool_model_id, AgentAdapter,
    AgentDetectResult, DriftStatus, ModelLimits, PreparedBind, PreparedFile,
};
use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

const DEFAULT_LIMITS: ModelLimits = ModelLimits {
    context: 262_144,
    output: 131_072,
};
const PROVIDER_ID: &str = "rhythm";
const PROVIDER_NAME: &str = "RhythmRouter";
const TOKEN: &str = "rhythm-codex";
const CATALOG_FILENAME: &str = "rhythm-model-catalog.json";
const PROVIDER_HEADER: &str = "[model_providers.rhythm]";

#[derive(Debug, Default, Serialize, Deserialize)]
struct CodexStash {
    config_existed: bool,
    prev_model: Option<String>,
    prev_model_provider: Option<String>,
    prev_model_catalog_json: Option<String>,
    prev_web_search: Option<String>,
    prev_rhythm_section: Option<String>,
}

pub struct CodexAdapter {
    codex_home: PathBuf,
}

impl CodexAdapter {
    pub fn new(home: PathBuf) -> Self {
        let dir = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        Self { codex_home: dir }
    }

    pub fn with_dir(codex_home: PathBuf) -> Self {
        Self { codex_home }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/codex/v1", gateway_base.trim_end_matches('/'))
    }

    fn catalog_path(&self) -> PathBuf {
        self.codex_home.join(CATALOG_FILENAME)
    }

    fn read_config_text(&self) -> Result<String> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(String::new());
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Ok(raw.trim_start_matches('\u{feff}').to_string())
    }

    /// Splits a TOML document into (top-level lines before first `[...]`, remaining section blocks).
    fn split_top_and_sections(text: &str) -> (Vec<String>, Vec<(String, Vec<String>)>) {
        let mut top: Vec<String> = Vec::new();
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        let mut current: Option<(String, Vec<String>)> = None;

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r').to_string();
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.starts_with("[[") {
                if let Some(prev) = current.take() {
                    sections.push(prev);
                }
                current = Some((trimmed.to_string(), vec![line]));
            } else if let Some((_, ref mut body)) = current {
                body.push(line);
            } else {
                top.push(line);
            }
        }
        if let Some(prev) = current.take() {
            sections.push(prev);
        }
        (top, sections)
    }

    fn parse_toml_kv(line: &str) -> Option<(&str, String)> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let (k, v) = trimmed.split_once('=')?;
        let key = k.trim();
        // Strip inline comments outside quotes
        let v_trimmed = v.trim();
        let val = if let Some(rest) = v_trimmed.strip_prefix('"') {
            let end = rest.find('"')?;
            rest[..end].to_string()
        } else if let Some(rest) = v_trimmed.strip_prefix('\'') {
            let end = rest.find('\'')?;
            rest[..end].to_string()
        } else {
            v_trimmed.split('#').next().unwrap_or("").trim().to_string()
        };
        Some((key, val))
    }

    fn find_top_key_line(top: &[String], key: &str) -> Option<String> {
        top.iter().find_map(|line| {
            Self::parse_toml_kv(line)
                .filter(|(k, _)| *k == key)
                .map(|_| line.clone())
        })
    }

    fn find_top_key_value(top: &[String], key: &str) -> Option<String> {
        top.iter().find_map(|line| {
            Self::parse_toml_kv(line)
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
    }

    fn set_top_key(top: &mut Vec<String>, key: &str, new_line: String) {
        for line in top.iter_mut() {
            if Self::parse_toml_kv(line).is_some_and(|(k, _)| k == key) {
                *line = new_line;
                return;
            }
        }
        // Insert before trailing blank lines so formatting stays clean
        let insert_pos = top
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map(|i| i + 1)
            .unwrap_or(0);
        top.insert(insert_pos, new_line);
    }

    fn restore_or_remove_top_key(top: &mut Vec<String>, key: &str, prev_line: Option<String>) {
        if let Some(prev) = prev_line {
            Self::set_top_key(top, key, prev);
        } else {
            top.retain(|line| !Self::parse_toml_kv(line).is_some_and(|(k, _)| k == key));
        }
    }

    fn render_toml(top: &[String], sections: &[(String, Vec<String>)]) -> String {
        let mut out = Vec::new();
        let top_trimmed_end = top
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map(|i| i + 1)
            .unwrap_or(0);
        if top_trimmed_end > 0 {
            out.extend_from_slice(&top[..top_trimmed_end]);
        }
        for (_, lines) in sections {
            if !out.is_empty() {
                out.push(String::new());
            }
            let end = lines
                .iter()
                .rposition(|l| !l.trim().is_empty())
                .map(|i| i + 1)
                .unwrap_or(0);
            out.extend_from_slice(&lines[..end]);
        }
        if out.is_empty() {
            String::new()
        } else {
            out.join("\n") + "\n"
        }
    }

    fn build_rhythm_section(gateway_base: &str) -> Vec<String> {
        let url = format!("{}/a/codex/v1", gateway_base.trim_end_matches('/'));
        vec![
            PROVIDER_HEADER.to_string(),
            format!("name = \"{PROVIDER_NAME}\""),
            format!("base_url = \"{url}\""),
            "wire_api = \"responses\"".to_string(),
            format!("experimental_bearer_token = \"{TOKEN}\""),
        ]
    }

    fn build_catalog_json(plans: &[Plan], include_auto: bool) -> Result<String> {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut items: Vec<(String, String, String, u64)> = Vec::new();
        if include_auto || enabled.is_empty() {
            items.push((
                "rhythm/auto".to_string(),
                "RhythmRouter Auto".to_string(),
                "RhythmRouter · OpenSquilla C0–C3 智能语义路由".to_string(),
                auto_limits(plans, DEFAULT_LIMITS).context,
            ));
        }
        for plan in enabled {
            items.push((
                pool_model_id(plan),
                pool_model_display_name(plan),
                format!("{} · {}", plan.vendor, plan.model_id),
                plan_limits(plan, DEFAULT_LIMITS).context,
            ));
        }

        let models: Vec<Value> = items
            .into_iter()
            .enumerate()
            .map(|(idx, (slug, display_name, description, context))| {
                json!({
                    "slug": slug,
                    "display_name": display_name,
                    "description": description,
                    "base_instructions": "You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.",
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [
                        { "effort": "none", "description": "Disable Thinking" },
                        { "effort": "low", "description": "Fast responses with light reasoning" },
                        { "effort": "medium", "description": "Balanced reasoning depth" },
                        { "effort": "high", "description": "Deep reasoning for complex tasks" },
                        { "effort": "max", "description": "Maximum reasoning budget" }
                    ],
                    "shell_type": "shell_command",
                    "visibility": "list",
                    "supported_in_api": true,
                    "priority": idx,
                    "supports_reasoning_summaries": true,
                    "default_reasoning_summary": "auto",
                    "support_verbosity": false,
                    "truncation_policy": {
                        "mode": "bytes",
                        "limit": 10000
                    },
                    "supports_parallel_tool_calls": true,
                    "supports_image_detail_original": false,
                    "context_window": context,
                    "max_context_window": context,
                    "auto_compact_token_limit": context * 9 / 10,
                    "effective_context_window_percent": 95,
                    "experimental_supported_tools": [],
                    "input_modalities": ["text", "image"],
                    "supports_search_tool": false
                })
            })
            .collect();

        Ok(serde_json::to_string_pretty(&json!({ "models": models }))? + "\n")
    }

    fn inspect_rhythm_provider(text: &str) -> (Option<String>, Option<String>, Option<String>) {
        let (top, sections) = Self::split_top_and_sections(text);
        let active_provider = Self::find_top_key_value(&top, "model_provider");
        let Some((_, lines)) = sections.iter().find(|(h, _)| h == PROVIDER_HEADER) else {
            return (active_provider, None, None);
        };
        let mut base_url = None;
        let mut wire_api = None;
        for line in lines.iter().skip(1) {
            if let Some((k, v)) = Self::parse_toml_kv(line) {
                match k {
                    "base_url" => base_url = Some(v),
                    "wire_api" => wire_api = Some(v),
                    _ => {}
                }
            }
        }
        (active_provider, base_url, wire_api)
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiResponses
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }

    fn detect(&self) -> AgentDetectResult {
        let path = self.config_path();
        let installed = self.codex_home.exists() || path.exists();
        let wired = self.read_config_text().ok().is_some_and(|txt| {
            let (active, base_url, _) = Self::inspect_rhythm_provider(&txt);
            active.as_deref() == Some(PROVIDER_ID) || base_url.is_some()
        });
        AgentDetectResult {
            installed,
            config_path: path.display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let expected = self.expected_url(gateway_base);
        let Ok(txt) = self.read_config_text() else {
            return DriftStatus::Unbound;
        };
        let (active_provider, base_url, wire_api) = Self::inspect_rhythm_provider(&txt);
        if active_provider.as_deref() != Some(PROVIDER_ID) && base_url.is_none() {
            return DriftStatus::Unbound;
        }
        if active_provider.as_deref() != Some(PROVIDER_ID) {
            return DriftStatus::Drifted {
                reason: format!(
                    "model_provider 当前为 {}，未指向 rhythm",
                    active_provider.as_deref().unwrap_or("(未设置)")
                ),
            };
        }
        match base_url {
            Some(url) if url == expected => {}
            Some(url) => {
                return DriftStatus::Drifted {
                    reason: format!("期望 base_url={expected}，实际为 {url}"),
                };
            }
            None => {
                return DriftStatus::Drifted {
                    reason: "缺少 [model_providers.rhythm].base_url".to_string(),
                };
            }
        }
        if wire_api.as_deref() != Some("responses") {
            return DriftStatus::Drifted {
                reason: format!(
                    "期望 wire_api=\"responses\"，实际为 {}",
                    wire_api.as_deref().unwrap_or("(未设置)")
                ),
            };
        }
        if !self.catalog_path().exists() {
            return DriftStatus::Drifted {
                reason: format!("缺少模型目录文件 {CATALOG_FILENAME}，请点击同步模型列表"),
            };
        }
        DriftStatus::Clean
    }

    fn prepare_bind(&self, gateway_base: &str) -> Result<PreparedBind> {
        self.prepare_bind_with_plans(gateway_base, &[], true)
    }

    fn prepare_bind_with_plans(
        &self,
        gateway_base: &str,
        plans: &[Plan],
        include_auto: bool,
    ) -> Result<PreparedBind> {
        let cfg_path = self.config_path();
        let cat_path = self.catalog_path();
        let config_existed = cfg_path.exists();
        let raw = self.read_config_text()?;
        let (mut top, mut sections) = Self::split_top_and_sections(&raw);

        let stash = CodexStash {
            config_existed,
            prev_model: Self::find_top_key_line(&top, "model"),
            prev_model_provider: Self::find_top_key_line(&top, "model_provider"),
            prev_model_catalog_json: Self::find_top_key_line(&top, "model_catalog_json"),
            prev_web_search: Self::find_top_key_line(&top, "web_search"),
            prev_rhythm_section: sections
                .iter()
                .find(|(h, _)| h == PROVIDER_HEADER)
                .map(|(_, lines)| lines.join("\n")),
        };

        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let default_model = if include_auto || enabled.is_empty() {
            "rhythm/auto".to_string()
        } else {
            pool_model_id(enabled[0])
        };

        Self::set_top_key(&mut top, "model", format!("model = \"{default_model}\""));
        Self::set_top_key(
            &mut top,
            "model_provider",
            format!("model_provider = \"{PROVIDER_ID}\""),
        );
        Self::set_top_key(
            &mut top,
            "model_catalog_json",
            format!("model_catalog_json = \"{CATALOG_FILENAME}\""),
        );
        Self::set_top_key(
            &mut top,
            "web_search",
            "web_search = \"disabled\"".to_string(),
        );

        let new_section = Self::build_rhythm_section(gateway_base);
        if let Some((_, lines)) = sections.iter_mut().find(|(h, _)| h == PROVIDER_HEADER) {
            *lines = new_section;
        } else {
            sections.push((PROVIDER_HEADER.to_string(), new_section));
        }

        let toml_out = Self::render_toml(&top, &sections);
        let catalog_out = Self::build_catalog_json(plans, include_auto)?;

        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files: vec![
                PreparedFile {
                    path: cfg_path.display().to_string(),
                    filename: "config.toml".into(),
                    content: toml_out,
                },
                PreparedFile {
                    path: cat_path.display().to_string(),
                    filename: CATALOG_FILENAME.into(),
                    content: catalog_out,
                },
            ],
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let cfg_path = self.config_path();
        if !cfg_path.exists() {
            return Ok(Vec::new());
        }
        let stash: CodexStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let raw = self.read_config_text()?;
        let (mut top, mut sections) = Self::split_top_and_sections(&raw);

        Self::restore_or_remove_top_key(&mut top, "model", stash.prev_model);
        Self::restore_or_remove_top_key(&mut top, "model_provider", stash.prev_model_provider);
        Self::restore_or_remove_top_key(
            &mut top,
            "model_catalog_json",
            stash.prev_model_catalog_json,
        );
        Self::restore_or_remove_top_key(&mut top, "web_search", stash.prev_web_search);

        sections.retain(|(h, _)| h != PROVIDER_HEADER);
        if let Some(prev_sec) = stash.prev_rhythm_section {
            let prev_lines: Vec<String> = prev_sec.lines().map(str::to_string).collect();
            if !prev_lines.is_empty() {
                sections.push((PROVIDER_HEADER.to_string(), prev_lines));
            }
        }

        let toml_out = Self::render_toml(&top, &sections);
        Ok(vec![PreparedFile {
            path: cfg_path.display().to_string(),
            filename: "config.toml".into(),
            content: toml_out,
        }])
    }

    fn bind(&self, gateway_base: &str) -> Result<String> {
        self.bind_with_plans(gateway_base, &[], true)
    }

    fn bind_with_plans(
        &self,
        gateway_base: &str,
        plans: &[Plan],
        include_auto: bool,
    ) -> Result<String> {
        let prepared = self.prepare_bind_with_plans(gateway_base, plans, include_auto)?;
        for f in &prepared.files {
            atomic_write(std::path::Path::new(&f.path), f.content.as_bytes())?;
        }
        Ok(prepared.stash_json)
    }

    fn unbind(&self, stash_json: Option<&str>) -> Result<()> {
        let files = self.prepare_unbind(stash_json)?;
        for f in &files {
            atomic_write(std::path::Path::new(&f.path), f.content.as_bytes())?;
        }
        let cat_path = self.catalog_path();
        if cat_path.exists() {
            let _ = std::fs::remove_file(cat_path);
        }
        Ok(())
    }

    fn preview_diff(&self, gateway_base: &str) -> String {
        self.preview_diff_with_plans(gateway_base, &[], true)
    }

    fn preview_diff_with_plans(
        &self,
        gateway_base: &str,
        plans: &[Plan],
        include_auto: bool,
    ) -> String {
        let cfg_path = self.config_path();
        let cat_path = self.catalog_path();
        let url = self.expected_url(gateway_base);
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut model_lines = Vec::new();
        if include_auto || enabled.is_empty() {
            model_lines.push("  + rhythm/auto (RhythmRouter Auto)".to_string());
        }
        for plan in enabled {
            model_lines.push(format!(
                "  + {} ({})",
                pool_model_id(plan),
                pool_model_display_name(plan)
            ));
        }
        format!(
            "文件 1: {}\n无损合并 [model_providers.rhythm]（保留已有供应商与 auth.json）:\n  + model_provider = \"rhythm\"\n  + model_catalog_json = \"{CATALOG_FILENAME}\"\n  + base_url = \"{url}\"\n  + wire_api = \"responses\"\n\n文件 2: {}\n同步 Codex 模型目录:\n{}",
            cfg_path.display(),
            cat_path.display(),
            model_lines.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{PlanKind, PlanThinkingCapabilities, ThinkingPolicy};

    fn sample_plan(id: &str, name: &str, enabled: bool) -> Plan {
        Plan {
            id: id.into(),
            name: name.into(),
            vendor: "TokenRhythm".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "https://tokenrhythm.studio/v1".into(),
            api_key: "sk-test".into(),
            model_id: id.into(),
            kind: PlanKind::TokenPlan,
            weight: 1.0,
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            cache_ttl_sec: 300,
            enabled,
            sort_order: 0,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            thinking_policy: ThinkingPolicy::Auto,
            thinking_caps: PlanThinkingCapabilities::default(),
        }
    }

    #[test]
    fn codex_lossless_toml_merge_catalog_sync_and_unbind() {
        let tmp = super::super::test_tempdir();
        let codex_dir = tmp.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let cfg_path = codex_dir.join("config.toml");
        let original = concat!(
            "model = \"openai/gpt-5.5\"\n",
            "model_provider = \"openrouter\"\n",
            "\n",
            "[model_providers.openrouter]\n",
            "name = \"OpenRouter\"\n",
            "base_url = \"https://openrouter.ai/api/v1\"\n",
            "env_key = \"OPENROUTER_API_KEY\"\n",
            "wire_api = \"responses\"\n"
        );
        std::fs::write(&cfg_path, original).unwrap();

        let adapter = CodexAdapter::with_dir(codex_dir.clone());
        assert!(adapter.detect().installed);
        assert!(!adapter.detect().wired);

        let plans = vec![
            sample_plan("glm-5.4", "GLM 5.4", true),
            sample_plan("disabled-m", "Disabled", false),
        ];
        let stash = adapter
            .bind_with_plans("http://127.0.0.1:3425", &plans, true)
            .unwrap();

        assert!(adapter.detect().wired);
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:9999"),
            DriftStatus::Drifted { .. }
        ));

        let bound_toml = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(bound_toml.contains("model = \"rhythm/auto\""));
        assert!(bound_toml.contains("model_provider = \"rhythm\""));
        assert!(bound_toml.contains("model_catalog_json = \"rhythm-model-catalog.json\""));
        assert!(bound_toml.contains("[model_providers.openrouter]"));
        assert!(bound_toml.contains("base_url = \"https://openrouter.ai/api/v1\""));
        assert!(bound_toml.contains("[model_providers.rhythm]"));
        assert!(bound_toml.contains("base_url = \"http://127.0.0.1:3425/a/codex/v1\""));
        assert!(bound_toml.contains("wire_api = \"responses\""));
        assert!(bound_toml.contains("experimental_bearer_token = \"rhythm-codex\""));

        let cat_path = codex_dir.join("rhythm-model-catalog.json");
        assert!(cat_path.exists());
        let cat: Value =
            serde_json::from_str(&std::fs::read_to_string(&cat_path).unwrap()).unwrap();
        let models = cat["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["slug"], "rhythm/auto");
        assert_eq!(models[1]["slug"], "rhythm/glm-5.4");

        // Unbind restores exact original config and deletes rhythm catalog
        adapter.unbind(Some(&stash)).unwrap();
        let restored = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(restored.contains("model = \"openai/gpt-5.5\""));
        assert!(restored.contains("model_provider = \"openrouter\""));
        assert!(!restored.contains("model_catalog_json"));
        assert!(!restored.contains("web_search"));
        assert!(!restored.contains("[model_providers.rhythm]"));
        assert!(restored.contains("[model_providers.openrouter]"));
        assert!(!cat_path.exists());
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));
    }
}
