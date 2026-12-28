import { useMemo, useState } from 'react';
import { AgentLogo } from './AgentLogo';
import { L } from '../i18n';
import type { XrayLog } from '../types';

interface Props {
  logs: XrayLog[];
  sseConnected: boolean;
  onFeedback: (id: string, fb: string) => Promise<void>;
  scopedAgent?: {
    id: string;
    displayName: string;
  };
}

function actionMeta(): Record<string, { label: string; chip: string }> {
  return {
    first_turn: { label: L('会话首轮路由', 'First turn of session'), chip: 'chip-neutral' },
    tool_loop_sticky: { label: L('Tool Loop 粘性留守', 'Tool loop stays sticky'), chip: 'chip-neutral' },
    explicit_override: { label: L('显式标签强制切换', 'Explicit tag override'), chip: 'chip-smart' },
    policy_off_switch: { label: L('纯语义切换 (门控关闭)', 'Pure semantic switch (gate off)'), chip: 'chip-success' },
    cache_stay_conservative: { label: L('Cache 拦截 (保守)', 'Cache hold (conservative)'), chip: 'chip-warning' },
    cache_stay_economic: { label: L('Cache 拦截 (经济)', 'Cache hold (economic)'), chip: 'chip-warning' },
    upgrade_allow: { label: L('升档放行 · 质量优先', 'Upgrade allowed · quality first'), chip: 'chip-smart' },
    upgrade_break_cache: { label: L('升档放行 · 清洗历史', 'Upgrade allowed · history sanitized'), chip: 'chip-smart' },
    cold_switch: { label: L('缓存已冷 · 直接路由', 'Cache cold · route directly'), chip: 'chip-success' },
    cold_cache_switch: { label: L('缓存已冷 · 直接路由', 'Cache cold · route directly'), chip: 'chip-success' },
    economic_downgrade: { label: L('经济放行降档', 'Economic downgrade allowed'), chip: 'chip-success' },
    economic_downgrade_switch: { label: L('经济放行降档', 'Economic downgrade allowed'), chip: 'chip-success' },
    same_tier_reuse: { label: L('同档复用缓存', 'Same tier reuses cache'), chip: 'chip-neutral' },
    rejected_body_too_large: { label: L('网关拒绝 · 请求体超限', 'Rejected by gateway · body too large'), chip: 'chip-danger' },
  };
}

function feedbackOptions(): Array<{ value: string; label: string }> {
  return [
    { value: 'too_low', label: L('判低了', 'Too low') },
    { value: 'ok', label: L('准确', 'Right') },
    { value: 'too_high', label: L('判高了', 'Too high') },
  ];
}

const CNY_PER_USD = 7.25;

function formatTime(ts: number): string {
  const d = new Date(ts * 1000);
  return d.toTimeString().slice(0, 8);
}

function formatUsd(usd: number, estimated?: boolean): string {
  const prefix = estimated ? '~' : '';
  if (!Number.isFinite(usd) || usd <= 0) return '$0.0000';
  if (usd < 0.01) return `${prefix}$${usd.toFixed(4)}`;
  if (usd < 1) return `${prefix}$${usd.toFixed(3)}`;
  return `${prefix}$${usd.toFixed(2)}`;
}

function formatCny(usd: number): string {
  const cny = usd * CNY_PER_USD;
  if (!Number.isFinite(cny) || cny <= 0) return '¥0.00';
  if (cny < 0.01) return `¥${cny.toFixed(4)}`;
  if (cny < 1) return `¥${cny.toFixed(3)}`;
  return `¥${cny.toFixed(2)}`;
}

function formatTok(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(Math.round(n));
}

function compactThinkingChip(
  inbound?: string | null,
  outbound?: string | null,
): { label: string; tone: string; title: string } | null {
  if (!inbound && !outbound) return null;
  const extractEffort = (s?: string | null) => {
    if (!s) return null;
    const m = s.match(/(?:reasoning_effort|output_config\.effort|reasoning\.effort)=([a-z]+)/i);
    return m ? m[1].toLowerCase() : null;
  };
  const isDisabled = (s?: string | null) =>
    Boolean(s && /(?:thinking=disabled|enable_thinking=false)/i.test(s));

  const inEff = extractEffort(inbound);
  const outEff = extractEffort(outbound);
  const inOff = isDisabled(inbound);
  const outOff = isDisabled(outbound);
  const title = L(
    `客户端请求: ${inbound || '未指定'} → 实际发往上游: ${outbound || '未发送（上游默认/不支持）'}`,
    `Client request: ${inbound || 'unspecified'} → sent upstream: ${outbound || 'not sent (upstream default / unsupported)'}`,
  );

  if (inOff || outOff) {
    return { label: L('思考 关', 'thinking off'), tone: 'chip-neutral', title };
  }
  if (outEff) {
    return {
      label:
        inEff && inEff !== outEff
          ? L(`思考 ${inEff}→${outEff}`, `thinking ${inEff}→${outEff}`)
          : L(`思考 ${outEff}`, `thinking ${outEff}`),
      tone: 'chip-smart',
      title,
    };
  }
  if (outbound && /(?:thinking=enabled|enable_thinking=true)/i.test(outbound)) {
    return {
      label: inEff
        ? L(`思考 开（忽略 ${inEff}）`, `thinking on (ignoring ${inEff})`)
        : L('思考 开', 'thinking on'),
      tone: 'chip-neutral',
      title,
    };
  }
  if (inEff) {
    return { label: L(`思考 ${inEff}→略过`, `thinking ${inEff}→dropped`), tone: 'chip-warning', title };
  }
  return { label: L('思考 开', 'thinking on'), tone: 'chip-neutral', title };
}

function tierBadge(tier: string) {
  const lower = tier.toLowerCase();
  if (!['c0', 'c1', 'c2', 'c3'].includes(lower)) {
    return (
      <span className="chip-neutral font-mono text-xs font-semibold px-1.5 py-0.5 rounded">
        {tier}
      </span>
    );
  }
  return (
    <span className={`tier-${lower} font-mono text-xs font-semibold px-1.5 py-0.5 rounded`}>
      {tier}
    </span>
  );
}

export function XrayPage({ logs, sseConnected, onFeedback, scopedAgent }: Props) {
  const [filter, setFilter] = useState('all');
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const scopedLogs = useMemo(() => {
    if (!scopedAgent) return logs;
    return logs.filter((l) => l.agent_id === scopedAgent.id);
  }, [logs, scopedAgent]);

  const stats = useMemo(() => {
    const total = scopedLogs.length;
    const fast = scopedLogs.filter((l) => l.engine === 'fast_path').length;
    const stayed = scopedLogs.filter((l) => l.cache_action.startsWith('cache_stay')).length;
    const tierCounts = { C0: 0, C1: 0, C2: 0, C3: 0 };
    for (const l of scopedLogs) {
      if (l.final_tier in tierCounts) {
        tierCounts[l.final_tier as keyof typeof tierCounts] += 1;
      }
    }
    const tierTotal = Math.max(
      1,
      tierCounts.C0 + tierCounts.C1 + tierCounts.C2 + tierCounts.C3,
    );
    const pcts = {
      C0: Math.round((tierCounts.C0 / tierTotal) * 100),
      C1: Math.round((tierCounts.C1 / tierTotal) * 100),
      C2: Math.round((tierCounts.C2 / tierTotal) * 100),
      C3: Math.round((tierCounts.C3 / tierTotal) * 100),
    };
    const totalCostUsd = scopedLogs.reduce((acc, l) => acc + (l.cost_usd || 0), 0);
    const totalBaselineUsd = scopedLogs.reduce(
      (acc, l) => acc + (l.baseline_cost_usd || l.cost_usd || 0),
      0,
    );
    const totalSavedUsd = Math.max(0, totalBaselineUsd - totalCostUsd);
    const savedPct =
      totalBaselineUsd > 0 ? Math.round((totalSavedUsd / totalBaselineUsd) * 100) : 0;

    // Normalize per-turn total input (OpenAI includes cached_tokens in input_tokens; Anthropic excludes it)
    const turnTotalInput = (l: XrayLog) => {
      const inp = l.input_tokens || 0;
      const cached = l.cached_tokens || 0;
      return cached > inp ? inp + cached : inp;
    };

    const totalInputTokens = scopedLogs.reduce((acc, l) => acc + turnTotalInput(l), 0);
    const totalCachedTokens = scopedLogs.reduce((acc, l) => acc + (l.cached_tokens || 0), 0);
    const totalOutputTokens = scopedLogs.reduce((acc, l) => acc + (l.output_tokens || 0), 0);
    const cachedInputSharePct =
      totalInputTokens > 0
        ? Math.min(100, Math.round((totalCachedTokens / totalInputTokens) * 100))
        : 0;

    // Effective cache hit rate = real cached_tokens / expected cacheable prefix tokens
    // Excludes cold first turns, <1024-token prompts, expired (>300s) gaps, and estimated usage logs.
    const CACHE_MIN_PREFIX = 1024;
    const CACHE_TTL_SEC = 300;
    const chrono = [...scopedLogs].reverse().sort((a, b) => a.ts - b.ts);
    const lastBySession = new Map<string, { ts: number; ctxTokens: number }>();
    let cacheableHits = 0;
    let cacheableDenom = 0;
    for (const l of chrono) {
      const inp = turnTotalInput(l);
      if (l.usage_estimated || inp <= 0) continue;
      const sk = l.session_key || `${l.agent_id}:default`;
      const prev = lastBySession.get(sk);
      const cached = l.cached_tokens || 0;
      if (prev && l.ts - prev.ts <= CACHE_TTL_SEC && prev.ctxTokens >= CACHE_MIN_PREFIX) {
        const expectedCacheable = Math.max(Math.min(inp, prev.ctxTokens), cached);
        cacheableDenom += expectedCacheable;
        cacheableHits += cached;
      }
      lastBySession.set(sk, { ts: l.ts, ctxTokens: inp + (l.output_tokens || 0) });
    }
    const effectiveCacheHitPct =
      cacheableDenom > 0
        ? Math.min(100, Math.round((cacheableHits / cacheableDenom) * 100))
        : null;

    const c01Share = total > 0 ? Math.round(((tierCounts.C0 + tierCounts.C1) / tierTotal) * 100) : 0;
    return {
      total,
      fastPct: total > 0 ? Math.round((fast / total) * 100) : 0,
      stayed,
      effectiveCacheHitPct,
      cacheableHits,
      cacheableDenom,
      cachedInputSharePct,
      pcts,
      c01Share,
      totalCostUsd,
      totalBaselineUsd,
      totalSavedUsd,
      savedPct,
      totalInputTokens,
      totalCachedTokens,
      totalOutputTokens,
    };
  }, [scopedLogs]);

  const filtered = useMemo(() => {
    return scopedLogs.filter((l) => {
      if (filter === 'all') return true;
      if (filter === 'cache_stay') return l.cache_action.startsWith('cache_stay');
      if (filter === 'shadow') return l.shadow;
      return l.agent_id === filter;
    });
  }, [scopedLogs, filter]);

  const filterOptions = scopedAgent
    ? [
        ['all', L('全部', 'All')],
        ['cache_stay', L('Cache 拦截', 'Cache hold')],
        ['shadow', L('影子', 'Shadow')],
      ]
    : [
        ['all', L('全部', 'All')],
        ['antigravity', 'Antigravity'],
        ['claude-code', 'Claude Code CLI'],
        ['claude-desktop', 'Claude Desktop'],
        ['codex', 'Codex'],
        ['dsh', 'dsh'],
        ['opencode', 'OpenCode'],
        ['zcode', 'ZCode'],
        ['workbuddy', 'WorkBuddy'],
        ['cache_stay', L('Cache 拦截', 'Cache hold')],
        ['shadow', L('影子', 'Shadow')],
      ];

  const current =
    filtered.find((l) => l.id === selectedId) || filtered[0] || null;

  return (
    <div className="space-y-4">
      {/* KPI Cards */}
      <div className="grid grid-cols-2 md:grid-cols-3 xl:grid-cols-5 gap-3">
        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3">
          <div className="flex items-center justify-between text-xs text-[var(--muted-foreground)]">
            <span>{L('累计路由记录', 'Routing decisions')}</span>
            <span className="inline-flex items-center gap-1 font-mono">
              <span
                className={`w-1.5 h-1.5 rounded-full ${
                  sseConnected ? 'bg-[var(--success)]' : 'bg-[var(--warning)]'
                }`}
              />
              {sseConnected ? L('SSE 实时', 'SSE live') : L('重连中', 'Reconnecting')}
            </span>
          </div>
          <div className="mt-1 flex items-baseline justify-between">
            <span className="text-lg font-semibold font-mono">{stats.total}</span>
            <span className="text-xs text-[var(--muted-foreground)]">
              {L('快路径', 'Fast path')} {stats.fastPct}%
            </span>
          </div>
        </div>

        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3">
          <div className="flex items-center justify-between text-xs text-[var(--muted-foreground)]">
            <span>{L('累计花费', 'Total spend')}</span>
            <span className="font-mono">≈ {formatCny(stats.totalCostUsd)}</span>
          </div>
          <div className="mt-1 flex items-baseline justify-between gap-2">
            <span className="text-lg font-semibold font-mono text-[var(--foreground)]">
              {formatUsd(stats.totalCostUsd)}
            </span>
            <span
              className={`text-xs font-mono ${
                stats.totalSavedUsd > 0 ? 'text-[var(--success)]' : 'text-[var(--muted-foreground)]'
              }`}
            >
              {stats.totalSavedUsd > 0
                ? L(`省 ${formatUsd(stats.totalSavedUsd)} (-${stats.savedPct}%)`, `saved ${formatUsd(stats.totalSavedUsd)} (-${stats.savedPct}%)`)
                : L('按实价计费', 'at actual cost')}
            </span>
          </div>
        </div>

        <div
          className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3"
          title={
            stats.cacheableDenom > 0
              ? L(
                  `真实缓存命中 ${formatTok(stats.cacheableHits)} / 应命中历史前缀 ${formatTok(stats.cacheableDenom)} tok（已排除首轮冷启动、短上下文与估算记录）`,
                  `Real cache hits ${formatTok(stats.cacheableHits)} / cacheable history prefix ${formatTok(stats.cacheableDenom)} tok (cold first turns, short contexts and estimated logs excluded)`,
                )
              : L(
                  '暂无可缓存续轮（需同会话 5 分钟内且上轮上下文 ≥ 1024 tok 并有真实 usage 回报）',
                  'No cacheable follow-up turns yet (same session within 5 min, previous context ≥ 1024 tok and real usage reported)',
                )
          }
        >
          <div className="flex items-center justify-between text-xs text-[var(--muted-foreground)]">
            <span>{L('Cache 有效命中', 'Effective cache hit')}</span>
            {stats.cacheableDenom > 0 && (
              <span className="font-mono text-[11px]">
                {formatTok(stats.cacheableHits)}/{formatTok(stats.cacheableDenom)}
              </span>
            )}
          </div>
          <div className="mt-1 flex items-baseline justify-between">
            <span className="text-lg font-semibold font-mono text-[var(--success)]">
              {stats.effectiveCacheHitPct !== null ? `${stats.effectiveCacheHitPct}%` : '—'}
            </span>
            <span className="text-xs text-[var(--muted-foreground)]">
              {L(`拦截留守 ${stats.stayed} 次`, `held by cache ${stats.stayed}×`)}
            </span>
          </div>
        </div>

        <div
          className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3"
          title={L(
            `总输入 ${stats.totalInputTokens.toLocaleString()} · 缓存输入 ${stats.totalCachedTokens.toLocaleString()} (${stats.cachedInputSharePct}%) · 输出 ${stats.totalOutputTokens.toLocaleString()}`,
            `Input ${stats.totalInputTokens.toLocaleString()} · cached input ${stats.totalCachedTokens.toLocaleString()} (${stats.cachedInputSharePct}%) · output ${stats.totalOutputTokens.toLocaleString()}`,
          )}
        >
          <div className="flex items-center justify-between text-xs text-[var(--muted-foreground)]">
            <span>{L('Token 用量', 'Token usage')}</span>
            <span className="font-mono text-[11px]">{L('缓存占比', 'Cached')} {stats.cachedInputSharePct}%</span>
          </div>
          <div className="mt-1.5 grid grid-cols-3 gap-1.5 font-mono">
            <div className="min-w-0">
              <div className="text-[10px] text-[var(--muted-foreground)]">{L('总输入', 'Input')}</div>
              <div className="text-xs font-semibold truncate">
                {formatTok(stats.totalInputTokens)}
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-[10px] text-[var(--muted-foreground)]">{L('缓存输入', 'Cached')}</div>
              <div className="text-xs font-semibold text-[var(--success)] truncate">
                {formatTok(stats.totalCachedTokens)}
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-[10px] text-[var(--muted-foreground)]">{L('输出', 'Output')}</div>
              <div className="text-xs font-semibold truncate">
                {formatTok(stats.totalOutputTokens)}
              </div>
            </div>
          </div>
        </div>

        <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] p-3 space-y-1.5">
          <div className="flex justify-between text-xs text-[var(--muted-foreground)]">
            <span>{L('C0–C3 分布 · 轻档', 'C0–C3 split · light tiers')} {stats.c01Share}%</span>
            <span className="font-mono">
              {stats.pcts.C0}/{stats.pcts.C1}/{stats.pcts.C2}/{stats.pcts.C3}%
            </span>
          </div>
          <div className="h-2 rounded-full overflow-hidden flex gap-0.5 surface-subtle">
            <div className="bar-c0 h-full" style={{ width: `${stats.pcts.C0}%` }} />
            <div className="bar-c1 h-full" style={{ width: `${stats.pcts.C1}%` }} />
            <div className="bar-c2 h-full" style={{ width: `${stats.pcts.C2}%` }} />
            <div className="bar-c3 h-full" style={{ width: `${stats.pcts.C3}%` }} />
          </div>
        </div>
      </div>

      {/* Stream + Inspector Split */}
      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-start">
        <div className="lg:col-span-7 rounded-xl border border-[var(--border)] bg-[var(--card)] overflow-hidden">
          <div className="px-3.5 py-2.5 border-b border-[var(--card-border)] flex flex-wrap items-center justify-between gap-2">
            <div className="inline-flex p-0.5 rounded-lg surface-subtle flex-wrap">
              {filterOptions.map(([k, label]) => {
                const isAgentFilter =
                  k === 'antigravity' ||
                  k === 'claude-code' ||
                  k === 'claude-desktop' ||
                  k === 'codex' ||
                  k === 'dsh' ||
                  k === 'opencode' ||
                  k === 'zcode' ||
                  k === 'workbuddy';
                return (
                  <button
                    key={k}
                    onClick={() => setFilter(k)}
                    className={`h-7 px-2.5 rounded-md text-xs transition-colors cursor-pointer inline-flex items-center gap-1.5 ${
                      filter === k
                        ? 'seg-active font-semibold text-[var(--foreground)]'
                        : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                    }`}
                  >
                    {isAgentFilter && <AgentLogo agentId={k} size={14} />}
                    <span>{label}</span>
                  </button>
                );
              })}
            </div>
            <span className="text-xs text-[var(--muted-foreground)]">{L('点选查看决策链', 'Click a row to inspect')}</span>
          </div>

          {filtered.length === 0 ? (
            <div className="p-8 text-center text-xs text-[var(--muted-foreground)]">
              {scopedAgent
                ? L(
                    `暂无 ${scopedAgent.displayName} 的路由决策日志。在 ${scopedAgent.displayName} 中发起对话后，实时记录将通过 SSE 自动推入此处。`,
                    `No routing decisions for ${scopedAgent.displayName} yet. Start a conversation there and live records will stream in over SSE.`,
                  )
                : L(
                    '暂无路由决策日志。接入任意 Agent 或通过本地网关发起请求后，实时记录将通过 SSE 自动推入此处。',
                    'No routing decisions yet. Bind an agent or send a request through the local gateway and live records will stream in over SSE.',
                  )}
            </div>
          ) : (
            <div className="divide-y divide-[var(--card-border)] max-h-[540px] overflow-y-auto">
              {filtered.map((l) => {
                const act = actionMeta()[l.cache_action] || {
                  label: l.cache_action,
                  chip: 'chip-neutral',
                };
                const isSel = current?.id === l.id;
                return (
                  <div
                    key={l.id}
                    onClick={() => setSelectedId(l.id)}
                    className={`px-3.5 py-2.5 cursor-pointer transition-colors space-y-1 ${
                      isSel
                        ? 'surface-selected'
                        : 'hover:bg-[color-mix(in_srgb,var(--foreground)_3%,transparent)]'
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2 text-xs">
                      <div className="flex items-center gap-2 min-w-0">
                        <span className="font-mono text-[var(--muted-foreground)]">
                          {formatTime(l.ts)}
                        </span>
                        <span className="inline-flex items-center gap-1.5 font-medium">
                          <AgentLogo agentId={l.agent_id} size={14} />
                          <span>{l.agent_id}</span>
                        </span>
                        <span className="text-[var(--muted-foreground)] font-mono">
                          {l.engine} {l.latency_ms.toFixed(1)}ms
                        </span>
                        {l.shadow && (
                          <span className="chip-warning px-1.5 py-0.5 rounded-full">{L('影子', 'Shadow')}</span>
                        )}
                      </div>
                      <div className="flex items-center gap-1 shrink-0">
                        {tierBadge(l.raw_tier)}
                        {l.raw_tier !== l.final_tier && (
                          <>
                            <span className="text-[var(--muted-foreground)]">→</span>
                            {tierBadge(l.final_tier)}
                          </>
                        )}
                      </div>
                    </div>
                    <div className="text-xs truncate">{l.query_excerpt || L('(空消息)', '(empty message)')}</div>
                    <div className="flex items-center justify-between gap-2 text-xs">
                      <div className="flex items-center gap-1.5 min-w-0 flex-wrap">
                        <span className={`${act.chip} px-1.5 py-0.5 rounded-full`}>
                          {act.label}
                        </span>
                        {(() => {
                          const chip = compactThinkingChip(l.inbound_thinking, l.outbound_thinking);
                          return chip ? (
                            <span
                              title={chip.title}
                              className={`${chip.tone} px-1.5 py-0.5 rounded-full font-mono text-[11px]`}
                            >
                              {chip.label}
                            </span>
                          ) : null;
                        })()}
                      </div>
                      <div className="flex items-center gap-2 font-mono text-[var(--muted-foreground)] min-w-0">
                        <span className="truncate">
                          {l.final_model} · {l.ttft_ms}ms
                        </span>
                        {(l.cost_usd || 0) > 0 && (
                          <span
                            title={L(
                              `约合 ${formatCny(l.cost_usd || 0)}${l.usage_estimated ? '（基于流式字符估算）' : '（上游精确账单）'}`,
                              `≈ ${formatCny(l.cost_usd || 0)}${l.usage_estimated ? ' (estimated from streamed characters)' : ' (upstream billing)'}`,
                            )}
                            className="text-[var(--foreground)] font-semibold shrink-0"
                          >
                            {formatUsd(l.cost_usd || 0, l.usage_estimated)}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {/* Right Detail Inspector */}
        <div className="lg:col-span-5 rounded-xl border border-[var(--border)] bg-[var(--card)] p-4 space-y-3.5 text-xs">
          {!current ? (
            <div className="py-10 text-center text-[var(--muted-foreground)]">
              {L('选择左侧一条决策记录查看完整推理与缓存成本对比', 'Pick a decision on the left to see the full reasoning and cache cost comparison')}
            </div>
          ) : (
            <>
              <div className="flex items-center justify-between border-b border-[var(--card-border)] pb-2.5">
                <div className="min-w-0">
                  <div className="text-[13px] font-semibold truncate">
                    {current.agent_id} · {L('决策详情', 'Decision detail')}
                  </div>
                  <div className="font-mono text-[var(--muted-foreground)] truncate">
                    {current.session_key} · {formatTime(current.ts)}
                  </div>
                </div>
                {tierBadge(current.final_tier)}
              </div>

              <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-2.5 leading-relaxed break-words">
                {current.query_excerpt || L('(空消息)', '(empty message)')}
              </div>

              <div className="grid grid-cols-2 gap-2 font-mono">
                <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-2">
                  <div className="text-[var(--muted-foreground)]">{L('引擎 / 耗时', 'Engine / latency')}</div>
                  <div className="mt-0.5 font-semibold">
                    {current.engine} · {current.latency_ms.toFixed(1)}ms
                  </div>
                </div>
                <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-2">
                  <div className="text-[var(--muted-foreground)]">{L('意图 / TTFT', 'Intent / TTFT')}</div>
                  <div className="mt-0.5 font-semibold">
                    {current.intent} · {current.ttft_ms}ms
                  </div>
                </div>
              </div>

              {(current.inbound_thinking || current.outbound_thinking) && (
                <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-3 space-y-1.5">
                  <div className="flex items-center justify-between">
                    <span className="font-medium">{L('思考强度与参数透视', 'Thinking effort & parameters')}</span>
                    {(() => {
                      const chip = compactThinkingChip(
                        current.inbound_thinking,
                        current.outbound_thinking,
                      );
                      return chip ? (
                        <span className={`${chip.tone} px-1.5 py-0.5 rounded-full font-mono text-[11px]`}>
                          {chip.label}
                        </span>
                      ) : null;
                    })()}
                  </div>
                  <div className="flex items-start justify-between gap-2 text-[11px]">
                    <span className="text-[var(--muted-foreground)] shrink-0">{L('客户端请求', 'Client request')}</span>
                    <code className="font-mono text-right text-[var(--foreground)] break-all">
                      {current.inbound_thinking || L('未指定（默认）', 'unspecified (default)')}
                    </code>
                  </div>
                  <div className="flex items-start justify-between gap-2 text-[11px]">
                    <span className="text-[var(--muted-foreground)] shrink-0">{L('实际发往上游', 'Sent upstream')}</span>
                    <code className="font-mono text-right text-[var(--foreground)] break-all">
                      {current.outbound_thinking ||
                        (current.inbound_thinking
                          ? L('未发送（目标模型不支持 effort / 已省略）', 'not sent (model does not support effort / omitted)')
                          : L('未指定（上游默认）', 'unspecified (upstream default)'))}
                    </code>
                  </div>
                </div>
              )}

              <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-3 space-y-1.5">
                <div className="flex items-center justify-between">
                  <span className="font-medium">{L('本轮花费与 Token 明细', 'Turn cost & token breakdown')}</span>
                  <span className="text-[11px] font-mono text-[var(--muted-foreground)]">
                    {current.usage_estimated
                      ? L('流式估算', 'stream estimate')
                      : current.input_tokens > 0 || current.output_tokens > 0
                        ? L('上游实测', 'upstream metered')
                        : L('流式进行中 / 无用量', 'streaming / no usage')}
                  </span>
                </div>
                <div className="flex items-baseline justify-between">
                  <span className="text-[var(--muted-foreground)]">{L('本轮实付', 'Charged this turn')}</span>
                  <span className="font-mono font-semibold text-[13px] text-[var(--foreground)]">
                    {formatUsd(current.cost_usd || 0, current.usage_estimated)}{' '}
                    <span className="text-xs font-normal text-[var(--muted-foreground)]">
                      (≈ {formatCny(current.cost_usd || 0)})
                    </span>
                  </span>
                </div>
                {(current.baseline_cost_usd || 0) > (current.cost_usd || 0) && (
                  <div className="flex items-center justify-between text-[var(--muted-foreground)]">
                    <span>{L('对比旗舰基线', 'vs flagship baseline')} ({formatUsd(current.baseline_cost_usd || 0)})</span>
                    <span className="font-mono font-medium text-[var(--success)]">
                      {L('省', 'saved')}{' '}
                      {formatUsd(
                        (current.baseline_cost_usd || 0) - (current.cost_usd || 0),
                      )}
                    </span>
                  </div>
                )}
                <div className="grid grid-cols-3 gap-1.5 pt-1 border-t border-[var(--card-border)] font-mono text-[11px] text-[var(--muted-foreground)]">
                  <div>
                    {L('输入', 'In')} <span className="text-[var(--foreground)]">{formatTok(current.input_tokens)}</span>
                  </div>
                  <div>
                    {L('缓存', 'Cache')} <span className="text-[var(--success)]">{formatTok(current.cached_tokens)}</span>
                  </div>
                  <div className="text-right">
                    {L('输出', 'Out')} <span className="text-[var(--foreground)]">{formatTok(current.output_tokens)}</span>
                  </div>
                </div>
              </div>

              <div className="rounded-lg surface-subtle border border-[var(--card-border)] p-3 space-y-1">
                <div className="flex justify-between font-medium">
                  <span>{L('Cache-Aware 成本评估', 'Cache-aware cost estimate')}</span>
                  <span className="font-mono text-[var(--muted-foreground)]">
                    {L('缓存', 'cached')} {(current.cached_tokens / 1000).toFixed(1)}K · {L('输入', 'in')} {current.input_tokens}
                  </span>
                </div>
                <div className="flex justify-between text-[var(--muted-foreground)]">
                  <span>{L('留守等效成本 (stay)', 'Equivalent cost if staying')}</span>
                  <span className="font-mono text-[var(--foreground)]">
                    {current.cost_stay.toFixed(2)}
                  </span>
                </div>
                <div className="flex justify-between text-[var(--muted-foreground)]">
                  <span>{L('切换重算成本 (switch)', 'Cost if switching')}</span>
                  <span className="font-mono text-[var(--foreground)]">
                    {current.cost_switch.toFixed(2)}
                  </span>
                </div>
                <div className="pt-1.5 border-t border-[var(--card-border)] text-[var(--muted-foreground)] leading-relaxed">
                  {current.reason}
                </div>
                <div className="font-semibold tone-smart-text">
                  {L('最终落位：', 'Final pick: ')}{current.final_plan_id} ({current.final_model})
                </div>
              </div>

              <div className="flex items-center justify-between pt-1">
                <span className="text-[var(--muted-foreground)]">{L('校准反馈', 'Calibration feedback')}</span>
                <div className="flex gap-1.5">
                  {feedbackOptions().map((opt) => (
                    <button
                      key={opt.value}
                      onClick={() => onFeedback(current.id, opt.value)}
                      className={`h-7 px-2.5 rounded-md border cursor-pointer ${
                        current.feedback === opt.value
                          ? 'border-[var(--primary)] text-[var(--primary)] font-semibold'
                          : 'border-[var(--border)] text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
