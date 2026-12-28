import type {
  AgentMutateResponse,
  AgentStatusView,
  CachePolicy,
  ModelsOverview,
  Plan,
  PlanThinkingCapabilities,
  PlaygroundResponse,
  RoutingConfig,
  RoutingMode,
  TokenRhythmAccountView,
  XrayLog,
} from './types';
import { L } from './i18n';

type TauriInternals = {
  invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
};

/** Invoke a Tauri command exposed by the desktop shell (no-op outside Tauri). */
export async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  if (!internals?.invoke) {
    throw new Error(L('仅桌面端可用', 'Only available in the desktop app'));
  }
  return internals.invoke(cmd, args ?? {}) as Promise<T>;
}

export const IS_TAURI =
  typeof window !== 'undefined' &&
  (window.location.protocol === 'tauri:' ||
    window.location.hostname === 'tauri.localhost' ||
    '__TAURI_INTERNALS__' in window);

const API_BASE = IS_TAURI ? 'http://127.0.0.1:3425' : '';

export async function openExternalUrl(url: string): Promise<void> {
  if (IS_TAURI) {
    await request<{ ok: boolean }>('/api/system/open-url', {
      method: 'POST',
      body: JSON.stringify({ url }),
    });
    return;
  }
  window.open(url, '_blank', 'noopener,noreferrer');
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const fullUrl = url.startsWith('/') ? `${API_BASE}${url}` : url;
  let resp: Response | null = null;
  let lastErr: unknown = null;
  // When running inside Tauri desktop app, retry briefly if the embedded gateway is still binding
  const maxAttempts = IS_TAURI && (!init?.method || init.method === 'GET') ? 6 : 1;
  for (let attempt = 0; attempt < maxAttempts; attempt++) {
    try {
      resp = await fetch(fullUrl, {
        headers: { 'Content-Type': 'application/json', ...(init?.headers || {}) },
        ...init,
      });
      break;
    } catch (e) {
      lastErr = e;
      if (attempt < maxAttempts - 1) {
        await new Promise((r) => setTimeout(r, 250));
      }
    }
  }
  if (!resp) {
    throw lastErr instanceof Error ? lastErr : new Error(L('无法连接本地网关 127.0.0.1:3425', 'Cannot reach the local gateway at 127.0.0.1:3425'));
  }
  const text = await resp.text();
  let data: unknown = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      if (!resp.ok) {
        throw new Error(text.slice(0, 240));
      }
      throw new Error(`Invalid JSON response: ${text.slice(0, 120)}`);
    }
  }
  if (!resp.ok) {
    const errObj = data as { error?: string } | null;
    throw new Error(errObj?.error || text.slice(0, 240) || `HTTP ${resp.status}`);
  }
  return data as T;
}

export const api = {
  getAgents: () => request<AgentStatusView[]>('/api/agents'),
  bindAgent: (id: string) =>
    request<AgentMutateResponse>(`/api/agents/${id}/bind`, { method: 'POST' }),
  unbindAgent: (id: string) =>
    request<AgentMutateResponse>(`/api/agents/${id}/unbind`, { method: 'POST' }),
  confirmManualBind: (id: string, stash_json?: string) =>
    request<{ ok: boolean }>(`/api/agents/${id}/confirm-bind`, {
      method: 'POST',
      body: JSON.stringify({ stash_json: stash_json || null }),
    }),
  confirmManualUnbind: (id: string) =>
    request<{ ok: boolean }>(`/api/agents/${id}/confirm-unbind`, { method: 'POST' }),
  setAgentOverride: (
    id: string,
    follow_global: boolean,
    override_plan_id: string | null,
    smart_routing: boolean | null = null,
  ) =>
    request<{ ok: boolean }>(`/api/agents/${id}/override`, {
      method: 'PUT',
      body: JSON.stringify({ follow_global, override_plan_id, smart_routing }),
    }),

  getPlans: () => request<Plan[]>('/api/plans'),
  createPlan: (plan: Plan) =>
    request<Plan>('/api/plans', { method: 'POST', body: JSON.stringify(plan) }),
  batchUpsertPlans: (payload: {
    plans: Plan[];
    remove_ids?: string[];
    sync_endpoint_credentials?: boolean;
    auto_assign_tiers?: boolean;
  }) =>
    request<{
      ok: boolean;
      saved_count: number;
      removed_count: number;
      plans: Plan[];
      routing_config: RoutingConfig;
    }>('/api/plans/batch', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  discoverProviderModels: (base_url: string, api_key: string) =>
    request<{
      ok: boolean;
      url: string;
      models: string[];
      model_capabilities?: Record<string, PlanThinkingCapabilities>;
    }>('/api/providers/models', {
      method: 'POST',
      body: JSON.stringify({ base_url, api_key }),
    }),
  getTokenRhythmAccount: () => request<TokenRhythmAccountView>('/api/tokenrhythm/account'),
  startTokenRhythmLogin: () =>
    request<TokenRhythmAccountView>('/api/tokenrhythm/account/login', { method: 'POST' }),
  cancelTokenRhythmLogin: () =>
    request<TokenRhythmAccountView>('/api/tokenrhythm/account/cancel', { method: 'POST' }),
  refreshTokenRhythmAccount: () =>
    request<TokenRhythmAccountView>('/api/tokenrhythm/account/refresh', { method: 'POST' }),
  logoutTokenRhythmAccount: () =>
    request<TokenRhythmAccountView>('/api/tokenrhythm/account/logout', { method: 'POST' }),
  updatePlan: (plan: Plan) =>
    request<Plan>(`/api/plans/${encodeURIComponent(plan.id)}`, {
      method: 'PUT',
      body: JSON.stringify(plan),
    }),
  deletePlan: (id: string) =>
    request<{ ok: boolean }>(`/api/plans/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  testPlan: (id: string) =>
    request<{ ok: boolean; latency_ms: number; thinking_caps?: PlanThinkingCapabilities }>(
      `/api/plans/${encodeURIComponent(id)}/test`,
      {
        method: 'POST',
      },
    ),
  probePlan: (id: string) =>
    request<{ ok: boolean; thinking_caps: PlanThinkingCapabilities }>(
      `/api/plans/${encodeURIComponent(id)}/probe`,
      {
        method: 'POST',
      },
    ),

  getRoutingConfig: () => request<RoutingConfig>('/api/routing/config'),
  saveRoutingConfig: (cfg: RoutingConfig) =>
    request<RoutingConfig>('/api/routing/config', {
      method: 'PUT',
      body: JSON.stringify(cfg),
    }),
  setMode: (active_mode: RoutingMode, pinned_plan_id: string | null, shadow_mode: boolean) =>
    request<{ ok: boolean }>('/api/mode', {
      method: 'PUT',
      body: JSON.stringify({ active_mode, pinned_plan_id, shadow_mode }),
    }),

  runPlayground: (payload: {
    query: string;
    prev_tier?: string;
    history_user?: string[];
    previous_answer?: string;
    warm_cache: boolean;
    cached_tokens: number;
    context_tokens?: number;
    has_images?: boolean;
    cache_policy?: CachePolicy;
    cache_margin?: number;
    intent_new_task_threshold?: number;
    intent_redo_threshold?: number;
  }) =>
    request<PlaygroundResponse>('/api/routing/playground', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),

  getModels: () => request<ModelsOverview>('/api/routing/models'),
  downloadModels: (mirror?: string) =>
    request<{ ok: boolean; overview: ModelsOverview }>('/api/routing/models/download', {
      method: 'POST',
      body: JSON.stringify({ mirror: mirror || null }),
    }),
  reloadModels: () =>
    request<{ ok: boolean; active_engine: string; overview: ModelsOverview }>(
      '/api/routing/models/reload',
      { method: 'POST' },
    ),

  getXrayLogs: (limit = 120) => request<XrayLog[]>(`/api/xray/logs?limit=${limit}`),
  submitFeedback: (id: string, feedback: string) =>
    request<{ ok: boolean }>(`/api/xray/${encodeURIComponent(id)}/feedback`, {
      method: 'POST',
      body: JSON.stringify({ feedback }),
    }),

  subscribeXray: (onLog: (log: XrayLog) => void, onStatus?: (connected: boolean) => void) => {
    const es = new EventSource(`${API_BASE}/api/xray/stream`);
    es.onopen = () => onStatus?.(true);
    es.onerror = () => onStatus?.(false);
    es.addEventListener('xray', (ev) => {
      try {
        const parsed = JSON.parse((ev as MessageEvent).data) as XrayLog;
        onLog(parsed);
      } catch {
        // ignore malformed chunk
      }
    });
    return () => es.close();
  },
};
