import { useEffect, useState } from 'react';
import { Download, Play, RefreshCw } from 'lucide-react';
import { api } from '../api';
import { L } from '../i18n';
import type {
  CachePolicy,
  ModelsOverview,
  Plan,
  PlaygroundResponse,
  RoutingConfig,
} from '../types';

interface Props {
  config: RoutingConfig;
  plans: Plan[];
  models: ModelsOverview | null;
  onSaveConfig: (cfg: RoutingConfig) => Promise<void>;
  onRefreshModels: () => Promise<void>;
  onToast: (msg: string) => void;
}

function tierInfo(): Record<string, { title: string; thinking: string }> {
  return {
    C0: { title: L('极简 / 寒暄 / 确认', 'Trivial / chit-chat / ack'), thinking: L('T0 · 关闭', 'T0 · off') },
    C1: { title: L('常规问答 / 注释改写', 'Everyday Q&A / comments'), thinking: 'T1 · Low' },
    C2: { title: L('复杂编码 / 多文件 Debug', 'Complex code / multi-file debug'), thinking: 'T2 · Medium' },
    C3: { title: L('架构设计 / 深度并发推理', 'Architecture / deep concurrency'), thinking: 'T3 · High' },
  };
}

interface PlaygroundPreset {
  label: string;
  query: string;
  prevTier: string;
  historyUser?: string;
  previousAnswer?: string;
}

function quickPrompts(): PlaygroundPreset[] {
  return [
  {
    label: L('首轮·闲聊', 'First · chit-chat'),
    query: '你是什么模型',
    prevTier: '',
  },
  {
    label: L('首轮·并发死锁', 'First · deadlock'),
    query: '线上 Rust axum 服务在高并发下出现 redb 写锁死锁和 Tokio 任务饥饿，请帮我设计无锁异步队列+批量刷盘架构并给出完整迁移方案',
    prevTier: '',
  },
  {
    label: L('多轮·continue', 'Turn · continue'),
    query: '继续把淘汰逻辑补完整',
    prevTier: 'C1',
    historyUser: '请用 Rust 写一个 LRU 缓存的基本结构',
    previousAnswer:
      '好的，下面给出基于 HashMap 和双向链表索引的 Rust LRU 缓存核心结构体定义：\n```rust\nstruct LruCache<K, V> { cap: usize, map: HashMap<K, usize> }\n```\n接下来我可以继续补充 get/put 和淘汰逻辑。',
  },
  {
    label: L('多轮·redo 升级', 'Turn · redo upgrade'),
    query: '不对，完全漏了 Upgrade 和 Connection 头，重新写一遍',
    prevTier: 'C1',
    historyUser: '帮我写一个 Nginx 反向代理配置，支持 WebSocket',
    previousAnswer: '可以在 location 里加上 proxy_pass http://127.0.0.1:8080; 即可。',
  },
  {
    label: L('多轮·切新任务', 'Turn · new task'),
    query: '换个任务，请帮我设计一个支持多租户隔离的 SaaS 权限与分布式限流架构',
    prevTier: 'C0',
    historyUser: '你是什么模型',
    previousAnswer: '我是轻量助手模型，有什么可以帮你？',
  },
  {
    label: L('@c3 标签', '@c3 tag'),
    query: '@c3 重新设计鉴权系统',
    prevTier: '',
  },
  ];
}

export function StudioPage({
  config,
  plans,
  models,
  onSaveConfig,
  onRefreshModels,
  onToast,
}: Props) {
  const [downloading, setDownloading] = useState(false);

  // Playground state (aligned 1:1 with OpenSquilla cold-start & multi-turn contract)
  const [pgQuery, setPgQuery] = useState('你是什么模型');
  const [pgPrev, setPgPrev] = useState('');
  const [pgHistoryUser, setPgHistoryUser] = useState('');
  const [pgPrevAnswer, setPgPrevAnswer] = useState('');
  const [pgWarm, setPgWarm] = useState(true);
  const [pgCacheK, setPgCacheK] = useState(48);
  const [pgResp, setPgResp] = useState<PlaygroundResponse | null>(null);
  const [pgLoading, setPgLoading] = useState(false);

  const applyPreset = (preset: PlaygroundPreset) => {
    setPgQuery(preset.query);
    setPgPrev(preset.prevTier);
    setPgHistoryUser(preset.historyUser ?? '');
    setPgPrevAnswer(preset.previousAnswer ?? '');
  };

  // Poll download progress while downloading
  useEffect(() => {
    if (models?.download.state !== 'downloading') return;
    const id = window.setInterval(() => {
      onRefreshModels();
    }, 1200);
    return () => window.clearInterval(id);
  }, [models?.download.state, onRefreshModels]);

  // Run playground automatically on mount & when inputs change (debounced)
  useEffect(() => {
    const q = pgQuery.trim();
    if (!q) {
      setPgResp(null);
      return;
    }
    const timer = window.setTimeout(async () => {
      setPgLoading(true);
      try {
        const historyLines = pgPrev
          ? pgHistoryUser
              .split('\n')
              .map((line) => line.trim())
              .filter(Boolean)
          : [];
        const res = await api.runPlayground({
          query: q,
          prev_tier: pgPrev || undefined,
          history_user: historyLines,
          previous_answer: pgPrev ? pgPrevAnswer : '',
          warm_cache: pgWarm,
          cached_tokens: pgCacheK * 1000,
          cache_policy: config.cache_policy,
          cache_margin: config.cache_margin,
          intent_new_task_threshold: config.intent_new_task_threshold ?? 0.06,
          intent_redo_threshold: config.intent_redo_threshold ?? 0.85,
        });
        setPgResp(res);
      } catch {
        // ignore transient errors while typing
      } finally {
        setPgLoading(false);
      }
    }, 220);
    return () => window.clearTimeout(timer);
  }, [
    pgQuery,
    pgPrev,
    pgHistoryUser,
    pgPrevAnswer,
    pgWarm,
    pgCacheK,
    config.cache_policy,
    config.cache_margin,
    config.intent_new_task_threshold,
    config.intent_redo_threshold,
  ]);

  const enabledPlans = plans.filter((p) => p.enabled);

  const updateTierSlot = async (
    tier: string,
    field: 'primary_plan_id' | 'fallback_plan_id',
    val: string,
  ) => {
    const next: RoutingConfig = {
      ...config,
      tier_map: {
        ...config.tier_map,
        [tier]: {
          primary_plan_id: config.tier_map[tier]?.primary_plan_id ?? null,
          fallback_plan_id: config.tier_map[tier]?.fallback_plan_id ?? null,
          [field]: val || null,
        },
      },
    };
    await onSaveConfig(next);
  };

  const toggleFastPath = async (key: keyof RoutingConfig['fastpath']) => {
    if (typeof config.fastpath[key] !== 'boolean') return;
    const next: RoutingConfig = {
      ...config,
      fastpath: {
        ...config.fastpath,
        [key]: !config.fastpath[key],
      },
    };
    await onSaveConfig(next);
  };

  const setCachePolicy = async (policy: CachePolicy) => {
    await onSaveConfig({ ...config, cache_policy: policy });
  };

  const setCacheMargin = async (margin: number) => {
    await onSaveConfig({ ...config, cache_margin: margin });
  };

  const setIntentThresholds = async (newTask: number, redo: number) => {
    await onSaveConfig({
      ...config,
      intent_new_task_threshold: Number(newTask.toFixed(2)),
      intent_redo_threshold: Number(redo.toFixed(2)),
    });
  };

  const handleDownloadModels = async () => {
    setDownloading(true);
    try {
      await api.downloadModels();
      onToast(
        L(
          '已启动同步与校验 OpenSquilla 授权双头模型 + ONNX Runtime',
          'Started syncing and verifying the OpenSquilla dual-head models + ONNX Runtime',
        ),
      );
      await onRefreshModels();
    } catch (e) {
      onToast(L(`同步启动失败：${(e as Error).message}`, `Failed to start sync: ${(e as Error).message}`));
    } finally {
      setDownloading(false);
    }
  };

  const handleReloadModels = async () => {
    try {
      const res = await api.reloadModels();
      onToast(L(`模型已热重载 · 当前引擎：${res.active_engine}`, `Models hot-reloaded · active engine: ${res.active_engine}`));
      await onRefreshModels();
    } catch (e) {
      onToast(L(`重载失败：${(e as Error).message}`, `Reload failed: ${(e as Error).message}`));
    }
  };

  const isDlActive = models?.download.state === 'downloading';

  return (
    <div className="space-y-4">
      {config.active_mode !== 'smart' && (
        <div className="rounded-lg border border-[var(--border)] surface-subtle px-3.5 py-2 text-xs text-[var(--muted-foreground)]">
          {L('当前全局运行在「', 'Global mode is currently "')}
          <span className="text-[var(--foreground)] font-medium">
            {config.failover_on_error !== false
              ? L('429 自动顺延', '429 auto-failover')
              : L('严格直连', 'strict direct')}
          </span>
          {L(
            '」模式；以下策略与试跑台可提前配置调试，打开右上角开关即刻接管生效。',
            '". The policy below and the playground can be configured ahead of time; flip the switch in the top-right corner to take over.',
          )}
        </div>
      )}

      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-start">
      {/* Left: Tier Mapping + FastPath + Cache-Aware */}
      <div className="lg:col-span-7 space-y-4">
        <div className="space-y-2">
          <div className="flex items-center justify-between">
            <h2 className="text-xs font-semibold text-[var(--muted-foreground)] uppercase tracking-wider">
              {L('C0 – C3 档位与 Plan 绑定', 'C0 – C3 tiers & plan binding')}
            </h2>
            <span className="text-xs text-[var(--muted-foreground)]">{L('429 自动切同档兜底', '429 falls back to the tier fallback')}</span>
          </div>

          <div className="space-y-2">
            {(['C0', 'C1', 'C2', 'C3'] as const).map((t) => {
              const slot = config.tier_map[t] || {
                primary_plan_id: null,
                fallback_plan_id: null,
              };
              return (
                <div
                  key={t}
                  className="rounded-xl border border-[var(--border)] bg-[var(--card)] px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5 text-xs"
                >
                  <div className="flex items-center gap-2.5 min-w-0">
                    <span
                      className={`tier-${t.toLowerCase()} font-mono text-xs font-semibold px-1.5 py-0.5 rounded`}
                    >
                      {t}
                    </span>
                    <div>
                      <div className="font-medium">{tierInfo()[t].title}</div>
                      <div className="text-[var(--muted-foreground)]">
                        {L('思考强度', 'Thinking')} {tierInfo()[t].thinking}
                      </div>
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <label className="inline-flex items-center gap-1.5 text-[var(--muted-foreground)]">
                      {L('主力', 'Primary')}
                      <select
                        value={slot.primary_plan_id || ''}
                        onChange={(e) => updateTierSlot(t, 'primary_plan_id', e.target.value)}
                        className="h-7 bg-[var(--background)] border border-[var(--border)] rounded-md px-2 text-xs text-[var(--foreground)]"
                      >
                        <option value="">{L('自动（按池顺序）', 'Auto (pool order)')}</option>
                        {enabledPlans.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="inline-flex items-center gap-1.5 text-[var(--muted-foreground)]">
                      {L('兜底', 'Fallback')}
                      <select
                        value={slot.fallback_plan_id || ''}
                        onChange={(e) => updateTierSlot(t, 'fallback_plan_id', e.target.value)}
                        className="h-7 bg-[var(--background)] border border-[var(--border)] rounded-md px-2 text-xs text-[var(--foreground)]"
                      >
                        <option value="">{L('无', 'None')}</option>
                        {enabledPlans.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name}
                          </option>
                        ))}
                      </select>
                    </label>
                  </div>
                </div>
              );
            })}
          </div>
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          {/* Fast Path */}
          <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3.5 space-y-2.5">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold">{L('启发式快路径', 'Heuristic fast path')}</span>
              <span className="chip-neutral text-xs px-1.5 py-0.5 rounded-full font-mono">
                &lt;1ms
              </span>
            </div>
            <div className="space-y-2 text-xs">
              <label className="flex items-center justify-between cursor-pointer">
                <span>
                  {L('显式标签', 'Explicit tags')} (<code>@c0</code>–<code>@c3</code>)
                </span>
                <input
                  type="checkbox"
                  checked={config.fastpath.enable_explicit_tags}
                  onChange={() => toggleFastPath('enable_explicit_tags')}
                  className="accent-[var(--primary)]"
                />
              </label>
              <label className="flex items-center justify-between cursor-pointer">
                <span>{L('极简确认直走 C0 (收到/ok)', 'Trivial acknowledgements go straight to C0 (ok / got it)')}</span>
                <input
                  type="checkbox"
                  checked={config.fastpath.enable_trivial_ack}
                  onChange={() => toggleFastPath('enable_trivial_ack')}
                  className="accent-[var(--primary)]"
                />
              </label>
              <label className="flex items-center justify-between cursor-pointer">
                <span>{L('纠错/报错词自动 redo 升档', 'Corrections / error reports trigger a redo upgrade')}</span>
                <input
                  type="checkbox"
                  checked={config.fastpath.enable_redo_upgrade}
                  onChange={() => toggleFastPath('enable_redo_upgrade')}
                  className="accent-[var(--primary)]"
                />
              </label>
              <label className="flex items-center justify-between cursor-pointer">
                <span>{L('Tool Loop 续跑强制粘性', 'Tool-loop continuations stay sticky')}</span>
                <input
                  type="checkbox"
                  checked={config.fastpath.enable_tool_loop_sticky}
                  onChange={() => toggleFastPath('enable_tool_loop_sticky')}
                  className="accent-[var(--primary)]"
                />
              </label>
            </div>
          </div>

          {/* Cache-Aware */}
          <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3.5 space-y-2.5">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold">{L('Cache-Aware 门控', 'Cache-aware gate')}</span>
              <span className="chip-success text-xs px-1.5 py-0.5 rounded-full">
                {config.cache_policy === 'off' ? L('OpenSquilla 原生', 'OpenSquilla native') : L('防击穿', 'Cache guard')}
              </span>
            </div>
            <div className="space-y-1.5 text-xs">
              <label className="flex items-center gap-2 p-1.5 rounded-lg border border-[var(--border)] cursor-pointer">
                <input
                  type="radio"
                  name="cache_policy"
                  checked={config.cache_policy === 'off'}
                  onChange={() => setCachePolicy('off')}
                  className="accent-[var(--primary)]"
                />
                <span>{L('关闭（严格 OpenSquilla 原生策略，仅保护 Tool Loop）', 'Off (strict OpenSquilla policy, protects tool loops only)')}</span>
              </label>
              <label className="flex items-center gap-2 p-1.5 rounded-lg border border-[var(--border)] cursor-pointer">
                <input
                  type="radio"
                  name="cache_policy"
                  checked={config.cache_policy === 'economic'}
                  onChange={() => setCachePolicy('economic')}
                  className="accent-[var(--primary)]"
                />
                <span>{L('经济模式（含输出成本摊销，净省 ≥ 阈值即切）', 'Economic (amortizes output cost; switch when net saving ≥ threshold)')}</span>
              </label>
              <label className="flex items-center gap-2 p-1.5 rounded-lg border border-[var(--border)] cursor-pointer">
                <input
                  type="radio"
                  name="cache_policy"
                  checked={config.cache_policy === 'conservative'}
                  onChange={() => setCachePolicy('conservative')}
                  className="accent-[var(--primary)]"
                />
                <span>{L('保守模式（热缓存内不降档）', 'Conservative (never downgrade inside a warm cache)')}</span>
              </label>
              {config.cache_policy === 'economic' && (
                <div className="pt-1 space-y-1">
                  <div className="flex justify-between text-[var(--muted-foreground)]">
                    <span>{L('最小净省阈值', 'Minimum net saving')}</span>
                    <span className="font-mono text-[var(--foreground)]">
                      {Math.round(config.cache_margin * 100)}%
                    </span>
                  </div>
                  <input
                    type="range"
                    min={0}
                    max={50}
                    step={5}
                    value={Math.round(config.cache_margin * 100)}
                    onChange={(e) => setCacheMargin(Number(e.target.value) / 100)}
                    className="w-full accent-[var(--primary)]"
                  />
                </div>
              )}
            </div>
          </div>
        </div>

        {/* Multi-turn Intent Head Thresholds (pure threshold tuning, zero hardcoded phrase rules) */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3.5 space-y-2.5 text-xs">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <span className="font-semibold">{L('多轮意图判定阈值（BERT-60）', 'Multi-turn intent thresholds (BERT-60)')}</span>
              <span className="ml-2 text-[11px] text-[var(--muted-foreground)]">
                {L('纯概率阈值调控，无硬编码词表', 'pure probability thresholds — no hard-coded phrase lists')}
              </span>
            </div>
            <div className="flex items-center gap-1.5">
              <button
                onClick={() => setIntentThresholds(0.06, 0.85)}
                className="px-2 py-0.5 rounded-md border border-[var(--border)] surface-subtle hover:border-[var(--foreground)] cursor-pointer text-[11px]"
              >
                {L('推荐平衡 (6% / 85%)', 'Recommended (6% / 85%)')}
              </button>
              <button
                onClick={() => setIntentThresholds(0.01, 0.25)}
                className="px-2 py-0.5 rounded-md border border-[var(--border)] surface-subtle hover:border-[var(--foreground)] cursor-pointer text-[11px]"
              >
                {L('OpenSquilla 原生 (1% / 25%)', 'OpenSquilla native (1% / 25%)')}
              </button>
            </div>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div className="space-y-1">
              <div className="flex justify-between">
                <span className="text-[var(--muted-foreground)]">{L('切新任务阈值 (p_new)', 'New-task threshold (p_new)')}</span>
                <span className="font-mono font-medium">
                  {Math.round((config.intent_new_task_threshold ?? 0.06) * 100)}%
                </span>
              </div>
              <input
                type="range"
                min={1}
                max={40}
                step={1}
                value={Math.round((config.intent_new_task_threshold ?? 0.06) * 100)}
                onChange={(e) =>
                  setIntentThresholds(
                    Number(e.target.value) / 100,
                    config.intent_redo_threshold ?? 0.85,
                  )
                }
                className="w-full accent-[var(--primary)]"
              />
              <div className="text-[11px] text-[var(--muted-foreground)]">
                {L('p_new ≥ 阈值才切新任务重算档位，调高可防短回复（如 "python"）误降档', 'A new task (and fresh tier) is only chosen when p_new ≥ threshold; raise it to stop short replies like "python" from downgrading')}
              </div>
            </div>
            <div className="space-y-1">
              <div className="flex justify-between">
                <span className="text-[var(--muted-foreground)]">{L('纠错升档阈值 (p_redo)', 'Redo-upgrade threshold (p_redo)')}</span>
                <span className="font-mono font-medium">
                  {Math.round((config.intent_redo_threshold ?? 0.85) * 100)}%
                </span>
              </div>
              <input
                type="range"
                min={25}
                max={95}
                step={5}
                value={Math.round((config.intent_redo_threshold ?? 0.85) * 100)}
                onChange={(e) =>
                  setIntentThresholds(
                    config.intent_new_task_threshold ?? 0.06,
                    Number(e.target.value) / 100,
                  )
                }
                className="w-full accent-[var(--primary)]"
              />
              <div className="text-[11px] text-[var(--muted-foreground)]">
                {L('p_redo ≥ 阈值才触发 +1 档纠错升级，调高可防故障现象描述误升档', 'A +1 tier correction upgrade only triggers when p_redo ≥ threshold; raise it to stop bug descriptions from upgrading')}
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* Right: ONNX Model Manager + Real Backend Playground */}
      <div className="lg:col-span-5 space-y-3">
        {/* OpenSquilla Dual-Head Engine Card */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3.5 space-y-2.5 text-xs">
          <div className="flex items-center justify-between gap-2">
            <div>
              <div className="font-semibold">{L('OpenSquilla 端侧双头路由引擎', 'OpenSquilla on-device dual-head engine')}</div>
              <div className="text-[11px] font-mono text-[var(--muted-foreground)]">
                router-bert60-int8-intent-lightgbm-tier-v1 · {L('纯 Rust 零 Python 依赖', 'pure Rust, no Python')}
              </div>
            </div>
            <span
              className={`px-1.5 py-0.5 rounded-full font-mono shrink-0 ${
                models?.all_ready ? 'chip-success' : 'chip-neutral'
              }`}
            >
              {models?.active_engine || 'heuristic'}
            </span>
          </div>

          <div className="space-y-1.5">
            {(models?.assets || []).map((a) => (
              <div
                key={a.id}
                className="flex items-center justify-between gap-2 py-1 border-b border-[var(--card-border)] last:border-b-0"
              >
                <div className="min-w-0">
                  <div className="truncate font-medium">{a.label}</div>
                  <div className="text-[var(--muted-foreground)] font-mono truncate">
                    {a.license} · {(a.size_bytes / (1024 * 1024)).toFixed(1)} MB
                  </div>
                </div>
                <span
                  className={`px-1.5 py-0.5 rounded-full shrink-0 ${
                    a.ready ? 'chip-success' : 'chip-warning'
                  }`}
                >
                  {a.ready ? L('就绪', 'Ready') : L('未同步', 'Not synced')}
                </span>
              </div>
            ))}
          </div>

          {isDlActive && models && (
            <div className="space-y-1 pt-1">
              <div className="flex justify-between text-[var(--muted-foreground)]">
                <span className="truncate">{models.download.current_asset || L('同步中...', 'Syncing...')}</span>
                <span className="font-mono">{models.download.progress_pct.toFixed(1)}%</span>
              </div>
              <div className="w-full h-1.5 rounded-full surface-subtle overflow-hidden">
                <div
                  className="h-full rounded-full bg-[var(--chart-1)] transition-all"
                  style={{ width: `${Math.min(100, models.download.progress_pct)}%` }}
                />
              </div>
            </div>
          )}

          {models?.download.state === 'error' && models.download.error && (
            <div className="text-[var(--danger)] bg-[color-mix(in_srgb,var(--danger)_10%,transparent)] rounded-md p-2">
              {models.download.error}
            </div>
          )}

          <div className="flex flex-wrap items-center justify-end gap-2 pt-1">
            <button
              onClick={handleDownloadModels}
              disabled={downloading || isDlActive}
              className="h-7 px-2.5 rounded-md bg-[var(--primary)] text-[var(--primary-foreground)] font-medium inline-flex items-center gap-1 hover:opacity-90 disabled:opacity-50 cursor-pointer"
            >
              <Download className="w-3.5 h-3.5" />
              <span>
                {isDlActive
                  ? L('同步中...', 'Syncing...')
                  : models?.all_ready
                    ? L('校验权重完整性', 'Verify weights')
                    : L('一键同步权重', 'Sync weights')}
              </span>
            </button>
            <button
              onClick={handleReloadModels}
              title={L('热重载本地模型', 'Hot-reload local models')}
              className="h-7 px-2 rounded-md border border-[var(--border)] hover:bg-[var(--secondary)] inline-flex items-center justify-center cursor-pointer"
            >
              <RefreshCw className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {/* Live Backend Playground */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3.5 space-y-2.5 text-xs">
          <div className="flex items-center justify-between">
            <span className="font-semibold inline-flex items-center gap-1.5">
              <Play className="w-3.5 h-3.5" />
              {L('交互式路由试跑台（直连后端引擎）', 'Routing playground (live backend engine)')}
            </span>
            {pgLoading && <span className="text-[var(--muted-foreground)] font-mono">{L('计算中...', 'Computing...')}</span>}
          </div>

          <div className="flex flex-wrap gap-1.5">
            {quickPrompts().map((qp) => (
              <button
                key={qp.label}
                onClick={() => applyPreset(qp)}
                className="px-2 py-1 rounded-md border border-[var(--border)] surface-subtle hover:border-[var(--foreground)] cursor-pointer"
              >
                {qp.label}
              </button>
            ))}
          </div>

          <textarea
            rows={2}
            value={pgQuery}
            onChange={(e) => setPgQuery(e.target.value)}
            placeholder={L('输入本轮测试 Query（支持粘贴原始 WorkBuddy/Claude XML，自动清洗）...', 'Enter a test query for this turn (raw WorkBuddy/Claude XML is cleaned automatically)...')}
            className="w-full text-xs bg-[var(--background)] border border-[var(--border)] rounded-lg p-2.5 focus:outline-none"
          />

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              <span className="text-[var(--muted-foreground)]">{L('会话状态:', 'Session:')}</span>
              <select
                value={pgPrev}
                onChange={(e) => setPgPrev(e.target.value)}
                className="h-6 bg-[var(--background)] border border-[var(--border)] rounded px-1.5 text-xs"
              >
                <option value="">{L('首轮（无上轮）', 'First turn (no previous)')}</option>
                <option value="C0">{L('多轮 · 上轮 C0', 'Multi-turn · previous C0')}</option>
                <option value="C1">{L('多轮 · 上轮 C1', 'Multi-turn · previous C1')}</option>
                <option value="C2">{L('多轮 · 上轮 C2', 'Multi-turn · previous C2')}</option>
                <option value="C3">{L('多轮 · 上轮 C3', 'Multi-turn · previous C3')}</option>
              </select>
            </div>
            {pgPrev && (
              <div className="flex items-center gap-2">
                <label className="inline-flex items-center gap-1 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={pgWarm}
                    onChange={(e) => setPgWarm(e.target.checked)}
                    className="accent-[var(--primary)]"
                  />
                  <span>{L('热缓存', 'Warm cache')}</span>
                </label>
                <input
                  type="range"
                  min={4}
                  max={100}
                  step={4}
                  value={pgCacheK}
                  onChange={(e) => setPgCacheK(Number(e.target.value))}
                  className="w-14 accent-[var(--primary)]"
                />
                <span className="font-mono text-[var(--muted-foreground)] w-7">{pgCacheK}K</span>
              </div>
            )}
          </div>

          {pgPrev && (
            <div className="rounded-lg border border-dashed border-[var(--border)] bg-[var(--background)]/60 p-2.5 space-y-2">
              <div className="text-[11px] text-[var(--muted-foreground)]">
                {L('多轮上下文（供 BERT-60 Intent Head 判定 ', 'Multi-turn context (for the BERT-60 intent head: ')}<code className="font-mono">continue / redo / new_task</code>{L('）', ')')}
              </div>
              <textarea
                rows={2}
                value={pgHistoryUser}
                onChange={(e) => setPgHistoryUser(e.target.value)}
                placeholder={L('上轮用户提问（每行一轮，最多取最近 4 轮）', 'Previous user messages (one per line, last 4 used)')}
                className="w-full text-[11px] bg-[var(--background)] border border-[var(--border)] rounded-md p-2 focus:outline-none"
              />
              <textarea
                rows={2}
                value={pgPrevAnswer}
                onChange={(e) => setPgPrevAnswer(e.target.value)}
                placeholder={L('上一轮助手回复（留空则按 [EMPTY] 处理）', 'Previous assistant reply (empty is treated as [EMPTY])')}
                className="w-full text-[11px] bg-[var(--background)] border border-[var(--border)] rounded-md p-2 focus:outline-none"
              />
            </div>
          )}

          {pgResp && (
            <div className="rounded-lg border border-[var(--border)] surface-subtle p-3 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[var(--muted-foreground)] font-mono">
                  {pgResp.verdict.engine} {pgResp.verdict.latency_ms.toFixed(1)}ms ·{' '}
                  {pgResp.verdict.intent} · {pgResp.verdict.thinking_mode}
                </span>
                <span className="flex items-center gap-1">
                  <span
                    className={`tier-${pgResp.verdict.raw_tier.toLowerCase()} font-mono font-semibold px-1.5 py-0.5 rounded`}
                  >
                    {pgResp.verdict.raw_tier}
                  </span>
                  {pgResp.cache_gate &&
                    pgResp.cache_gate.final_tier !== pgResp.verdict.raw_tier && (
                      <>
                        <span className="text-[var(--muted-foreground)]">→</span>
                        <span
                          className={`tier-${pgResp.cache_gate.final_tier.toLowerCase()} font-mono font-semibold px-1.5 py-0.5 rounded`}
                        >
                          {pgResp.cache_gate.final_tier}
                        </span>
                      </>
                    )}
                </span>
              </div>
              <div className="text-[var(--muted-foreground)]">{pgResp.verdict.reason}</div>
              {pgResp.cache_gate ? (
                <div className="pt-1.5 border-t border-[var(--card-border)] space-y-1">
                  <div className="flex items-center justify-between">
                    <span className="chip-smart px-1.5 py-0.5 rounded-full">
                      {pgResp.cache_gate.action}
                    </span>
                    <span className="font-mono text-[var(--muted-foreground)]">
                      {L('留守', 'Stay')} {pgResp.cache_gate.cost_stay.toFixed(2)} {L('vs 切换', 'vs switch')}{' '}
                      {pgResp.cache_gate.cost_switch.toFixed(2)}
                    </span>
                  </div>
                  <div className="text-[var(--muted-foreground)]">{pgResp.cache_gate.reason}</div>
                  <div className="font-semibold">
                    {L('最终落位：', 'Final pick: ')}{pgResp.cache_gate.selected_plan.name} (
                    <code className="font-normal">
                      {pgResp.cache_gate.selected_plan.model_id}
                    </code>
                    )
                  </div>
                </div>
              ) : (
                pgResp.warning && (
                  <div className="pt-1.5 border-t border-[var(--card-border)] text-[var(--warning)]">
                    {pgResp.warning}
                  </div>
                )
              )}
            </div>
          )}
        </div>
      </div>
      </div>
    </div>
  );
}
