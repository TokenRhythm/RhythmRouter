use super::{
    atomic_write, auto_limits, plan_limits, pool_model_display_name, pool_model_id, AgentAdapter,
    AgentDetectResult, DriftStatus, ModelLimits, PreparedBind, PreparedFile,
};
use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value as Yaml};
use std::path::PathBuf;

const DEFAULT_LIMITS: ModelLimits = ModelLimits {
    context: 1_000_000,
    output: 131_072,
};
const PROVIDER_KEY: &str = "rhythm";
const PROVIDER_DISPLAY_NAME: &str = "RhythmRouter";
const ENV_KEY: &str = "RHYTHM_GATEWAY_KEY";
const TOKEN: &str = "rhythm-dsh";
const PI_ROW_ID: &str = "llm-pi-ai";
const PI_ROW_PACKAGE: &str = "@deepseek-ai/dsh-llm-pi-ai";
const DSH_PROFILES: &[&str] = &["desktop", "web", "headless"];

#[derive(Debug, Default, Serialize, Deserialize)]
struct DshStash {
    patch_existed: bool,
    #[serde(default)]
    existed_patches: Vec<String>,
    env_existed: bool,
    prev_env_line: Option<String>,
}

pub struct DshAdapter {
    dsh_home: PathBuf,
}

impl DshAdapter {
    pub fn new(home: PathBuf) -> Self {
        let dir = std::env::var_os("DSH_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".dsh"));
        Self { dsh_home: dir }
    }

    pub fn with_dir(dsh_home: PathBuf) -> Self {
        Self { dsh_home }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/dsh/v1", gateway_base.trim_end_matches('/'))
    }

    fn env_path(&self) -> PathBuf {
        self.dsh_home.join(".env")
    }

    /// Returns all `cordis.patch.yml` targets across installed dsh profiles
    /// (`desktop`, `web`, `headless`). Falls back to `profiles/web/cordis.patch.yml`
    /// if no profile directory exists yet.
    fn profile_patch_paths(&self) -> Vec<PathBuf> {
        let profiles_dir = self.dsh_home.join("profiles");
        let mut targets = Vec::new();
        for name in DSH_PROFILES {
            let dir = profiles_dir.join(name);
            let patch = dir.join("cordis.patch.yml");
            if dir.is_dir() || patch.exists() {
                targets.push(patch);
            }
        }
        if targets.is_empty() {
            targets.push(profiles_dir.join("web").join("cordis.patch.yml"));
        }
        targets
    }

    fn read_patch_at(path: &std::path::Path) -> Result<Vec<Yaml>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let val: Yaml = serde_yaml::from_str(trimmed)
            .with_context(|| format!("invalid YAML in {}", path.display()))?;
        match val {
            Yaml::Sequence(seq) => Ok(seq),
            Yaml::Null => Ok(Vec::new()),
            _ => anyhow::bail!("{} must be a YAML sequence", path.display()),
        }
    }

    /// Reads the `rhythm` provider's `baseURL` from a single `cordis.patch.yml`.
    /// Returns `Ok(Some(url))` if valid `baseURL` is set, `Err(legacy)` if only the
    /// buggy lowercase `baseUrl` was found, or `Ok(None)` if `rhythm` is absent.
    fn inspect_rhythm_url_at(
        path: &std::path::Path,
    ) -> std::result::Result<Option<String>, String> {
        let Ok(seq) = Self::read_patch_at(path) else {
            return Ok(None);
        };
        for item in seq {
            let Some(map) = item.as_mapping() else {
                continue;
            };
            if map.get(Yaml::String("id".into())).and_then(Yaml::as_str) != Some(PI_ROW_ID) {
                continue;
            }
            let Some(rhythm) = map
                .get(Yaml::String("config".into()))
                .and_then(Yaml::as_mapping)
                .and_then(|c| c.get(Yaml::String("providers".into())))
                .and_then(Yaml::as_mapping)
                .and_then(|p| p.get(Yaml::String(PROVIDER_KEY.into())))
                .and_then(Yaml::as_mapping)
            else {
                continue;
            };
            if let Some(url) = rhythm
                .get(Yaml::String("baseURL".into()))
                .and_then(Yaml::as_str)
            {
                return Ok(Some(url.to_string()));
            }
            if let Some(legacy) = rhythm
                .get(Yaml::String("baseUrl".into()))
                .and_then(Yaml::as_str)
            {
                return Err(legacy.to_string());
            }
        }
        Ok(None)
    }

    /// Returns true if at least one model under `providers.rhythm.models` declares `reasoningEfforts`.
    fn has_reasoning_efforts_at(path: &std::path::Path) -> bool {
        let Ok(seq) = Self::read_patch_at(path) else {
            return false;
        };
        for item in seq {
            let Some(map) = item.as_mapping() else {
                continue;
            };
            if map.get(Yaml::String("id".into())).and_then(Yaml::as_str) != Some(PI_ROW_ID) {
                continue;
            }
            let Some(models) = map
                .get(Yaml::String("config".into()))
                .and_then(Yaml::as_mapping)
                .and_then(|c| c.get(Yaml::String("providers".into())))
                .and_then(Yaml::as_mapping)
                .and_then(|p| p.get(Yaml::String(PROVIDER_KEY.into())))
                .and_then(Yaml::as_mapping)
                .and_then(|r| r.get(Yaml::String("models".into())))
                .and_then(Yaml::as_sequence)
            else {
                continue;
            };
            return models.iter().any(|m| {
                m.as_mapping()
                    .and_then(|mm| mm.get(Yaml::String("reasoningEfforts".into())))
                    .is_some()
            });
        }
        false
    }

    fn build_rhythm_entry(gateway_base: &str, plans: &[Plan], include_auto: bool) -> Mapping {
        let mut rhythm_entry = Mapping::new();
        rhythm_entry.insert(
            Yaml::String("displayName".into()),
            Yaml::String(PROVIDER_DISPLAY_NAME.into()),
        );
        rhythm_entry.insert(
            Yaml::String("apiKeyEnv".into()),
            Yaml::String(ENV_KEY.into()),
        );
        rhythm_entry.insert(
            Yaml::String("api".into()),
            Yaml::String("openai-completions".into()),
        );
        // dsh-llm-pi-ai requires exact camelCase `baseURL` (capital URL)
        rhythm_entry.insert(
            Yaml::String("baseURL".into()),
            Yaml::String(format!("{}/a/dsh/v1", gateway_base.trim_end_matches('/'))),
        );

        let enabled: Vec<&Plan> = plans.iter().filter(|p| p.enabled).collect();
        let mut model_entries = Vec::new();
        let make_model_node =
            |id: String, name: String, limits: ModelLimits, efforts: Option<&[String]>| {
                let mut m = Mapping::new();
                m.insert(Yaml::String("id".into()), Yaml::String(id));
                m.insert(Yaml::String("name".into()), Yaml::String(name));
                m.insert(
                    Yaml::String("contextWindow".into()),
                    Yaml::Number(limits.context.into()),
                );
                m.insert(
                    Yaml::String("maxTokens".into()),
                    Yaml::Number(limits.output.into()),
                );
                m.insert(
                    Yaml::String("input".into()),
                    Yaml::Sequence(vec![
                        Yaml::String("text".into()),
                        Yaml::String("image".into()),
                    ]),
                );
                if let Some(levels) = efforts {
                    let mut re_map = Mapping::new();
                    re_map.insert(Yaml::String("off".into()), Yaml::Null);
                    for lvl in levels {
                        re_map.insert(Yaml::String(lvl.clone()), Yaml::String(lvl.clone()));
                    }
                    m.insert(
                        Yaml::String("reasoningEfforts".into()),
                        Yaml::Mapping(re_map),
                    );
                }
                Yaml::Mapping(m)
            };
        let default_efforts: Vec<String> = ["low", "medium", "high", "max"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        if include_auto || enabled.is_empty() {
            model_entries.push(make_model_node(
                "rhythm/auto".into(),
                "RhythmRouter Auto".into(),
                auto_limits(plans, DEFAULT_LIMITS),
                Some(&default_efforts),
            ));
        }
        for plan in enabled {
            let plan_efforts = if plan.thinking_caps.supports_effort == Some(false) {
                None
            } else if !plan.thinking_caps.supported_efforts.is_empty() {
                Some(plan.thinking_caps.supported_efforts.as_slice())
            } else {
                Some(default_efforts.as_slice())
            };
            model_entries.push(make_model_node(
                pool_model_id(plan),
                pool_model_display_name(plan),
                plan_limits(plan, DEFAULT_LIMITS),
                plan_efforts,
            ));
        }
        rhythm_entry.insert(Yaml::String("models".into()), Yaml::Sequence(model_entries));
        rhythm_entry
    }
}

impl AgentAdapter for DshAdapter {
    fn id(&self) -> &'static str {
        "dsh"
    }

    fn display_name(&self) -> &'static str {
        "dsh (DeepSeek Harness)"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::OpenAiChat
    }

    fn supports_model_list(&self) -> bool {
        true
    }

    fn config_path(&self) -> PathBuf {
        let desktop = self
            .dsh_home
            .join("profiles")
            .join("desktop")
            .join("cordis.patch.yml");
        let web = self
            .dsh_home
            .join("profiles")
            .join("web")
            .join("cordis.patch.yml");
        if desktop.exists() || !web.exists() {
            desktop
        } else {
            web
        }
    }

    fn detect(&self) -> AgentDetectResult {
        let targets = self.profile_patch_paths();
        let installed = self.dsh_home.exists() || targets.iter().any(|p| p.exists());
        let wired = targets
            .iter()
            .any(|p| !matches!(Self::inspect_rhythm_url_at(p), Ok(None)));
        AgentDetectResult {
            installed,
            config_path: self.config_path().display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let expected = self.expected_url(gateway_base);
        let targets = self.profile_patch_paths();
        let mut any_wired = false;
        let mut missing_profiles: Vec<String> = Vec::new();
        let mut issues: Vec<String> = Vec::new();

        for path in &targets {
            let prof_name = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("profile")
                .to_string();
            match Self::inspect_rhythm_url_at(path) {
                Ok(Some(url)) => {
                    any_wired = true;
                    if url != expected {
                        issues.push(format!(
                            "{prof_name}: 期望 baseURL={expected}，实际为 {url}"
                        ));
                    } else if !Self::has_reasoning_efforts_at(path) {
                        issues.push(format!(
                            "{prof_name}: 模型列表缺少 reasoningEfforts 思考档位声明，请点击同步模型列表补齐"
                        ));
                    }
                }
                Err(_) => {
                    any_wired = true;
                    issues.push(format!(
                        "{prof_name}: 使用了旧版小写 baseUrl 字段（dsh 需要 baseURL），请点击同步修复"
                    ));
                }
                Ok(None) => {
                    missing_profiles.push(prof_name);
                }
            }
        }

        if !any_wired {
            DriftStatus::Unbound
        } else if !issues.is_empty() {
            DriftStatus::Drifted {
                reason: issues.join("；"),
            }
        } else if !missing_profiles.is_empty() {
            DriftStatus::Drifted {
                reason: format!(
                    "以下 dsh profile 尚未写入 RhythmRouter：{}，请点击同步模型列表补齐",
                    missing_profiles.join(", ")
                ),
            }
        } else {
            DriftStatus::Clean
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
        let targets = self.profile_patch_paths();
        let env_path = self.env_path();
        let env_existed = env_path.exists();
        let rhythm_entry = Self::build_rhythm_entry(gateway_base, plans, include_auto);

        let mut existed_patches = Vec::new();
        let mut files = Vec::new();

        for patch_path in &targets {
            if patch_path.exists() {
                existed_patches.push(patch_path.display().to_string());
            }
            let mut seq = Self::read_patch_at(patch_path)?;
            let mut updated = false;
            for item in &mut seq {
                if let Some(map) = item.as_mapping_mut() {
                    if map.get(Yaml::String("id".into())).and_then(Yaml::as_str) == Some(PI_ROW_ID)
                    {
                        let cfg = map
                            .entry(Yaml::String("config".into()))
                            .or_insert_with(|| Yaml::Mapping(Mapping::new()));
                        if let Some(cfg_map) = cfg.as_mapping_mut() {
                            let providers = cfg_map
                                .entry(Yaml::String("providers".into()))
                                .or_insert_with(|| Yaml::Mapping(Mapping::new()));
                            if let Some(p_map) = providers.as_mapping_mut() {
                                p_map.insert(
                                    Yaml::String(PROVIDER_KEY.into()),
                                    Yaml::Mapping(rhythm_entry.clone()),
                                );
                                updated = true;
                            }
                        }
                    }
                }
            }
            if !updated {
                let mut providers = Mapping::new();
                providers.insert(
                    Yaml::String(PROVIDER_KEY.into()),
                    Yaml::Mapping(rhythm_entry.clone()),
                );
                let mut cfg = Mapping::new();
                cfg.insert(Yaml::String("providers".into()), Yaml::Mapping(providers));
                let mut row = Mapping::new();
                row.insert(Yaml::String("id".into()), Yaml::String(PI_ROW_ID.into()));
                row.insert(
                    Yaml::String("name".into()),
                    Yaml::String(PI_ROW_PACKAGE.into()),
                );
                row.insert(Yaml::String("config".into()), Yaml::Mapping(cfg));
                seq.push(Yaml::Mapping(row));
            }
            let yaml_out = serde_yaml::to_string(&Yaml::Sequence(seq))?;
            files.push(PreparedFile {
                path: patch_path.display().to_string(),
                filename: "cordis.patch.yml".into(),
                content: yaml_out,
            });
        }

        // Update ~/.dsh/.env losslessly
        let existing_env = if env_existed {
            std::fs::read_to_string(&env_path).unwrap_or_default()
        } else {
            String::new()
        };
        let mut prev_env_line = None;
        let mut lines: Vec<String> = Vec::new();
        let prefix = format!("{ENV_KEY}=");
        let mut replaced = false;
        for line in existing_env.lines() {
            if line.trim_start().starts_with(&prefix) {
                prev_env_line = Some(line.to_string());
                lines.push(format!("{ENV_KEY}={TOKEN}"));
                replaced = true;
            } else {
                lines.push(line.to_string());
            }
        }
        if !replaced {
            lines.push(format!("{ENV_KEY}={TOKEN}"));
        }
        let env_out = lines.join("\n") + "\n";

        let stash = DshStash {
            patch_existed: !existed_patches.is_empty(),
            existed_patches,
            env_existed,
            prev_env_line,
        };
        files.push(PreparedFile {
            path: env_path.display().to_string(),
            filename: ".env".into(),
            content: env_out,
        });
        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files,
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let targets = self.profile_patch_paths();
        let env_path = self.env_path();
        let stash: DshStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let mut files = Vec::new();

        for patch_path in &targets {
            if !patch_path.exists() {
                continue;
            }
            let mut seq = Self::read_patch_at(patch_path)?;
            seq.retain_mut(|item| {
                let Some(map) = item.as_mapping_mut() else {
                    return true;
                };
                if map.get(Yaml::String("id".into())).and_then(Yaml::as_str) != Some(PI_ROW_ID) {
                    return true;
                }
                if let Some(p_map) = map
                    .get_mut(Yaml::String("config".into()))
                    .and_then(Yaml::as_mapping_mut)
                    .and_then(|c| c.get_mut(Yaml::String("providers".into())))
                    .and_then(Yaml::as_mapping_mut)
                {
                    p_map.remove(Yaml::String(PROVIDER_KEY.into()));
                    if p_map.is_empty() {
                        return false;
                    }
                }
                true
            });
            let yaml_out = serde_yaml::to_string(&Yaml::Sequence(seq))?;
            files.push(PreparedFile {
                path: patch_path.display().to_string(),
                filename: "cordis.patch.yml".into(),
                content: yaml_out,
            });
        }

        if env_path.exists() {
            let raw = std::fs::read_to_string(&env_path).unwrap_or_default();
            let prefix = format!("{ENV_KEY}=");
            let mut out_lines: Vec<String> = Vec::new();
            for line in raw.lines() {
                if line.trim_start().starts_with(&prefix) {
                    if let Some(prev) = &stash.prev_env_line {
                        out_lines.push(prev.clone());
                    }
                } else {
                    out_lines.push(line.to_string());
                }
            }
            let content = if out_lines.is_empty() {
                String::new()
            } else {
                out_lines.join("\n") + "\n"
            };
            files.push(PreparedFile {
                path: env_path.display().to_string(),
                filename: ".env".into(),
                content,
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
        for f in &prepared.files {
            atomic_write(std::path::Path::new(&f.path), f.content.as_bytes())?;
        }
        Ok(prepared.stash_json)
    }

    fn unbind(&self, stash_json: Option<&str>) -> Result<()> {
        let env_path = self.env_path();
        let stash: DshStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let files = self.prepare_unbind(stash_json)?;
        for f in files {
            let p = std::path::Path::new(&f.path);
            let existed_before = stash.existed_patches.iter().any(|e| e == &f.path)
                || (stash.existed_patches.is_empty() && stash.patch_existed);
            if p != env_path && !existed_before && f.content.trim() == "[]" {
                let _ = std::fs::remove_file(p);
            } else if p == env_path && !stash.env_existed && f.content.trim().is_empty() {
                let _ = std::fs::remove_file(&env_path);
            } else {
                atomic_write(p, f.content.as_bytes())?;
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
        let mut rows = Vec::new();
        if include_auto || enabled.is_empty() {
            rows.push(format!(
                "        - {{ id: rhythm/auto, name: RhythmRouter Auto, contextWindow: {} }}",
                auto_limits(plans, DEFAULT_LIMITS).context
            ));
        }
        for plan in enabled {
            rows.push(format!(
                "        - {{ id: {}, name: {}, contextWindow: {} }}",
                pool_model_id(plan),
                pool_model_display_name(plan),
                plan_limits(plan, DEFAULT_LIMITS).context
            ));
        }
        format!(
            "llm-pi-ai:\n  providers:\n    {PROVIDER_KEY}:\n      displayName: \"{PROVIDER_DISPLAY_NAME}\"\n      apiKeyEnv: \"{ENV_KEY}\"\n      api: \"openai-completions\"\n      baseURL: \"{}\"\n      models:\n{}",
            self.expected_url(gateway_base),
            rows.join("\n")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;

    #[test]
    fn dsh_bind_and_unbind_preserve_existing_rows() {
        let tmp = test_tempdir();
        let adapter = DshAdapter::with_dir(tmp.path().to_path_buf());
        let desktop_patch = tmp.path().join("profiles/desktop/cordis.patch.yml");
        let web_patch = tmp.path().join("profiles/web/cordis.patch.yml");
        let initial = "- id: other-plugin\n  config:\n    foo: bar\n";
        atomic_write(&desktop_patch, initial.as_bytes()).unwrap();
        atomic_write(&web_patch, initial.as_bytes()).unwrap();
        atomic_write(&adapter.env_path(), b"OTHER_KEY=123\n").unwrap();

        let stash = adapter.bind("http://127.0.0.1:3425").unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Clean
        ));

        for p in [&desktop_patch, &web_patch] {
            let content = std::fs::read_to_string(p).unwrap();
            assert!(content.contains("baseURL: http://127.0.0.1:3425/a/dsh/v1"));
            assert!(!content.contains("baseUrl:"));
            assert!(content.contains("displayName: RhythmRouter"));
            assert!(content.contains("contextWindow: 1000000"));
        }

        adapter.unbind(Some(&stash)).unwrap();
        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Unbound
        ));
        let env_after = std::fs::read_to_string(adapter.env_path()).unwrap();
        assert!(env_after.contains("OTHER_KEY=123"));
        assert!(!env_after.contains(ENV_KEY));
    }

    #[test]
    fn dsh_drift_detects_legacy_lowercase_base_url_and_missing_desktop_profile() {
        let tmp = test_tempdir();
        let adapter = DshAdapter::with_dir(tmp.path().to_path_buf());
        let desktop_patch = tmp.path().join("profiles/desktop/cordis.patch.yml");
        let web_patch = tmp.path().join("profiles/web/cordis.patch.yml");
        atomic_write(&desktop_patch, b"- id: ui-chat\n  config: {}\n").unwrap();
        atomic_write(
            &web_patch,
            b"- id: llm-pi-ai\n  config:\n    providers:\n      rhythm:\n        baseUrl: http://127.0.0.1:3425/a/dsh/v1\n",
        )
        .unwrap();

        assert!(matches!(
            adapter.check_drift("http://127.0.0.1:3425"),
            DriftStatus::Drifted { .. }
        ));
    }
}
