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
    output: 128_000,
};
const PROVIDER_ID: &str = "rhythm";
const PROVIDER_NAME: &str = "RhythmRouter";
const TOKEN: &str = "rhythm-zcode";
const API_TYPE: &str = "openai-chat-completions";
const PROVIDER_GROUP: &str = "standard-personal";
const REASONING_LEVEL_MAP: &str = r#"reasoningLevel == "disabled" ? {"reasoning_effort": "none"} : {"reasoning_effort": reasoningLevel}"#;

#[derive(Debug, Default, Serialize, Deserialize)]
struct ZCodeStash {
    file_existed: bool,
    was_in_order: bool,
    prev_provider_rule: Option<Value>,
    prev_model_rules: Vec<Value>,
}

pub struct ZCodeAdapter {
    zcode_home: PathBuf,
}

impl ZCodeAdapter {
    pub fn new(home: PathBuf) -> Self {
        Self {
            zcode_home: home.join(".zcode"),
        }
    }

    pub fn with_dir(zcode_home: PathBuf) -> Self {
        Self { zcode_home }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/zcode/v1", gateway_base.trim_end_matches('/'))
    }

    fn provider_config_path(&self) -> PathBuf {
        self.zcode_home.join("v2").join("provider_config.json")
    }

    fn read_root(&self) -> Result<Map<String, Value>> {
        let path = self.provider_config_path();
        if !path.exists() {
            return Ok(Map::new());
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Ok(Map::new());
        }
        let val: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        match val {
            Value::Object(map) => Ok(map),
            Value::Null => Ok(Map::new()),
            _ => anyhow::bail!("{} root must be a JSON object", path.display()),
        }
    }

    fn inspect_rhythm_rule(root: &Map<String, Value>) -> Option<(String, String, usize)> {
        let rules = root
            .get("config")
            .and_then(Value::as_object)
            .and_then(|c| c.get("providerConfigRules"))
            .and_then(Value::as_object)
            .and_then(|p| p.get("providerRules"))
            .and_then(Value::as_array)?;

        for item in rules {
            if item.get("providerId").and_then(Value::as_str) != Some(PROVIDER_ID) {
                continue;
            }
            let cfg = item.get("config").and_then(Value::as_object)?;
            let api = cfg.get("api").and_then(Value::as_object)?;
            let api_type = api
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let base_url = api
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let model_count = cfg
                .get("personalModelIds")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            return Some((api_type, base_url, model_count));
        }
        None
    }

    fn model_ids(plans: &[Plan], include_auto: bool) -> Vec<String> {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut ids = Vec::new();
        if include_auto || enabled.is_empty() {
            ids.push("rhythm/auto".to_string());
        }
        for plan in enabled {
            ids.push(pool_model_id(plan));
        }
        ids
    }

    fn build_provider_rule(gateway_base: &str, model_ids: &[String]) -> Value {
        json!({
            "providerId": PROVIDER_ID,
            "providerName": PROVIDER_NAME,
            "config": {
                "group": PROVIDER_GROUP,
                "access": {
                    "type": "api-key",
                    "apiKey": TOKEN
                },
                "api": {
                    "type": API_TYPE,
                    "baseUrl": format!("{}/a/zcode/v1", gateway_base.trim_end_matches('/'))
                },
                "personalModelIds": model_ids,
                "modelOrder": model_ids
            }
        })
    }

    fn build_model_rule(model_id: &str, limits: ModelLimits) -> Value {
        json!({
            "providerId": PROVIDER_ID,
            "modelId": model_id,
            "config": {
                "enabled": true,
                "properties": {
                    "contextWindow": limits.context,
                    "inputFormat": {
                        "supportsText": true,
                        "supportsImage": true
                    },
                    "outputFormat": {
                        "supportsText": true
                    },
                    "supportsToolCall": true
                },
                "optionSpecs": {
                    "maxOutputTokens": {
                        "max": limits.output
                    },
                    "reasoningLevel": {
                        "values": ["disabled", "low", "medium", "high", "max"],
                        "map": REASONING_LEVEL_MAP
                    }
                }
            }
        })
    }
}

impl AgentAdapter for ZCodeAdapter {
    fn id(&self) -> &'static str {
        "zcode"
    }

    fn display_name(&self) -> &'static str {
        "ZCode"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiChat
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.provider_config_path()
    }

    fn detect(&self) -> AgentDetectResult {
        let path = self.provider_config_path();
        let installed = self.zcode_home.exists() || path.exists();
        let wired = self
            .read_root()
            .ok()
            .and_then(|root| Self::inspect_rhythm_rule(&root))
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
        match Self::inspect_rhythm_rule(&root) {
            None => DriftStatus::Unbound,
            Some((api_type, url, model_count)) => {
                if api_type != API_TYPE {
                    DriftStatus::Drifted {
                        reason: format!("期望 api.type={API_TYPE}，实际为 {api_type}"),
                    }
                } else if url != expected {
                    DriftStatus::Drifted {
                        reason: format!("期望 baseUrl={expected}，实际为 {url}"),
                    }
                } else if model_count == 0 {
                    DriftStatus::Drifted {
                        reason: "personalModelIds 为空，请点击同步模型列表".to_string(),
                    }
                } else {
                    DriftStatus::Clean
                }
            }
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
        let path = self.provider_config_path();
        let file_existed = path.exists();
        let mut root = self.read_root()?;

        if !root.contains_key("schemaVersion") {
            root.insert("schemaVersion".into(), json!(1));
        }

        let cfg_val = root
            .entry("config".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !cfg_val.is_object() {
            *cfg_val = Value::Object(Map::new());
        }
        let cfg = cfg_val.as_object_mut().unwrap();

        // 1. providerOrder: ensure "rhythm" is present (prepend if new, preserve order otherwise)
        let order_val = cfg
            .entry("providerOrder".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !order_val.is_array() {
            *order_val = Value::Array(Vec::new());
        }
        let order = order_val.as_array_mut().unwrap();
        let was_in_order = order.iter().any(|v| v.as_str() == Some(PROVIDER_ID));
        if !was_in_order {
            order.insert(0, Value::String(PROVIDER_ID.into()));
        }

        // 2. providerConfigRules.providerRules: upsert providerId == "rhythm"
        let pcr_val = cfg
            .entry("providerConfigRules".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !pcr_val.is_object() {
            *pcr_val = Value::Object(Map::new());
        }
        let pcr = pcr_val.as_object_mut().unwrap();
        let pr_val = pcr
            .entry("providerRules".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !pr_val.is_array() {
            *pr_val = Value::Array(Vec::new());
        }
        let provider_rules = pr_val.as_array_mut().unwrap();

        let model_ids = Self::model_ids(plans, include_auto);
        let new_provider_rule = Self::build_provider_rule(gateway_base, &model_ids);
        let mut prev_provider_rule = None;
        let mut replaced = false;
        for rule in provider_rules.iter_mut() {
            if rule.get("providerId").and_then(Value::as_str) == Some(PROVIDER_ID) {
                prev_provider_rule = Some(rule.clone());
                *rule = new_provider_rule.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            provider_rules.insert(0, new_provider_rule);
        }

        // 3. modelConfigRules.providerModelRules: replace all entries for providerId == "rhythm"
        let mcr_val = cfg
            .entry("modelConfigRules".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !mcr_val.is_object() {
            *mcr_val = Value::Object(Map::new());
        }
        let mcr = mcr_val.as_object_mut().unwrap();
        let pmr_val = mcr
            .entry("providerModelRules".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !pmr_val.is_array() {
            *pmr_val = Value::Array(Vec::new());
        }
        let provider_model_rules = pmr_val.as_array_mut().unwrap();

        let mut prev_model_rules = Vec::new();
        let mut kept_model_rules = Vec::new();
        for rule in provider_model_rules.drain(..) {
            if rule.get("providerId").and_then(Value::as_str) == Some(PROVIDER_ID) {
                prev_model_rules.push(rule);
            } else {
                kept_model_rules.push(rule);
            }
        }
        for mid in &model_ids {
            let limits = plans
                .iter()
                .find(|p| p.enabled && &pool_model_id(p) == mid)
                .map_or_else(
                    || auto_limits(plans, DEFAULT_LIMITS),
                    |p| plan_limits(p, DEFAULT_LIMITS),
                );
            provider_model_rules.push(Self::build_model_rule(mid, limits));
        }
        provider_model_rules.extend(kept_model_rules);

        if !mcr.contains_key("manualProviderModelRules") {
            mcr.insert("manualProviderModelRules".into(), Value::Array(Vec::new()));
        }

        let stash = ZCodeStash {
            file_existed,
            was_in_order,
            prev_provider_rule,
            prev_model_rules,
        };
        let content = serde_json::to_string_pretty(&Value::Object(root))? + "\n";

        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files: vec![PreparedFile {
                path: path.display().to_string(),
                filename: "provider_config.json".into(),
                content,
            }],
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let path = self.provider_config_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let stash: ZCodeStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let mut root = self.read_root()?;

        if let Some(cfg) = root.get_mut("config").and_then(Value::as_object_mut) {
            if !stash.was_in_order {
                if let Some(order) = cfg.get_mut("providerOrder").and_then(Value::as_array_mut) {
                    order.retain(|v| v.as_str() != Some(PROVIDER_ID));
                }
            }

            if let Some(rules) = cfg
                .get_mut("providerConfigRules")
                .and_then(Value::as_object_mut)
                .and_then(|p| p.get_mut("providerRules"))
                .and_then(Value::as_array_mut)
            {
                rules.retain(|r| r.get("providerId").and_then(Value::as_str) != Some(PROVIDER_ID));
                if let Some(prev) = stash.prev_provider_rule {
                    rules.push(prev);
                }
            }

            if let Some(model_rules) = cfg
                .get_mut("modelConfigRules")
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut("providerModelRules"))
                .and_then(Value::as_array_mut)
            {
                model_rules
                    .retain(|r| r.get("providerId").and_then(Value::as_str) != Some(PROVIDER_ID));
                model_rules.extend(stash.prev_model_rules);
            }
        }

        let content = serde_json::to_string_pretty(&Value::Object(root))? + "\n";
        Ok(vec![PreparedFile {
            path: path.display().to_string(),
            filename: "provider_config.json".into(),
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
        let path = self.provider_config_path();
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
            "文件: {}\n无损合并供应商 \"{PROVIDER_NAME}\" (providerId: \"{PROVIDER_ID}\"，保留已有供应商):\n  + api.type    = \"{API_TYPE}\"\n  + api.baseUrl = \"{url}\"\n  + access      = api-key ({TOKEN})\n同步模型列表:\n{}",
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
    fn zcode_lossless_merge_sync_and_unbind() {
        let tmp = super::super::test_tempdir();
        let zcode_dir = tmp.path().join(".zcode");
        let v2_dir = zcode_dir.join("v2");
        std::fs::create_dir_all(&v2_dir).unwrap();
        let cfg_path = v2_dir.join("provider_config.json");
        std::fs::write(
            &cfg_path,
            r#"{
  "schemaVersion": 1,
  "config": {
    "providerOrder": ["new-provider"],
    "providerConfigRules": {
      "providerRules": [
        {
          "providerId": "new-provider",
          "providerName": "新供应商",
          "config": {
            "group": "standard-personal",
            "access": { "type": "api-key", "apiKey": "sk-existing" },
            "api": { "type": "openai-chat-completions", "baseUrl": "https://example.com/v1" },
            "personalModelIds": ["neohorse-1.5-flash-preview"],
            "modelOrder": ["neohorse-1.5-flash-preview"]
          }
        }
      ]
    },
    "modelConfigRules": {
      "providerModelRules": [
        {
          "modelId": "neohorse-1.5-flash-preview",
          "providerId": "new-provider",
          "config": { "enabled": true }
        }
      ],
      "manualProviderModelRules": []
    }
  }
}"#,
        )
        .unwrap();

        let adapter = ZCodeAdapter::with_dir(zcode_dir);
        assert!(adapter.detect().installed);
        assert!(!adapter.detect().wired);

        let plans = vec![
            sample_plan("glm-5", "GLM 5", true),
            sample_plan("disabled-x", "Disabled", false),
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
            adapter.check_drift("http://127.0.0.1:4444"),
            DriftStatus::Drifted { .. }
        ));

        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            saved["config"]["providerOrder"],
            json!(["rhythm", "new-provider"])
        );

        let rules = saved["config"]["providerConfigRules"]["providerRules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 2);
        let rhythm = rules.iter().find(|r| r["providerId"] == "rhythm").unwrap();
        assert_eq!(rhythm["providerName"], "RhythmRouter");
        assert_eq!(
            rhythm["config"]["api"]["baseUrl"],
            "http://127.0.0.1:3425/a/zcode/v1"
        );
        assert_eq!(
            rhythm["config"]["personalModelIds"],
            json!(["rhythm/auto", "rhythm/glm-5"])
        );

        let model_rules = saved["config"]["modelConfigRules"]["providerModelRules"]
            .as_array()
            .unwrap();
        assert_eq!(model_rules.len(), 3);
        assert!(model_rules
            .iter()
            .any(|m| m["providerId"] == "rhythm" && m["modelId"] == "rhythm/auto"));
        assert!(model_rules
            .iter()
            .any(|m| m["providerId"] == "rhythm" && m["modelId"] == "rhythm/glm-5"));
        assert!(model_rules
            .iter()
            .any(|m| m["providerId"] == "new-provider"
                && m["modelId"] == "neohorse-1.5-flash-preview"));

        // Re-sync with include_auto = false removes rhythm/auto without duplicating providerOrder
        adapter
            .bind_with_plans("http://127.0.0.1:3425", &plans, false)
            .unwrap();
        let resynced: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            resynced["config"]["providerOrder"],
            json!(["rhythm", "new-provider"])
        );
        let rhythm2 = resynced["config"]["providerConfigRules"]["providerRules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["providerId"] == "rhythm")
            .unwrap();
        assert_eq!(
            rhythm2["config"]["personalModelIds"],
            json!(["rhythm/glm-5"])
        );

        // Unbind removes rhythm cleanly and keeps existing provider intact
        adapter.unbind(Some(&stash)).unwrap();
        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after["config"]["providerOrder"], json!(["new-provider"]));
        assert_eq!(
            after["config"]["providerConfigRules"]["providerRules"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            after["config"]["modelConfigRules"]["providerModelRules"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));
    }
}
