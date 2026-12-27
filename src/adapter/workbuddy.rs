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
    context: 200_000,
    output: 65_536,
};
const VENDOR_MARK: &str = "rhythm";
const MODEL_ID: &str = "rhythm/auto";
const TOKEN: &str = "rhythm-workbuddy";

#[derive(Debug, Default, Serialize, Deserialize)]
struct WorkBuddyStash {
    existed: bool,
}

pub struct WorkBuddyAdapter {
    config_dir: PathBuf,
}

enum WorkBuddyDoc {
    BareArray(Vec<Value>),
    WrappedObject(Map<String, Value>),
}

impl WorkBuddyAdapter {
    pub fn new(home: PathBuf) -> Self {
        let dir = std::env::var_os("WORKBUDDY_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".workbuddy"));
        Self { config_dir: dir }
    }

    pub fn with_dir(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!(
            "{}/a/workbuddy/v1/chat/completions",
            gateway_base.trim_end_matches('/')
        )
    }

    fn read_doc(&self) -> Result<WorkBuddyDoc> {
        let path = self.config_path();
        if !path.exists() {
            // WorkBuddy 5.6 desktop natively uses a bare JSON array `[...]`
            return Ok(WorkBuddyDoc::BareArray(Vec::new()));
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            // Recover from backup if an external tool previously truncated models.json to 0 bytes
            if let Ok(cwd) = std::env::current_dir() {
                let backup = cwd
                    .join(".rhythm-router")
                    .join("workbuddy-models-full.json");
                if let Ok(b_raw) = std::fs::read_to_string(&backup) {
                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(b_raw.trim()) {
                        return Ok(WorkBuddyDoc::BareArray(arr));
                    }
                }
            }
            return Ok(WorkBuddyDoc::BareArray(Vec::new()));
        }
        match serde_json::from_str::<Value>(trimmed)
            .with_context(|| format!("invalid JSON in {}", path.display()))?
        {
            Value::Array(arr) => Ok(WorkBuddyDoc::BareArray(arr)),
            Value::Object(m) => Ok(WorkBuddyDoc::WrappedObject(m)),
            _ => anyhow::bail!("{} must be a JSON array or object", path.display()),
        }
    }

    fn find_rhythm_url(&self) -> Option<String> {
        let doc = self.read_doc().ok()?;
        let models: &[Value] = match &doc {
            WorkBuddyDoc::BareArray(arr) => arr.as_slice(),
            WorkBuddyDoc::WrappedObject(m) => m.get("models")?.as_array()?.as_slice(),
        };
        models.iter().find_map(|entry| {
            let obj = entry.as_object()?;
            if obj.get("vendor").and_then(Value::as_str) == Some(VENDOR_MARK) {
                obj.get("url").and_then(Value::as_str).map(str::to_string)
            } else {
                None
            }
        })
    }

    fn build_model_entries(
        &self,
        gateway_base: &str,
        plans: &[Plan],
        include_auto: bool,
    ) -> Vec<Value> {
        let url = self.expected_url(gateway_base);
        let make_entry = |id: String, name: String, limits: ModelLimits| {
            // WorkBuddy budgets with `defaultLength`, and offers a choice only for two or more
            // sizes: list its usual 200K next to a larger full window.
            let mut lengths = vec![limits.context];
            if limits.context > DEFAULT_LIMITS.context {
                lengths.insert(0, DEFAULT_LIMITS.context);
            }
            json!({
                "id": id,
                "name": name,
                "vendor": VENDOR_MARK,
                "apiKey": TOKEN,
                "url": url,
                "maxInputTokens": limits.context,
                "maxOutputTokens": limits.output,
                "contextWindow": {
                    "defaultLength": limits.context,
                    "supportedLengths": lengths
                },
                "supportsToolCall": true,
                "supportsImages": true,
                "supportsReasoning": true,
                "reasoning": {
                    "canDisableThinking": true,
                    "defaultEffort": "high",
                    "supportedEfforts": ["low", "medium", "high", "max"]
                }
            })
        };

        let mut entries = Vec::new();
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        // Only inject `RhythmRouter Auto` when semantic routing is enabled (or pool is empty so bind stays wired)
        if include_auto || enabled.is_empty() {
            entries.push(make_entry(
                MODEL_ID.to_string(),
                "RhythmRouter Auto".to_string(),
                auto_limits(plans, DEFAULT_LIMITS),
            ));
        }
        for plan in enabled {
            entries.push(make_entry(
                pool_model_id(plan),
                pool_model_display_name(plan),
                plan_limits(plan, DEFAULT_LIMITS),
            ));
        }
        entries
    }

    fn is_rhythm_entry(m: &Value) -> bool {
        m.get("vendor").and_then(Value::as_str) == Some(VENDOR_MARK)
            || m.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id == MODEL_ID || id.starts_with("rhythm/"))
    }
}

impl AgentAdapter for WorkBuddyAdapter {
    fn id(&self) -> &'static str {
        "workbuddy"
    }

    fn display_name(&self) -> &'static str {
        "WorkBuddy"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiChat
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.config_dir.join("models.json")
    }

    fn detect(&self) -> AgentDetectResult {
        let path = self.config_path();
        let installed = self.config_dir.exists() || path.exists();
        let wired = self.find_rhythm_url().is_some();
        AgentDetectResult {
            installed,
            config_path: path.display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let expected = self.expected_url(gateway_base);
        match self.find_rhythm_url() {
            None => DriftStatus::Unbound,
            Some(url) if url == expected => DriftStatus::Clean,
            Some(url) => DriftStatus::Drifted {
                reason: format!("期望 url={expected}，实际为 {url}"),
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
        let path = self.config_path();
        let existed = path.exists();
        let doc = self.read_doc()?;

        let entries = self.build_model_entries(gateway_base, plans, include_auto);
        let entry_ids: Vec<String> = entries
            .iter()
            .filter_map(|e| e.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();

        let out_val = match doc {
            WorkBuddyDoc::BareArray(mut arr) => {
                arr.retain(|m| !Self::is_rhythm_entry(m));
                // Insert RhythmRouter Auto + all pool models at top in order
                for (i, entry) in entries.into_iter().enumerate() {
                    arr.insert(i, entry);
                }
                Value::Array(arr)
            }
            WorkBuddyDoc::WrappedObject(mut map) => {
                let models = map
                    .entry("models")
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .ok_or_else(|| anyhow::anyhow!("models field must be an array"))?;
                models.retain(|m| !Self::is_rhythm_entry(m));
                for (i, entry) in entries.into_iter().enumerate() {
                    models.insert(i, entry);
                }

                if let Some(avail) = map.get_mut("availableModels").and_then(Value::as_array_mut) {
                    avail.retain(|v| {
                        v.as_str()
                            .is_none_or(|s| s != MODEL_ID && !s.starts_with("rhythm/"))
                    });
                    for (i, id) in entry_ids.into_iter().enumerate() {
                        avail.insert(i, Value::String(id));
                    }
                }
                Value::Object(map)
            }
        };

        let out = serde_json::to_string_pretty(&out_val)? + "\n";
        Ok(PreparedBind {
            stash_json: serde_json::to_string(&WorkBuddyStash { existed })?,
            files: vec![PreparedFile {
                path: path.display().to_string(),
                filename: "models.json".into(),
                content: out,
            }],
        })
    }

    fn prepare_unbind(&self, _stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let doc = self.read_doc()?;

        let out_val = match doc {
            WorkBuddyDoc::BareArray(mut arr) => {
                arr.retain(|m| !Self::is_rhythm_entry(m));
                Value::Array(arr)
            }
            WorkBuddyDoc::WrappedObject(mut map) => {
                if let Some(models) = map.get_mut("models").and_then(Value::as_array_mut) {
                    models.retain(|m| !Self::is_rhythm_entry(m));
                }
                if let Some(avail) = map.get_mut("availableModels").and_then(Value::as_array_mut) {
                    avail.retain(|v| {
                        v.as_str()
                            .is_none_or(|s| s != MODEL_ID && !s.starts_with("rhythm/"))
                    });
                }
                Value::Object(map)
            }
        };

        let out = serde_json::to_string_pretty(&out_val)? + "\n";
        Ok(vec![PreparedFile {
            path: path.display().to_string(),
            filename: "models.json".into(),
            content: out,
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
        let path = self.config_path();
        if !path.exists() {
            return Ok(());
        }
        let stash: WorkBuddyStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let files = self.prepare_unbind(stash_json)?;
        if let Some(f) = files.first() {
            let parsed: Value = serde_json::from_str(&f.content).unwrap_or_default();
            let is_empty = match &parsed {
                Value::Array(a) => a.is_empty(),
                Value::Object(m) => {
                    m.get("models")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty)
                        && m.get("availableModels")
                            .and_then(Value::as_array)
                            .is_none_or(Vec::is_empty)
                }
                _ => false,
            };
            if !stash.existed && is_empty {
                let _ = std::fs::remove_file(&path);
            } else {
                atomic_write(&path, f.content.as_bytes())?;
            }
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
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut lines = Vec::new();
        if include_auto || enabled.is_empty() {
            lines.push(format!(
                "\"id\": \"{MODEL_ID}\"  (\"RhythmRouter Auto\" · C0–C3 智能语义路由)"
            ));
        }
        for p in &enabled {
            lines.push(format!(
                "\"id\": \"{}\"  (\"{}\" · 直连 {})",
                pool_model_id(p),
                pool_model_display_name(p),
                p.model_id
            ));
        }
        let auto_note = if include_auto {
            "含 RhythmRouter Auto"
        } else {
            "未开语义路由，不注入 Auto"
        };
        format!(
            "// 将向 models.json 注入 {} 个模型（{auto_note}，保留原有模型）：\n// url: {}\n{}",
            lines.len(),
            self.expected_url(gateway_base),
            lines.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;

    #[test]
    fn workbuddy_bind_and_unbind_keep_user_models() {
        let tmp = test_tempdir();
        let adapter = WorkBuddyAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!({
            "models": [{ "id": "user-custom", "vendor": "custom", "url": "https://x.test" }],
            "availableModels": ["user-custom"]
        });
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();

        let stash = adapter.bind("http://127.0.0.1:3425").unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));

        adapter.unbind(Some(&stash)).unwrap();
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert_eq!(raw["models"].as_array().unwrap().len(), 1);
        assert_eq!(raw["models"][0]["id"], "user-custom");
    }

    #[test]
    fn workbuddy_preserves_bare_array_format() {
        let tmp = test_tempdir();
        let adapter = WorkBuddyAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!([{ "id": "kimi-k3", "vendor": "Custom", "url": "https://x.test" }]);
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();

        let stash = adapter.bind("http://127.0.0.1:3425").unwrap();
        let bound_val: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert!(bound_val.is_array());
        assert_eq!(bound_val.as_array().unwrap().len(), 2);
        assert_eq!(bound_val[0]["id"], MODEL_ID);

        adapter.unbind(Some(&stash)).unwrap();
        let restored: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert!(restored.is_array());
        assert_eq!(restored.as_array().unwrap().len(), 1);
        assert_eq!(restored[0]["id"], "kimi-k3");
    }

    #[test]
    fn workbuddy_syncs_full_enabled_pool_list_and_unbinds_all() {
        use crate::models::PlanKind;
        let tmp = test_tempdir();
        let adapter = WorkBuddyAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!([{ "id": "user-1", "vendor": "custom", "url": "https://u.test" }]);
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();

        let make_plan = |id: &str, name: &str, model: &str, enabled: bool| Plan {
            id: id.into(),
            name: name.into(),
            vendor: "TokenRhythm".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "https://tokenrhythm.studio/v1".into(),
            api_key: "sk-x".into(),
            model_id: model.into(),
            kind: PlanKind::PayAsYouGo,
            weight: 0.3,
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            cache_ttl_sec: 1800,
            enabled,
            sort_order: 0,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            thinking_policy: Default::default(),
            thinking_caps: Default::default(),
        };
        let plans = vec![
            make_plan(
                "tr-qwen",
                "TokenRhythm · qwen3.7-flash",
                "qwen3.7-flash",
                true,
            ),
            make_plan("tr-kimi", "TokenRhythm · kimi-k3", "kimi-k3", true),
            make_plan("tr-off", "Disabled Model", "disabled-x", false),
        ];

        let stash = adapter
            .bind_with_plans("http://127.0.0.1:43210", &plans, true)
            .unwrap();
        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        let arr = after.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[0]["id"], "rhythm/auto");
        assert_eq!(arr[1]["id"], "rhythm/tr-qwen");
        assert_eq!(arr[1]["name"], "Rhythm · TokenRhythm · qwen3.7-flash");
        assert_eq!(arr[2]["id"], "rhythm/tr-kimi");
        assert_eq!(arr[3]["id"], "user-1");

        // When semantic routing is OFF (`include_auto = false`), `rhythm/auto` is omitted cleanly
        adapter
            .bind_with_plans("http://127.0.0.1:43210", &plans, false)
            .unwrap();
        let no_auto: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        let arr_no_auto = no_auto.as_array().unwrap();
        assert_eq!(arr_no_auto.len(), 3);
        assert_eq!(arr_no_auto[0]["id"], "rhythm/tr-qwen");
        assert_eq!(arr_no_auto[1]["id"], "rhythm/tr-kimi");
        assert_eq!(arr_no_auto[2]["id"], "user-1");

        adapter.unbind(Some(&stash)).unwrap();
        let restored: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        let arr = restored.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["id"], "user-1");
    }
}
