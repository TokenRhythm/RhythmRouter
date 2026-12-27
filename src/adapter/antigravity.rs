//! Antigravity（Google 的 Agent 桌面端 / agy）接入。
//!
//! Antigravity 启动时读取 `~/.gemini/config/config.json` 顶层的 Enterprise Gateway 设置：
//! `gateway` 写网关地址、Key 和协议，`models` 写网关模式下的模型表。网关与 Google 登录互斥，
//! `gateway.enabled` 为真时 Antigravity 只走网关。
//!
//! 这里用 `wireProtocol: "openai"`：Antigravity 会在 `gateway.url` 后面拼
//! `/v1/chat/completions` 和 `/v1/models`，正好对应 RhythmRouter 的
//! `/a/antigravity/v1/...` 入口。openai 协议下 Antigravity 不会从网关取模型元数据，
//! 所以模型表（显示名、上下文、输出上限）必须写在 `models.list` 里。
//!
//! 桌面版只在启动时读这个文件，绑定或同步模型列表后需要重启 Antigravity 才会生效。

use super::{
    atomic_write, auto_limits, plan_limits, pool_model_display_name, pool_model_id, AgentAdapter,
    AgentDetectResult, DriftStatus, ModelLimits, PreparedBind, PreparedFile,
};
use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// 目录里没有公布上下文的模型用这组默认值，和 DSH / OpenCode 保持一致。
const DEFAULT_LIMITS: ModelLimits = ModelLimits {
    context: 1_000_000,
    output: 131_072,
};
const AGENT_ID: &str = "antigravity";
const TOKEN: &str = "rhythm-antigravity";
const WIRE_PROTOCOL: &str = "openai";
/// Antigravity 把显示名写成 `<主干> (<档位>)`、同一主干至少两条的模型收成一行，点出
/// 「Thinking effort」子菜单；档位词（不分大小写）只认这五个。网关模型没有别的调档入口，
/// 所以每个支持的档位列成一条，模型 ID 加 `@<档位>` 后缀，由网关按后缀拆回档位
/// （`gateway::split_effort_variant`）。
const EFFORT_SUFFIX: char = '@';
const KNOWN_EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];
/// 没探测/没公布思考档位的模型给出和 DSH 相同的默认档位集。
const DEFAULT_EFFORTS: [&str; 4] = ["low", "medium", "high", "max"];

fn effort_label(level: &str) -> Option<&'static str> {
    KNOWN_EFFORTS
        .iter()
        .find(|(l, _)| *l == level)
        .map(|(_, label)| *label)
}

/// 计划支持的思考档位（Antigravity 认识的词，按从低到高排序）。
fn plan_efforts(plan: &Plan) -> Vec<String> {
    if plan.thinking_caps.supports_effort == Some(false) {
        return Vec::new();
    }
    let declared: Vec<String> = if plan.thinking_caps.supported_efforts.is_empty() {
        DEFAULT_EFFORTS.iter().map(|s| s.to_string()).collect()
    } else {
        plan.thinking_caps
            .supported_efforts
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect()
    };
    KNOWN_EFFORTS
        .iter()
        .map(|(level, _)| level.to_string())
        .filter(|level| declared.contains(level))
        .collect()
}

/// 每个档位一条模型记录；`None` 表示该模型不支持（或不暴露）思考档位。
fn effort_variants(
    base_id: &str,
    stem: &str,
    limits: ModelLimits,
    efforts: &[String],
) -> Option<(Vec<Value>, String)> {
    if efforts.is_empty() {
        return None;
    }
    let entries = efforts
        .iter()
        .map(|level| {
            let label = effort_label(level).expect("plan_efforts 已过滤");
            json!({
                "modelId": format!("{base_id}{EFFORT_SUFFIX}{level}"),
                "displayName": format!("{stem} ({label})"),
                "maxTokens": limits.context,
                "maxOutputTokens": limits.output,
                "supportsThinking": true,
            })
        })
        .collect();
    let default_level = efforts
        .iter()
        .find(|l| l.as_str() == "medium")
        .or_else(|| efforts.iter().find(|l| l.as_str() == "high"))
        .unwrap_or(&efforts[0]);
    Some((entries, format!("{base_id}{EFFORT_SUFFIX}{default_level}")))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AntigravityStash {
    /// config.json 在绑定前是否已经存在；不存在时解绑后删掉文件。
    existed: bool,
    /// 绑定前 config.json 里原来的 `gateway` / `models` 值（没有则为 None）。
    #[serde(default)]
    prev_gateway: Option<Value>,
    #[serde(default)]
    prev_models: Option<Value>,
}

pub struct AntigravityAdapter {
    config_dir: PathBuf,
}

impl AntigravityAdapter {
    pub fn new(home: PathBuf) -> Self {
        Self {
            config_dir: home.join(".gemini").join("config"),
        }
    }

    pub fn with_dir(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/{AGENT_ID}", gateway_base.trim_end_matches('/'))
    }

    fn read_doc(&self) -> Result<Map<String, Value>> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(Map::new());
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            return Ok(Map::new());
        }
        match serde_json::from_str::<Value>(trimmed)
            .with_context(|| format!("invalid JSON in {}", path.display()))?
        {
            Value::Object(map) => Ok(map),
            _ => anyhow::bail!("{} must be a JSON object", path.display()),
        }
    }

    /// 当前生效的 RhythmRouter 网关地址（`gateway.enabled` 为真时）。
    fn rhythm_gateway(&self) -> Option<(String, String)> {
        let doc = self.read_doc().ok()?;
        let gateway = doc.get("gateway")?.as_object()?;
        if gateway.get("enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let url = gateway.get("url").and_then(Value::as_str)?.trim();
        if url.is_empty() {
            return None;
        }
        let protocol = gateway
            .get("wireProtocol")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Some((url.to_string(), protocol))
    }

    /// 网关模式下的模型表：`modelId`、显示名、上下文上限（`maxTokens`）和输出上限
    /// （`maxOutputTokens`）。Antigravity 对不认识模型族的模型要求必须有上下文上限，
    /// 且上下文至少是输出上限的 2 倍；`plan_limits` 已经保证了这两点。
    ///
    /// 支持思考档位的模型按档位展开成多条（`<ID>@<档位>` / `<显示名> (<档位>)`），
    /// 让 Antigravity 的模型菜单出现「Thinking effort」子菜单；不支持或没档位的模型
    /// 保持单条、不带 `supportsThinking`，走上游默认。
    fn build_models_block(plans: &[Plan], include_auto: bool) -> Option<Value> {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut groups: Vec<(String, String, ModelLimits, Vec<String>)> = Vec::new();
        if include_auto || enabled.is_empty() {
            groups.push((
                "rhythm/auto".into(),
                "RhythmRouter Auto".into(),
                auto_limits(plans, DEFAULT_LIMITS),
                DEFAULT_EFFORTS.iter().map(|s| s.to_string()).collect(),
            ));
        }
        for plan in &enabled {
            groups.push((
                pool_model_id(plan),
                pool_model_display_name(plan),
                plan_limits(plan, DEFAULT_LIMITS),
                plan_efforts(plan),
            ));
        }
        let mut list = Vec::new();
        let mut default_model_id: Option<String> = None;
        for (base_id, stem, limits, efforts) in groups {
            match effort_variants(&base_id, &stem, limits, &efforts) {
                Some((entries, default_id)) => {
                    if default_model_id.is_none() {
                        default_model_id = Some(default_id);
                    }
                    list.extend(entries);
                }
                None => {
                    if default_model_id.is_none() {
                        default_model_id = Some(base_id.clone());
                    }
                    list.push(Self::model_entry(base_id, stem, limits));
                }
            }
        }
        Some(json!({
            "defaultModelId": default_model_id?,
            "list": list,
        }))
    }

    fn model_entry(model_id: String, display_name: String, limits: ModelLimits) -> Value {
        json!({
            "modelId": model_id,
            "displayName": display_name,
            "maxTokens": limits.context,
            "maxOutputTokens": limits.output,
        })
    }

    fn build_gateway(&self, gateway_base: &str) -> Value {
        json!({
            "enabled": true,
            "url": self.expected_url(gateway_base),
            "apiKey": TOKEN,
            "wireProtocol": WIRE_PROTOCOL,
        })
    }

    fn render(doc: &Map<String, Value>) -> Result<String> {
        Ok(serde_json::to_string_pretty(&Value::Object(doc.clone()))? + "\n")
    }
}

impl AgentAdapter for AntigravityAdapter {
    fn id(&self) -> &'static str {
        AGENT_ID
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiChat
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    fn detect(&self) -> AgentDetectResult {
        let gemini_dir = self.config_dir.parent().map(|p| p.to_path_buf());
        let installed = self.config_path().exists()
            || gemini_dir.as_ref().is_some_and(|g| {
                g.join("antigravity").exists()
                    || g.join("antigravity-ide").exists()
                    || g.join("antigravity-cli").exists()
            });
        let wired = self.rhythm_gateway().is_some();
        AgentDetectResult {
            installed,
            config_path: self.config_path().display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let expected = self.expected_url(gateway_base);
        match self.rhythm_gateway() {
            None => DriftStatus::Unbound,
            Some((url, protocol)) if url == expected && protocol == WIRE_PROTOCOL => {
                DriftStatus::Clean
            }
            Some((url, protocol)) => DriftStatus::Drifted {
                reason: format!(
                    "期望 gateway.url={expected}（wireProtocol={WIRE_PROTOCOL}），实际为 url={url}（wireProtocol={protocol}）"
                ),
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
        let mut doc = self.read_doc()?;
        let stash = AntigravityStash {
            existed,
            prev_gateway: doc.get("gateway").cloned(),
            prev_models: doc.get("models").cloned(),
        };

        doc.insert("gateway".into(), self.build_gateway(gateway_base));
        if let Some(models) = Self::build_models_block(plans, include_auto) {
            doc.insert("models".into(), models);
        } else {
            doc.remove("models");
        }

        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files: vec![PreparedFile {
                path: path.display().to_string(),
                filename: "config.json".into(),
                content: Self::render(&doc)?,
            }],
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let stash: AntigravityStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let mut doc = self.read_doc()?;
        for (key, prev) in [
            ("gateway", stash.prev_gateway),
            ("models", stash.prev_models),
        ] {
            match prev {
                Some(value) => {
                    doc.insert(key.into(), value);
                }
                None => {
                    doc.remove(key);
                }
            }
        }
        Ok(vec![PreparedFile {
            path: path.display().to_string(),
            filename: "config.json".into(),
            content: Self::render(&doc)?,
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
        let stash: AntigravityStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let files = self.prepare_unbind(stash_json)?;
        let Some(f) = files.first() else {
            return Ok(());
        };
        if !stash.existed && f.content.trim() == "{}" {
            let _ = std::fs::remove_file(&path);
        } else {
            atomic_write(&path, f.content.as_bytes())?;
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
        let efforts_note = |efforts: &[String]| {
            if efforts.is_empty() {
                String::new()
            } else {
                format!(" · 档位 {}", efforts.join("/"))
            }
        };
        if include_auto || enabled.is_empty() {
            let limits = auto_limits(plans, DEFAULT_LIMITS);
            let auto_efforts: Vec<String> = DEFAULT_EFFORTS.iter().map(|s| s.to_string()).collect();
            lines.push(format!(
                "\"rhythm/auto\"  (\"RhythmRouter Auto\" · 上下文 {} / 输出 {}{})",
                limits.context,
                limits.output,
                efforts_note(&auto_efforts)
            ));
        }
        for p in &enabled {
            let limits = plan_limits(p, DEFAULT_LIMITS);
            lines.push(format!(
                "\"{}\"  (\"{}\" · 上下文 {} / 输出 {}{})",
                pool_model_id(p),
                pool_model_display_name(p),
                limits.context,
                limits.output,
                efforts_note(&plan_efforts(p))
            ));
        }
        format!(
            "// 将写入 ~/.gemini/config/config.json（保留 plugins / sidecars / userSettings 等其他设置）\n// gateway.url = {}（wireProtocol = {WIRE_PROTOCOL}）\n// 同步模型列表（{} 个，桌面版需重启 Antigravity 生效）：\n{}",
            self.expected_url(gateway_base),
            lines.len(),
            lines.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;

    fn make_plan(id: &str, enabled: bool, limits: Value, caps: Value) -> Plan {
        serde_json::from_value(json!({
            "id": id,
            "name": id,
            "vendor": "TokenRhythm",
            "protocol": "openai_chat",
            "base_url": "https://tokenrhythm.studio/v1",
            "api_key": "sk-test",
            "model_id": id,
            "kind": "token_plan",
            "weight": 0.3,
            "cache_ttl_sec": 300,
            "enabled": enabled,
            "sort_order": 0,
            "limits": limits,
            "thinking_caps": caps,
        }))
        .unwrap()
    }

    fn sample_plans() -> Vec<Plan> {
        vec![
            make_plan(
                "tokenrhythm-neohorse-1-6-flash-47bc",
                true,
                json!({ "context_window": 1048576, "max_output_tokens": 1048576 }),
                json!({ "supports_effort": true, "supported_efforts": ["low", "medium", "xhigh"] }),
            ),
            // 不支持思考档位的模型保持单条、不带 supportsThinking。
            make_plan(
                "tokenrhythm-kimi-k2-6-abcd",
                true,
                json!({ "context_window": 256000, "max_output_tokens": 128000 }),
                json!({ "supports_effort": false, "supported_efforts": [] }),
            ),
            make_plan("disabled-plan", false, json!({}), json!({})),
        ]
    }

    #[test]
    fn antigravity_bind_merges_gateway_and_models_and_unbinds_cleanly() {
        let tmp = test_tempdir();
        let adapter = AntigravityAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!({
            "plugins": { "swarm": { "enabled": true } },
            "userSettings": { "themeMode": "THEME_MODE_LIGHT" }
        });
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();

        let stash = adapter
            .bind_with_plans("http://127.0.0.1:3425", &sample_plans(), true)
            .unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));

        let bound: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert_eq!(
            bound["gateway"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:3425/a/antigravity",
                "apiKey": "rhythm-antigravity",
                "wireProtocol": "openai",
            })
        );
        let list = bound["models"]["list"].as_array().unwrap();
        let ids: Vec<&str> = list
            .iter()
            .map(|m| m["modelId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                // Auto 与支持思考的模型按档位展开，显示名带 (<档位>)，让 Antigravity 收成
                // 一行并弹出 Thinking effort 子菜单。
                "rhythm/auto@low",
                "rhythm/auto@medium",
                "rhythm/auto@high",
                "rhythm/auto@max",
                "rhythm/tokenrhythm-neohorse-1-6-flash-47bc@low",
                "rhythm/tokenrhythm-neohorse-1-6-flash-47bc@medium",
                "rhythm/tokenrhythm-neohorse-1-6-flash-47bc@xhigh",
                "rhythm/tokenrhythm-kimi-k2-6-abcd",
            ]
        );
        assert_eq!(bound["models"]["defaultModelId"], "rhythm/auto@medium");
        // Limits are written and satisfy Antigravity's "context >= 2 * output" rule.
        let neo_low = &list[4];
        assert_eq!(neo_low["maxTokens"], 1_048_576);
        assert_eq!(neo_low["maxOutputTokens"], 131_072);
        assert_eq!(
            neo_low["displayName"],
            "Rhythm · tokenrhythm-neohorse-1-6-flash-47bc (Low)"
        );
        assert_eq!(neo_low["supportsThinking"], true);
        for (entry, suffix) in [(&list[5], "(Medium)"), (&list[6], "(XHigh)")] {
            assert!(
                entry["displayName"].as_str().unwrap().ends_with(suffix),
                "{entry}"
            );
            assert_eq!(entry["supportsThinking"], true);
        }
        let kimi = &list[7];
        assert_eq!(kimi["maxTokens"], 256_000);
        assert_eq!(kimi["maxOutputTokens"], 64_000);
        assert!(kimi.get("supportsThinking").is_none());
        for entry in list {
            let ctx = entry["maxTokens"].as_u64().unwrap();
            let out = entry["maxOutputTokens"].as_u64().unwrap();
            assert!(ctx >= out * 2, "{entry}");
        }
        // Unrelated settings are preserved.
        assert_eq!(bound["plugins"]["swarm"]["enabled"], true);
        assert_eq!(bound["userSettings"]["themeMode"], "THEME_MODE_LIGHT");

        adapter.unbind(Some(&stash)).unwrap();
        let restored: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert_eq!(restored, initial);
    }

    #[test]
    fn antigravity_bind_creates_missing_config_and_unbind_removes_it() {
        let tmp = test_tempdir();
        let adapter = AntigravityAdapter::with_dir(tmp.path().to_path_buf());
        assert!(!adapter.config_path().exists());
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));

        let stash = adapter.bind("http://127.0.0.1:3425").unwrap();
        assert!(adapter.config_path().exists());
        let bound: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        // Empty plan pool still exposes RhythmRouter Auto (with the default effort levels).
        let list = bound["models"]["list"].as_array().unwrap();
        let ids: Vec<&str> = list
            .iter()
            .map(|m| m["modelId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "rhythm/auto@low",
                "rhythm/auto@medium",
                "rhythm/auto@high",
                "rhythm/auto@max"
            ]
        );
        assert_eq!(bound["models"]["defaultModelId"], "rhythm/auto@medium");

        adapter.unbind(Some(&stash)).unwrap();
        assert!(!adapter.config_path().exists());
    }

    #[test]
    fn antigravity_unbind_restores_a_previous_gateway_and_drift_detects_changes() {
        let tmp = test_tempdir();
        let adapter = AntigravityAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!({
            "gateway": {
                "enabled": true,
                "url": "https://other.example",
                "apiKey": "other-key",
                "wireProtocol": "genai"
            },
            "models": { "defaultModelId": "gemini-x", "list": [{ "modelId": "gemini-x" }] }
        });
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();
        // A foreign gateway is not ours: drift reports it instead of claiming unbound.
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Drifted { .. }
        ));

        let stash = adapter.bind("http://127.0.0.1:3425").unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:9999"),
            DriftStatus::Drifted { .. }
        ));

        adapter.unbind(Some(&stash)).unwrap();
        let restored: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.config_path()).unwrap()).unwrap();
        assert_eq!(restored, initial);
    }

    #[test]
    fn antigravity_disabled_gateway_counts_as_unbound() {
        let tmp = test_tempdir();
        let adapter = AntigravityAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!({
            "gateway": { "enabled": false, "url": "http://127.0.0.1:3425/a/antigravity" }
        });
        atomic_write(
            &adapter.config_path(),
            serde_json::to_string_pretty(&initial).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));
    }
}
