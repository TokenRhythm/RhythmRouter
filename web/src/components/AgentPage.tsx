import { useEffect, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  ChevronDown,
  ChevronUp,
  Copy,
  FileCode2,
  Route,
} from 'lucide-react';
import {
  formatProtocol,
  isDrifted,
  type AgentStatusView,
  type Plan,
  type RoutingConfig,
  type XrayLog,
} from '../types';
import { XrayPage } from './XrayPage';

interface Props {
  agent: AgentStatusView;
  plans: Plan[];
  config: RoutingConfig;
  xrayLogs: XrayLog[];
  sseConnected: boolean;
  onBind: (id: string) => Promise<void>;
  onOverride: (
    id: string,
    followGlobal: boolean,
    overridePlanId: string | null,
    smartRouting?: boolean | null,
  ) => Promise<void>;
  onFeedback: (id: string, fb: string) => Promise<void>;
}

function describeGlobalMode(config: RoutingConfig): string {
  if (config.active_mode === 'smart') return '智能语义路由';
  return config.failover_on_error !== false ? '429 自动顺延' : '严格直连';
}

export function AgentPage({
  agent,
  plans,
  config,
  xrayLogs,
  sseConnected,
  onBind,
  onOverride,
  onFeedback,
}: Props) {
  const driftReason = isDrifted(agent.drift);
  const [showPreview, setShowPreview] = useState<boolean>(
    () => !agent.bound || Boolean(driftReason),
  );
  useEffect(() => {
    setShowPreview(!agent.bound || Boolean(driftReason));
  }, [agent.bound, driftReason]);

  const supportsModelList =
    agent.supports_model_list ??
    (agent.id === 'antigravity' ||
      agent.id === 'workbuddy' ||
      agent.id === 'dsh' ||
      agent.id === 'claude-desktop' ||
      agent.id === 'codex' ||
      agent.id === 'opencode' ||
      agent.id === 'zcode');
  const isPlanLocked =
    !supportsModelList && !agent.follow_global && Boolean(agent.override_plan_id);
  const effectiveSmart =
    agent.smart_routing !== undefined && agent.smart_routing !== null
      ? agent.smart_routing
      : isPlanLocked
        ? false
        : config.active_mode === 'smart';

  const enabledPlans = plans.filter((p) => p.enabled);
  const topPlan = enabledPlans[0] || plans[0];
  const failoverOnError = config.failover_on_error !== false;
  const syncedCount = enabledPlans.length + (effectiveSmart || enabledPlans.length === 0 ? 1 : 0);

  const currentSelectVal = agent.follow_global
    ? 'global'
    : agent.override_plan_id || 'global';

  const handleToggleSmart = () => {
    const nextSmart = !effectiveSmart;
    if (nextSmart) {
      // Enabling semantic routing clears any single-model lock on this agent
      onOverride(agent.id, true, null, true);
    } else if (supportsModelList) {
      onOverride(agent.id, true, null, false);
    } else {
      onOverride(agent.id, agent.follow_global, agent.override_plan_id, false);
    }
  };

  const smartStatusLabel =
    agent.smart_routing === true
      ? '已单独开启'
      : agent.smart_routing === false
        ? '已单独关闭'
        : isPlanLocked
          ? '单模型锁定中'
          : config.active_mode === 'smart'
            ? '跟随全局 · 已开启'
            : '跟随全局 · 未开启';

  return (
    <div className="space-y-5 text-xs">
      {driftReason && (
        <div className="rounded-xl border border-[color-mix(in_srgb,var(--warning)_45%,transparent)] bg-[color-mix(in_srgb,var(--warning)_10%,var(--card))] p-3.5 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 min-w-0">
            <AlertTriangle className="w-4 h-4 text-[var(--warning)] shrink-0" />
            <span>检测到配置漂移（{driftReason}），当前流量可能未经过本地网关。</span>
          </div>
          <button
            onClick={() => onBind(agent.id)}
            className="h-7 px-3 rounded-md bg-[var(--primary)] text-[var(--primary-foreground)] font-medium cursor-pointer"
          >
            一键重新接管
          </button>
        </div>
      )}

      {/* Compact Full-Width Control Card + Collapsible Config Injection Preview */}
      <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-4 space-y-3.5">
        {/* Row 1: Per-Agent Semantic Routing Master Switch */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <Route className="w-3.5 h-3.5 text-[var(--foreground)] shrink-0" />
              <span className="text-[13px] font-semibold">启用语义路由</span>
              <span
                className={`text-[11px] px-2 py-0.5 rounded-full font-medium ${
                  effectiveSmart ? 'chip-smart' : 'chip-neutral'
                }`}
              >
                {smartStatusLabel}
              </span>
            </div>
            <div className="text-[var(--muted-foreground)] mt-1">
              {supportsModelList ? (
                <>
                  独立控制 {agent.display_name} 是否启用 OpenSquilla C0–C3 智能分流与 Cache-Aware
                  门控。开启后自动向模型列表注入 <code>RhythmRouter Auto</code>
                  ；关闭后仅暴露模型池中的具体模型。
                </>
              ) : (
                <>
                  独立控制 {agent.display_name} 是否启用 OpenSquilla C0–C3 智能分流与 Cache-Aware
                  门控，不影响其他 Agent。
                </>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2.5 shrink-0">
            {agent.smart_routing !== undefined && agent.smart_routing !== null && (
              <button
                onClick={() => onOverride(agent.id, true, null, null)}
                className="text-[11px] text-[var(--muted-foreground)] hover:text-[var(--foreground)] hover:underline cursor-pointer"
              >
                恢复跟随全局
              </button>
            )}
            <button
              onClick={handleToggleSmart}
              className="ios-switch"
              data-checked={String(effectiveSmart)}
              aria-label={`为 ${agent.display_name} 启用或关闭语义路由`}
            />
          </div>
        </div>

        <div className="h-px bg-[var(--border)]" />

        {/* Row 2: Model Sync / Default Model + Collapsible Config Preview Toggle */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          {supportsModelList ? (
            /* WorkBuddy / dsh route: full model list synced into client dropdown */
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="text-[13px] font-semibold">客户端模型列表同步</span>
                <span className="chip-neutral text-[11px] px-2 py-0.5 rounded-full font-mono">
                  {formatProtocol(agent.protocol)}
                </span>
                <span className="chip-neutral text-[11px] px-2 py-0.5 rounded-full font-mono">
                  共 {syncedCount} 个模型
                </span>
              </div>
              <div className="text-[var(--muted-foreground)] mt-1">
                模型池中 {enabledPlans.length} 个已启用模型
                {effectiveSmart ? ' + RhythmRouter Auto ' : ' '}
                已同步至 {agent.display_name} 模型下拉列表，直接在客户端选择即可；429 故障策略跟随全局（
                {failoverOnError ? '自动顺延' : '严格直连'}）。
              </div>
            </div>
          ) : (
            /* Claude Code route: no custom model dropdown, keep optional default model override */
            <div className="min-w-0 flex-1 flex flex-wrap items-center justify-between gap-3">
              <div className="min-w-0">
                <div className="flex items-center gap-2 flex-wrap">
                  <span className="text-[13px] font-semibold">默认指定模型</span>
                  <span className="chip-neutral text-[11px] px-2 py-0.5 rounded-full font-mono">
                    {formatProtocol(agent.protocol)}
                  </span>
                </div>
                <div className="text-[var(--muted-foreground)] mt-0.5">
                  {agent.display_name} 不支持注入自定义模型下拉列表；关闭语义路由时默认按模型池优先级路由，也可在此指定固定模型。
                </div>
              </div>
              <select
                value={currentSelectVal}
                onChange={(e) => {
                  const v = e.target.value;
                  if (v === 'global') {
                    onOverride(agent.id, true, null, null);
                  } else {
                    onOverride(agent.id, false, v, false);
                  }
                }}
                className="h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5 text-xs shrink-0"
              >
                <option value="global">
                  跟随全局（{topPlan ? `#1 ${topPlan.name} · ` : ''}
                  {describeGlobalMode(config)}）
                </option>
                {plans.map((p) => (
                  <option key={p.id} value={p.id}>
                    单独指定 · {p.name}
                  </option>
                ))}
              </select>
            </div>
          )}

          <button
            type="button"
            onClick={() => setShowPreview((v) => !v)}
            className="h-8 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--background)] hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1.5 cursor-pointer shrink-0 transition-colors"
            title={agent.config_path}
          >
            <FileCode2 className="w-3.5 h-3.5" />
            <span>{showPreview ? '收起配置预览' : '查看配置预览'}</span>
            {showPreview ? (
              <ChevronUp className="w-3.5 h-3.5" />
            ) : (
              <ChevronDown className="w-3.5 h-3.5" />
            )}
          </button>
        </div>

        {/* Collapsible Lossless Config Injection Preview */}
        {showPreview && (
          <div className="pt-3 border-t border-[var(--card-border)] space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 min-w-0">
                <span className="font-medium text-[var(--foreground)]">无损配置注入预览</span>
                <code className="text-[11px] text-[var(--muted-foreground)] truncate">
                  {agent.config_path}
                </code>
              </div>
              <button
                type="button"
                onClick={() => navigator.clipboard?.writeText(agent.preview_diff)}
                title="复制配置片段"
                className="h-6 px-2 rounded border border-[var(--border)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer shrink-0"
              >
                <Copy className="w-3 h-3" />
                <span>复制</span>
              </button>
            </div>
            <pre className="rounded-lg surface-subtle border border-[var(--card-border)] p-2.5 font-mono text-[11px] overflow-auto max-h-40 text-[var(--muted-foreground)] whitespace-pre-wrap">
              {agent.preview_diff}
            </pre>
            <div className="text-[11px] text-[var(--muted-foreground)]">
              {agent.installed ? '已检测到本机安装目录' : '未检测到现有配置（接管时自动创建）'} ·
              支持一键无痕还原
            </div>
          </div>
        )}
      </div>

      {/* Dedicated Per-Agent X-Ray */}
      <div className="space-y-2.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Activity className="w-4 h-4 text-[var(--foreground)]" />
            <h2 className="text-[14px] font-semibold tracking-tight">
              {agent.display_name} · 实时透视 X-Ray
            </h2>
            <span className="chip-neutral text-[11px] px-2 py-0.5 rounded-full">
              仅展示 {agent.display_name} 流量
            </span>
          </div>
        </div>

        <XrayPage
          logs={xrayLogs}
          sseConnected={sseConnected}
          onFeedback={onFeedback}
          scopedAgent={{ id: agent.id, displayName: agent.display_name }}
        />
      </div>
    </div>
  );
}
