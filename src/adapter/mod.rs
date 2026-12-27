pub mod antigravity;
pub mod claude;
pub mod claude_desktop;
pub mod codex;
pub mod dsh;
pub mod opencode;
pub mod workbuddy;
pub mod zcode;

use crate::models::{Plan, ProtocolKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftStatus {
    Unbound,
    Clean,
    Drifted { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDetectResult {
    pub installed: bool,
    pub config_path: String,
    pub wired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusView {
    pub id: String,
    pub display_name: String,
    pub protocol: ProtocolKind,
    /// True when the agent supports injecting a custom model dropdown list
    /// (WorkBuddy / dsh route); false when only base URL redirection is supported
    /// (Claude Code route).
    #[serde(default)]
    pub supports_model_list: bool,
    pub installed: bool,
    pub config_path: String,
    pub bound: bool,
    pub drift: DriftStatus,
    pub follow_global: bool,
    pub override_plan_id: Option<String>,
    #[serde(default)]
    pub smart_routing: Option<bool>,
    pub preview_diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedFile {
    pub path: String,
    pub filename: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedBind {
    pub stash_json: String,
    pub files: Vec<PreparedFile>,
}

pub fn pool_model_id(plan: &Plan) -> String {
    format!("rhythm/{}", plan.id)
}

pub fn pool_model_display_name(plan: &Plan) -> String {
    let trimmed = plan.name.trim();
    if trimmed.to_ascii_lowercase().starts_with("rhythm") {
        trimmed.to_string()
    } else {
        format!("Rhythm · {trimmed}")
    }
}

/// Context / output limits as written into an agent's model list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelLimits {
    pub context: u64,
    pub output: u64,
}

/// Limits for one plan. `agent` is what this agent gets for models with unknown limits, and its
/// `output` is also the ceiling for known ones: agents reserve the output limit out of the context
/// window, and some vendors publish the whole window as max output. For the same reason a known
/// model never reserves more than a quarter of its window.
pub fn plan_limits(plan: &Plan, agent: ModelLimits) -> ModelLimits {
    let output = plan
        .limits
        .max_output_tokens
        .unwrap_or(agent.output)
        .min(agent.output);
    match plan.limits.context_window {
        Some(context) => ModelLimits {
            context,
            output: output.min((context / 4).max(1)),
        },
        None => ModelLimits {
            context: agent.context,
            output,
        },
    }
}

/// Limits for `rhythm/auto`, which may be routed to any enabled plan: the smallest of them all.
pub fn auto_limits(plans: &[Plan], agent: ModelLimits) -> ModelLimits {
    plans
        .iter()
        .filter(|p| p.enabled)
        .map(|p| plan_limits(p, agent))
        .reduce(|a, b| ModelLimits {
            context: a.context.min(b.context),
            output: a.output.min(b.output),
        })
        .unwrap_or(agent)
}

/// Claude clients only know a 200K / 1M switch. Unknown limits keep 1M enabled.
pub fn plan_supports_1m(plan: &Plan) -> bool {
    plan.limits.context_window.is_none_or(|c| c >= 1_000_000)
}

pub fn auto_supports_1m(plans: &[Plan]) -> bool {
    plans.iter().filter(|p| p.enabled).all(plan_supports_1m)
}

pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn protocol(&self) -> ProtocolKind;
    /// Whether this agent supports injecting a synced custom model dropdown list.
    /// - `true` (WorkBuddy / dsh route): injects all enabled pool models (+ `rhythm/auto`
    ///   when semantic routing is enabled); users pick models inside the agent client.
    /// - `false` (Claude Code route): redirects base URL only; RhythmRouter UI offers a
    ///   per-agent default model override when semantic routing is off.
    fn supports_model_list(&self) -> bool {
        false
    }
    fn config_path(&self) -> PathBuf;
    fn detect(&self) -> AgentDetectResult;
    fn check_drift(&self, gateway_base: &str) -> DriftStatus;
    /// Computes lossless merged file contents + stash without touching disk.
    fn prepare_bind(&self, gateway_base: &str) -> Result<PreparedBind>;
    /// Computes lossless merged file contents + stash including all enabled pool models.
    /// When `include_auto` is true, also injects `rhythm/auto` ("RhythmRouter Auto") at the top.
    fn prepare_bind_with_plans(
        &self,
        gateway_base: &str,
        _plans: &[Plan],
        _include_auto: bool,
    ) -> Result<PreparedBind> {
        self.prepare_bind(gateway_base)
    }
    /// Computes restored file contents from stash without touching disk.
    fn prepare_unbind(&self, stash_json: Option<&str>) -> Result<Vec<PreparedFile>>;
    /// Injects gateway settings into the agent config and returns a JSON stash of original values.
    fn bind(&self, gateway_base: &str) -> Result<String>;
    /// Injects gateway settings + enabled pool models into the agent config.
    fn bind_with_plans(
        &self,
        gateway_base: &str,
        _plans: &[Plan],
        _include_auto: bool,
    ) -> Result<String> {
        self.bind(gateway_base)
    }
    /// Restores the agent config from the previously saved JSON stash.
    fn unbind(&self, stash_json: Option<&str>) -> Result<()>;
    fn preview_diff(&self, gateway_base: &str) -> String;
    fn preview_diff_with_plans(
        &self,
        gateway_base: &str,
        _plans: &[Plan],
        _include_auto: bool,
    ) -> String {
        self.preview_diff(gateway_base)
    }
}

pub struct AgentRegistry {
    adapters: Vec<Arc<dyn AgentAdapter>>,
}

impl AgentRegistry {
    pub fn default_with_home(home: PathBuf) -> Self {
        Self {
            adapters: vec![
                Arc::new(antigravity::AntigravityAdapter::new(home.clone())),
                Arc::new(claude::ClaudeAdapter::new(home.clone())),
                Arc::new(claude_desktop::ClaudeDesktopAdapter::new(home.clone())),
                Arc::new(codex::CodexAdapter::new(home.clone())),
                Arc::new(dsh::DshAdapter::new(home.clone())),
                Arc::new(opencode::OpenCodeAdapter::new(home.clone())),
                Arc::new(zcode::ZCodeAdapter::new(home.clone())),
                Arc::new(workbuddy::WorkBuddyAdapter::new(home)),
            ],
        }
    }

    pub fn system_default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self::default_with_home(home)
    }

    pub fn all(&self) -> &[Arc<dyn AgentAdapter>] {
        &self.adapters
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentAdapter>> {
        self.adapters.iter().find(|a| a.id() == id).cloned()
    }
}

/// Atomically writes bytes to `path` via a sibling temporary file + rename,
/// with in-place fallback if creating a sibling temp file is denied.
pub fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create parent dir {}", parent.display()))?;
        }
    }

    // Clear accidental read-only flag on existing config file if permitted
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }

    let tmp_name = format!(
        ".{}.rhythm.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config")
    );
    let tmp_path = path.with_file_name(tmp_name);

    match std::fs::write(&tmp_path, content) {
        Ok(()) => {
            if path.exists() {
                #[cfg(windows)]
                let _ = std::fs::remove_file(path);
            }
            if let Err(rename_err) = std::fs::rename(&tmp_path, path) {
                let _ = std::fs::remove_file(&tmp_path);
                std::fs::write(path, content).with_context(|| {
                    format!(
                        "failed to write {} after rename error ({rename_err})",
                        path.display()
                    )
                })?;
            }
            Ok(())
        }
        Err(tmp_err) => std::fs::write(path, content)
            .with_context(|| format!("无法写入 {} (临时文件错误: {tmp_err})", path.display())),
    }
}

#[cfg(test)]
pub fn test_tempdir() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    let _ = std::fs::create_dir_all(&base);
    tempfile::tempdir_in(base).expect("failed to create test tempdir under target/test-tmp")
}
