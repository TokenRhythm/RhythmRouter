import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  ArrowUpToLine,
  Check,
  ClipboardPaste,
  ExternalLink,
  GripVertical,
  Layers,
  LogOut,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  UserCheck,
  Wallet,
  Zap,
} from 'lucide-react';
import { api, IS_TAURI, openExternalUrl } from '../api';
import {
  formatProtocol,
  formatTtl,
  type Plan,
  type PlanKind,
  type PlanThinkingCapabilities,
  type ProtocolKind,
  type RoutingConfig,
  type ThinkingPolicy,
  type TokenRhythmAccountView,
} from '../types';

interface Props {
  config: RoutingConfig;
  plans: Plan[];
  addOpen: boolean;
  setAddOpen: (open: boolean) => void;
  onSaveConfig: (cfg: RoutingConfig) => Promise<void>;
  onSavePlan: (plan: Plan, isEdit: boolean) => Promise<void>;
  onBatchSavePlans: (payload: {
    plans: Plan[];
    remove_ids?: string[];
    sync_endpoint_credentials?: boolean;
    auto_assign_tiers?: boolean;
  }) => Promise<void>;
  onDeletePlan: (id: string) => Promise<void>;
  onTestPlan: (id: string) => Promise<void>;
  onNavigateStudio: () => void;
  onToast: (msg: string) => void;
}

interface PresetDef {
  key: string;
  label: string;
  name: string;
  vendor: string;
  category?: 'sponsor' | 'aggregator' | 'official' | 'custom';
  hiddenInPicker?: boolean;
  tagline?: string;
  protocol: ProtocolKind;
  base_url: string;
  model_id: string;
  kind: PlanKind;
  weight: number;
  cache_ttl_sec: number;
  suggested_models: string[];
  default_checked?: string[];
}

const TOKENRHYTHM_REGISTER_URL = 'https://tokenrhythm.studio/register';
const TOKENRHYTHM_KEYS_URL = 'https://tokenrhythm.studio/account/keys';
const MICU_WEBSITE_URL = 'https://www.micuapi.ai';

const PRESETS: PresetDef[] = [
  {
    key: 'tokenrhythm',
    label: 'TokenRhythm 基元律动 (OpenAI Chat 聚合)',
    name: 'TokenRhythm',
    vendor: 'TokenRhythm',
    category: 'sponsor',
    tagline: '官方赞助商 · 一把密钥直连 DeepSeek / Qwen / GLM / Kimi / MiniMax',
    protocol: 'openai_chat',
    base_url: 'https://tokenrhythm.studio/v1',
    model_id: 'deepseek-v4-pro-0813',
    kind: 'pay_as_you_go',
    weight: 0.25,
    cache_ttl_sec: 1800,
    suggested_models: [
      'qwen3.7-flash',
      'qwen3.8-flash',
      'deepseek-flash',
      'deepseek-v4-flash-0731',
      'deepseek-v4-pro-0813',
      'glm-5.3',
      'glm-5.3-flash',
      'glm-5.2',
      'kimi-k2.6',
      'kimi-k2.7-code',
      'minimax-m2.7',
      'qwen3.8-max',
      'seed-2.1-turbo',
      'seed-2.1-pro',
      'mimo-v2.5-pro',
      'longcat-2.0',
    ],
    default_checked: [
      'qwen3.7-flash',
      'deepseek-flash',
      'deepseek-v4-pro-0813',
      'glm-5.3',
    ],
  },
  {
    key: 'tokenrhythm-anthropic',
    label: 'TokenRhythm 基元律动 (Anthropic Messages 兼容)',
    name: 'TokenRhythm',
    vendor: 'TokenRhythm',
    category: 'sponsor',
    tagline: '官方赞助商 · Anthropic Messages 协议直连',
    protocol: 'anthropic',
    base_url: 'https://tokenrhythm.studio',
    model_id: 'deepseek-v4-pro-0813',
    kind: 'token_plan',
    weight: 0.3,
    cache_ttl_sec: 1800,
    suggested_models: [
      'deepseek-flash',
      'deepseek-v4-flash-0731',
      'deepseek-v4-pro-0813',
      'kimi-k2.6',
      'glm-5.2',
      'glm-5.1',
      'minimax-m2.7',
      'mimo-v2.5-pro',
    ],
    default_checked: [
      'deepseek-flash',
      'deepseek-v4-pro-0813',
      'kimi-k2.6',
      'glm-5.2',
    ],
  },
  {
    key: 'openrouter',
    label: 'OpenRouter 聚合网关 (OpenAI Chat)',
    name: 'OpenRouter',
    vendor: 'OpenRouter',
    category: 'aggregator',
    tagline: '国际多厂聚合网关',
    protocol: 'openai_chat',
    base_url: 'https://openrouter.ai/api/v1',
    model_id: 'anthropic/claude-sonnet-4',
    kind: 'pay_as_you_go',
    weight: 0.35,
    cache_ttl_sec: 300,
    suggested_models: [
      'google/gemini-2.5-flash',
      'deepseek/deepseek-chat-v3-0324',
      'anthropic/claude-sonnet-4',
      'anthropic/claude-opus-4',
    ],
  },
  {
    key: 'micu',
    label: 'MicuAPI 聚合站 (Anthropic Messages)',
    name: 'MicuAPI',
    vendor: 'Micu',
    category: 'aggregator',
    tagline: 'Claude / GPT / Gemini 多协议聚合',
    protocol: 'anthropic',
    base_url: 'https://www.micuapi.ai',
    model_id: 'claude-sonnet-5-5',
    kind: 'pay_as_you_go',
    weight: 0.45,
    cache_ttl_sec: 300,
    suggested_models: [
      'claude-haiku-4-5',
      'claude-sonnet-4-6',
      'claude-sonnet-5-5',
      'claude-fable-5-1',
      'claude-opus-4-6',
      'claude-opus-5-5',
    ],
    default_checked: ['claude-sonnet-5-5', 'claude-opus-5-5'],
  },
  {
    key: 'micu-openai',
    label: 'MicuAPI 聚合站 (OpenAI Chat)',
    name: 'MicuAPI',
    vendor: 'Micu',
    category: 'aggregator',
    hiddenInPicker: true,
    tagline: 'GPT / Gemini OpenAI 兼容聚合',
    protocol: 'openai_chat',
    base_url: 'https://www.micuapi.ai/v1',
    model_id: 'gpt-6.1-sol',
    kind: 'pay_as_you_go',
    weight: 0.4,
    cache_ttl_sec: 300,
    suggested_models: [
      'gpt-5.4-mini',
      'gpt-6.1-sol',
      'gemini-3.8-flash',
      'claude-sonnet-5-5',
      'claude-opus-5-5',
    ],
    default_checked: ['gpt-6.1-sol', 'gemini-3.8-flash'],
  },
  {
    key: 'siliconflow',
    label: 'SiliconFlow 硅基流动 (OpenAI Chat)',
    name: 'SiliconFlow',
    vendor: 'SiliconFlow',
    category: 'aggregator',
    tagline: '国内开源模型云聚合',
    protocol: 'openai_chat',
    base_url: 'https://api.siliconflow.cn/v1',
    model_id: 'deepseek-ai/DeepSeek-V3',
    kind: 'pay_as_you_go',
    weight: 0.2,
    cache_ttl_sec: 600,
    suggested_models: [
      'Qwen/Qwen3-8B',
      'Qwen/Qwen3-Coder-30B-A3B-Instruct',
      'deepseek-ai/DeepSeek-V3',
      'deepseek-ai/DeepSeek-R1',
    ],
  },
  {
    key: 'claude',
    label: 'Claude Max / Pro (Anthropic)',
    name: 'Claude',
    vendor: 'Anthropic',
    category: 'official',
    tagline: 'Anthropic 官方 API',
    protocol: 'anthropic',
    base_url: 'https://api.anthropic.com',
    model_id: 'claude-opus-4-6',
    kind: 'token_plan',
    weight: 1.0,
    cache_ttl_sec: 300,
    suggested_models: ['claude-haiku-4-5', 'claude-sonnet-4-6', 'claude-opus-4-6'],
  },
  {
    key: 'deepseek',
    label: 'DeepSeek 官方 API (OpenAI Chat)',
    name: 'DeepSeek',
    vendor: 'DeepSeek',
    category: 'official',
    tagline: 'DeepSeek 官方直连',
    protocol: 'openai_chat',
    base_url: 'https://api.deepseek.com/v1',
    model_id: 'deepseek-chat',
    kind: 'pay_as_you_go',
    weight: 0.25,
    cache_ttl_sec: 3600,
    suggested_models: ['deepseek-chat', 'deepseek-reasoner'],
  },
  {
    key: 'bailian',
    label: '阿里云百炼 Coding / DashScope (OpenAI)',
    name: '阿里云百炼',
    vendor: 'Bailian',
    category: 'official',
    tagline: 'DashScope / 通义千问',
    protocol: 'openai_chat',
    base_url: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
    model_id: 'qwen3-coder-plus',
    kind: 'token_plan',
    weight: 0.18,
    cache_ttl_sec: 1800,
    suggested_models: [
      'qwen-turbo-latest',
      'qwen-plus-latest',
      'qwen3-coder-plus',
      'qwen-max-latest',
    ],
  },
  {
    key: 'kimi',
    label: 'Kimi Code Plan (OpenAI Chat)',
    name: 'Kimi',
    vendor: 'Moonshot',
    category: 'official',
    tagline: '月之暗面 Moonshot 官方',
    protocol: 'openai_chat',
    base_url: 'https://api.moonshot.cn/v1',
    model_id: 'kimi-k2-turbo-preview',
    kind: 'token_plan',
    weight: 0.22,
    cache_ttl_sec: 1800,
    suggested_models: ['moonshot-v1-8k', 'kimi-k2-turbo-preview', 'kimi-thinking-preview'],
  },
  {
    key: 'glm',
    label: 'GLM Coding Plan (OpenAI Chat)',
    name: 'GLM',
    vendor: 'Zhipu',
    category: 'official',
    tagline: '智谱开放平台官方',
    protocol: 'openai_chat',
    base_url: 'https://open.bigmodel.cn/api/paas/v4',
    model_id: 'glm-4.7',
    kind: 'token_plan',
    weight: 0.14,
    cache_ttl_sec: 900,
    suggested_models: ['glm-4-flash', 'glm-4-air', 'glm-4.7', 'glm-z1-air'],
  },
  {
    key: 'volc',
    label: '火山方舟 Coding Plan (OpenAI)',
    name: '火山方舟',
    vendor: 'Volcengine',
    category: 'official',
    tagline: '字节火山引擎方舟',
    protocol: 'openai_chat',
    base_url: 'https://ark.cn-beijing.volces.com/api/v3',
    model_id: 'doubao-seed-code',
    kind: 'token_plan',
    weight: 0.16,
    cache_ttl_sec: 1800,
    suggested_models: ['doubao-1-5-lite-32k', 'doubao-seed-code', 'deepseek-v3-250324'],
  },
  {
    key: 'custom',
    label: '自定义 OpenAI / Anthropic 聚合站',
    name: 'Custom Hub',
    vendor: 'Custom',
    category: 'custom',
    tagline: '任意兼容端点 / 本地网关',
    protocol: 'openai_chat',
    base_url: 'https://api.openai.com/v1',
    model_id: 'gpt-4.1',
    kind: 'pay_as_you_go',
    weight: 0.4,
    cache_ttl_sec: 300,
    suggested_models: ['gpt-4.1-mini', 'gpt-4.1', 'o4-mini'],
  },
];

function normalizeBaseUrl(u: string): string {
  return u
    .trim()
    .replace(/\/+$/, '')
    .replace(/\/(chat\/completions|messages)$/i, '')
    .replace(/\/+$/, '')
    .toLowerCase();
}

function slugifyId(s: string): string {
  return (
    s
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 36) || 'model'
  );
}

function shortModelLabel(modelId: string): string {
  const parts = modelId.split('/');
  return parts[parts.length - 1] || modelId;
}

/** Infer sensible scarcity weight (C0..C3 cost tier) from model identifier when batch-adding */
function inferModelWeight(modelId: string, fallbackWeight: number): number {
  const m = modelId.toLowerCase();
  if (/(flash|mini|nano|lite|haiku|8b|7b|air|turbo-latest)/.test(m)) {
    return m.includes('deepseek') ? 0.14 : 0.08;
  }
  if (/(opus|k3|gpt-5|o3-pro|max-latest)/.test(m)) {
    return 0.85;
  }
  if (/(pro|r1|reasoner|thinking|k2\.6|sonnet|coder-plus|gpt-4\.1$)/.test(m)) {
    return 0.36;
  }
  return Number(fallbackWeight) || 0.25;
}

function emptyForm(preset: PresetDef, sortOrder: number, existingPlans: Plan[]): Plan {
  const norm = normalizeBaseUrl(preset.base_url);
  const reusedKey =
    existingPlans.find((p) => normalizeBaseUrl(p.base_url) === norm && p.api_key.trim())
      ?.api_key || '';
  return {
    id: `${preset.key}-${Date.now().toString(36)}`,
    name: preset.name,
    vendor: preset.vendor,
    protocol: preset.protocol,
    base_url: preset.base_url,
    api_key: reusedKey,
    model_id: preset.model_id,
    kind: preset.kind,
    weight: preset.weight,
    cache_ttl_sec: preset.cache_ttl_sec,
    enabled: true,
    sort_order: sortOrder,
  };
}

export function PlansPage({
  config,
  plans,
  addOpen,
  setAddOpen,
  onSaveConfig,
  onSavePlan,
  onBatchSavePlans,
  onDeletePlan,
  onTestPlan,
  onNavigateStudio,
  onToast,
}: Props) {
  const [presetKey, setPresetKey] = useState(PRESETS[0].key);
  // Two-step add flow: 'pick' = provider gallery with TokenRhythm spotlight; 'configure' = credentials + models
  const [addStep, setAddStep] = useState<'pick' | 'configure'>('pick');
  const [providerQuery, setProviderQuery] = useState('');
  const [trAccount, setTrAccount] = useState<TokenRhythmAccountView | null>(null);
  const [trBusy, setTrBusy] = useState(false);
  const prevTrStatusRef = useRef<string | null>(null);
  const apiKeyInputRef = useRef<HTMLInputElement | null>(null);
  // 'batch' = single API Key + multi-select models; 'single-edit' = editing 1 specific Plan card
  const [formMode, setFormMode] = useState<'batch' | 'single-edit'>('batch');
  const [editingPlan, setEditingPlan] = useState<Plan | null>(null);
  // Track whether batch form was opened via "管理同源模型" on an existing endpoint group
  const [managingEndpointGroup, setManagingEndpointGroup] = useState(false);

  // Load TokenRhythm OAuth account status on mount and when opening drawer
  useEffect(() => {
    let active = true;
    api
      .getTokenRhythmAccount()
      .then((view) => {
        if (active) {
          setTrAccount(view);
          prevTrStatusRef.current = view.status;
        }
      })
      .catch(() => {
        // Older backend binary without /api/tokenrhythm/account — stay graceful
      });
    return () => {
      active = false;
    };
  }, [addOpen]);

  // Poll while TokenRhythm OAuth PKCE login is authorizing/verifying
  useEffect(() => {
    if (!trAccount || !['authorizing', 'verifying'].includes(trAccount.status)) return;
    const timer = window.setInterval(() => {
      api
        .getTokenRhythmAccount()
        .then((next) => {
          const prevStatus = prevTrStatusRef.current;
          prevTrStatusRef.current = next.status;
          setTrAccount(next);
          if (
            next.status === 'signed_in' &&
            next.key_ready &&
            prevStatus &&
            prevStatus !== 'signed_in'
          ) {
            const name =
              next.profile?.display_name || next.profile?.masked_phone || 'TokenRhythm';
            onToast(`已成功关联账户「${name}」，托管密钥已自动下发，正在拉取全量模型...`);
            applyPreset('tokenrhythm');
            setAddStep('configure');
            setAddOpen(true);
            void fetchModelsWithCredentials('https://tokenrhythm.studio/v1', '');
          } else if (next.error && next.status !== 'authorizing' && next.status !== 'verifying') {
            onToast(`TokenRhythm 授权未完成：${next.error}`);
          }
        })
        .catch(() => {});
    }, 1500);
    return () => window.clearInterval(timer);
  }, [trAccount?.status]);

  // Reset to provider picker whenever the drawer closes
  useEffect(() => {
    if (!addOpen) {
      setAddStep('pick');
      setProviderQuery('');
      setEditingPlan(null);
      setManagingEndpointGroup(false);
      setFormMode('batch');
    }
  }, [addOpen]);

  const [form, setForm] = useState<Plan>(() => emptyForm(PRESETS[0], plans.length, plans));
  const [selectedModels, setSelectedModels] = useState<string[]>(
    () => PRESETS[0].default_checked || [PRESETS[0].model_id],
  );
  const [extraModels, setExtraModels] = useState<string[]>([]);
  const [discoveredCaps, setDiscoveredCaps] = useState<Record<string, PlanThinkingCapabilities>>(
    {},
  );
  const [customModelInput, setCustomModelInput] = useState('');
  const [modelFilter, setModelFilter] = useState('');
  const [fetchingModels, setFetchingModels] = useState(false);
  const [autoAssignTiers, setAutoAssignTiers] = useState(true);
  const [syncEndpointKey, setSyncEndpointKey] = useState(true);

  const [saving, setSaving] = useState(false);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [dragIdx, setDragIdx] = useState<number | null>(null);
  const [dragOverIdx, setDragOverIdx] = useState<number | null>(null);
  const [reordering, setReordering] = useState(false);

  const nowSec = Math.floor(Date.now() / 1000);
  const failoverOnError = config.failover_on_error !== false;

  // Existing plans sharing the current form's normalized base_url + protocol
  const sameEndpointPlans = useMemo(() => {
    const norm = normalizeBaseUrl(form.base_url);
    if (!norm) return [];
    return plans.filter(
      (p) => normalizeBaseUrl(p.base_url) === norm && p.protocol === form.protocol,
    );
  }, [plans, form.base_url, form.protocol]);

  const pooledModelSet = useMemo(
    () => new Set(sameEndpointPlans.map((p) => p.model_id)),
    [sameEndpointPlans],
  );

  // Count how many sibling models share each card's endpoint
  const endpointCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const p of plans) {
      const k = `${normalizeBaseUrl(p.base_url)}|${p.protocol}`;
      counts.set(k, (counts.get(k) || 0) + 1);
    }
    return counts;
  }, [plans]);

  // Candidate model list = preset suggested + already pooled on this endpoint + fetched/custom
  const candidateModels = useMemo(() => {
    const preset = PRESETS.find((x) => x.key === presetKey);
    const merged: string[] = [];
    const seen = new Set<string>();
    const push = (m: string) => {
      const t = m.trim();
      if (t && !seen.has(t)) {
        seen.add(t);
        merged.push(t);
      }
    };
    for (const m of preset?.suggested_models || []) push(m);
    for (const p of sameEndpointPlans) push(p.model_id);
    for (const m of extraModels) push(m);
    for (const m of selectedModels) push(m);
    return merged;
  }, [presetKey, sameEndpointPlans, extraModels, selectedModels]);

  const filteredModels = useMemo(() => {
    const q = modelFilter.trim().toLowerCase();
    if (!q) return candidateModels;
    return candidateModels.filter((m) => m.toLowerCase().includes(q));
  }, [candidateModels, modelFilter]);

  const tiersForPlan = (planId: string): string[] => {
    const out: string[] = [];
    for (const t of ['C0', 'C1', 'C2', 'C3']) {
      if (config.tier_map[t]?.primary_plan_id === planId) out.push(t);
    }
    return out;
  };

  const applyPreset = (key: string) => {
    setPresetKey(key);
    setManagingEndpointGroup(false);
    setFormMode('batch');
    setEditingPlan(null);
    setExtraModels([]);
    setModelFilter('');
    const p = PRESETS.find((x) => x.key === key) || PRESETS[0];
    const nextForm = emptyForm(p, plans.length, plans);
    setForm(nextForm);

    const existingOnEndpoint = plans
      .filter(
        (pl) =>
          normalizeBaseUrl(pl.base_url) === normalizeBaseUrl(p.base_url) &&
          pl.protocol === p.protocol,
      )
      .map((pl) => pl.model_id);

    if (existingOnEndpoint.length > 0) {
      setSelectedModels(existingOnEndpoint);
    } else if (p.default_checked && p.default_checked.length > 0) {
      setSelectedModels([...p.default_checked]);
    } else if (p.suggested_models.length > 0) {
      setSelectedModels([p.suggested_models[0]]);
    } else {
      setSelectedModels([p.model_id]);
    }
  };

  const openManageGroup = (anchorPlan: Plan) => {
    const norm = normalizeBaseUrl(anchorPlan.base_url);
    const matchedPreset = PRESETS.find(
      (pr) => normalizeBaseUrl(pr.base_url) === norm && pr.protocol === anchorPlan.protocol,
    );
    setPresetKey(matchedPreset?.key || 'custom');
    setFormMode('batch');
    setEditingPlan(null);
    setManagingEndpointGroup(true);
    setExtraModels([]);
    setModelFilter('');

    const siblings = plans.filter(
      (p) => normalizeBaseUrl(p.base_url) === norm && p.protocol === anchorPlan.protocol,
    );
    const cleanPrefix = anchorPlan.vendor.trim() || anchorPlan.name.split('·')[0].trim();

    setForm({
      ...anchorPlan,
      name: cleanPrefix,
    });
    setSelectedModels(siblings.map((s) => s.model_id));
    setAddStep('configure');
    setAddOpen(true);
  };

  const openSingleEdit = (p: Plan) => {
    setFormMode('single-edit');
    setManagingEndpointGroup(false);
    setEditingPlan(p);
    setForm({ ...p });
    setAddStep('configure');
    setAddOpen(true);
  };

  const closeForm = () => {
    setAddStep('pick');
    setEditingPlan(null);
    setManagingEndpointGroup(false);
    setFormMode('batch');
    setAddOpen(false);
  };

  const selectProviderFromPicker = (key: string) => {
    applyPreset(key);
    setAddStep('configure');
    if (
      (key === 'tokenrhythm' || key === 'tokenrhythm-anthropic') &&
      trAccount?.status === 'signed_in' &&
      trAccount.key_ready
    ) {
      const targetUrl =
        key === 'tokenrhythm-anthropic'
          ? 'https://tokenrhythm.studio'
          : 'https://tokenrhythm.studio/v1';
      void fetchModelsWithCredentials(targetUrl, '');
    }
  };

  const handleTokenRhythmOAuthLogin = async () => {
    setTrBusy(true);
    // In regular web browsers, open popup synchronously inside click handler to avoid popup blockers;
    // in Tauri desktop WebView2, launch via backend OS browser handler instead of window.open.
    const popup = !IS_TAURI ? window.open('', 'rhythm-tokenrhythm-oauth') : null;
    try {
      const view = await api.startTokenRhythmLogin();
      prevTrStatusRef.current = view.status;
      setTrAccount(view);
      if (view.authorize_url) {
        if (IS_TAURI) {
          await openExternalUrl(view.authorize_url);
        } else if (popup) {
          popup.location.replace(view.authorize_url);
        } else {
          await openExternalUrl(view.authorize_url);
        }
        onToast('已在系统浏览器打开 TokenRhythm OAuth 授权页，完成授权后将自动关联账户并拉取模型');
      } else {
        popup?.close();
      }
    } catch (e) {
      popup?.close();
      onToast(`发起一键登录失败：${(e as Error).message}`);
    } finally {
      setTrBusy(false);
    }
  };

  const handleTokenRhythmCancel = async () => {
    try {
      const view = await api.cancelTokenRhythmLogin();
      prevTrStatusRef.current = view.status;
      setTrAccount(view);
    } catch (e) {
      onToast(`取消授权失败：${(e as Error).message}`);
    }
  };

  const handleTokenRhythmRefresh = async () => {
    setTrBusy(true);
    try {
      const view = await api.refreshTokenRhythmAccount();
      prevTrStatusRef.current = view.status;
      setTrAccount(view);
      onToast('已刷新 TokenRhythm 账户状态与钱包余额');
    } catch (e) {
      onToast(`刷新账户失败：${(e as Error).message}`);
    } finally {
      setTrBusy(false);
    }
  };

  const handleTokenRhythmLogout = async () => {
    setTrBusy(true);
    try {
      const view = await api.logoutTokenRhythmAccount();
      prevTrStatusRef.current = view.status;
      setTrAccount(view);
      onToast('已断开 TokenRhythm 关联账户');
    } catch (e) {
      onToast(`退出失败：${(e as Error).message}`);
    } finally {
      setTrBusy(false);
    }
  };

  const handlePasteKeyAndFetch = async () => {
    try {
      const text = (await navigator.clipboard.readText()).trim();
      if (!text) {
        onToast('剪贴板为空，请先在 TokenRhythm 控制台复制 API Key');
        return;
      }
      setForm((prev) => ({ ...prev, api_key: text }));
      await fetchModelsWithCredentials(form.base_url, text);
    } catch {
      onToast('浏览器未授予剪贴板读取权限，请直接在 API Key 输入框按 Ctrl+V 粘贴');
      apiKeyInputRef.current?.focus();
    }
  };

  const toggleModelChecked = (modelId: string) => {
    setSelectedModels((prev) =>
      prev.includes(modelId) ? prev.filter((x) => x !== modelId) : [...prev, modelId],
    );
  };

  const handleAddCustomModels = () => {
    const tokens = customModelInput
      .split(/[,;\n\s]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (tokens.length === 0) return;
    setExtraModels((prev) => Array.from(new Set([...prev, ...tokens])));
    setSelectedModels((prev) => Array.from(new Set([...prev, ...tokens])));
    setCustomModelInput('');
  };

  const fetchModelsWithCredentials = async (baseUrl: string, apiKey: string) => {
    if (!baseUrl.trim()) {
      onToast('请先填写 Base URL');
      return;
    }
    setFetchingModels(true);
    try {
      const res = await api.discoverProviderModels(baseUrl, apiKey);
      if (res.models.length === 0) {
        onToast('上游端点返回的模型列表为空，请手动输入模型 ID');
      } else {
        setExtraModels((prev) => Array.from(new Set([...prev, ...res.models])));
        if (res.model_capabilities) {
          setDiscoveredCaps((prev) => ({ ...prev, ...res.model_capabilities }));
        }
        const capCount = res.model_capabilities ? Object.keys(res.model_capabilities).length : 0;
        onToast(
          capCount > 0
            ? `成功拉取到 ${res.models.length} 个模型（已自动同步 ${capCount} 个模型的思考能力元数据）`
            : `成功从端点拉取到 ${res.models.length} 个可用模型，可直接勾选`,
        );
      }
    } catch (e) {
      onToast(`拉取模型列表失败：${(e as Error).message}`);
    } finally {
      setFetchingModels(false);
    }
  };

  const handleFetchRemoteModels = async () => {
    await fetchModelsWithCredentials(form.base_url, form.api_key);
  };

  const handleBaseUrlChange = (nextUrl: string) => {
    const norm = normalizeBaseUrl(nextUrl);
    const existingMatch = plans.find(
      (p) => normalizeBaseUrl(p.base_url) === norm && p.api_key.trim(),
    );
    setForm((prev) => ({
      ...prev,
      base_url: nextUrl,
      api_key: prev.api_key.trim() ? prev.api_key : existingMatch?.api_key || '',
    }));
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!form.base_url.trim()) return;

    // Single-card edit mode
    if (formMode === 'single-edit' && editingPlan) {
      if (!form.name.trim() || !form.model_id.trim()) return;
      setSaving(true);
      try {
        const updated: Plan = {
          ...form,
          id: editingPlan.id,
          weight: Number(form.weight) || 0.25,
          cache_ttl_sec: Number(form.cache_ttl_sec) || 300,
        };
        if (syncEndpointKey && sameEndpointPlans.length > 1 && form.api_key.trim()) {
          await onBatchSavePlans({
            plans: [updated],
            sync_endpoint_credentials: true,
            auto_assign_tiers: false,
          });
        } else {
          await onSavePlan(updated, true);
        }
        closeForm();
      } finally {
        setSaving(false);
      }
      return;
    }

    // Batch multi-model mode (1 API Key -> N checked models)
    if (selectedModels.length === 0) {
      onToast('请至少勾选 1 个要入池的模型');
      return;
    }

    setSaving(true);
    try {
      const prefix = (form.name.trim() || form.vendor.trim() || 'Provider').replace(/\s*·.*$/, '');
      const vendorSlug = slugifyId(form.vendor || prefix);
      const batchPlans: Plan[] = selectedModels.map((modelId, i) => {
        const existing = sameEndpointPlans.find(
          (p) => p.model_id.toLowerCase() === modelId.toLowerCase(),
        );
        const displayName =
          selectedModels.length === 1 && !managingEndpointGroup
            ? form.name.trim() || `${prefix} · ${shortModelLabel(modelId)}`
            : existing?.name || `${prefix} · ${shortModelLabel(modelId)}`;

        return {
          id:
            existing?.id ||
            `${vendorSlug}-${slugifyId(shortModelLabel(modelId))}-${(Date.now() + i).toString(36).slice(-4)}`,
          name: displayName,
          vendor: form.vendor.trim() || prefix,
          protocol: form.protocol,
          base_url: form.base_url.trim(),
          api_key: form.api_key.trim(),
          model_id: modelId,
          kind: form.kind,
          weight: existing ? existing.weight : inferModelWeight(modelId, form.weight),
          cache_ttl_sec: Number(form.cache_ttl_sec) || 300,
          enabled: existing ? existing.enabled : true,
          sort_order: existing ? existing.sort_order : plans.length + i,
          thinking_policy: existing?.thinking_policy || 'auto',
          thinking_caps: discoveredCaps[modelId]
            ? {
                ...(existing?.thinking_caps || {}),
                ...discoveredCaps[modelId],
                learned_no_effort: existing?.thinking_caps?.learned_no_effort || false,
                learned_no_thinking_param:
                  existing?.thinking_caps?.learned_no_thinking_param || false,
              }
            : existing?.thinking_caps,
        };
      });

      // Only remove unchecked models when explicitly in "管理同源模型" mode
      const removeIds = managingEndpointGroup
        ? sameEndpointPlans
            .filter(
              (p) => !selectedModels.some((m) => m.toLowerCase() === p.model_id.toLowerCase()),
            )
            .map((p) => p.id)
        : [];

      await onBatchSavePlans({
        plans: batchPlans,
        remove_ids: removeIds,
        sync_endpoint_credentials: syncEndpointKey,
        auto_assign_tiers: autoAssignTiers,
      });
      closeForm();
    } finally {
      setSaving(false);
    }
  };

  const reorderPlans = async (fromIdx: number, toIdx: number) => {
    if (
      reordering ||
      fromIdx === toIdx ||
      fromIdx < 0 ||
      toIdx < 0 ||
      fromIdx >= plans.length ||
      toIdx >= plans.length
    ) {
      return;
    }
    setReordering(true);
    try {
      const next = [...plans];
      const [moved] = next.splice(fromIdx, 1);
      next.splice(toIdx, 0, moved);
      for (let i = 0; i < next.length; i++) {
        if (i !== toIdx && next[i].sort_order !== i) {
          await api.updatePlan({ ...next[i], sort_order: i });
        }
      }
      await onSavePlan({ ...next[toIdx], sort_order: toIdx }, true);
    } finally {
      setReordering(false);
      setDragIdx(null);
      setDragOverIdx(null);
    }
  };

  const handleMove = async (idx: number, delta: number) => {
    await reorderPlans(idx, idx + delta);
  };

  const handleMoveToTop = async (idx: number) => {
    await reorderPlans(idx, 0);
  };

  const failoverRankById = useMemo(() => {
    const map = new Map<string, number>();
    let rank = 1;
    for (const p of plans) {
      if (p.enabled) {
        map.set(p.id, rank++);
      }
    }
    return map;
  }, [plans]);

  const handleToggleEnabled = async (p: Plan) => {
    await onSavePlan({ ...p, enabled: !p.enabled }, true);
  };

  const handleTest = async (id: string) => {
    setTestingId(id);
    try {
      await onTestPlan(id);
    } finally {
      setTestingId(null);
    }
  };

  const handleProbeCaps = async (planId: string) => {
    setProbingId(planId);
    try {
      const res = await api.probePlan(planId);
      setForm((prev) => ({
        ...prev,
        thinking_caps: res.thinking_caps,
      }));
      const efforts = res.thinking_caps?.supported_efforts;
      if (efforts && efforts.length > 0) {
        onToast(`探测完成：支持 reasoning_effort (${efforts.join(' / ')})`);
      } else if (res.thinking_caps?.supports_effort === false) {
        onToast('实测完成：该模型不支持 reasoning_effort 分档，已自动避开');
      } else {
        onToast('探测未获得明确响应，请检查连通性后重试');
      }
    } catch (e) {
      onToast(`探测失败：${(e as Error).message}`);
    } finally {
      setProbingId(null);
    }
  };

  const handleToggleFailover = async () => {
    const nextFailover = !failoverOnError;
    const nextMode = config.active_mode === 'smart' ? 'smart' : 'failover';
    await onSaveConfig({
      ...config,
      active_mode: nextMode,
      failover_on_error: nextFailover,
    });
  };

  const enabledCount = plans.filter((p) => p.enabled).length;

  const activeProviders = useMemo(() => {
    interface ProviderSummary {
      key: string;
      name: string;
      vendor: string;
      protocol: ProtocolKind;
      baseUrl: string;
      host: string;
      isTokenRhythm: boolean;
      enabledModels: string[];
      totalCount: number;
      coolingCount: number;
      bestLatencyMs: number | null;
      cacheTtlSec: number;
      anchorPlan: Plan | null;
    }

    const extractHost = (u: string) => {
      try {
        return new URL(u).host;
      } catch {
        return u.replace(/^https?:\/\//i, '').split('/')[0] || u;
      }
    };

    const map = new Map<string, ProviderSummary>();
    for (const p of plans) {
      const norm = normalizeBaseUrl(p.base_url);
      const key = `${norm}|${p.protocol}`;
      const isTr = norm.startsWith('https://tokenrhythm.studio');
      const isCooling = Boolean(p.cooldown_until && p.cooldown_until > nowSec);
      const existing = map.get(key);
      if (!existing) {
        map.set(key, {
          key,
          name: p.vendor.trim() || p.name.split('·')[0].trim() || 'Provider',
          vendor: p.vendor.trim() || p.name.split('·')[0].trim() || 'PR',
          protocol: p.protocol,
          baseUrl: p.base_url,
          host: extractHost(p.base_url),
          isTokenRhythm: isTr,
          enabledModels: p.enabled ? [p.model_id] : [],
          totalCount: 1,
          coolingCount: isCooling ? 1 : 0,
          bestLatencyMs:
            p.enabled && typeof p.last_latency_ms === 'number' ? p.last_latency_ms : null,
          cacheTtlSec: p.cache_ttl_sec,
          anchorPlan: p,
        });
      } else {
        existing.totalCount += 1;
        if (p.enabled) {
          existing.enabledModels.push(p.model_id);
          if (typeof p.last_latency_ms === 'number') {
            existing.bestLatencyMs =
              existing.bestLatencyMs === null
                ? p.last_latency_ms
                : Math.min(existing.bestLatencyMs, p.last_latency_ms);
          }
        }
        if (isCooling) existing.coolingCount += 1;
      }
    }

    const list = Array.from(map.values()).filter((g) => g.enabledModels.length > 0);
    const hasTrEntry = list.some((g) => g.isTokenRhythm);
    if (!hasTrEntry && trAccount?.status === 'signed_in') {
      list.unshift({
        key: 'tokenrhythm-oauth',
        name: 'TokenRhythm',
        vendor: 'TokenRhythm',
        protocol: 'openai_chat',
        baseUrl: 'https://tokenrhythm.studio/v1',
        host: 'tokenrhythm.studio',
        isTokenRhythm: true,
        enabledModels: [],
        totalCount: 0,
        coolingCount: 0,
        bestLatencyMs: null,
        cacheTtlSec: 1800,
        anchorPlan: null,
      });
    }

    // Keep TokenRhythm first, then by enabled model count desc
    return list.sort((a, b) => {
      if (a.isTokenRhythm !== b.isTokenRhythm) return a.isTokenRhythm ? -1 : 1;
      return b.enabledModels.length - a.enabledModels.length;
    });
  }, [plans, nowSec, trAccount?.status]);

  return (
    <div className="space-y-4">
      {/* Unified Pool Top Control Strip (Single Priority List + 429 Failover Toggle) */}
      <div className="rounded-xl border border-[var(--border)] surface-subtle px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs">
        <div className="flex items-center gap-2 flex-wrap min-w-0 text-[var(--muted-foreground)]">
          <span>
            共 <strong className="text-[var(--foreground)] font-mono">{enabledCount}</strong> 个已启用模型 · 按{' '}
            <span className="font-mono text-[var(--foreground)]">#1 → #2 → #3</span> 顺位排布并同步至 Agent 下拉列表
          </span>
          {config.active_mode === 'smart' && (
            <button
              onClick={onNavigateStudio}
              className="chip-smart px-2 py-0.5 rounded-full font-medium hover:underline cursor-pointer"
            >
              智能语义路由运行中{config.shadow_mode ? '（影子）' : ''} →
            </button>
          )}
          {trAccount?.status === 'signed_in' && trAccount.profile && (
            <button
              type="button"
              onClick={() => {
                setAddOpen(true);
                setAddStep('pick');
              }}
              className="chip-success px-2 py-0.5 rounded-full font-medium inline-flex items-center gap-1 hover:opacity-90 cursor-pointer"
              title="已通过 OAuth 关联 TokenRhythm 账户"
            >
              <UserCheck className="w-3 h-3" />
              <span>
                TokenRhythm · {trAccount.profile.display_name || trAccount.profile.masked_phone}
              </span>
              {trAccount.wallet && (
                <span className="font-mono">
                  · {trAccount.wallet.currency === 'CNY' ? '¥' : `${trAccount.wallet.currency} `}
                  {Number(trAccount.wallet.available).toFixed(2)}
                </span>
              )}
            </button>
          )}
        </div>

        <label
          title="开启：遇到 429 限流或 5xx 时按顺位自动切下一个健康模型；关闭：严格只走首选/指定模型，绝不跨模型漂移"
          className="inline-flex items-center gap-2 font-medium text-[var(--foreground)] cursor-pointer shrink-0"
        >
          <span>429 故障自动顺延</span>
          <button
            type="button"
            onClick={handleToggleFailover}
            className="ios-switch"
            data-checked={String(failoverOnError)}
          />
        </label>
      </div>

      {/* Step 1: Provider Picker (TokenRhythm Sponsor Spotlight + Other Providers Grid) */}
      {addOpen && addStep === 'pick' && (
        <div className="bg-[var(--card)] border border-[var(--border)] rounded-xl p-4 space-y-4 text-xs">
          <div className="flex items-center justify-between gap-2">
            <div>
              <h2 className="font-semibold text-[13px] text-[var(--foreground)]">
                选择模型供应商 / 聚合站
              </h2>
              <p className="text-[var(--muted-foreground)] mt-0.5">
                选择一个接入源，只需填 1 次 Key 即可勾选多个模型共同入池
              </p>
            </div>
            <button
              type="button"
              onClick={closeForm}
              className="text-[var(--muted-foreground)] hover:text-[var(--foreground)] cursor-pointer"
            >
              关闭
            </button>
          </div>

          {/* Highlighted Sponsor Hero Card: TokenRhythm OAuth 2.0 PKCE One-Click Account Link */}
          {(() => {
            const trPooledCount = plans.filter((p) =>
              normalizeBaseUrl(p.base_url).startsWith('https://tokenrhythm.studio'),
            ).length;
            const trSignedIn = trAccount?.status === 'signed_in' && trAccount.key_ready;
            const trAuthorizing =
              trAccount?.status === 'authorizing' || trAccount?.status === 'verifying';
            return (
              <div
                style={{
                  background:
                    'linear-gradient(135deg, color-mix(in srgb, var(--primary) 11%, var(--card)), color-mix(in srgb, var(--success) 8%, var(--card)))',
                }}
                className="rounded-xl border-2 border-[color-mix(in_srgb,var(--primary)_55%,var(--border))] p-4 shadow-sm space-y-3"
              >
                <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-4">
                  <div className="space-y-1.5 min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <span className="w-7 h-7 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] flex items-center justify-center font-bold text-xs shrink-0 shadow-xs">
                        TR
                      </span>
                      <span className="text-[15px] font-semibold tracking-tight text-[var(--foreground)]">
                        TokenRhythm 基元律动
                      </span>
                      <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-[var(--primary)] text-[var(--primary-foreground)]">
                        <Sparkles className="w-3 h-3" />
                        <span>项目官方赞助 · 限时免费</span>
                      </span>
                      {trSignedIn && (
                        <span className="chip-success px-2 py-0.5 rounded-full font-medium text-[11px] inline-flex items-center gap-1">
                          <UserCheck className="w-3 h-3" />
                          <span>已关联账户</span>
                        </span>
                      )}
                      {trPooledCount > 0 && (
                        <span className="chip-neutral px-2 py-0.5 rounded-full font-mono text-[11px]">
                          已在池 {trPooledCount} 个模型
                        </span>
                      )}
                    </div>

                    {trSignedIn && trAccount.profile ? (
                      <div className="flex flex-wrap items-center gap-3 text-xs text-[var(--foreground)]/90 pt-0.5">
                        <span className="font-medium">
                          {trAccount.profile.display_name || 'TokenRhythm 用户'}
                          {trAccount.profile.masked_phone && (
                            <span className="text-[var(--muted-foreground)] font-mono ml-1.5">
                              ({trAccount.profile.masked_phone})
                            </span>
                          )}
                        </span>
                        {trAccount.wallet && (
                          <span className="inline-flex items-center gap-1 font-mono text-[var(--success)] font-semibold">
                            <Wallet className="w-3.5 h-3.5" />
                            可用余额{' '}
                            {trAccount.wallet.currency === 'CNY'
                              ? '¥'
                              : `${trAccount.wallet.currency} `}
                            {Number(trAccount.wallet.available).toFixed(2)}
                          </span>
                        )}
                        {trAccount.key_masked && (
                          <span className="text-[11px] font-mono text-[var(--muted-foreground)]">
                            托管密钥 {trAccount.key_masked}
                          </span>
                        )}
                      </div>
                    ) : (
                      <p className="text-[var(--foreground)]/85 leading-relaxed">
                        本开源项目由 <strong>TokenRhythm</strong> 赞助支持。点击右侧一键 OAuth 登录关联账户，自动下发托管密钥并拉取 DeepSeek V4、Qwen 3.8、GLM 5.3、Kimi、MiniMax 全系模型，无需手动复制 API Key。
                      </p>
                    )}

                    {trAccount?.error && !trSignedIn && (
                      <div className="text-[11px] text-[var(--danger)]">{trAccount.error}</div>
                    )}
                  </div>

                  <div className="flex sm:flex-col items-stretch sm:items-end gap-2 shrink-0">
                    {trSignedIn ? (
                      <>
                        <button
                          type="button"
                          onClick={() => selectProviderFromPicker('tokenrhythm')}
                          className="h-9 px-4 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 font-semibold inline-flex items-center justify-center gap-1.5 shadow-sm cursor-pointer whitespace-nowrap"
                        >
                          <Sparkles className="w-3.5 h-3.5" />
                          <span>勾选 TokenRhythm 模型入池 →</span>
                        </button>
                        <div className="flex items-center gap-1.5 justify-end flex-wrap">
                          <button
                            type="button"
                            onClick={handleTokenRhythmRefresh}
                            disabled={trBusy}
                            className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)]/90 hover:bg-[var(--secondary)] text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer disabled:opacity-50"
                          >
                            <RefreshCw className={`w-3 h-3 ${trBusy ? 'animate-spin' : ''}`} />
                            <span>刷新余额</span>
                          </button>
                          {trAccount.profile?.links?.recharge && (
                            <button
                              type="button"
                              onClick={() => void openExternalUrl(trAccount.profile!.links!.recharge!)}
                              className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)]/90 hover:bg-[var(--secondary)] text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                            >
                              <span>充值</span>
                              <ExternalLink className="w-3 h-3 opacity-70" />
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={handleTokenRhythmLogout}
                            disabled={trBusy}
                            className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)]/90 hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--danger)] inline-flex items-center gap-1 cursor-pointer disabled:opacity-50"
                          >
                            <LogOut className="w-3 h-3" />
                            <span>断开</span>
                          </button>
                        </div>
                      </>
                    ) : trAuthorizing ? (
                      <>
                        <div className="h-9 px-4 rounded-lg bg-[var(--primary)]/15 border border-[var(--primary)]/40 text-[var(--foreground)] font-medium inline-flex items-center justify-center gap-2 whitespace-nowrap">
                          <RefreshCw className="w-3.5 h-3.5 animate-spin text-[var(--primary)]" />
                          <span>
                            {trAccount.status === 'verifying'
                              ? '正在获取托管密钥...'
                              : '等待浏览器完成授权...'}
                          </span>
                        </div>
                        <div className="flex items-center gap-1.5 justify-end">
                          {trAccount.authorize_url && (
                            <button
                              type="button"
                              onClick={() => void openExternalUrl(trAccount.authorize_url!)}
                              className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 cursor-pointer"
                            >
                              <span>重新打开授权页</span>
                              <ExternalLink className="w-3 h-3" />
                            </button>
                          )}
                          <button
                            type="button"
                            onClick={handleTokenRhythmCancel}
                            className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] text-[var(--muted-foreground)] cursor-pointer"
                          >
                            取消
                          </button>
                        </div>
                      </>
                    ) : (
                      <>
                        <button
                          type="button"
                          onClick={handleTokenRhythmOAuthLogin}
                          disabled={trBusy}
                          className="h-9 px-4 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 font-semibold inline-flex items-center justify-center gap-1.5 shadow-sm cursor-pointer whitespace-nowrap disabled:opacity-50"
                        >
                          <Sparkles className="w-3.5 h-3.5" />
                          <span>{trBusy ? '拉起授权中...' : '一键登录关联 TokenRhythm'}</span>
                          <ExternalLink className="w-3 h-3 opacity-80" />
                        </button>
                        <div className="flex items-center gap-1.5 justify-end">
                          <button
                            type="button"
                            onClick={() => void openExternalUrl(TOKENRHYTHM_REGISTER_URL)}
                            className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)]/90 hover:bg-[var(--secondary)] text-[var(--foreground)] font-medium inline-flex items-center gap-1 cursor-pointer whitespace-nowrap"
                          >
                            <span>新用户注册</span>
                            <ExternalLink className="w-3 h-3 opacity-70" />
                          </button>
                          <button
                            type="button"
                            onClick={() => selectProviderFromPicker('tokenrhythm')}
                            className="h-7 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--card)]/90 hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] font-medium cursor-pointer whitespace-nowrap"
                          >
                            手动填 Key →
                          </button>
                        </div>
                      </>
                    )}
                  </div>
                </div>
              </div>
            );
          })()}

          {/* Other Providers Grid with Search (aligned with OpenSquilla SetupProviderCatalogDialog) */}
          <div className="space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="text-[11px] font-medium text-[var(--muted-foreground)]">
                其他聚合站与官方厂商
              </div>
              <div className="relative w-full sm:w-56">
                <Search className="w-3.5 h-3.5 text-[var(--muted-foreground)] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                <input
                  value={providerQuery}
                  onChange={(e) => setProviderQuery(e.target.value)}
                  placeholder="搜索供应商..."
                  className="w-full h-7 pl-8 pr-2.5 rounded-md bg-[var(--background)] border border-[var(--border)] text-xs"
                />
              </div>
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2">
              {PRESETS.filter((pr) => {
                if (pr.category === 'sponsor' || pr.hiddenInPicker) return false;
                const q = providerQuery.trim().toLowerCase();
                if (!q) return true;
                return `${pr.name} ${pr.vendor} ${pr.label} ${pr.tagline || ''}`
                  .toLowerCase()
                  .includes(q);
              }).map((pr) => {
                const count =
                  pr.key === 'custom'
                    ? 0
                    : pr.key === 'micu'
                      ? plans.filter((p) =>
                          normalizeBaseUrl(p.base_url).startsWith('https://www.micuapi.ai'),
                        ).length
                      : plans.filter(
                          (p) => normalizeBaseUrl(p.base_url) === normalizeBaseUrl(pr.base_url),
                        ).length;
                return (
                  <button
                    key={pr.key}
                    type="button"
                    onClick={() => selectProviderFromPicker(pr.key)}
                    className="rounded-xl border border-[var(--border)] bg-[var(--background)] hover:border-[var(--foreground)]/35 hover:bg-[var(--secondary)]/60 p-3 text-left transition-all cursor-pointer flex items-start justify-between gap-2"
                  >
                    <div className="flex items-start gap-2.5 min-w-0">
                      <span className="w-7 h-7 rounded-lg surface-subtle border border-[var(--card-border)] flex items-center justify-center font-semibold text-xs shrink-0 uppercase">
                        {pr.vendor.slice(0, 2)}
                      </span>
                      <div className="min-w-0">
                        <div className="font-semibold text-[var(--foreground)] truncate">
                          {pr.name}
                        </div>
                        <div className="text-[11px] text-[var(--muted-foreground)] truncate mt-0.5">
                          {pr.tagline || pr.label}
                        </div>
                      </div>
                    </div>
                    <div className="flex flex-col items-end gap-1 shrink-0">
                      <span className="chip-neutral px-1.5 py-0.5 rounded font-mono text-[10px]">
                        {formatProtocol(pr.protocol)}
                      </span>
                      {count > 0 && (
                        <span className="text-[10px] font-mono text-[var(--success)]">
                          已在池 {count}
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      )}

      {/* Step 2: Configure Provider Credentials & Select Models / Single Edit Form */}
      {addOpen && addStep === 'configure' && (
        <form
          onSubmit={handleSubmit}
          className="bg-[var(--card)] border border-[var(--border)] rounded-xl p-4 space-y-3.5 text-xs"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 flex-wrap">
              {formMode === 'batch' && !managingEndpointGroup && (
                <button
                  type="button"
                  onClick={() => setAddStep('pick')}
                  className="h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--background)] hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                >
                  <ArrowLeft className="w-3.5 h-3.5" />
                  <span>重选供应商</span>
                </button>
              )}
              <span className="font-semibold text-[13px]">
                {formMode === 'single-edit' && editingPlan
                  ? `编辑单模型 · ${editingPlan.name}`
                  : managingEndpointGroup
                    ? `同源模型管理 · ${form.vendor || form.name}`
                    : `配置 ${form.name || form.vendor || '供应商'}（填 1 次 Key 勾选多模型）`}
              </span>
              {formMode === 'batch' && sameEndpointPlans.length > 0 && (
                <span className="chip-success px-2 py-0.5 rounded-full">
                  当前端点已在池 {sameEndpointPlans.length} 个模型
                </span>
              )}
            </div>
            <button
              type="button"
              onClick={closeForm}
              className="text-[var(--muted-foreground)] hover:text-[var(--foreground)] cursor-pointer"
            >
              关闭
            </button>
          </div>

          {/* TokenRhythm Quick-Connect Strip */}
          {formMode === 'batch' &&
            (presetKey === 'tokenrhythm' || presetKey === 'tokenrhythm-anthropic') && (
              <div className="rounded-xl border border-[color-mix(in_srgb,var(--primary)_40%,var(--border))] bg-[color-mix(in_srgb,var(--primary)_6%,var(--card))] px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5">
                <div className="flex items-center gap-2 flex-wrap">
                  <span className="inline-flex items-center gap-1 font-semibold text-[var(--foreground)]">
                    <Sparkles className="w-3.5 h-3.5 text-[var(--primary)]" />
                    TokenRhythm 极速接入
                  </span>
                  <div className="inline-flex p-0.5 rounded-lg border border-[var(--border)] bg-[var(--card)]">
                    <button
                      type="button"
                      onClick={() => applyPreset('tokenrhythm')}
                      className={`h-6 px-2 rounded-md text-[11px] font-medium cursor-pointer ${
                        presetKey === 'tokenrhythm'
                          ? 'bg-[var(--primary)] text-[var(--primary-foreground)]'
                          : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                      }`}
                    >
                      OpenAI Chat
                    </button>
                    <button
                      type="button"
                      onClick={() => applyPreset('tokenrhythm-anthropic')}
                      className={`h-6 px-2 rounded-md text-[11px] font-medium cursor-pointer ${
                        presetKey === 'tokenrhythm-anthropic'
                          ? 'bg-[var(--primary)] text-[var(--primary-foreground)]'
                          : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                      }`}
                    >
                      Anthropic 兼容
                    </button>
                  </div>
                  {trAccount?.status === 'signed_in' && trAccount.key_ready ? (
                    <span className="chip-success px-2 py-0.5 rounded-full text-[11px] font-medium inline-flex items-center gap-1">
                      <UserCheck className="w-3 h-3" />
                      <span>
                        已关联 {trAccount.profile?.display_name || trAccount.profile?.masked_phone} ·
                        托管密钥 {trAccount.key_masked} 自动生效
                      </span>
                    </span>
                  ) : (
                    <span className="text-[11px] text-[var(--muted-foreground)]">
                      推荐一键 OAuth 登录自动下发密钥，也可手动粘贴 API Key
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-1.5 flex-wrap">
                  {!(trAccount?.status === 'signed_in' && trAccount.key_ready) && (
                    <button
                      type="button"
                      onClick={handleTokenRhythmOAuthLogin}
                      disabled={trBusy}
                      className="h-7 px-2.5 rounded-md bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 inline-flex items-center gap-1 font-medium cursor-pointer disabled:opacity-50"
                    >
                      <Sparkles className="w-3 h-3" />
                      <span>一键 OAuth 登录</span>
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void openExternalUrl(TOKENRHYTHM_KEYS_URL)}
                    className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 font-medium cursor-pointer"
                  >
                    <ExternalLink className="w-3 h-3" />
                    <span>API Keys</span>
                  </button>
                  <button
                    type="button"
                    onClick={handlePasteKeyAndFetch}
                    disabled={fetchingModels}
                    className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 font-medium cursor-pointer disabled:opacity-50"
                  >
                    <ClipboardPaste className="w-3 h-3" />
                    <span>粘贴 Key 并拉取</span>
                  </button>
                </div>
              </div>
            )}

          {/* MicuAPI Dual-Protocol Quick-Connect Strip */}
          {formMode === 'batch' && (presetKey === 'micu' || presetKey === 'micu-openai') && (
            <div className="rounded-xl border border-[var(--border)] surface-subtle px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="font-semibold text-[var(--foreground)]">MicuAPI 协议切换</span>
                <div className="inline-flex p-0.5 rounded-lg border border-[var(--border)] bg-[var(--card)]">
                  <button
                    type="button"
                    onClick={() => applyPreset('micu')}
                    className={`h-6 px-2 rounded-md text-[11px] font-medium cursor-pointer ${
                      presetKey === 'micu'
                        ? 'bg-[var(--primary)] text-[var(--primary-foreground)]'
                        : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                    }`}
                  >
                    Anthropic (Claude)
                  </button>
                  <button
                    type="button"
                    onClick={() => applyPreset('micu-openai')}
                    className={`h-6 px-2 rounded-md text-[11px] font-medium cursor-pointer ${
                      presetKey === 'micu-openai'
                        ? 'bg-[var(--primary)] text-[var(--primary-foreground)]'
                        : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                    }`}
                  >
                    OpenAI Chat (GPT / Gemini)
                  </button>
                </div>
                <span className="text-[11px] text-[var(--muted-foreground)]">
                  兼容 Claude、GPT 与 Gemini，支持拉取模型列表
                </span>
              </div>

              <div className="flex items-center gap-1.5 flex-wrap">
                <button
                  type="button"
                  onClick={() => void openExternalUrl(MICU_WEBSITE_URL)}
                  className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 font-medium cursor-pointer"
                >
                  <ExternalLink className="w-3 h-3" />
                  <span>打开 MicuAPI</span>
                </button>
                <button
                  type="button"
                  onClick={handlePasteKeyAndFetch}
                  disabled={fetchingModels}
                  className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 font-medium cursor-pointer disabled:opacity-50"
                >
                  <ClipboardPaste className="w-3 h-3" />
                  <span>粘贴 Key 并拉取</span>
                </button>
              </div>
            </div>
          )}

          {/* Shared Provider Credentials Row (Fill API Key ONCE) */}
          <div className="grid grid-cols-1 sm:grid-cols-12 gap-2.5">
            <label className="sm:col-span-3 space-y-1">
              <span className="text-[var(--muted-foreground)]">
                {formMode === 'batch' ? '名称前缀' : '显示名称'}
              </span>
              <input
                required
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
                placeholder="如 TokenRhythm"
                className="w-full h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              />
            </label>
            <label className="sm:col-span-2 space-y-1">
              <span className="text-[var(--muted-foreground)]">厂商标识</span>
              <input
                value={form.vendor}
                onChange={(e) => setForm({ ...form, vendor: e.target.value })}
                className="w-full h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              />
            </label>
            <label className="sm:col-span-3 space-y-1">
              <span className="text-[var(--muted-foreground)]">上游协议</span>
              <select
                value={form.protocol}
                onChange={(e) => setForm({ ...form, protocol: e.target.value as ProtocolKind })}
                className="w-full h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              >
                <option value="openai_chat">OpenAI Chat</option>
                <option value="anthropic">Anthropic Messages</option>
                <option value="openai_responses">OpenAI Responses</option>
              </select>
            </label>
            <label className="sm:col-span-2 space-y-1">
              <span className="text-[var(--muted-foreground)]">计费类型</span>
              <select
                value={form.kind}
                onChange={(e) => setForm({ ...form, kind: e.target.value as PlanKind })}
                className="w-full h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              >
                <option value="pay_as_you_go">按量 / 聚合 API</option>
                <option value="token_plan">Token Plan</option>
                <option value="local">本地模型</option>
              </select>
            </label>
            <label className="sm:col-span-2 space-y-1">
              <span className="text-[var(--muted-foreground)]">Cache TTL (秒)</span>
              <input
                type="number"
                step="60"
                min="0"
                value={form.cache_ttl_sec}
                onChange={(e) =>
                  setForm({ ...form, cache_ttl_sec: parseInt(e.target.value, 10) || 0 })
                }
                className="w-full h-8 font-mono bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              />
            </label>

            <label className="sm:col-span-6 space-y-1">
              <span className="text-[var(--muted-foreground)]">Base URL（同源共享）</span>
              <input
                required
                value={form.base_url}
                onChange={(e) => handleBaseUrlChange(e.target.value)}
                className="w-full h-8 font-mono bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              />
            </label>
            <label className="sm:col-span-6 space-y-1">
              <span className="text-[var(--muted-foreground)] flex items-center justify-between">
                <span>API Key / Token（只需填 1 次，勾选模型全部复用）</span>
              </span>
              <input
                ref={apiKeyInputRef}
                type="password"
                placeholder={
                  (presetKey === 'tokenrhythm' || presetKey === 'tokenrhythm-anthropic') &&
                  trAccount?.status === 'signed_in' &&
                  trAccount.key_ready
                    ? `已自动使用关联账户托管密钥 (${trAccount.key_masked || 'sk_••••'})，留空即可`
                    : 'sk-...（留空则沿用同端点已保存的 Key）'
                }
                value={form.api_key}
                onChange={(e) => setForm({ ...form, api_key: e.target.value })}
                className="w-full h-8 font-mono bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
              />
            </label>
          </div>

          {/* Multi-Model Checkbox Selector vs Single-Edit Model Row */}
          {formMode === 'batch' ? (
            <div className="rounded-xl border border-[var(--border)] surface-subtle p-3 space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <span className="font-semibold text-[var(--foreground)]">
                    勾选要入池的模型
                  </span>
                  <span className="chip-smart px-2 py-0.5 rounded-full font-mono">
                    已选 {selectedModels.length} 个
                  </span>
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    onClick={handleFetchRemoteModels}
                    disabled={fetchingModels}
                    className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 font-medium cursor-pointer disabled:opacity-50"
                  >
                    <RefreshCw className={`w-3 h-3 ${fetchingModels ? 'animate-spin' : ''}`} />
                    <span>{fetchingModels ? '拉取中...' : '从端点拉取模型列表'}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      setSelectedModels(
                        Array.from(new Set([...selectedModels, ...filteredModels])),
                      )
                    }
                    className="h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] cursor-pointer"
                  >
                    全选
                  </button>
                  <button
                    type="button"
                    onClick={() => setSelectedModels([])}
                    className="h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] cursor-pointer"
                  >
                    清空
                  </button>
                </div>
              </div>

              {/* Filter + Custom Model Input */}
              <div className="grid grid-cols-1 sm:grid-cols-12 gap-2">
                <div className="sm:col-span-5 relative">
                  <Search className="w-3.5 h-3.5 text-[var(--muted-foreground)] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                  <input
                    value={modelFilter}
                    onChange={(e) => setModelFilter(e.target.value)}
                    placeholder="过滤模型列表..."
                    className="w-full h-7 pl-8 pr-2.5 rounded-md bg-[var(--background)] border border-[var(--border)] text-xs"
                  />
                </div>
                <div className="sm:col-span-7 flex items-center gap-1.5">
                  <input
                    value={customModelInput}
                    onChange={(e) => setCustomModelInput(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        handleAddCustomModels();
                      }
                    }}
                    placeholder="手动追加模型 ID（可逗号分隔多个，回车直接勾选）"
                    className="flex-1 h-7 px-2.5 font-mono rounded-md bg-[var(--background)] border border-[var(--border)] text-xs"
                  />
                  <button
                    type="button"
                    onClick={handleAddCustomModels}
                    className="h-7 px-2.5 rounded-md border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] inline-flex items-center gap-1 shrink-0 cursor-pointer"
                  >
                    <Plus className="w-3 h-3" />
                    <span>追加</span>
                  </button>
                </div>
              </div>

              {/* Checkable Model Grid */}
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-1.5 max-h-[220px] overflow-y-auto pr-0.5">
                {filteredModels.map((m) => {
                  const checked = selectedModels.includes(m);
                  const alreadyInPool = pooledModelSet.has(m);
                  const estWeight = inferModelWeight(m, form.weight);
                  return (
                    <button
                      key={m}
                      type="button"
                      onClick={() => toggleModelChecked(m)}
                      className={`h-8 px-2.5 rounded-lg border text-left flex items-center justify-between gap-2 transition-colors cursor-pointer ${
                        checked
                          ? 'border-[var(--primary)] bg-[color-mix(in_srgb,var(--primary)_8%,var(--card))] text-[var(--foreground)]'
                          : 'border-[var(--border)] bg-[var(--card)] text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                      }`}
                    >
                      <span className="flex items-center gap-2 min-w-0">
                        <span
                          className={`w-4 h-4 rounded flex items-center justify-center border shrink-0 ${
                            checked
                              ? 'bg-[var(--primary)] border-[var(--primary)] text-[var(--primary-foreground)]'
                              : 'border-[var(--border)]'
                          }`}
                        >
                          {checked && <Check className="w-3 h-3" />}
                        </span>
                        <span className="font-mono truncate">{m}</span>
                      </span>
                      <span className="flex items-center gap-1 shrink-0 font-mono text-[11px] text-[var(--muted-foreground)]">
                        {alreadyInPool && (
                          <span className="chip-neutral px-1 py-0.2 rounded">在池</span>
                        )}
                        <span>W{estWeight.toFixed(2)}</span>
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          ) : (
            <div className="grid grid-cols-1 sm:grid-cols-12 gap-2.5">
              <label className="sm:col-span-8 space-y-1">
                <span className="text-[var(--muted-foreground)]">Model ID</span>
                <input
                  required
                  value={form.model_id}
                  onChange={(e) => setForm({ ...form, model_id: e.target.value })}
                  className="w-full h-8 font-mono bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
                />
              </label>
              <label className="sm:col-span-4 space-y-1">
                <span className="text-[var(--muted-foreground)]">稀缺度权重 (0.05~2.0)</span>
                <input
                  type="number"
                  step="0.05"
                  min="0.05"
                  max="5"
                  value={form.weight}
                  onChange={(e) => setForm({ ...form, weight: parseFloat(e.target.value) })}
                  className="w-full h-8 font-mono bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5"
                />
              </label>

              {/* Layer 1 + Layer 2 + Layer 3 Thinking & Effort Policy */}
              <div className="sm:col-span-12 rounded-xl border border-[var(--border)] surface-subtle p-3 space-y-2">
                <div className="grid grid-cols-1 sm:grid-cols-12 gap-2.5 items-center">
                  <div className="sm:col-span-5 min-w-0">
                    <div className="font-medium text-[var(--foreground)]">思考与强度策略</div>
                    <div className="text-[11px] text-[var(--muted-foreground)] mt-0.5">
                      默认三层联动：接口元数据 → 400 自动降级自学习 → 厂商规则
                    </div>
                  </div>
                  <div className="sm:col-span-7">
                    <select
                      value={form.thinking_policy || 'auto'}
                      onChange={(e) =>
                        setForm({
                          ...form,
                          thinking_policy: e.target.value as ThinkingPolicy,
                        })
                      }
                      className="w-full h-8 bg-[var(--background)] border border-[var(--border)] rounded-lg px-2.5 text-xs"
                    >
                      <option value="auto">自动推断（推荐 · 元数据 + 400 自学习 + 规则）</option>
                      <option value="effort_passthrough">
                        强制透传思考强度（透传 reasoning_effort）
                      </option>
                      <option value="toggle_only">
                        仅开/关思考（发送 thinking 开关，不发强度档位）
                      </option>
                      <option value="off">关闭思考参数（不向该模型发送任何思考/强度字段）</option>
                    </select>
                  </div>
                </div>

                {/* Live Layer 1 discovered metadata & Layer 2 learned status */}
                <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[var(--card-border)] text-[11px]">
                  <div className="flex flex-wrap items-center gap-1.5 text-[var(--muted-foreground)]">
                    {form.thinking_caps?.supports_reasoning !== undefined &&
                      form.thinking_caps?.supports_reasoning !== null && (
                        <span className="chip-neutral px-1.5 py-0.5 rounded-full font-mono">
                          接口元数据:{' '}
                          {form.thinking_caps.supports_reasoning ? '支持思考' : '不支持思考'}
                        </span>
                      )}
                    {form.thinking_caps?.supported_efforts &&
                      form.thinking_caps.supported_efforts.length > 0 && (
                        <span className="chip-smart px-1.5 py-0.5 rounded-full font-mono">
                          支持档位: {form.thinking_caps.supported_efforts.join('/')}
                        </span>
                      )}
                    {form.thinking_caps?.supports_effort === false &&
                      !form.thinking_caps?.learned_no_effort && (
                        <span className="chip-neutral px-1.5 py-0.5 rounded-full">
                          实测: 不支持 Effort 分档
                        </span>
                      )}
                    {form.thinking_caps?.learned_no_effort && (
                      <span className="chip-warning px-1.5 py-0.5 rounded-full">
                        已自学习/实测: 上游拒收 effort
                      </span>
                    )}
                    {form.thinking_caps?.learned_no_thinking_param && (
                      <span className="chip-warning px-1.5 py-0.5 rounded-full">
                        已自学习: 上游拒收 thinking 参数
                      </span>
                    )}
                    {form.thinking_caps?.supports_reasoning === undefined &&
                      form.thinking_caps?.supports_effort === undefined &&
                      !form.thinking_caps?.learned_no_effort &&
                      !form.thinking_caps?.learned_no_thinking_param && (
                        <span>尚未探测思考档位（接入后自动探测，或点击右侧立即实测）</span>
                      )}
                  </div>
                  <div className="flex items-center gap-2 shrink-0">
                    {editingPlan && (
                      <button
                        type="button"
                        disabled={probingId === editingPlan.id}
                        onClick={() => handleProbeCaps(editingPlan.id)}
                        className="text-[11px] text-[var(--primary)] hover:underline cursor-pointer disabled:opacity-50"
                      >
                        {probingId === editingPlan.id ? '探测中...' : '立即探测思考档位'}
                      </button>
                    )}
                    {(form.thinking_caps?.learned_no_effort ||
                      form.thinking_caps?.learned_no_thinking_param) && (
                      <button
                        type="button"
                        onClick={() =>
                          setForm({
                            ...form,
                            thinking_caps: {
                              ...(form.thinking_caps || {}),
                              supports_effort: undefined,
                              supported_efforts: [],
                              learned_no_effort: false,
                              learned_no_thinking_param: false,
                            },
                          })
                        }
                        className="text-[11px] text-[var(--muted-foreground)] hover:text-[var(--foreground)] hover:underline cursor-pointer"
                      >
                        重置探测记录
                      </button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          )}

          {/* Footer Options & Submit */}
          <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
            <div className="flex flex-wrap items-center gap-4 text-[var(--muted-foreground)]">
              {formMode === 'batch' && (
                <label className="inline-flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={autoAssignTiers}
                    onChange={(e) => setAutoAssignTiers(e.target.checked)}
                    className="accent-[var(--primary)]"
                  />
                  <span>自动按模型轻重填充空白 C0–C3 语义路由档位</span>
                </label>
              )}
              {(formMode === 'batch' || sameEndpointPlans.length > 1) && (
                <label className="inline-flex items-center gap-1.5 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={syncEndpointKey}
                    onChange={(e) => setSyncEndpointKey(e.target.checked)}
                    className="accent-[var(--primary)]"
                  />
                  <span>同步更新同端点所有模型的 API Key</span>
                </label>
              )}
            </div>

            <div className="flex items-center gap-2 ml-auto">
              <button
                type="button"
                onClick={closeForm}
                className="h-8 px-3 rounded-lg border border-[var(--border)] hover:bg-[var(--secondary)] cursor-pointer"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={saving}
                className="h-8 px-4 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] font-medium hover:opacity-90 disabled:opacity-50 cursor-pointer"
              >
                {saving
                  ? '保存中...'
                  : formMode === 'single-edit'
                    ? '保存修改'
                    : managingEndpointGroup
                      ? `保存同源模型 (${selectedModels.length} 个)`
                      : `一键入池 (${selectedModels.length} 个模型)`}
              </button>
            </div>
          </div>
        </form>
      )}

      {/* Enabled Providers Overview */}
      {activeProviders.length > 0 && (
        <div className="space-y-2 text-xs">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <span className="font-semibold text-[var(--foreground)]">已启用供应商</span>
              <span className="chip-neutral px-2 py-0.5 rounded-full font-mono text-[11px]">
                {activeProviders.length} 个端点
              </span>
            </div>
            <span className="text-[11px] text-[var(--muted-foreground)]">
              按接入端点汇总 · 点「管理模型」批量增删同源模型
            </span>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-2.5">
            {activeProviders.map((prov) => {
              const trLinked =
                prov.isTokenRhythm && trAccount?.status === 'signed_in' && trAccount.profile;
              return (
                <div
                  key={prov.key}
                  className={`rounded-xl border p-3 flex flex-col justify-between gap-2.5 transition-colors ${
                    prov.isTokenRhythm
                      ? 'border-[color-mix(in_srgb,var(--primary)_38%,var(--border))] bg-[color-mix(in_srgb,var(--primary)_4%,var(--card))]'
                      : 'border-[var(--border)] bg-[var(--card)]'
                  }`}
                >
                  <div className="space-y-2">
                    <div className="flex items-start justify-between gap-2">
                      <div className="flex items-center gap-2 min-w-0">
                        <span
                          className={`w-7 h-7 rounded-lg flex items-center justify-center font-semibold text-xs shrink-0 uppercase ${
                            prov.isTokenRhythm
                              ? 'bg-[var(--primary)] text-[var(--primary-foreground)]'
                              : 'surface-subtle border border-[var(--card-border)] text-[var(--foreground)]'
                          }`}
                        >
                          {prov.isTokenRhythm ? 'TR' : prov.vendor.slice(0, 2)}
                        </span>
                        <div className="min-w-0">
                          <div className="flex items-center gap-1.5 flex-wrap">
                            <span className="font-semibold text-[13px] text-[var(--foreground)] truncate">
                              {prov.name}
                            </span>
                            <span className="chip-neutral px-1.5 py-0.5 rounded font-mono text-[10px]">
                              {formatProtocol(prov.protocol)}
                            </span>
                          </div>
                          <div className="text-[11px] text-[var(--muted-foreground)] font-mono truncate">
                            {prov.host} · TTL {formatTtl(prov.cacheTtlSec)}
                          </div>
                        </div>
                      </div>

                      <div className="flex flex-col items-end gap-0.5 shrink-0 font-mono text-[11px]">
                        <span
                          className={`inline-flex items-center gap-1 ${
                            prov.coolingCount > 0
                              ? 'text-[var(--warning)]'
                              : 'text-[var(--success)]'
                          }`}
                        >
                          <span
                            className={`w-1.5 h-1.5 rounded-full ${
                              prov.coolingCount > 0
                                ? 'bg-[var(--warning)]'
                                : 'bg-[var(--success)]'
                            }`}
                          />
                          {prov.coolingCount > 0 ? `${prov.coolingCount} 冷却` : '正常'}
                        </span>
                        {prov.bestLatencyMs !== null && (
                          <span className="text-[var(--muted-foreground)]">
                            {prov.bestLatencyMs}ms
                          </span>
                        )}
                      </div>
                    </div>

                    {/* TokenRhythm Live OAuth Account & Wallet Info */}
                    {trLinked && trAccount?.profile && (
                      <div className="rounded-lg border border-[color-mix(in_srgb,var(--success)_30%,var(--border))] bg-[color-mix(in_srgb,var(--success)_7%,var(--card))] px-2.5 py-1.5 flex flex-wrap items-center justify-between gap-2 text-[11px]">
                        <div className="flex items-center gap-2 flex-wrap min-w-0">
                          <span className="inline-flex items-center gap-1 font-medium text-[var(--foreground)] truncate">
                            <UserCheck className="w-3 h-3 text-[var(--success)] shrink-0" />
                            <span className="truncate">
                              {trAccount.profile.display_name || trAccount.profile.masked_phone}
                            </span>
                          </span>
                          {trAccount.wallet && (
                            <span className="inline-flex items-center gap-1 font-mono font-semibold text-[var(--success)]">
                              <Wallet className="w-3 h-3" />
                              {trAccount.wallet.currency === 'CNY'
                                ? '¥'
                                : `${trAccount.wallet.currency} `}
                              {Number(trAccount.wallet.available).toFixed(2)}
                            </span>
                          )}
                        </div>
                        <div className="flex items-center gap-1 shrink-0">
                          <button
                            type="button"
                            onClick={handleTokenRhythmRefresh}
                            disabled={trBusy}
                            title="刷新账户与余额"
                            className="h-5 px-1.5 rounded border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center cursor-pointer disabled:opacity-50"
                          >
                            <RefreshCw className={`w-2.5 h-2.5 ${trBusy ? 'animate-spin' : ''}`} />
                          </button>
                          {trAccount.profile.links?.recharge && (
                            <button
                              type="button"
                              onClick={() => void openExternalUrl(trAccount.profile!.links!.recharge!)}
                              className="h-5 px-1.5 rounded border border-[var(--border)] bg-[var(--card)] hover:bg-[var(--secondary)] text-[var(--foreground)] inline-flex items-center gap-0.5 cursor-pointer"
                            >
                              <span>充值</span>
                              <ExternalLink className="w-2.5 h-2.5 opacity-70" />
                            </button>
                          )}
                        </div>
                      </div>
                    )}
                  </div>

                  {/* Footer: Model summary chips + Manage CTA */}
                  <div className="pt-2 border-t border-[var(--card-border)] flex items-center justify-between gap-2">
                    <div className="flex items-center gap-1 flex-wrap min-w-0">
                      <span className="text-[11px] font-mono text-[var(--muted-foreground)] shrink-0 mr-0.5">
                        {prov.enabledModels.length}/{prov.totalCount} 模型
                      </span>
                      {prov.enabledModels.slice(0, 2).map((m) => (
                        <span
                          key={m}
                          className="px-1.5 py-0.5 rounded surface-subtle border border-[var(--card-border)] font-mono text-[10px] text-[var(--muted-foreground)] truncate max-w-[110px]"
                          title={m}
                        >
                          {shortModelLabel(m)}
                        </span>
                      ))}
                      {prov.enabledModels.length > 2 && (
                        <span className="text-[10px] font-mono text-[var(--muted-foreground)]">
                          +{prov.enabledModels.length - 2}
                        </span>
                      )}
                    </div>

                    <div className="flex items-center gap-1 shrink-0">
                      {prov.isTokenRhythm && !trLinked && (
                        <button
                          type="button"
                          onClick={handleTokenRhythmOAuthLogin}
                          disabled={trBusy}
                          className="h-6 px-2 rounded-md bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 text-[11px] font-medium cursor-pointer disabled:opacity-50"
                        >
                          关联账户
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          if (prov.anchorPlan) {
                            openManageGroup(prov.anchorPlan);
                          } else {
                            selectProviderFromPicker('tokenrhythm');
                            setAddOpen(true);
                          }
                        }}
                        className="h-6 px-2 rounded-md border border-[var(--border)] bg-[var(--background)] hover:bg-[var(--secondary)] text-[11px] font-medium cursor-pointer"
                      >
                        {prov.anchorPlan ? '管理模型' : '勾选模型'}
                      </button>
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* Horizontal ProviderCard List */}
      {plans.length === 0 ? (
        <div className="rounded-xl border border-dashed border-[var(--border)] bg-[var(--card)] p-8 text-center space-y-2">
          <div className="text-sm font-medium">模型池为空</div>
          <div className="text-xs text-[var(--muted-foreground)]">
            点击右上角「添加凭证 / 聚合站」，只需填写 1 次 TokenRhythm 或其他聚合站 API Key，即可一键勾选多个模型共同入池。
          </div>
        </div>
      ) : (
        <div className="space-y-2">
          {activeProviders.length > 0 && (
            <div className="flex items-center justify-between gap-2 text-xs">
              <span className="font-semibold text-[var(--foreground)]">模型优先级列表</span>
              <span className="text-[11px] text-[var(--muted-foreground)]">
                支持拖拽或点击置顶调整 #1 → #2 → #3 顺位
              </span>
            </div>
          )}
          <div className="space-y-0">
          {plans.map((p, idx) => {
            const isCooling = Boolean(p.cooldown_until && p.cooldown_until > nowSec);
            const coolLeft = isCooling ? (p.cooldown_until || 0) - nowSec : 0;
            const tiers = tiersForPlan(p.id);
            const failoverRank = failoverRankById.get(p.id) ?? null;
            const isPrimaryFailover = failoverRank === 1;
            const cardTone = isPrimaryFailover
              ? 'tone-failover-card'
              : 'border-[var(--border)] bg-[var(--card)]';
            const weightPct = Math.min(100, Math.max(8, Math.round((p.weight / 1.2) * 100)));
            const epCount =
              endpointCounts.get(`${normalizeBaseUrl(p.base_url)}|${p.protocol}`) || 1;
            const nextPlan = idx < plans.length - 1 ? plans[idx + 1] : null;
            const nextRank = nextPlan ? (failoverRankById.get(nextPlan.id) ?? null) : null;
            const isDragTarget = dragOverIdx === idx && dragIdx !== null && dragIdx !== idx;

            return (
              <div key={p.id}>
                <div
                  draggable
                  onDragStart={(e) => {
                    setDragIdx(idx);
                    e.dataTransfer.effectAllowed = 'move';
                  }}
                  onDragOver={(e) => {
                    if (dragIdx === null) return;
                    e.preventDefault();
                    e.dataTransfer.dropEffect = 'move';
                    if (dragOverIdx !== idx) setDragOverIdx(idx);
                  }}
                  onDragLeave={() => {
                    if (dragOverIdx === idx) setDragOverIdx(null);
                  }}
                  onDrop={(e) => {
                    if (dragIdx === null) return;
                    e.preventDefault();
                    reorderPlans(dragIdx, idx);
                  }}
                  onDragEnd={() => {
                    setDragIdx(null);
                    setDragOverIdx(null);
                  }}
                  className={`provider-card group rounded-xl border ${cardTone} px-3 py-3 flex items-center gap-3 transition-all ${
                    !p.enabled ? 'opacity-60' : ''
                  } ${
                    isDragTarget ? 'ring-2 ring-[var(--primary)] ring-offset-1 ring-offset-[var(--background)]' : ''
                  } ${dragIdx === idx ? 'opacity-45' : ''}`}
                >
                  {/* Always-visible Priority Rail */}
                  <div className="flex items-center gap-1.5 shrink-0">
                    <span
                      title="按住拖拽排序"
                      className="text-[var(--muted-foreground)] hover:text-[var(--foreground)] cursor-grab active:cursor-grabbing"
                    >
                      <GripVertical className="w-3.5 h-3.5" />
                    </span>
                    <div
                      className={`w-7 h-7 rounded-lg font-mono text-xs font-bold flex items-center justify-center border shrink-0 ${
                        failoverRank === 1
                          ? 'bg-[var(--primary)] text-[var(--primary-foreground)] border-transparent'
                          : failoverRank !== null
                            ? 'surface-subtle text-[var(--foreground)] border-[var(--border)]'
                            : 'surface-subtle text-[var(--muted-foreground)] border-dashed border-[var(--border)]'
                      }`}
                      title={
                        failoverRank === 1
                          ? '第 1 顺位（首选主力）'
                          : failoverRank !== null
                            ? `第 ${failoverRank} 顺位`
                            : '已停用，未同步至 Agent'
                      }
                    >
                      {failoverRank !== null ? `#${failoverRank}` : '—'}
                    </div>
                    <div className="flex flex-col gap-0.5 shrink-0">
                      <button
                        onClick={() => handleMove(idx, -1)}
                        disabled={idx === 0 || reordering}
                        title="上移优先级"
                        className="p-0.5 rounded hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] disabled:opacity-25 cursor-pointer"
                      >
                        <ArrowUp className="w-3 h-3" />
                      </button>
                      <button
                        onClick={() => handleMove(idx, 1)}
                        disabled={idx === plans.length - 1 || reordering}
                        title="下移优先级"
                        className="p-0.5 rounded hover:bg-[var(--secondary)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] disabled:opacity-25 cursor-pointer"
                      >
                        <ArrowDown className="w-3 h-3" />
                      </button>
                    </div>
                  </div>

                  {/* Clean brand emblem */}
                  <div className="w-9 h-9 rounded-lg surface-subtle border border-[var(--card-border)] flex items-center justify-center font-semibold text-sm shrink-0 uppercase">
                    {p.vendor.slice(0, 1) || p.name.slice(0, 1)}
                  </div>

                  {/* Middle metadata */}
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5 flex-wrap">
                      <span className="text-[13px] font-semibold truncate">{p.name}</span>
                      {failoverRank === 1 ? (
                        <span className="chip-failover text-xs px-1.5 py-0.5 rounded-full font-semibold">
                          首选主力
                        </span>
                      ) : failoverRank !== null ? (
                        <span className="chip-neutral text-xs px-1.5 py-0.5 rounded-full font-mono">
                          {failoverOnError ? `第 ${failoverRank} 顺位兜底` : `顺位 #${failoverRank}`}
                        </span>
                      ) : (
                        <span className="chip-neutral text-xs px-1.5 py-0.5 rounded-full">
                          未启用
                        </span>
                      )}
                      {tiers.map((t) => (
                        <span
                          key={t}
                          className={`tier-${t.toLowerCase()} font-mono text-xs font-semibold px-1.5 py-0.5 rounded`}
                        >
                          {t}
                        </span>
                      ))}
                      {isCooling ? (
                        <span className="chip-warning text-xs px-1.5 py-0.5 rounded-full">
                          429 冷却 {coolLeft}s
                        </span>
                      ) : p.enabled ? (
                        <span className="chip-success text-xs px-1.5 py-0.5 rounded-full">正常</span>
                      ) : (
                        <span className="chip-neutral text-xs px-1.5 py-0.5 rounded-full">已停用</span>
                      )}
                      {p.thinking_policy && p.thinking_policy !== 'auto' ? (
                        <span
                          title="手动覆盖了该模型的思考与强度参数策略"
                          className="chip-smart text-[11px] px-1.5 py-0.5 rounded-full"
                        >
                          {p.thinking_policy === 'effort_passthrough'
                            ? '透传 effort'
                            : p.thinking_policy === 'toggle_only'
                              ? '仅开关思考'
                              : '禁用思考参数'}
                        </span>
                      ) : p.thinking_caps?.supports_effort === true &&
                        p.thinking_caps?.supported_efforts &&
                        p.thinking_caps.supported_efforts.length > 0 ? (
                        <span
                          title={`该模型支持 reasoning_effort 档位：${p.thinking_caps.supported_efforts.join(' / ')}`}
                          className="chip-smart text-[11px] px-1.5 py-0.5 rounded-full font-mono"
                        >
                          Effort: {p.thinking_caps.supported_efforts.join('/')}
                        </span>
                      ) : p.thinking_caps?.learned_no_effort ||
                        p.thinking_caps?.learned_no_thinking_param ||
                        p.thinking_caps?.supports_effort === false ? (
                        <span
                          title="实测或 400 自学习确认该模型不支持 reasoning_effort 分档，网关已自动避开"
                          className="chip-neutral text-[11px] px-1.5 py-0.5 rounded-full"
                        >
                          无 Effort 分档
                        </span>
                      ) : null}
                    </div>
                    <div className="mt-0.5 flex items-center gap-2 text-xs text-[var(--muted-foreground)] truncate">
                      <span className="font-mono">{p.model_id}</span>
                      <span>·</span>
                      <span>{formatProtocol(p.protocol)}</span>
                      <span className="hidden sm:inline">·</span>
                      <span className="hidden sm:inline">Cache TTL {formatTtl(p.cache_ttl_sec)}</span>
                    </div>
                  </div>

                  {/* Scarcity weight meter (cc-switch QuotaFooter rhythm, 124px) */}
                  <div className="hidden sm:flex flex-col items-end gap-1 w-[124px] shrink-0">
                    <div className="w-full flex items-center justify-between text-xs text-[var(--muted-foreground)] font-mono">
                      <span>
                        {p.kind === 'token_plan' ? 'Token Plan' : p.kind === 'local' ? '本地' : '按量'}
                      </span>
                      <span>W {p.weight.toFixed(2)}</span>
                    </div>
                    <div className="w-full h-1.5 rounded-full surface-subtle overflow-hidden">
                      <div
                        className={`h-full rounded-full ${
                          p.weight >= 0.8 ? 'bg-[var(--chart-5)]' : 'bg-[var(--chart-1)]'
                        }`}
                        style={{ width: `${weightPct}%` }}
                      />
                    </div>
                  </div>

                  {/* Actions */}
                  <div className="flex items-center gap-1.5 shrink-0">
                    {idx > 0 && p.enabled && (
                      <button
                        onClick={() => handleMoveToTop(idx)}
                        disabled={reordering}
                        title="设为第 1 顺位首选主力"
                        className="hover-reveal h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--background)] text-xs text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                      >
                        <ArrowUpToLine className="w-3 h-3" />
                        <span className="hidden lg:inline">置顶</span>
                      </button>
                    )}
                    <button
                      onClick={() => openManageGroup(p)}
                      title={`管理 ${p.vendor} 同端点多模型 / 统一更新 Key（当前共 ${epCount} 个）`}
                      className="hover-reveal h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--background)] text-xs text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                    >
                      <Layers className="w-3 h-3" />
                      <span className="hidden md:inline">同源模型</span>
                    </button>
                    <button
                      onClick={() => handleTest(p.id)}
                      disabled={testingId === p.id}
                      title="测试连通性与延迟"
                      className="h-7 px-2 rounded-md border border-[var(--border)] bg-[var(--background)] text-xs font-mono text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 cursor-pointer"
                    >
                      <Zap className="w-3 h-3" />
                      <span>
                        {testingId === p.id
                          ? '...'
                          : p.last_latency_ms
                            ? `${p.last_latency_ms}ms`
                            : '测速'}
                      </span>
                    </button>
                    <button
                      onClick={() => openSingleEdit(p)}
                      title="单独编辑此模型参数"
                      className="hover-reveal h-7 w-7 rounded-md border border-[var(--border)] bg-[var(--background)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center justify-center cursor-pointer"
                    >
                      <Pencil className="w-3.5 h-3.5" />
                    </button>
                    <button
                      onClick={() => onDeletePlan(p.id)}
                      title="删除"
                      className="hover-reveal h-7 w-7 rounded-md border border-[var(--border)] bg-[var(--background)] text-[var(--muted-foreground)] hover:text-[var(--danger)] inline-flex items-center justify-center cursor-pointer"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                    <button
                      onClick={() => handleToggleEnabled(p)}
                      className="ios-switch"
                      data-checked={String(p.enabled)}
                      title="启用 / 停用（同步影响 Agent 模型列表）"
                    />
                  </div>
                </div>

                {/* Vertical Failover Flow Connector between cards */}
                {nextPlan && (
                  <div className="pl-[36px] py-1 flex items-center gap-2 text-[11px] text-[var(--muted-foreground)] select-none">
                    <div className="flex flex-col items-center w-3">
                      <div
                        className={`w-px h-2.5 ${
                          failoverOnError ? 'bg-[var(--border)]' : 'border-l border-dashed border-[var(--border)]'
                        }`}
                      />
                      {failoverOnError && (
                        <ArrowDown className="w-3 h-3 -mt-0.5 text-[var(--muted-foreground)]" />
                      )}
                    </div>
                    <span>
                      {!failoverOnError
                        ? '已关闭 429 自动顺延（仅作列表展示顺序，不跨模型漂移）'
                        : failoverRank !== null && nextRank !== null
                          ? `429 限流 / 5xx 失败时自动顺延至 #${nextRank}`
                          : nextRank === null
                            ? '下方已停用，自动跳过'
                            : `跳过停用项，顺延至 #${nextRank}`}
                    </span>
                  </div>
                )}
              </div>
            );
          })}
          </div>
        </div>
      )}
    </div>
  );
}
