import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  ChevronsLeft,
  Copy,
  Layers,
  Plus,
  Route,
  Settings,
  X,
  Zap,
} from 'lucide-react';
import { api } from './api';
import { L, useLang } from './i18n';
import { AgentLogo } from './components/AgentLogo';
import { AgentPage } from './components/AgentPage';
import { AgentRestartModal, type AgentRestartNotice } from './components/AgentRestartModal';
import { BrandLogo, BrandWordmark } from './components/BrandLogo';
import { PlansPage } from './components/PlansPage';
import { SaveFallbackModal, type PendingManualSave } from './components/SaveFallbackModal';
import { SettingsPage, type ThemeMode } from './components/SettingsPage';
import { StudioPage } from './components/StudioPage';
import { XrayPage } from './components/XrayPage';
import {
  isDrifted,
  type AgentStatusView,
  type ModelsOverview,
  type Plan,
  type RoutingConfig,
  type RoutingMode,
  type XrayLog,
} from './types';

const DEFAULT_CONFIG: RoutingConfig = {
  active_mode: 'failover',
  pinned_plan_id: null,
  shadow_mode: false,
  tier_map: {
    C0: { primary_plan_id: null, fallback_plan_id: null },
    C1: { primary_plan_id: null, fallback_plan_id: null },
    C2: { primary_plan_id: null, fallback_plan_id: null },
    C3: { primary_plan_id: null, fallback_plan_id: null },
  },
  fastpath: {
    enable_explicit_tags: true,
    enable_trivial_ack: true,
    enable_redo_upgrade: true,
    enable_tool_loop_sticky: true,
    large_context_c2_floor_tokens: 0,
  },
  cache_policy: 'economic',
  cache_margin: 0.15,
  intent_new_task_threshold: 0.06,
  intent_redo_threshold: 0.85,
  failover_on_error: true,
};

const MODEL_LIST_AGENT_IDS = new Set([
  'antigravity',
  'workbuddy',
  'dsh',
  'claude-desktop',
  'codex',
  'opencode',
  'zcode',
]);

function modeBadge(mode: RoutingMode): { name: string; short: string; dot: string; chip: string } {
  if (mode === 'smart') {
    return {
      name: L('智能语义路由', 'Smart semantic routing'),
      short: L('智能', 'Smart'),
      dot: 'tone-smart-dot',
      chip: 'chip-smart',
    };
  }
  if (mode === 'failover') {
    return {
      name: L('429 自动顺延', '429 auto-failover'),
      short: L('顺延', 'Failover'),
      dot: 'tone-failover-dot',
      chip: 'chip-failover',
    };
  }
  return {
    name: L('严格直连', 'Strict direct'),
    short: L('直连', 'Direct'),
    dot: 'tone-pinned-dot',
    chip: 'chip-pinned',
  };
}

export function App() {
  // Subscribe to UI language changes so every child re-renders with new strings.
  const lang = useLang();
  useEffect(() => {
    document.title = L(
      'RhythmRouter — 统一多 Agent 模型网关与语义路由',
      'RhythmRouter — local multi-agent LLM gateway & semantic router',
    );
  }, [lang]);
  const [page, setPage] = useState<string>('plans');
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [addPlanOpen, setAddPlanOpen] = useState(false);
  const [theme, setTheme] = useState<ThemeMode>(
    () => (localStorage.getItem('rhythm-theme') as ThemeMode) || 'system',
  );

  const [config, setConfig] = useState<RoutingConfig>(DEFAULT_CONFIG);
  const [plans, setPlans] = useState<Plan[]>([]);
  const [agents, setAgents] = useState<AgentStatusView[]>([]);
  const [models, setModels] = useState<ModelsOverview | null>(null);
  const [xrayLogs, setXrayLogs] = useState<XrayLog[]>([]);
  const [sseConnected, setSseConnected] = useState(false);
  const [pendingSave, setPendingSave] = useState<PendingManualSave | null>(null);
  const [restartNotice, setRestartNotice] = useState<AgentRestartNotice | null>(null);
  const [toast, setToast] = useState<{ msg: string; isError: boolean } | null>(null);

  const showToast = useCallback((msg: string) => {
    const isError = /失败|错误|无法|HTTP [45]\d\d|error|failed/i.test(msg);
    setToast({ msg, isError });
    window.clearTimeout((window as unknown as { _rt?: number })._rt);
    if (!isError) {
      (window as unknown as { _rt?: number })._rt = window.setTimeout(() => setToast(null), 3500);
    }
  }, []);

  // Theme application
  useEffect(() => {
    localStorage.setItem('rhythm-theme', theme);
    const root = document.documentElement;
    const apply = () => {
      const dark =
        theme === 'dark' ||
        (theme === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches);
      root.classList.toggle('dark', dark);
    };
    apply();
    if (theme === 'system') {
      const mq = window.matchMedia('(prefers-color-scheme: dark)');
      mq.addEventListener('change', apply);
      return () => mq.removeEventListener('change', apply);
    }
  }, [theme]);

  const refreshModels = useCallback(async () => {
    try {
      const m = await api.getModels();
      setModels(m);
    } catch {
      // ignore
    }
  }, []);

  const refreshAll = useCallback(async () => {
    try {
      const [cfg, ps, ags, logs, m] = await Promise.all([
        api.getRoutingConfig(),
        api.getPlans(),
        api.getAgents(),
        api.getXrayLogs(120),
        api.getModels(),
      ]);
      setConfig(cfg);
      setPlans(ps);
      setAgents(ags);
      setXrayLogs(logs);
      setModels(m);
    } catch (e) {
      showToast(
        L(`无法连接本地网关：${(e as Error).message}`, `Cannot reach local gateway: ${(e as Error).message}`),
      );
    }
  }, [showToast]);

  useEffect(() => {
    refreshAll();
    const unsub = api.subscribeXray(
      (log) => {
        setXrayLogs((prev) => [log, ...prev.filter((x) => x.id !== log.id)].slice(0, 200));
      },
      (connected) => setSseConnected(connected),
    );
    return unsub;
  }, [refreshAll]);

  const handleSwitchMode = async (mode: RoutingMode, pinnedPlanId?: string | null) => {
    const nextPinned =
      pinnedPlanId !== undefined ? pinnedPlanId : config.pinned_plan_id || plans[0]?.id || null;
    try {
      await api.setMode(mode, nextPinned, config.shadow_mode);
      setConfig((c) => ({ ...c, active_mode: mode, pinned_plan_id: nextPinned }));
      setAgents(await api.getAgents());
      const nonSmartLabel =
        config.failover_on_error !== false
          ? L('429 自动顺延', '429 auto-failover')
          : L('严格直连', 'strict direct');
      showToast(
        mode === 'smart'
          ? L(
              '已开启全局语义路由 · 已自动向已接管 Agent 同步 RhythmRouter Auto',
              'Global semantic routing is on · RhythmRouter Auto synced to bound agents',
            )
          : L(
              `全局运行模式已切至「${mode === 'pinned' ? '严格直连' : nonSmartLabel}」· 已自动更新 Agent 模型列表`,
              `Global routing mode switched to "${mode === 'pinned' ? 'strict direct' : nonSmartLabel}" · agent model lists updated`,
            ),
      );
    } catch (e) {
      showToast(L(`切换失败：${(e as Error).message}`, `Switch failed: ${(e as Error).message}`));
    }
  };

  const handleToggleShadow = async () => {
    const nextShadow = !config.shadow_mode;
    try {
      await api.setMode(config.active_mode, config.pinned_plan_id, nextShadow);
      setConfig((c) => ({ ...c, shadow_mode: nextShadow }));
      showToast(
        nextShadow
          ? L(
              '已开启影子模式：仅模拟路由与缓存账单，不实际切模型',
              'Shadow mode on: routing and cache costs are simulated only, no model switching',
            )
          : L(
              '已关闭影子模式：语义路由正式接管',
              'Shadow mode off: semantic routing is now live',
            ),
      );
    } catch (e) {
      showToast(L(`操作失败：${(e as Error).message}`, `Action failed: ${(e as Error).message}`));
    }
  };

  const handleSaveConfig = async (next: RoutingConfig) => {
    try {
      const saved = await api.saveRoutingConfig(next);
      setConfig(saved);
      setAgents(await api.getAgents());
      showToast(L('路由策略已保存并即时生效', 'Routing policy saved and applied immediately'));
    } catch (e) {
      showToast(L(`保存失败：${(e as Error).message}`, `Save failed: ${(e as Error).message}`));
    }
  };

  const handleSavePlan = async (plan: Plan, isEdit: boolean) => {
    try {
      if (isEdit) {
        await api.updatePlan(plan);
        showToast(L(`已更新「${plan.name}」`, `Updated "${plan.name}"`));
      } else {
        await api.createPlan(plan);
        showToast(
          L(
            `已添加「${plan.name}」至统一凭证池，后台正在自动探测思考档位`,
            `Added "${plan.name}" to the pool — probing thinking-effort support in the background`,
          ),
        );
        window.setTimeout(() => {
          api.getPlans().then(setPlans).catch(() => {});
        }, 5000);
      }
      setPlans(await api.getPlans());
      setAgents(await api.getAgents());
    } catch (e) {
      showToast(L(`保存 Plan 失败：${(e as Error).message}`, `Saving plan failed: ${(e as Error).message}`));
    }
  };

  const handleBatchSavePlans = async (payload: {
    plans: Plan[];
    remove_ids?: string[];
    sync_endpoint_credentials?: boolean;
    auto_assign_tiers?: boolean;
  }) => {
    try {
      const res = await api.batchUpsertPlans(payload);
      setPlans(res.plans);
      setConfig(res.routing_config);
      setAgents(await api.getAgents());
      const removedNote =
        res.removed_count > 0
          ? L(`，移出 ${res.removed_count} 个旧模型`, `, removed ${res.removed_count} stale models`)
          : '';
      const hasUnprobed = res.plans.some(
        (p) =>
          p.enabled &&
          (p.thinking_caps?.supports_effort === undefined ||
            p.thinking_caps?.supports_effort === null),
      );
      showToast(
        L(
          `已同步 ${res.saved_count} 个模型至统一模型池${removedNote}${hasUnprobed ? '（后台正在自动探测思考档位）' : ''}`,
          `Synced ${res.saved_count} models to the pool${removedNote}${hasUnprobed ? ' (probing thinking-effort support in the background)' : ''}`,
        ),
      );
      if (hasUnprobed) {
        window.setTimeout(() => {
          api.getPlans().then(setPlans).catch(() => {});
        }, 6000);
      }
    } catch (e) {
      showToast(L(`批量保存失败：${(e as Error).message}`, `Batch save failed: ${(e as Error).message}`));
      throw e;
    }
  };

  const handleDeletePlan = async (id: string) => {
    try {
      await api.deletePlan(id);
      setPlans(await api.getPlans());
      setAgents(await api.getAgents());
      showToast(L('已移出该 Plan 并同步模型列表', 'Plan removed and model lists synced'));
    } catch (e) {
      showToast(L(`删除失败：${(e as Error).message}`, `Delete failed: ${(e as Error).message}`));
    }
  };

  const handleTestPlan = async (id: string) => {
    try {
      const res = await api.testPlan(id);
      setPlans(await api.getPlans());
      const efforts = res.thinking_caps?.supported_efforts;
      const effortSuffix =
        efforts && efforts.length > 0
          ? ` · Effort: ${efforts.join('/')}`
          : res.thinking_caps?.supports_effort === false
            ? L(' · 不支持 Effort 分档', ' · no effort levels')
            : '';
      showToast(L(`连通性正常 · ${res.latency_ms}ms${effortSuffix}`, `Reachable · ${res.latency_ms}ms${effortSuffix}`));
    } catch (e) {
      showToast(L(`测速失败：${(e as Error).message}`, `Test failed: ${(e as Error).message}`));
    }
  };

  const handleTestAllPlans = async () => {
    showToast(L('正在并发测试所有 Plan 连通性...', 'Testing all plans concurrently...'));
    await Promise.allSettled(plans.map((p) => api.testPlan(p.id)));
    setPlans(await api.getPlans());
    showToast(L('全部 Plan 测速完成', 'All plans tested'));
  };

  const handleBindOrUnbind = async (agent: AgentStatusView) => {
    const drifted = Boolean(isDrifted(agent.drift));
    try {
      if (!agent.bound || drifted) {
        const res = await api.bindAgent(agent.id);
        if (res.permission_denied && res.files) {
          setPendingSave({
            action: 'bind',
            agentId: agent.id,
            agentName: agent.display_name,
            stashJson: res.stash_json,
            files: res.files,
          });
          return;
        }
        showToast(
          drifted
            ? L(`已修复 ${agent.display_name} 配置漂移`, `Repaired config drift for ${agent.display_name}`)
            : L(`已备份并接管 ${agent.display_name}`, `Backed up and bound ${agent.display_name}`),
        );
        setRestartNotice({
          agentId: agent.id,
          agentName: agent.display_name,
          configPath: agent.config_path,
          action: drifted ? 'repair' : 'bind',
        });
      } else {
        const res = await api.unbindAgent(agent.id);
        if (res.permission_denied && res.files) {
          setPendingSave({
            action: 'unbind',
            agentId: agent.id,
            agentName: agent.display_name,
            files: res.files,
          });
          return;
        }
        showToast(
          L(`已还原 ${agent.display_name} 原始配置`, `Restored original config for ${agent.display_name}`),
        );
        setRestartNotice({
          agentId: agent.id,
          agentName: agent.display_name,
          configPath: agent.config_path,
          action: 'unbind',
        });
      }
      setAgents(await api.getAgents());
    } catch (e) {
      showToast(L(`操作失败：${(e as Error).message}`, `Action failed: ${(e as Error).message}`));
    }
  };

  const handleBindAgentById = async (id: string) => {
    const target = agents.find((a) => a.id === id);
    const drifted = target ? Boolean(isDrifted(target.drift)) : false;
    try {
      const res = await api.bindAgent(id);
      if (res.permission_denied && res.files) {
        setPendingSave({
          action: 'bind',
          agentId: id,
          agentName: target?.display_name || id,
          stashJson: res.stash_json,
          files: res.files,
        });
        return;
      }
      setAgents(await api.getAgents());
      showToast(L('已同步模型列表与接管配置', 'Model list and binding config synced'));
      setRestartNotice({
        agentId: id,
        agentName: target?.display_name || id,
        configPath: target?.config_path,
        action: drifted ? 'repair' : target?.bound ? 'sync' : 'bind',
      });
    } catch (e) {
      showToast(L(`接管失败：${(e as Error).message}`, `Bind failed: ${(e as Error).message}`));
    }
  };

  const handleManualSaveCompleted = async (p: PendingManualSave) => {
    const target = agents.find((a) => a.id === p.agentId);
    try {
      if (p.action === 'bind') {
        await api.confirmManualBind(p.agentId, p.stashJson);
        showToast(L(`已完成授权写入并接管 ${p.agentName}`, `Authorized write completed — ${p.agentName} bound`));
      } else {
        await api.confirmManualUnbind(p.agentId);
        showToast(L(`已还原 ${p.agentName} 原始配置`, `Restored original config for ${p.agentName}`));
      }
      setPendingSave(null);
      setAgents(await api.getAgents());
      setRestartNotice({
        agentId: p.agentId,
        agentName: p.agentName,
        configPath: target?.config_path || p.files[0]?.path,
        action: p.action === 'bind' ? 'bind' : 'unbind',
      });
    } catch (e) {
      showToast(
        L(`同步接管状态失败：${(e as Error).message}`, `Failed to sync binding status: ${(e as Error).message}`),
      );
    }
  };

  const handleAgentOverride = async (
    id: string,
    followGlobal: boolean,
    overridePlanId: string | null,
    smartRouting: boolean | null = null,
  ) => {
    const target = agents.find((a) => a.id === id);
    const supportsList = target
      ? (target.supports_model_list ?? MODEL_LIST_AGENT_IDS.has(target.id))
      : false;
    const prevEffectiveSmart = target
      ? target.smart_routing !== undefined && target.smart_routing !== null
        ? target.smart_routing
        : config.active_mode === 'smart'
      : false;
    const nextEffectiveSmart =
      smartRouting !== null ? smartRouting : config.active_mode === 'smart';

    try {
      await api.setAgentOverride(id, followGlobal, overridePlanId, smartRouting);
      setAgents(await api.getAgents());
      if (smartRouting === true) {
        showToast(
          L(
            '已为该 Agent 单独开启语义路由，并同步注入 RhythmRouter Auto',
            'Semantic routing enabled for this agent · RhythmRouter Auto injected',
          ),
        );
      } else if (smartRouting === false && followGlobal) {
        showToast(
          L(
            '已为该 Agent 单独关闭语义路由，并从模型列表移除 RhythmRouter Auto',
            'Semantic routing disabled for this agent · RhythmRouter Auto removed from its model list',
          ),
        );
      } else {
        showToast(L('Agent 路由归属已更新并同步模型列表', 'Agent routing assignment updated and model list synced'));
      }
      if (target?.bound && supportsList && prevEffectiveSmart !== nextEffectiveSmart) {
        setRestartNotice({
          agentId: target.id,
          agentName: target.display_name,
          configPath: target.config_path,
          action: 'override',
          detail: nextEffectiveSmart
            ? L(
                '已向模型列表写入 RhythmRouter Auto 智能路由入口。',
                'RhythmRouter Auto was added to the model list as the smart-routing entry.',
              )
            : L(
                '已从模型列表移除 RhythmRouter Auto，仅保留模型池中的具体模型。',
                'RhythmRouter Auto was removed from the model list; only the pool\'s concrete models remain.',
              ),
        });
      }
    } catch (e) {
      showToast(L(`更新失败：${(e as Error).message}`, `Update failed: ${(e as Error).message}`));
    }
  };

  const handleFeedback = async (id: string, fb: string) => {
    try {
      await api.submitFeedback(id, fb);
      setXrayLogs((prev) => prev.map((l) => (l.id === id ? { ...l, feedback: fb } : l)));
      showToast(L('已记录反馈用于后续阈值校准', 'Feedback recorded for threshold calibration'));
    } catch (e) {
      showToast(L(`反馈失败：${(e as Error).message}`, `Feedback failed: ${(e as Error).message}`));
    }
  };

  const boundCount = agents.filter((a) => a.bound).length;
  const enabledPlanCount = plans.filter((p) => p.enabled).length;
  const failoverOnError = config.failover_on_error !== false;
  const activeModeBadge =
    config.active_mode === 'smart'
      ? modeBadge('smart')
      : modeBadge(failoverOnError ? 'failover' : 'pinned');
  const currentAgent = page.startsWith('agent-')
    ? agents.find((a) => a.id === page.replace('agent-', '')) || agents[0]
    : null;
  const currentAgentSupportsList = currentAgent
    ? (currentAgent.supports_model_list ?? MODEL_LIST_AGENT_IDS.has(currentAgent.id))
    : false;
  const currentAgentSmart = currentAgent
    ? currentAgent.smart_routing !== undefined && currentAgent.smart_routing !== null
      ? currentAgent.smart_routing
      : !currentAgentSupportsList &&
          !currentAgent.follow_global &&
          Boolean(currentAgent.override_plan_id)
        ? false
        : config.active_mode === 'smart'
    : false;
  const currentAgentSyncCount =
    enabledPlanCount + (currentAgentSmart || enabledPlanCount === 0 ? 1 : 0);

  return (
    <div className="flex h-screen w-full min-w-0 bg-[var(--background)] overflow-hidden">
      {/* ==================== LEFT SIDEBAR ==================== */}
      <aside
        style={{ width: sidebarCollapsed ? 64 : 224 }}
        className="hidden md:flex flex-col shrink-0 bg-[var(--sidebar)] border-r border-[var(--border)] select-none transition-[width] duration-150"
      >
        <div className="h-12 px-3.5 flex items-center justify-between gap-2 shrink-0">
          {!sidebarCollapsed && (
            <div className="flex items-center gap-2 min-w-0">
              <BrandLogo size={26} />
              <BrandWordmark />
            </div>
          )}
          <button
            onClick={() => setSidebarCollapsed((v) => !v)}
            title={L('收起/展开侧栏', 'Collapse / expand sidebar')}
            className="w-7 h-7 rounded-md flex items-center justify-center text-[var(--muted-foreground)] hover:text-[var(--foreground)] hover:bg-[color-mix(in_srgb,var(--foreground)_6%,transparent)] transition-colors cursor-pointer"
          >
            {sidebarCollapsed ? (
              <BrandLogo size={24} />
            ) : (
              <ChevronsLeft className="w-4 h-4" />
            )}
          </button>
        </div>

        <div className="px-2 pt-1 pb-2 flex-1 overflow-y-auto space-y-0.5">
          {!sidebarCollapsed && (
            <div className="px-2.5 pb-1 pt-0.5 text-xs text-[var(--muted-foreground)]">
              {L('全局模型中枢', 'Model hub')}
            </div>
          )}
          <div className="space-y-0.5">
            {[
              {
                id: 'plans',
                label: L('统一模型池', 'Model pool'),
                Icon: Layers,
                trailing: L(`${enabledPlanCount} 源`, `${enabledPlanCount} plans`),
                activeDot: false,
              },
              {
                id: 'studio',
                label: L('智能语义路由', 'Semantic routing'),
                Icon: Route,
                trailing:
                  config.active_mode === 'smart'
                    ? config.shadow_mode
                      ? L('影子', 'Shadow')
                      : L('已开启', 'On')
                    : L('未开启', 'Off'),
                activeDot: config.active_mode === 'smart',
              },
              {
                id: 'xray',
                label: L('实时透视 X-Ray', 'X-Ray'),
                Icon: Activity,
                trailing: `${xrayLogs.length}`,
                activeDot: false,
              },
            ].map((g) => {
              const Icon = g.Icon;
              const active = page === g.id;
              return (
                <button
                  key={g.id}
                  onClick={() => setPage(g.id)}
                  title={g.label}
                  className={`nav-item w-full h-9 px-2.5 rounded-lg flex items-center ${
                    sidebarCollapsed ? 'justify-center' : 'justify-between'
                  } gap-2 text-xs cursor-pointer ${
                    active
                      ? 'nav-item-active'
                      : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                  }`}
                >
                  <span className="flex items-center gap-2.5 min-w-0">
                    <Icon className="w-4 h-4 shrink-0" />
                    {!sidebarCollapsed && <span className="truncate">{g.label}</span>}
                  </span>
                  {!sidebarCollapsed && (
                    <span className="inline-flex items-center gap-1.5 font-mono text-xs text-[var(--muted-foreground)] shrink-0">
                      <span className={g.activeDot ? 'tone-smart-text font-medium' : ''}>
                        {g.trailing}
                      </span>
                      {g.activeDot && <span className="w-1.5 h-1.5 rounded-full tone-smart-dot" />}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          <div className="mx-2.5 my-2.5 h-px bg-[var(--border)]" />

          {!sidebarCollapsed && (
            <div className="px-2.5 pb-1 text-xs text-[var(--muted-foreground)] flex items-center justify-between">
              <span>{L('已接管 Agent', 'Bound agents')}</span>
              <span className="font-mono">
                {boundCount}/{agents.length}
              </span>
            </div>
          )}

          <div className="space-y-0.5">
            {agents.map((a) => {
              const active = page === `agent-${a.id}`;
              const drifted = Boolean(isDrifted(a.drift));
              const supportsModelList =
                a.supports_model_list ?? MODEL_LIST_AGENT_IDS.has(a.id);
              const isLocked =
                !supportsModelList && !a.follow_global && Boolean(a.override_plan_id);
              const effSmart =
                a.smart_routing !== undefined && a.smart_routing !== null
                  ? a.smart_routing
                  : isLocked
                    ? false
                    : config.active_mode === 'smart';
              const dotCls = !a.bound
                ? 'bg-[var(--muted-foreground)]'
                : drifted
                  ? 'bg-[var(--warning)]'
                  : effSmart
                    ? 'tone-smart-dot'
                    : isLocked
                      ? 'tone-pinned-dot'
                      : a.smart_routing === false && config.active_mode === 'smart'
                        ? failoverOnError
                          ? 'tone-failover-dot'
                          : 'tone-pinned-dot'
                        : activeModeBadge.dot;
              const tag = !a.bound
                ? L('未接', 'Unbound')
                : drifted
                  ? L('漂移', 'Drift')
                  : effSmart
                    ? L('语义', 'Smart')
                    : isLocked
                      ? L('锁定', 'Locked')
                      : a.smart_routing === false && config.active_mode === 'smart'
                        ? failoverOnError
                          ? L('顺延', 'Failover')
                          : L('直连', 'Direct')
                        : activeModeBadge.short;
              return (
                <button
                  key={a.id}
                  onClick={() => setPage(`agent-${a.id}`)}
                  title={a.display_name}
                  className={`nav-item w-full h-9 px-2.5 rounded-lg flex items-center ${
                    sidebarCollapsed ? 'justify-center' : 'justify-between'
                  } gap-2 text-xs cursor-pointer ${
                    active
                      ? 'nav-item-active'
                      : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                  }`}
                >
                  <span className="flex items-center gap-2.5 min-w-0">
                    <AgentLogo agentId={a.id} size={18} />
                    {!sidebarCollapsed && <span className="truncate">{a.display_name}</span>}
                  </span>
                  {!sidebarCollapsed && (
                    <span className="flex items-center gap-1.5 shrink-0">
                      <span
                        className={`text-xs ${
                          drifted ? 'text-[var(--warning)]' : 'text-[var(--muted-foreground)]'
                        }`}
                      >
                        {tag}
                      </span>
                      <span className={`w-1.5 h-1.5 rounded-full ${dotCls}`} />
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </div>

        <div className="mx-3 h-px bg-[var(--border)]" />
        <div className="p-2 shrink-0">
          <button
            onClick={() => setPage('settings')}
            className={`nav-item w-full h-8 px-2.5 rounded-lg flex items-center ${
              sidebarCollapsed ? 'justify-center' : 'justify-start'
            } gap-2 text-xs cursor-pointer ${
              page === 'settings'
                ? 'nav-item-active'
                : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
            }`}
          >
            <Settings className="w-3.5 h-3.5 shrink-0" />
            {!sidebarCollapsed && <span className="truncate">{L('设置', 'Settings')}</span>}
          </button>
        </div>
      </aside>

      {/* ==================== RIGHT CONTENT SHELL ==================== */}
      <div className="flex-1 flex flex-col min-w-0 bg-[var(--background)]">
        {/* Mobile Nav */}
        <div className="md:hidden flex items-center justify-between gap-2 px-3 py-2 bg-[var(--sidebar)] border-b border-[var(--border)]">
          <div className="flex items-center gap-2">
            <BrandLogo size={22} />
            <BrandWordmark />
          </div>
          <div className="flex items-center gap-1 overflow-x-auto text-xs">
            {[
              ['plans', L('模型池', 'Pool')],
              ['studio', L('路由', 'Routing')],
              ['xray', L('透视', 'X-Ray')],
              ['settings', L('设置', 'Settings')],
            ].map(([k, label]) => (
              <button
                key={k}
                onClick={() => setPage(k)}
                className="px-2 py-1 rounded bg-[var(--card)] border border-[var(--border)]"
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {/* 52px AppPageHeader */}
        <header className="h-[52px] shrink-0 px-5 border-b border-[var(--border)] flex items-center justify-between gap-4 bg-[var(--background)]">
          {page === 'plans' && (
            <>
              <div className="flex items-center gap-2.5 min-w-0">
                <Layers className="w-4 h-4 shrink-0" />
                <h1 className="text-[15px] font-semibold tracking-tight truncate">{L('统一模型池', 'Model pool')}</h1>
                <span className="hidden sm:inline text-xs text-[var(--muted-foreground)] truncate">
                  {L('所有 Agent 共享一套 Token Plan 与 API', 'One shared pool of Token Plans and APIs for every agent')}
                </span>
                <span
                  className={`hidden sm:inline-flex items-center gap-1.5 text-xs px-2 py-0.5 rounded-full font-medium shrink-0 ${activeModeBadge.chip}`}
                >
                  <span className={`w-1.5 h-1.5 rounded-full ${activeModeBadge.dot}`} />
                  {activeModeBadge.name}
                  {config.shadow_mode && config.active_mode === 'smart' ? L(' · 影子', ' · shadow') : ''}
                </span>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                <button
                  onClick={handleTestAllPlans}
                  disabled={plans.length === 0}
                  className="h-8 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] text-xs font-medium inline-flex items-center gap-1.5 disabled:opacity-40 cursor-pointer"
                >
                  <Zap className="w-3.5 h-3.5" />
                  <span>{L('全部测速', 'Test all')}</span>
                </button>
                <button
                  onClick={() => setAddPlanOpen((v) => !v)}
                  className="h-8 px-3 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 text-xs font-medium inline-flex items-center gap-1.5 cursor-pointer"
                >
                  <Plus className="w-3.5 h-3.5" />
                  <span>{L('添加凭证 / 聚合站', 'Add credential / gateway')}</span>
                </button>
              </div>
            </>
          )}

          {page === 'studio' && (
            <>
              <div className="flex items-center gap-2.5 min-w-0">
                <Route className="w-4 h-4 shrink-0" />
                <h1 className="text-[15px] font-semibold tracking-tight truncate">{L('智能语义路由', 'Semantic routing')}</h1>
                <span className="hidden sm:inline text-xs text-[var(--muted-foreground)] truncate">
                  {L('OpenSquilla 双头 C0–C3 分流 · Cache-Aware 门控', 'OpenSquilla dual-head C0–C3 tiers · cache-aware gate')}
                </span>
                <span
                  className={`hidden sm:inline-flex items-center gap-1.5 text-xs px-2 py-0.5 rounded-full font-medium shrink-0 ${
                    models?.all_ready ? 'chip-success' : 'chip-neutral'
                  }`}
                >
                  <span
                    className={`w-1.5 h-1.5 rounded-full ${
                      models?.all_ready ? 'bg-[var(--success)]' : 'bg-[var(--muted-foreground)]'
                    }`}
                  />
                  {models?.all_ready ? L('OpenSquilla 双头就绪', 'OpenSquilla dual-head ready') : L('启发式运行中', 'Heuristics only')}
                </span>
              </div>
              <div className="flex items-center gap-4 shrink-0 text-xs">
                {config.active_mode === 'smart' && (
                  <label className="inline-flex items-center gap-2 text-[var(--muted-foreground)] cursor-pointer">
                    <span>{L('影子模式', 'Shadow mode')}</span>
                    <button
                      onClick={handleToggleShadow}
                      className="ios-switch"
                      data-checked={String(config.shadow_mode)}
                    />
                  </label>
                )}
                <label className="inline-flex items-center gap-2 font-medium cursor-pointer">
                  <span>
                    {config.active_mode === 'smart'
                      ? L('已启用', 'Enabled')
                      : L('启用语义路由', 'Enable semantic routing')}
                  </span>
                  <button
                    onClick={() =>
                      handleSwitchMode(config.active_mode === 'smart' ? 'failover' : 'smart')
                    }
                    className="ios-switch"
                    data-checked={String(config.active_mode === 'smart')}
                  />
                </label>
              </div>
            </>
          )}

          {page === 'xray' && (
            <>
              <div className="flex items-center gap-2.5 min-w-0">
                <Activity className="w-4 h-4 shrink-0" />
                <h1 className="text-[15px] font-semibold tracking-tight truncate">{L('实时透视 X-Ray', 'X-Ray')}</h1>
                <span className="hidden sm:inline text-xs text-[var(--muted-foreground)] truncate">
                  {L(`最近 ${xrayLogs.length} 条真实决策 · SSE 实时推送`, `Last ${xrayLogs.length} real decisions · live via SSE`)}
                </span>
              </div>
              <button
                onClick={() => setPage('studio')}
                className="h-8 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] text-xs font-medium cursor-pointer shrink-0"
              >
                {L('打开试跑台', 'Open playground')}
              </button>
            </>
          )}

          {currentAgent && (
            <>
              <div className="flex items-center gap-2.5 min-w-0">
                <AgentLogo agentId={currentAgent.id} size={20} />
                <h1 className="text-[15px] font-semibold tracking-tight truncate">
                  {currentAgent.display_name}
                </h1>
                <span
                  className={`hidden sm:inline-flex items-center gap-1.5 text-xs px-2 py-0.5 rounded-full font-medium shrink-0 ${
                    !currentAgent.bound
                      ? 'chip-neutral'
                      : isDrifted(currentAgent.drift)
                        ? 'chip-warning'
                        : 'chip-success'
                  }`}
                >
                  {!currentAgent.bound
                    ? L('未接管', 'Not bound')
                    : isDrifted(currentAgent.drift)
                      ? L('配置漂移', 'Config drift')
                      : L('已接管网关', 'Bound to gateway')}
                </span>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                {currentAgent.bound &&
                  !isDrifted(currentAgent.drift) &&
                  currentAgentSupportsList && (
                    <button
                      onClick={() => handleBindAgentById(currentAgent.id)}
                      title={
                        currentAgentSmart
                          ? L(
                              '将 RhythmRouter Auto 与统一模型池内所有已启用模型同步写入该 Agent 的模型列表',
                              'Write RhythmRouter Auto plus every enabled model in the pool to this agent\'s model list',
                            )
                          : L(
                              '将统一模型池内所有已启用模型同步写入该 Agent 的模型列表（未开启语义路由，不注入 Auto）',
                              'Write every enabled model in the pool to this agent\'s model list (semantic routing off, so no Auto entry)',
                            )
                      }
                      className="h-8 px-3 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 text-xs font-medium cursor-pointer"
                    >
                      {L('同步模型列表', 'Sync model list')} ({currentAgentSyncCount})
                    </button>
                  )}
                <button
                  onClick={() => handleBindOrUnbind(currentAgent)}
                  className={`h-8 px-3 rounded-lg text-xs font-medium cursor-pointer shrink-0 ${
                    currentAgent.bound && !isDrifted(currentAgent.drift)
                      ? 'border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)]'
                      : 'bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90'
                  }`}
                >
                  {!currentAgent.bound
                    ? L('一键接管', 'Bind')
                    : isDrifted(currentAgent.drift)
                      ? L('修复配置漂移', 'Repair drift')
                      : L('还原原始配置', 'Restore original')}
                </button>
              </div>
            </>
          )}

          {page === 'settings' && (
            <div className="flex items-center gap-2.5 min-w-0">
              <Settings className="w-4 h-4 shrink-0" />
              <h1 className="text-[15px] font-semibold tracking-tight truncate">{L('设置', 'Settings')}</h1>
              <span className="hidden sm:inline text-xs text-[var(--muted-foreground)] truncate">
                {L('本地网关端点、主题外观与数据导出', 'Local gateway endpoints, language, appearance and data export')}
              </span>
            </div>
          )}
        </header>

        {/* Main Scrollable Viewport */}
        <main className="flex-1 overflow-y-auto px-5 py-4 min-w-0">
          {page === 'plans' && (
            <PlansPage
              config={config}
              plans={plans}
              addOpen={addPlanOpen}
              setAddOpen={setAddPlanOpen}
              onSaveConfig={handleSaveConfig}
              onSavePlan={handleSavePlan}
              onBatchSavePlans={handleBatchSavePlans}
              onDeletePlan={handleDeletePlan}
              onTestPlan={handleTestPlan}
              onNavigateStudio={() => setPage('studio')}
              onToast={showToast}
            />
          )}

          {page === 'studio' && (
            <StudioPage
              config={config}
              plans={plans}
              models={models}
              onSaveConfig={handleSaveConfig}
              onRefreshModels={refreshModels}
              onToast={showToast}
            />
          )}

          {page === 'xray' && (
            <XrayPage
              logs={xrayLogs}
              sseConnected={sseConnected}
              onFeedback={handleFeedback}
            />
          )}

          {currentAgent && (
            <AgentPage
              key={currentAgent.id}
              agent={currentAgent}
              plans={plans}
              config={config}
              xrayLogs={xrayLogs}
              sseConnected={sseConnected}
              onBind={handleBindAgentById}
              onOverride={handleAgentOverride}
              onFeedback={handleFeedback}
            />
          )}

          {page === 'settings' && (
            <SettingsPage
              theme={theme}
              setTheme={setTheme}
              config={config}
              plans={plans}
              models={models}
              onToast={showToast}
            />
          )}
        </main>
      </div>

      {/* Browser Native Save Picker Fallback Modal */}
      <SaveFallbackModal
        pending={pendingSave}
        onClose={() => setPendingSave(null)}
        onCompleted={handleManualSaveCompleted}
        onToast={showToast}
      />

      {/* Post-Configure Restart Reminder Modal */}
      <AgentRestartModal
        notice={restartNotice}
        onClose={() => setRestartNotice(null)}
      />

      {/* Toast (errors stay sticky with Copy + Close buttons) */}
      {toast && (
        <div
          className={`fixed bottom-4 right-4 z-50 max-w-md bg-[var(--card)] border rounded-lg px-3.5 py-2.5 text-xs shadow-xl flex items-start gap-2.5 ${
            toast.isError
              ? 'border-[color-mix(in_srgb,var(--danger)_50%,var(--border))]'
              : 'border-[var(--border)]'
          }`}
        >
          <span
            className={`w-1.5 h-1.5 rounded-full mt-1.5 shrink-0 ${
              toast.isError ? 'bg-[var(--danger)]' : 'bg-[var(--success)]'
            }`}
          />
          <span className="select-text break-all leading-relaxed flex-1">{toast.msg}</span>
          {toast.isError && (
            <button
              onClick={() => {
                navigator.clipboard?.writeText(toast.msg);
              }}
              title={L('复制错误信息', 'Copy error message')}
              className="h-6 px-1.5 rounded border border-[var(--border)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 shrink-0 cursor-pointer"
            >
              <Copy className="w-3 h-3" />
              <span>{L('复制', 'Copy')}</span>
            </button>
          )}
          <button
            onClick={() => setToast(null)}
            title={L('关闭', 'Close')}
            className="h-6 w-6 rounded text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center justify-center shrink-0 cursor-pointer"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      )}
    </div>
  );
}
export default App;
