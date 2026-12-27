use super::{
    atomic_write, AgentAdapter, AgentDetectResult, DriftStatus, PreparedBind, PreparedFile,
};
use crate::models::ProtocolKind;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const TOKEN: &str = "rhythm-claude-code";

#[derive(Debug, Default, Serialize, Deserialize)]
struct ClaudeStash {
    existed: bool,
    prev_base_url: Option<Value>,
    prev_auth_token: Option<Value>,
    #[serde(default)]
    prev_api_key_env: Option<Value>,
    #[serde(default)]
    prev_api_key_helper: Option<Value>,
    #[serde(default)]
    prev_api_base_url_top: Option<Value>,
    #[serde(default)]
    prev_api_key_top: Option<Value>,
}

pub struct ClaudeAdapter {
    config_dir: PathBuf,
}

impl ClaudeAdapter {
    pub fn new(home: PathBuf) -> Self {
        let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"));
        Self { config_dir: dir }
    }

    pub fn with_dir(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }

    fn expected_url(&self, gateway_base: &str) -> String {
        format!("{}/a/claude-code", gateway_base.trim_end_matches('/'))
    }

    fn read_doc(&self) -> Result<Map<String, Value>> {
        let path = self.config_path();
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
        val.as_object()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{} root must be a JSON object", path.display()))
    }
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> &'static str {
        "claude-code"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code CLI"
    }

    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Anthropic
    }

    fn supports_model_list(&self) -> bool {
        false
    }

    fn config_path(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    fn detect(&self) -> AgentDetectResult {
        let path = self.config_path();
        let installed = self.config_dir.exists() || path.exists();
        let wired = self
            .read_doc()
            .ok()
            .and_then(|doc| doc.get("env")?.as_object().cloned())
            .and_then(|env| {
                env.get("ANTHROPIC_AUTH_TOKEN")
                    .and_then(Value::as_str)
                    .map(|t| t == TOKEN)
            })
            .unwrap_or(false);
        AgentDetectResult {
            installed,
            config_path: path.display().to_string(),
            wired,
        }
    }

    fn check_drift(&self, gateway_base: &str) -> DriftStatus {
        let Ok(doc) = self.read_doc() else {
            return DriftStatus::Drifted {
                reason: "settings.json 无法解析".into(),
            };
        };
        let Some(env) = doc.get("env").and_then(Value::as_object) else {
            return DriftStatus::Unbound;
        };
        let expected = self.expected_url(gateway_base);
        let url = env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str);
        let tok = env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str);
        if url == Some(expected.as_str()) && tok == Some(TOKEN) {
            DriftStatus::Clean
        } else if tok == Some(TOKEN) || url.is_some_and(|u| u.contains("/a/claude-code")) {
            DriftStatus::Drifted {
                reason: format!("期望 ANTHROPIC_BASE_URL={expected}，实际为 {:?}", url),
            }
        } else {
            DriftStatus::Unbound
        }
    }

    fn prepare_bind(&self, gateway_base: &str) -> Result<PreparedBind> {
        let path = self.config_path();
        let existed = path.exists();
        let mut doc = self.read_doc()?;

        // Stash and clear conflicting top-level credential keys (matching cc-switch floor)
        let prev_api_key_helper = doc.remove("apiKeyHelper");
        let prev_api_base_url_top = doc.remove("apiBaseUrl");
        let prev_api_key_top = doc.remove("apiKey");

        let env = doc
            .entry("env")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("settings.json env field must be an object"))?;

        let prev_api_key_env = env.remove("ANTHROPIC_API_KEY");

        let stash = ClaudeStash {
            existed,
            prev_base_url: env.get("ANTHROPIC_BASE_URL").cloned(),
            prev_auth_token: env.get("ANTHROPIC_AUTH_TOKEN").cloned(),
            prev_api_key_env,
            prev_api_key_helper,
            prev_api_base_url_top,
            prev_api_key_top,
        };

        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            Value::String(self.expected_url(gateway_base)),
        );
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), Value::String(TOKEN.into()));

        let out = serde_json::to_string_pretty(&Value::Object(doc))? + "\n";
        Ok(PreparedBind {
            stash_json: serde_json::to_string(&stash)?,
            files: vec![PreparedFile {
                path: path.display().to_string(),
                filename: "settings.json".into(),
                content: out,
            }],
        })
    }

    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let stash: ClaudeStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut doc = self.read_doc()?;
        if let Some(v) = stash.prev_api_key_helper {
            doc.insert("apiKeyHelper".into(), v);
        }
        if let Some(v) = stash.prev_api_base_url_top {
            doc.insert("apiBaseUrl".into(), v);
        }
        if let Some(v) = stash.prev_api_key_top {
            doc.insert("apiKey".into(), v);
        }
        if let Some(env) = doc.get_mut("env").and_then(Value::as_object_mut) {
            match stash.prev_base_url {
                Some(v) => {
                    env.insert("ANTHROPIC_BASE_URL".into(), v);
                }
                None => {
                    env.remove("ANTHROPIC_BASE_URL");
                }
            }
            match stash.prev_auth_token {
                Some(v) => {
                    env.insert("ANTHROPIC_AUTH_TOKEN".into(), v);
                }
                None => {
                    env.remove("ANTHROPIC_AUTH_TOKEN");
                }
            }
            if let Some(v) = stash.prev_api_key_env {
                env.insert("ANTHROPIC_API_KEY".into(), v);
            }
            if env.is_empty() {
                doc.remove("env");
            }
        }
        let out = serde_json::to_string_pretty(&Value::Object(doc))? + "\n";
        Ok(vec![PreparedFile {
            path: path.display().to_string(),
            filename: "settings.json".into(),
            content: out,
        }])
    }

    fn bind(&self, gateway_base: &str) -> Result<String> {
        let prepared = self.prepare_bind(gateway_base)?;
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
        let stash: ClaudeStash = stash_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let files = self.prepare_unbind(stash_json)?;
        if let Some(f) = files.first() {
            if !stash.existed && f.content.trim() == "{}" {
                let _ = std::fs::remove_file(&path);
            } else {
                atomic_write(&path, f.content.as_bytes())?;
            }
        }
        Ok(())
    }

    fn preview_diff(&self, gateway_base: &str) -> String {
        format!(
            "env.ANTHROPIC_BASE_URL   = \"{}\"\nenv.ANTHROPIC_AUTH_TOKEN = \"{}\"",
            self.expected_url(gateway_base),
            TOKEN
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::test_tempdir;

    #[test]
    fn bind_preserves_user_keys_and_unbind_restores() {
        let tmp = test_tempdir();
        let adapter = ClaudeAdapter::with_dir(tmp.path().to_path_buf());
        let initial = json!({
            "permissions": { "defaultMode": "plan" },
            "env": { "ANTHROPIC_BASE_URL": "https://orig.example", "CUSTOM": "1" }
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

        let bound_doc = adapter.read_doc().unwrap();
        assert_eq!(bound_doc["permissions"]["defaultMode"], "plan");
        assert_eq!(bound_doc["env"]["CUSTOM"], "1");
        assert_eq!(
            bound_doc["env"]["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:3425/a/claude-code"
        );

        adapter.unbind(Some(&stash)).unwrap();
        let restored = adapter.read_doc().unwrap();
        assert_eq!(
            restored["env"]["ANTHROPIC_BASE_URL"],
            "https://orig.example"
        );
        assert!(restored["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
    }
}
