use crate::models::{AgentBinding, Plan, RoutingConfig, SessionAffinity, XrayLog};
use crate::tokenrhythm_auth::SavedTokenRhythmAccount;
use anyhow::{Context, Result};
use chrono::Utc;
use redb::{backends::InMemoryBackend, Database, ReadableTable, TableDefinition};
use std::path::Path;
use std::sync::Arc;

const PLANS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("plans");
const BINDINGS_TABLE: TableDefinition<&str, &str> = TableDefinition::new("agent_bindings");
const CONFIG_TABLE: TableDefinition<&str, &str> = TableDefinition::new("routing_config");
const AFFINITY_TABLE: TableDefinition<&str, &str> = TableDefinition::new("session_affinity");
const XRAY_TABLE: TableDefinition<&str, &str> = TableDefinition::new("xray_logs");

const ROUTING_CONFIG_KEY: &str = "singleton";
const TOKENRHYTHM_ACCOUNT_KEY: &str = "tokenrhythm_account";

#[derive(Clone)]
pub struct Store {
    db: Arc<Database>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db directory {}", parent.display()))?;
        }
        let db = Database::create(path)
            .with_context(|| format!("failed to open redb database {}", path.display()))?;
        let store = Self { db: Arc::new(db) };
        store.init_tables()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let db = Database::builder().create_with_backend(InMemoryBackend::new())?;
        let store = Self { db: Arc::new(db) };
        store.init_tables()?;
        Ok(store)
    }

    fn init_tables(&self) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let _ = write_txn.open_table(PLANS_TABLE)?;
            let _ = write_txn.open_table(BINDINGS_TABLE)?;
            let mut cfg_table = write_txn.open_table(CONFIG_TABLE)?;
            if cfg_table.get(ROUTING_CONFIG_KEY)?.is_none() {
                let json = serde_json::to_string(&RoutingConfig::default())?;
                cfg_table.insert(ROUTING_CONFIG_KEY, json.as_str())?;
            }
            let _ = write_txn.open_table(AFFINITY_TABLE)?;
            let _ = write_txn.open_table(XRAY_TABLE)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ==================== PLANS ====================

    pub fn list_plans(&self) -> Result<Vec<Plan>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(PLANS_TABLE)?;
        let mut plans = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let p: Plan = serde_json::from_str(val.value())?;
            plans.push(p);
        }
        plans.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(plans)
    }

    pub fn get_plan(&self, id: &str) -> Result<Option<Plan>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(PLANS_TABLE)?;
        match table.get(id)? {
            Some(v) => Ok(Some(serde_json::from_str(v.value())?)),
            None => Ok(None),
        }
    }

    pub fn upsert_plan(&self, plan: &Plan) -> Result<()> {
        let json = serde_json::to_string(plan)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(PLANS_TABLE)?;
            table.insert(plan.id.as_str(), json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    pub fn delete_plan(&self, id: &str) -> Result<bool> {
        let write_txn = self.db.begin_write()?;
        let removed = {
            let mut table = write_txn.open_table(PLANS_TABLE)?;
            let existed = table.remove(id)?.is_some();
            existed
        };
        write_txn.commit()?;
        Ok(removed)
    }

    pub fn set_plan_cooldown(&self, id: &str, until_ts: Option<i64>) -> Result<()> {
        if let Some(mut plan) = self.get_plan(id)? {
            plan.cooldown_until = until_ts;
            self.upsert_plan(&plan)?;
        }
        Ok(())
    }

    pub fn set_plan_latency(&self, id: &str, latency_ms: i64) -> Result<()> {
        if let Some(mut plan) = self.get_plan(id)? {
            plan.last_latency_ms = Some(latency_ms);
            self.upsert_plan(&plan)?;
        }
        Ok(())
    }

    // ==================== ROUTING CONFIG ====================

    pub fn get_routing_config(&self) -> Result<RoutingConfig> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(CONFIG_TABLE)?;
        match table.get(ROUTING_CONFIG_KEY)? {
            Some(v) => Ok(serde_json::from_str(v.value())?),
            None => Ok(RoutingConfig::default()),
        }
    }

    pub fn save_routing_config(&self, cfg: &RoutingConfig) -> Result<()> {
        let json = serde_json::to_string(cfg)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            table.insert(ROUTING_CONFIG_KEY, json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ==================== TOKENRHYTHM ACCOUNT ====================

    pub fn get_tokenrhythm_account(&self) -> Result<Option<SavedTokenRhythmAccount>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(CONFIG_TABLE)?;
        match table.get(TOKENRHYTHM_ACCOUNT_KEY)? {
            Some(v) => Ok(Some(serde_json::from_str(v.value())?)),
            None => Ok(None),
        }
    }

    pub fn save_tokenrhythm_account(&self, acct: &SavedTokenRhythmAccount) -> Result<()> {
        let json = serde_json::to_string(acct)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            table.insert(TOKENRHYTHM_ACCOUNT_KEY, json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ==================== AGENT BINDINGS ====================

    pub fn get_agent_binding(&self, agent_id: &str) -> Result<Option<AgentBinding>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(BINDINGS_TABLE)?;
        match table.get(agent_id)? {
            Some(v) => Ok(Some(serde_json::from_str(v.value())?)),
            None => Ok(None),
        }
    }

    pub fn upsert_agent_binding(&self, b: &AgentBinding) -> Result<()> {
        let mut to_save = b.clone();
        if to_save.stash_json.is_none() {
            if let Some(existing) = self.get_agent_binding(&b.agent_id)? {
                to_save.stash_json = existing.stash_json;
            }
        }
        let json = serde_json::to_string(&to_save)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(BINDINGS_TABLE)?;
            table.insert(to_save.agent_id.as_str(), json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    pub fn clear_agent_stash(&self, agent_id: &str) -> Result<()> {
        let mut binding = self
            .get_agent_binding(agent_id)?
            .unwrap_or_else(|| AgentBinding {
                agent_id: agent_id.to_string(),
                bound: false,
                stash_json: None,
                follow_global: true,
                override_plan_id: None,
                smart_routing: None,
                updated_at: Utc::now().timestamp(),
            });
        binding.bound = false;
        binding.stash_json = None;
        binding.updated_at = Utc::now().timestamp();
        let json = serde_json::to_string(&binding)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(BINDINGS_TABLE)?;
            table.insert(agent_id, json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ==================== SESSION AFFINITY ====================

    pub fn get_session_affinity(&self, session_key: &str) -> Result<Option<SessionAffinity>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(AFFINITY_TABLE)?;
        match table.get(session_key)? {
            Some(v) => Ok(Some(serde_json::from_str(v.value())?)),
            None => Ok(None),
        }
    }

    pub fn upsert_session_affinity(&self, a: &SessionAffinity) -> Result<()> {
        let mut to_save = a.clone();
        if to_save.task_anchor.is_empty() {
            if let Some(existing) = self.get_session_affinity(&a.session_key)? {
                to_save.task_anchor = existing.task_anchor;
            }
        }
        let json = serde_json::to_string(&to_save)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(AFFINITY_TABLE)?;
            table.insert(to_save.session_key.as_str(), json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ==================== X-RAY LOGS ====================

    pub fn insert_xray_log(&self, log: &XrayLog) -> Result<()> {
        let json = serde_json::to_string(log)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(XRAY_TABLE)?;
            table.insert(log.id.as_str(), json.as_str())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    pub fn list_xray_logs(&self, agent_filter: Option<&str>, limit: usize) -> Result<Vec<XrayLog>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(XRAY_TABLE)?;
        let mut results = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let log: XrayLog = serde_json::from_str(val.value())?;
            if agent_filter.is_none_or(|a| log.agent_id == a) {
                results.push(log);
            }
        }
        results.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
        results.truncate(limit);
        Ok(results)
    }

    pub fn set_xray_feedback(&self, id: &str, feedback: &str) -> Result<bool> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(XRAY_TABLE)?;
        let existing = match table.get(id)? {
            Some(v) => Some(serde_json::from_str::<XrayLog>(v.value())?),
            None => None,
        };
        drop(table);
        drop(read_txn);

        let Some(mut log) = existing else {
            return Ok(false);
        };
        log.feedback = Some(feedback.to_string());
        self.insert_xray_log(&log)?;
        Ok(true)
    }

    pub fn update_xray_log_usage(
        &self,
        id: &str,
        input_tokens: i64,
        output_tokens: i64,
        cached_tokens: i64,
        cost_usd: f64,
        baseline_cost_usd: f64,
        usage_estimated: bool,
    ) -> Result<Option<XrayLog>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(XRAY_TABLE)?;
        let existing = match table.get(id)? {
            Some(v) => Some(serde_json::from_str::<XrayLog>(v.value())?),
            None => None,
        };
        drop(table);
        drop(read_txn);

        let Some(mut log) = existing else {
            return Ok(None);
        };
        log.input_tokens = input_tokens;
        log.output_tokens = output_tokens;
        log.cached_tokens = cached_tokens;
        log.cost_usd = cost_usd;
        log.baseline_cost_usd = baseline_cost_usd;
        log.usage_estimated = usage_estimated;
        self.insert_xray_log(&log)?;
        Ok(Some(log))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{PlanKind, ProtocolKind, RoutingMode};

    #[test]
    fn round_trip_plans_and_routing_config() {
        let store = Store::open_in_memory().unwrap();
        let plan = Plan {
            id: "glm-plan".into(),
            name: "GLM Coding Plan".into(),
            vendor: "zhipu".into(),
            protocol: ProtocolKind::OpenAiChat,
            base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
            api_key: "sk-test".into(),
            model_id: "glm-5-flash".into(),
            kind: PlanKind::TokenPlan,
            weight: 0.12,
            input_price_per_mtok: None,
            output_price_per_mtok: None,
            cache_ttl_sec: 900,
            enabled: true,
            sort_order: 1,
            cooldown_until: None,
            last_latency_ms: None,
            limits: Default::default(),
            thinking_policy: Default::default(),
            thinking_caps: Default::default(),
        };
        store.upsert_plan(&plan).unwrap();
        let plans = store.list_plans().unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].name, "GLM Coding Plan");

        let mut cfg = store.get_routing_config().unwrap();
        cfg.active_mode = RoutingMode::Pinned;
        cfg.pinned_plan_id = Some("glm-plan".into());
        store.save_routing_config(&cfg).unwrap();

        let reloaded = store.get_routing_config().unwrap();
        assert_eq!(reloaded.active_mode, RoutingMode::Pinned);
        assert_eq!(reloaded.pinned_plan_id.as_deref(), Some("glm-plan"));
    }
}
