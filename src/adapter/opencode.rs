use super::{
    atomic_write, auto_limits, plan_limits, pool_model_display_name, pool_model_id, AgentAdapter,
    AgentDetectResult, DriftStatus, ModelLimits, PreparedBind, PreparedFile,
};
use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const DEFAULT_LIMITS: ModelLimits = ModelLimits {
    context: 1_000_000,
    output: 131_072,
};
const PROVIDER_KEY: &str = "rhythm";
const PROVIDER_DISPLAY_NAME: &str = "RhythmRouter";
const TOKEN: &str = "rhythm-opencode";
const V2_PACKAGE: &str = "@opencode/ai/providers/openai-compatible";
const V1_NPM: &str = "@ai-sdk/openai-compatible";
const SCHEMA_URL: &str = "https://opencode.ai/config.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OpenCodeFormat {
    V1,
    V2,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OpenCodeStash {
    file_existed: bool,
    prev_v2_provider: Option<Value>,
    prev_v1_provider: Option<Value>,
}

pub struct OpenCodeAdapter {
    config_dir: PathBuf,
    data_dir: PathBuf,
}

impl OpenCodeAdapter {
    pub fn new(home: PathBuf) -> Self {
        let config_dir = std::env::var_os("OPENCODE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config").join("opencode"));
        let data_dir = home.join(".local").join("share").join("opencode");
        Self {
            config_dir,
            data_dir,
        }
    }

    pub fn with_dir(config_dir: PathBuf) -> Self {
        let data_dir = config_dir.join(".data");
        Self {
            config_dir,
            data_dir,
        }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/opencode/v1", gateway_base.trim_end_matches('/'))
    }

    fn resolve_config_path(&self) -> PathBuf {
        let json = self.config_dir.join("opencode.json");
        let jsonc = self.config_dir.join("opencode.jsonc");
        if json.exists() {
            json
        } else if jsonc.exists() {
            jsonc
        } else {
            json
        }
    }

    /// Strips single-line (`//`), block (`/* ... */`) comments and trailing commas
    /// outside JSON string literals so both `opencode.json` and `opencode.jsonc`
    /// parse cleanly.
    fn strip_jsonc(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut in_string = false;

        while i < len {
            let b = bytes[i];
            if in_string {
                let ch = input[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < len {
                    let next_ch = input[i..].chars().next().unwrap();
                    out.push(next_ch);
                    i += next_ch.len_utf8();
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            if b == b'"' {
                in_string = true;
                out.push('"');
                i += 1;
                continue;
            }
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
            // Push UTF-8 character safely
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }

        // Remove trailing commas before `}` or `]` outside strings
        let mut cleaned = String::with_capacity(out.len());
        let chars: Vec<char> = out.chars().collect();
        let mut j = 0;
        in_string = false;
        while j < chars.len() {
            let c = chars[j];
            if in_string {
                cleaned.push(c);
                if c == '\\' && j + 1 < chars.len() {
                    j += 1;
                    cleaned.push(chars[j]);
                } else if c == '"' {
                    in_string = false;
                }
                j += 1;
                continue;
            }
            if c == '"' {
                in_string = true;
                cleaned.push(c);
                j += 1;
                continue;
            }
            if c == ',' {
                let mut k = j + 1;
                while k < chars.len() && chars[k].is_whitespace() {
                    k += 1;
                }
                if k < chars.len() && (chars[k] == '}' || chars[k] == ']') {
                    j += 1;
                    continue;
                }
            }
            cleaned.push(c);
            j += 1;
        }
        cleaned
    }

    fn read_root(&self) -> Result<Map<String, Value>> {
        let path = self.resolve_config_path();
        if !path.exists() {
            return Ok(Map::new());
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Ok(Map::new());
        }
        let cleaned = Self::strip_jsonc(trimmed);
        let val: Value = serde_json::from_str(&cleaned)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        match val {
            Value::Object(map) => Ok(map),
            Value::Null => Ok(Map::new()),
            _ => anyhow::bail!("{} root must be a JSON object", path.display()),
        }
    }

    /// Detects whether the existing OpenCode config uses V2 (`providers`) or V1 (`provider`).
    /// Defaults to V2 when creating a brand-new config.
    fn detect_format(root: &Map<String, Value>) -> OpenCodeFormat {
        if root.get("providers").and_then(Value::as_object).is_some() {
            OpenCodeFormat::V2
        } else if root.get("provider").and_then(Value::as_object).is_some() {
            OpenCodeFormat::V1
        } else {
            OpenCodeFormat::V2
        }
    }

    fn inspect_rhythm_url(root: &Map<String, Value>) -> Option<(OpenCodeFormat, String)> {
        if let Some(url) = root
            .get("providers")
            .and_then(Value::as_object)
            .and_then(|p| p.get(PROVIDER_KEY))
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("settings"))
            .and_then(Value::as_object)
            .and_then(|s| s.get("baseURL"))
            .and_then(Value::as_str)
        {
            return Some((OpenCodeFormat::V2, url.to_string()));
        }
        if let Some(url) = root
            .get("provider")
            .and_then(Value::as_object)
            .and_then(|p| p.get(PROVIDER_KEY))
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("options"))
            .and_then(Value::as_object)
            .and_then(|o| o.get("baseURL"))
            .and_then(Value::as_str)
        {
            return Some((OpenCodeFormat::V1, url.to_string()));
        }
        None
    }

    fn build_rhythm_provider_v2(gateway_base: &str, plans: &[Plan], include_auto: bool) -> Value {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut models = Map::new();
        let default_efforts: Vec<String> = ["low", "medium", "high", "max"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let make_model = |name: String, limits: ModelLimits, efforts: Option<&[String]>| {
            let mut obj = json!({
                "name": name,
                "limit": {
                    "context": limits.context,
                    "output": limits.output
                },
                "capabilities": {
                    "tools": true,
                    "input": ["text", "image"],
                    "output": ["text"]
                }
            });
            if let Some(levels) = efforts {
                let variants: Vec<Value> = levels
                    .iter()
                    .map(|lvl| {
                        json!({
                            "id": lvl,
                            "settings": { "reasoningEffort": lvl }
                        })
                    })
                    .collect();
                obj["variants"] = Value::Array(variants);
            }
            obj
        };
        if include_auto || enabled.is_empty() {
            models.insert(
                "rhythm/auto".into(),
                make_model(
                    "RhythmRouter Auto".into(),
                    auto_limits(plans, DEFAULT_LIMITS),
                    Some(&default_efforts),
                ),
            );
        }
        for plan in enabled {
            let plan_efforts = if plan.thinking_caps.supports_effort == Some(false) {
                None
            } else if !plan.thinking_caps.supported_efforts.is_empty() {
                Some(plan.thinking_caps.supported_efforts.as_slice())
            } else {
                Some(default_efforts.as_slice())
            };
            models.insert(
                pool_model_id(plan),
                make_model(
                    pool_model_display_name(plan),
                    plan_limits(plan, DEFAULT_LIMITS),
                    plan_efforts,
                ),
            );
        }

        json!({
            "name": PROVIDER_DISPLAY_NAME,
            "package": V2_PACKAGE,
            "settings": {
                "baseURL": format!("{}/a/opencode/v1", gateway_base.trim_end_matches('/')),
                "apiKey": TOKEN
            },
            "headers": {
                "Authorization": format!("Bearer {TOKEN}")
            },
            "models": Value::Object(models)
        })
    }

    fn build_rhythm_provider_v1(gateway_base: &str, plans: &[Plan], include_auto: bool) -> Value {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut models = Map::new();
        let default_efforts: Vec<String> = ["low", "medium", "high", "max"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let make_model = |name: String, limits: ModelLimits, efforts: Option<&[String]>| {
            let mut obj = json!({
                "name": name,
                "limit": {
                    "context": limits.context,
                    "output": limits.output
                },
                "modalities": {
                    "input": ["text", "image"],
                    "output": ["text"]
                }
            });
            if let Some(levels) = efforts {
                let mut vmap = Map::new();
                for lvl in levels {
                    vmap.insert(lvl.clone(), json!({ "reasoningEffort": lvl }));
                }
                obj["variants"] = Value::Object(vmap);
            }
            obj
        };
        if include_auto || enabled.is_empty() {
            models.insert(
                "rhythm/auto".into(),
                make_model(
                    "RhythmRouter Auto".into(),
                    auto_limits(plans, DEFAULT_LIMITS),
                    Some(&default_efforts),
                ),
            );
        }
        for plan in enabled {
            let plan_efforts = if plan.thinking_caps.supports_effort == Some(false) {
                None
            } else if !plan.thinking_caps.supported_efforts.is_empty() {
                Some(plan.thinking_caps.supported_efforts.as_slice())
            } else {
                Some(default_efforts.as_slice())
            };
            models.insert(
                pool_model_id(plan),
                make_model(
                    pool_model_display_name(plan),
                    plan_limits(plan, DEFAULT_LIMITS),
                    plan_efforts,
                ),
            );
        }

        json!({
            "npm": V1_NPM,
            "name": PROVIDER_DISPLAY_NAME,
            "options": {
                "baseURL": format!("{}/a/opencode/v1", gateway_base.trim_end_matches('/')),
                "apiKey": TOKEN
            },
            "models": Value::Object(models)
        })
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiChat
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.resolve_config_path()
    }

    fn detect(&self) -> AgentDetectResult {
        let path = self.resolve_config_path();
        let installed = path.exists() || self.config_dir.exists() || self.data_dir.exists();
        let wired = self
            .read_root()
            .ok()
            .and_then(|root| Self::inspect_rhythm_url(&root))
            .is_some();
        AgentDetectResult {
            installed,
            config_path: path.display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let expected = self.expected_url(gateway_base);
        let Ok(root) = self.read_root() else {
            return DriftStatus::Unbound;
        };
        match Self::inspect_rhythm_url(&root) {
            None => DriftStatus::Unbound,
            Some((_, url)) if url == expected => DriftStatus::Clean,
            Some((_, url)) => DriftStatus::Drifted {
                reason: format!("期望 baseURL={expected}，实际为 {url}"),
            },
        }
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
        let path = self.resolve_config_path();
        let file_existed = path.exists();
        let mut root = self.read_root()?;
        let format = Self::detect_format(&root);

        let prev_v2_provider = root
            .get("providers")
            .and_then(Value::as_object)
            .and_then(|p| p.get(PROVIDER_KEY))
            .cloned();
        let prev_v1_provider = root
            .get("provider")
            .and_then(Value::as_object)
            .and_then(|p| p.get(PROVIDER_KEY))
            .cloned();

        if !root.contains_key("$schema") {
            root.insert("$schema".into(), Value::String(SCHEMA_URL.into()));
        }

        match format {
            OpenCodeFormat::V2 => {
                let entry = Self::build_rhythm_provider_v2(gateway_base, plans, include_auto);
                let providers = root
                    .entry("providers".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !providers.is_object() {
                    *providers = Value::Object(Map::new());
                }
                if let Some(map) = providers.as_object_mut() {
                    map.insert(PROVIDER_KEY.into(), entry);
                }
            }
            OpenCodeFormat::V1 => {
                let entry = Self::build_rhythm_provider_v1(gateway_base, plans, include_auto);
                let providers = root
                    .entry("provider".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !providers.is_object() {
                    *providers = Value::Object(Map::new());
                }
                if let Some(map) = providers.as_object_mut() {
                    map.insert(PROVIDER_KEY.into(), entry);
                }
            }
        }

        let stash = OpenCodeStash {
            file_existed,
            prev_v2_provider,
            prev_v1_provider,
        };
        let content = serde_json::to_string_pretty(&Value::Object(root))? + "\n";
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("opencode.json")
            .to_string();

        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files: vec![PreparedFile {
                path: path.display().to_string(),
                filename,
                content,
            }],
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let path = self.resolve_config_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let stash: OpenCodeStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let mut root = self.read_root()?;

        if let Some(providers) = root.get_mut("providers").and_then(Value::as_object_mut) {
            if let Some(prev) = stash.prev_v2_provider {
                providers.insert(PROVIDER_KEY.into(), prev);
            } else {
                providers.remove(PROVIDER_KEY);
            }
        }
        if let Some(providers) = root.get_mut("provider").and_then(Value::as_object_mut) {
            if let Some(prev) = stash.prev_v1_provider {
                providers.insert(PROVIDER_KEY.into(), prev);
            } else {
                providers.remove(PROVIDER_KEY);
            }
        }

        let content = serde_json::to_string_pretty(&Value::Object(root))? + "\n";
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("opencode.json")
            .to_string();
        Ok(vec![PreparedFile {
            path: path.display().to_string(),
            filename,
            content,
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
        let path = self.resolve_config_path();
        let url = self.expected_url(gateway_base);
        let root = self.read_root().unwrap_or_default();
        let format = Self::detect_format(&root);
        let section = match format {
            OpenCodeFormat::V2 => "providers.rhythm (OpenCode V2)",
            OpenCodeFormat::V1 => "provider.rhythm (OpenCode V1)",
        };
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut model_lines = Vec::new();
        if include_auto || enabled.is_empty() {
            model_lines.push("  + \"rhythm/auto\": \"RhythmRouter Auto\"".to_string());
        }
        for plan in enabled {
            model_lines.push(format!(
                "  + \"{}\": \"{}\"",
                pool_model_id(plan),
                pool_model_display_name(plan)
            ));
        }
        format!(
            "文件: {}\n无损合并 {section}（保留已有供应商与其他设置）:\n  + baseURL = \"{url}\"\n  + apiKey  = \"{TOKEN}\"\n同步模型列表:\n{}",
            path.display(),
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
            vendor: "Test".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "https://api.example.com/v1".into(),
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
    fn opencode_v2_preserves_existing_providers_and_unbinds_cleanly() {
        let tmp = super::super::test_tempdir();
        let dir = tmp.path().join("opencode");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("opencode.json");
        std::fs::write(
            &cfg_path,
            r#"{
  "$schema": "https://opencode.ai/config.json",
  "providers": {
    "tokenrhythm": {
      "name": "TokenRhythm",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": { "baseURL": "https://tokenrhythm.studio/v1" },
      "models": { "deepseek-v4-flash": { "name": "DeepSeek V4 Flash" } }
    }
  }
}"#,
        )
        .unwrap();

        let adapter = OpenCodeAdapter::with_dir(dir);
        assert!(adapter.detect().installed);
        assert!(!adapter.detect().wired);

        let plans = vec![
            sample_plan("ds-v4", "DeepSeek V4", true),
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

        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        // Preserves existing provider
        assert_eq!(saved["providers"]["tokenrhythm"]["name"], "TokenRhythm");
        // Injects V2 rhythm provider
        assert_eq!(
            saved["providers"]["rhythm"]["package"],
            "@opencode/ai/providers/openai-compatible"
        );
        assert_eq!(
            saved["providers"]["rhythm"]["settings"]["baseURL"],
            "http://127.0.0.1:3425/a/opencode/v1"
        );
        assert_eq!(
            saved["providers"]["rhythm"]["models"]["rhythm/auto"]["name"],
            "RhythmRouter Auto"
        );
        assert_eq!(
            saved["providers"]["rhythm"]["models"]["rhythm/ds-v4"]["name"],
            "Rhythm · DeepSeek V4"
        );
        assert!(saved["providers"]["rhythm"]["models"]
            .get("rhythm/disabled-m")
            .is_none());

        // Unbind removes rhythm and keeps tokenrhythm
        adapter.unbind(Some(&stash)).unwrap();
        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(after["providers"].get("rhythm").is_none());
        assert_eq!(after["providers"]["tokenrhythm"]["name"], "TokenRhythm");
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));
    }

    #[test]
    fn opencode_v1_legacy_format_and_jsonc_comments() {
        let tmp = super::super::test_tempdir();
        let dir = tmp.path().join("opencode");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("opencode.jsonc");
        std::fs::write(
            &cfg_path,
            r#"{
  // legacy OpenCode v1 config
  "provider": {
    "my-provider": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "baseURL": "https://example.com/v1" },
    }
  },
}"#,
        )
        .unwrap();

        let adapter = OpenCodeAdapter::with_dir(dir);
        let plans = vec![sample_plan("qwen3", "Qwen 3", true)];
        adapter
            .bind_with_plans("http://127.0.0.1:3425", &plans, false)
            .unwrap();

        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            saved["provider"]["rhythm"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            saved["provider"]["rhythm"]["options"]["baseURL"],
            "http://127.0.0.1:3425/a/opencode/v1"
        );
        assert!(saved["provider"]["rhythm"]["models"]
            .get("rhythm/auto")
            .is_none());
        assert_eq!(
            saved["provider"]["rhythm"]["models"]["rhythm/qwen3"]["name"],
            "Rhythm · Qwen 3"
        );
        assert!(saved["provider"].get("my-provider").is_some());
    }
}
