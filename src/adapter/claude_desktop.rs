use super::{
    atomic_write, pool_model_display_name, AgentAdapter, AgentDetectResult, DriftStatus,
    PreparedBind, PreparedFile,
};
use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const PROFILE_ID: &str = "00000000-0000-4000-8000-72687974686d";
const PROFILE_NAME: &str = "RhythmRouter";
const TOKEN: &str = "rhythm-claude-desktop";
const MAX_INFERENCE_MODELS: usize = 200;
const CODE_DIGITS: usize = 6;

/// Claude Desktop strictly validates `inferenceModels[*].name`:
/// 1) Must use an Anthropic role prefix (`claude-sonnet-*`, `claude-opus-*`, `claude-haiku-*`, `claude-fable-*`)
/// 2) Must NOT contain non-Anthropic vendor tokens (`deepseek`, `qwen`, `glm`, `kimi`, `gpt`, etc.)
/// 3) Must NOT end with 8 digits (`-\d{8}` is stripped as a release date) or `[1m]`
/// Using `claude-sonnet-rr-000000` (Auto) and `claude-fable-rr-<6-digit FNV-1a>` (pool plans)
/// passes every Desktop validator while preserving `labelOverride` for real model names.
pub const CLAUDE_DESKTOP_AUTO_MODEL: &str = "claude-sonnet-rr-000000";
pub const CLAUDE_DESKTOP_MODEL_PREFIX: &str = "claude-fable-rr-";
const LEGACY_CLAUDE_DESKTOP_AUTO_MODEL: &str = "claude-rhythm-auto";
const LEGACY_CLAUDE_DESKTOP_MODEL_PREFIX: &str = "claude-rhythm-";

const NON_ANTHROPIC_VENDOR_TOKENS: &[&str] = &[
    "ark-code",
    "astron",
    "command-r",
    "deepseek",
    "doubao",
    "gemini",
    "gemma",
    "glm",
    "gpt",
    "grok",
    "hermes",
    "hy3",
    "kimi",
    "lfm",
    "llama",
    "longcat",
    "mimo",
    "minimax",
    "mistral",
    "mixtral",
    "moonshot",
    "nemotron",
    "openai",
    "phi-",
    "qianfan",
    "qwen",
    "tc-code",
    "yi-",
    "stepfun",
    "step-3",
    "seed-",
    "bytedance",
    "hunyuan",
    "granite",
    "amazon.nova",
    "nova-",
    "devstral",
    "ministral",
    "ernie",
    "codex",
    "arcee",
    "trinity",
    "abab",
    "jamba",
    "arctic",
    "solar",
    "mercury",
    "zamba",
    "kat-coder",
    "dpsk",
];

#[derive(Debug, Default, Serialize, Deserialize)]
struct ClaudeDesktopStash {
    prev_normal_mode: Option<Value>,
    prev_threep_mode: Option<Value>,
    prev_applied_id: Option<String>,
    profile_existed: bool,
}

pub struct ClaudeDesktopAdapter {
    normal_dir: PathBuf,
    threep_dir: PathBuf,
}

impl ClaudeDesktopAdapter {
    pub fn new(home: PathBuf) -> Self {
        let (normal_dir, threep_dir) = resolve_platform_dirs(&home);
        Self {
            normal_dir,
            threep_dir,
        }
    }

    pub fn with_dirs(normal_dir: PathBuf, threep_dir: PathBuf) -> Self {
        Self {
            normal_dir,
            threep_dir,
        }
    }

    fn normal_config_path(&self) -> PathBuf {
        self.normal_dir.join("claude_desktop_config.json")
    }

    fn threep_config_path(&self) -> PathBuf {
        self.threep_dir.join("claude_desktop_config.json")
    }

    fn config_library_dir(&self) -> PathBuf {
        self.threep_dir.join("configLibrary")
    }

    fn meta_path(&self) -> PathBuf {
        self.config_library_dir().join("_meta.json")
    }

    fn profile_path(&self) -> PathBuf {
        self.config_library_dir().join(format!("{PROFILE_ID}.json"))
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/claude-desktop", gateway_base.trim_end_matches('/'))
    }

    fn read_json_obj(path: &Path) -> Result<Map<String, Value>> {
        if !path.exists() {
            return Ok(Map::new());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Ok(Map::new());
        }
        let val: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        Ok(val.as_object().cloned().unwrap_or_default())
    }

    fn build_inference_models(plans: &[Plan], include_auto: bool) -> Vec<Value> {
        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut out = Vec::new();
        if include_auto || enabled.is_empty() {
            out.push(json!({
                "name": CLAUDE_DESKTOP_AUTO_MODEL,
                "labelOverride": "RhythmRouter Auto",
                "supports1m": super::auto_supports_1m(plans),
                "prefer1m": super::auto_supports_1m(plans)
            }));
        }
        for plan in enabled {
            if out.len() >= MAX_INFERENCE_MODELS {
                break;
            }
            out.push(json!({
                "name": claude_desktop_model_id(plan),
                "labelOverride": pool_model_display_name(plan),
                "supports1m": super::plan_supports_1m(plan),
                "prefer1m": super::plan_supports_1m(plan)
            }));
        }
        out
    }

    fn build_profile_json(gateway_base: &str, plans: &[Plan], include_auto: bool) -> Value {
        json!({
            "coworkEgressAllowedHosts": ["*"],
            "disableDeploymentModeChooser": true,
            "inferenceGatewayApiKey": TOKEN,
            "inferenceGatewayAuthScheme": "bearer",
            "inferenceGatewayBaseUrl": format!("{}/a/claude-desktop", gateway_base.trim_end_matches('/')),
            "inferenceModels": Self::build_inference_models(plans, include_auto),
            "inferenceProvider": "gateway",
            "modelDiscoveryEnabled": true
        })
    }

    fn current_applied_id(&self) -> Option<String> {
        Self::read_json_obj(&self.meta_path())
            .ok()
            .and_then(|m| m.get("appliedId").and_then(Value::as_str).map(String::from))
    }

    fn current_profile_base_url(&self) -> Option<String> {
        Self::read_json_obj(&self.profile_path())
            .ok()
            .and_then(|p| {
                p.get("inferenceGatewayBaseUrl")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
    }

    fn current_deployment_mode(&self) -> Option<String> {
        Self::read_json_obj(&self.normal_config_path())
            .ok()
            .and_then(|c| {
                c.get("deploymentMode")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
    }

    fn has_unsafe_inference_models(&self) -> bool {
        Self::read_json_obj(&self.profile_path())
            .ok()
            .and_then(|p| p.get("inferenceModels").and_then(Value::as_array).cloned())
            .is_some_and(|models| {
                models.iter().any(|item| {
                    item.as_str()
                        .or_else(|| item.get("name").and_then(Value::as_str))
                        .is_some_and(|name| !is_claude_safe_model_id(name))
                })
            })
    }
}

/// Stable 6-digit FNV-1a code derived from `plan_id`.
/// Kept at 6 digits because Claude Desktop strips trailing `-<8 digits>` as release dates.
fn plan_desktop_code(plan_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in plan_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:0width$}", hash % 1_000_000, width = CODE_DIGITS)
}

pub fn claude_desktop_model_id(plan: &Plan) -> String {
    format!(
        "{CLAUDE_DESKTOP_MODEL_PREFIX}{}",
        plan_desktop_code(&plan.id)
    )
}

pub fn is_claude_desktop_auto_model(model: &str) -> bool {
    model.eq_ignore_ascii_case(CLAUDE_DESKTOP_AUTO_MODEL)
        || model.eq_ignore_ascii_case(LEGACY_CLAUDE_DESKTOP_AUTO_MODEL)
}

pub fn is_claude_safe_model_id(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.contains("[1m]") {
        return false;
    }
    if NON_ANTHROPIC_VENDOR_TOKENS
        .iter()
        .any(|token| normalized.contains(token))
    {
        return false;
    }
    let Some(route_tail) = normalized
        .strip_prefix("anthropic/claude-")
        .or_else(|| normalized.strip_prefix("claude-"))
    else {
        return false;
    };
    ["sonnet-", "opus-", "haiku-", "fable-"]
        .iter()
        .any(|prefix| {
            route_tail
                .strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty())
        })
}

pub fn resolve_claude_desktop_plan<'a>(plans: &'a [Plan], requested: &str) -> Option<&'a Plan> {
    let lower = requested.trim().to_ascii_lowercase();
    if let Some(code) = lower.strip_prefix(CLAUDE_DESKTOP_MODEL_PREFIX) {
        if code.len() == CODE_DIGITS && code.bytes().all(|b| b.is_ascii_digit()) {
            return plans
                .iter()
                .find(|p| p.enabled && plan_desktop_code(&p.id) == code);
        }
    }
    // Backwards-compatible fallback for older sessions using `claude-rhythm-<plan.id>`
    if let Some(plan_id) = requested
        .trim()
        .strip_prefix(LEGACY_CLAUDE_DESKTOP_MODEL_PREFIX)
    {
        return plans
            .iter()
            .find(|p| p.enabled && p.id.eq_ignore_ascii_case(plan_id));
    }
    None
}

fn resolve_platform_dirs(home: &Path) -> (PathBuf, PathBuf) {
    #[cfg(windows)]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let normal = pick_windows_claude_dir(&local, false).unwrap_or_else(|| local.join("Claude"));
        let threep =
            pick_windows_claude_dir(&local, true).unwrap_or_else(|| local.join("Claude-3p"));
        (normal, threep)
    }
    #[cfg(target_os = "macos")]
    {
        let app_support = home.join("Library").join("Application Support");
        (app_support.join("Claude"), app_support.join("Claude-3p"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let cfg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        (cfg.join("Claude"), cfg.join("Claude-3p"))
    }
}

#[cfg(windows)]
fn pick_windows_claude_dir(local_app_data: &Path, threep: bool) -> Option<PathBuf> {
    let exact_name = if threep { "Claude-3p" } else { "Claude" };
    let exact = local_app_data.join(exact_name);
    if exact.exists() {
        return Some(exact);
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(local_app_data)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
                return false;
            };
            name.starts_with("Claude") && name.contains("-3p") == threep
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

impl AgentAdapter for ClaudeDesktopAdapter {
    fn id(&self) -> &'static str {
        "claude-desktop"
    }

    fn display_name(&self) -> &'static str {
        "Claude Desktop"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Anthropic
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        self.profile_path()
    }

    fn detect(&self) -> AgentDetectResult {
        let installed = self.normal_dir.is_dir() || self.threep_dir.is_dir();
        let wired = self.current_applied_id().as_deref() == Some(PROFILE_ID)
            && self.current_deployment_mode().as_deref() == Some("3p")
            && self.current_profile_base_url().is_some();
        AgentDetectResult {
            installed,
            config_path: self.profile_path().display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let applied = self.current_applied_id();
        let mode = self.current_deployment_mode();
        let url = self.current_profile_base_url();
        let expected = self.expected_url(gateway_base);

        if applied.as_deref() == Some(PROFILE_ID)
            && mode.as_deref() == Some("3p")
            && url.as_deref() == Some(expected.as_str())
        {
            if self.has_unsafe_inference_models() {
                DriftStatus::Drifted {
                    reason: "inferenceModels 包含旧版非 Anthropic 规范路由名，请点击同步模型列表以消除 Claude Desktop 配置警告".into(),
                }
            } else {
                DriftStatus::Clean
            }
        } else if applied.as_deref() == Some(PROFILE_ID)
            || url
                .as_deref()
                .is_some_and(|u| u.contains("/a/claude-desktop"))
        {
            DriftStatus::Drifted {
                reason: format!(
                    "期望 deploymentMode=3p、appliedId={PROFILE_ID}、baseUrl={expected}，实际 mode={:?} appliedId={:?} url={:?}",
                    mode, applied, url
                ),
            }
        } else {
            DriftStatus::Unbound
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
        let mut normal_doc = Self::read_json_obj(&self.normal_config_path())?;
        let mut threep_doc = Self::read_json_obj(&self.threep_config_path())?;
        let mut meta_doc = Self::read_json_obj(&self.meta_path())?;

        let prev_applied = meta_doc
            .get("appliedId")
            .and_then(Value::as_str)
            .filter(|id| *id != PROFILE_ID)
            .map(String::from);

        let stash = ClaudeDesktopStash {
            prev_normal_mode: normal_doc.get("deploymentMode").cloned(),
            prev_threep_mode: threep_doc.get("deploymentMode").cloned(),
            prev_applied_id: prev_applied,
            profile_existed: self.profile_path().exists(),
        };

        let normal_already_3p =
            normal_doc.get("deploymentMode").and_then(Value::as_str) == Some("3p");
        let threep_already_3p =
            threep_doc.get("deploymentMode").and_then(Value::as_str) == Some("3p");

        normal_doc.insert("deploymentMode".into(), json!("3p"));
        threep_doc.insert("deploymentMode".into(), json!("3p"));

        // Upsert RhythmRouter profile entry in configLibrary/_meta.json and set appliedId
        let entries = meta_doc
            .entry("entries")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(arr) = entries.as_array_mut() {
            if let Some(slot) = arr
                .iter_mut()
                .find(|e| e.get("id").and_then(Value::as_str) == Some(PROFILE_ID))
            {
                if let Some(obj) = slot.as_object_mut() {
                    obj.insert("name".into(), json!(PROFILE_NAME));
                }
            } else {
                arr.push(json!({ "id": PROFILE_ID, "name": PROFILE_NAME }));
            }
        }
        meta_doc.insert("appliedId".into(), json!(PROFILE_ID));

        let profile_val = Self::build_profile_json(gateway_base, plans, include_auto);

        let mut files = Vec::new();
        if !normal_already_3p {
            files.push(PreparedFile {
                path: self.normal_config_path().display().to_string(),
                filename: "claude_desktop_config.json".into(),
                content: serde_json::to_string_pretty(&Value::Object(normal_doc))? + "\n",
            });
        }
        if !threep_already_3p {
            files.push(PreparedFile {
                path: self.threep_config_path().display().to_string(),
                filename: "claude_desktop_config.json".into(),
                content: serde_json::to_string_pretty(&Value::Object(threep_doc))? + "\n",
            });
        }
        files.push(PreparedFile {
            path: self.profile_path().display().to_string(),
            filename: format!("{PROFILE_ID}.json"),
            content: serde_json::to_string_pretty(&profile_val)? + "\n",
        });
        files.push(PreparedFile {
            path: self.meta_path().display().to_string(),
            filename: "_meta.json".into(),
            content: serde_json::to_string_pretty(&Value::Object(meta_doc))? + "\n",
        });

        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files,
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let stash: ClaudeDesktopStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut files = Vec::new();

        if self.normal_config_path().exists() {
            let mut normal_doc = Self::read_json_obj(&self.normal_config_path())?;
            let current = normal_doc.get("deploymentMode").cloned();
            if current != stash.prev_normal_mode {
                match stash.prev_normal_mode {
                    Some(v) => {
                        normal_doc.insert("deploymentMode".into(), v);
                    }
                    None => {
                        normal_doc.remove("deploymentMode");
                    }
                }
                files.push(PreparedFile {
                    path: self.normal_config_path().display().to_string(),
                    filename: "claude_desktop_config.json".into(),
                    content: serde_json::to_string_pretty(&Value::Object(normal_doc))? + "\n",
                });
            }
        }

        if self.threep_config_path().exists() {
            let mut threep_doc = Self::read_json_obj(&self.threep_config_path())?;
            let current = threep_doc.get("deploymentMode").cloned();
            if current != stash.prev_threep_mode {
                match stash.prev_threep_mode {
                    Some(v) => {
                        threep_doc.insert("deploymentMode".into(), v);
                    }
                    None => {
                        threep_doc.remove("deploymentMode");
                    }
                }
                files.push(PreparedFile {
                    path: self.threep_config_path().display().to_string(),
                    filename: "claude_desktop_config.json".into(),
                    content: serde_json::to_string_pretty(&Value::Object(threep_doc))? + "\n",
                });
            }
        }

        if self.meta_path().exists() {
            let mut meta_doc = Self::read_json_obj(&self.meta_path())?;
            let mut fallback_id: Option<String> = None;
            if let Some(arr) = meta_doc.get_mut("entries").and_then(Value::as_array_mut) {
                arr.retain(|e| e.get("id").and_then(Value::as_str) != Some(PROFILE_ID));
                fallback_id = arr
                    .iter()
                    .find_map(|e| e.get("id").and_then(Value::as_str).map(String::from));
            }
            if meta_doc.get("appliedId").and_then(Value::as_str) == Some(PROFILE_ID) {
                match stash.prev_applied_id.or(fallback_id) {
                    Some(prev) => {
                        meta_doc.insert("appliedId".into(), json!(prev));
                    }
                    None => {
                        meta_doc.remove("appliedId");
                    }
                }
            }
            files.push(PreparedFile {
                path: self.meta_path().display().to_string(),
                filename: "_meta.json".into(),
                content: serde_json::to_string_pretty(&Value::Object(meta_doc))? + "\n",
            });
        }

        Ok(files)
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
        for file in &prepared.files {
            atomic_write(Path::new(&file.path), file.content.as_bytes())?;
        }
        Ok(prepared.stash_json)
    }

    fn unbind(&self, stash_json: Option<&str>) -> Result<()> {
        let files = self.prepare_unbind(stash_json)?;
        for file in &files {
            atomic_write(Path::new(&file.path), file.content.as_bytes())?;
        }
        let profile = self.profile_path();
        if profile.exists() {
            let _ = std::fs::remove_file(&profile);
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
        let profile = Self::build_profile_json(gateway_base, plans, include_auto);
        format!(
            "// 1) 切换 deploymentMode = \"3p\" 并在 configLibrary/_meta.json 启用 RhythmRouter Profile\n// 2) 写入 {}\n{}",
            self.profile_path().display(),
            serde_json::to_string_pretty(&profile).unwrap_or_default()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PlanKind;

    fn make_plan(id: &str, name: &str, model_id: &str, enabled: bool) -> Plan {
        Plan {
            id: id.into(),
            name: name.into(),
            vendor: "Micu".into(),
            protocol: ProtocolKind::Anthropic,
            base_url: "https://www.micuapi.ai".into(),
            api_key: "sk-test".into(),
            model_id: model_id.into(),
            kind: PlanKind::PayAsYouGo,
            weight: 0.4,
            cache_ttl_sec: 300,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            enabled,
            sort_order: 0,
            thinking_policy: Default::default(),
            thinking_caps: Default::default(),
        }
    }

    #[test]
    fn claude_desktop_binds_full_pool_and_restores_previous_profile_on_unbind() {
        let dir = crate::adapter::test_tempdir();
        let normal = dir.path().join("Claude");
        let threep = dir.path().join("Claude-3p");
        std::fs::create_dir_all(&normal).unwrap();
        std::fs::create_dir_all(threep.join("configLibrary")).unwrap();

        std::fs::write(
            normal.join("claude_desktop_config.json"),
            r#"{"deploymentMode":"3p"}"#,
        )
        .unwrap();
        std::fs::write(
            threep.join("configLibrary").join("_meta.json"),
            r#"{"appliedId":"cc-switch-id","entries":[{"id":"cc-switch-id","name":"CC Switch"}]}"#,
        )
        .unwrap();

        let adapter = ClaudeDesktopAdapter::with_dirs(normal.clone(), threep.clone());
        let plans = vec![
            make_plan(
                "p1",
                "MicuAPI · claude-sonnet-5-5",
                "claude-sonnet-5-5",
                true,
            ),
            make_plan(
                "p2",
                "TokenRhythm · deepseek-v4",
                "deepseek-v4-pro-0813",
                true,
            ),
            make_plan("p3", "Disabled", "disabled-model", false),
        ];

        // Bind with semantic routing ON -> Auto + 2 enabled models
        let stash = adapter
            .bind_with_plans("http://127.0.0.1:3425", &plans, true)
            .unwrap();
        assert!(adapter.detect().wired);
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));

        let profile: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.profile_path()).unwrap())
                .unwrap();
        assert_eq!(
            profile["inferenceGatewayBaseUrl"],
            "http://127.0.0.1:3425/a/claude-desktop"
        );
        let models = profile["inferenceModels"].as_array().unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(profile["modelDiscoveryEnabled"], true);
        assert_eq!(models[0]["name"], CLAUDE_DESKTOP_AUTO_MODEL);
        assert_eq!(models[0]["labelOverride"], "RhythmRouter Auto");
        assert_eq!(models[1]["name"], claude_desktop_model_id(&plans[0]));
        assert_eq!(models[2]["name"], claude_desktop_model_id(&plans[1]));
        for m in models {
            let name = m["name"].as_str().unwrap();
            assert!(
                is_claude_safe_model_id(name),
                "route id must pass Claude Desktop validator: {name}"
            );
        }
        assert_eq!(
            resolve_claude_desktop_plan(&plans, models[1]["name"].as_str().unwrap())
                .map(|p| p.id.as_str()),
            Some("p1")
        );
        assert_eq!(
            resolve_claude_desktop_plan(&plans, models[2]["name"].as_str().unwrap())
                .map(|p| p.id.as_str()),
            Some("p2")
        );
        // Legacy route ids still resolve for existing chats
        assert_eq!(
            resolve_claude_desktop_plan(&plans, "claude-rhythm-p2").map(|p| p.id.as_str()),
            Some("p2")
        );

        // Re-sync with semantic routing OFF -> omit Auto, keep 2 concrete models
        adapter
            .bind_with_plans("http://127.0.0.1:3425", &plans, false)
            .unwrap();
        let profile_no_auto: Value =
            serde_json::from_str(&std::fs::read_to_string(adapter.profile_path()).unwrap())
                .unwrap();
        let models_no_auto = profile_no_auto["inferenceModels"].as_array().unwrap();
        assert_eq!(models_no_auto.len(), 2);
        assert_eq!(
            models_no_auto[0]["name"],
            claude_desktop_model_id(&plans[0])
        );

        // Unbind restores previous CC Switch appliedId and removes RhythmRouter profile
        adapter.unbind(Some(&stash)).unwrap();
        assert!(!adapter.detect().wired);
        assert!(!adapter.profile_path().exists());
        let meta: Value = serde_json::from_str(
            &std::fs::read_to_string(threep.join("configLibrary").join("_meta.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(meta["appliedId"], "cc-switch-id");
        assert_eq!(meta["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn non_anthropic_vendor_models_map_to_claude_safe_routes_without_warnings() {
        let plans = vec![
            make_plan(
                "tokenrhythm-deepseek-v4-1-flash-1017-5lra",
                "TokenRhythm · deepseek-v4-1-flash-1017",
                "deepseek-v4-1-flash-1017",
                true,
            ),
            make_plan(
                "tokenrhythm-qwen3-8-flash-5lr7",
                "TokenRhythm · qwen3-8-flash",
                "qwen3-8-flash",
                true,
            ),
            make_plan(
                "tokenrhythm-glm-5-4-5lr9",
                "TokenRhythm · glm-5-4",
                "glm-5-4",
                true,
            ),
            make_plan(
                "tokenrhythm-qwen4-max-5lrb",
                "TokenRhythm · qwen4-max",
                "qwen4-max",
                true,
            ),
            make_plan(
                "tokenrhythm-kimi-k3-1234",
                "TokenRhythm · kimi-k3",
                "kimi-k3",
                true,
            ),
        ];

        assert!(!is_claude_safe_model_id(
            "claude-rhythm-tokenrhythm-deepseek-v4-1-flash-1017-5lra"
        ));
        assert!(is_claude_safe_model_id(CLAUDE_DESKTOP_AUTO_MODEL));

        let mut seen = std::collections::HashSet::new();
        for p in &plans {
            let route_id = claude_desktop_model_id(p);
            assert!(
                is_claude_safe_model_id(&route_id),
                "generated route {route_id} must be Claude Desktop safe"
            );
            assert!(
                route_id.starts_with(CLAUDE_DESKTOP_MODEL_PREFIX),
                "unexpected prefix: {route_id}"
            );
            let digits = route_id.strip_prefix(CLAUDE_DESKTOP_MODEL_PREFIX).unwrap();
            assert_eq!(digits.len(), 6);
            assert!(digits.bytes().all(|b| b.is_ascii_digit()));
            assert!(seen.insert(route_id.clone()), "collision on {route_id}");
            assert_eq!(
                resolve_claude_desktop_plan(&plans, &route_id).map(|x| x.id.as_str()),
                Some(p.id.as_str())
            );
        }
    }

    #[test]
    fn drift_detects_legacy_unsafe_inference_models() {
        let dir = crate::adapter::test_tempdir();
        let normal = dir.path().join("Claude");
        let threep = dir.path().join("Claude-3p");
        std::fs::create_dir_all(&normal).unwrap();
        std::fs::create_dir_all(threep.join("configLibrary")).unwrap();
        std::fs::write(
            normal.join("claude_desktop_config.json"),
            r#"{"deploymentMode":"3p"}"#,
        )
        .unwrap();
        std::fs::write(
            threep.join("configLibrary").join("_meta.json"),
            format!(r#"{{"appliedId":"{PROFILE_ID}","entries":[{{"id":"{PROFILE_ID}","name":"{PROFILE_NAME}"}}]}}"#),
        )
        .unwrap();
        std::fs::write(
            threep.join("configLibrary").join(format!("{PROFILE_ID}.json")),
            r#"{
                "inferenceGatewayBaseUrl": "http://127.0.0.1:3425/a/claude-desktop",
                "inferenceModels": [
                    {"name": "claude-rhythm-tokenrhythm-deepseek-v4-1-flash-1017-5lra", "labelOverride": "DeepSeek"}
                ]
            }"#,
        )
        .unwrap();

        let adapter = ClaudeDesktopAdapter::with_dirs(normal, threep);
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Drifted { .. }
        ));
    }
}
