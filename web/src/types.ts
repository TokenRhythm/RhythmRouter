export type ProtocolKind = 'anthropic' | 'openai_chat' | 'openai_responses';
export type PlanKind = 'token_plan' | 'pay_as_you_go' | 'local';
export type RoutingMode = 'pinned' | 'failover' | 'smart';
export type Tier = 'C0' | 'C1' | 'C2' | 'C3';
export type CachePolicy = 'off' | 'conservative' | 'economic';

export type ThinkingPolicy = 'auto' | 'effort_passthrough' | 'toggle_only' | 'off';

export interface PlanThinkingCapabilities {
  supports_reasoning?: boolean | null;
  supports_effort?: boolean | null;
  supported_efforts?: string[];
  learned_no_effort?: boolean;
  learned_no_thinking_param?: boolean;
}

export interface Plan {
  id: string;
  name: string;
  vendor: string;
  protocol: ProtocolKind;
  base_url: string;
  api_key: string;
  model_id: string;
  kind: PlanKind;
  weight: number;
  cache_ttl_sec: number;
  enabled: boolean;
  sort_order: number;
  cooldown_until?: number | null;
  last_latency_ms?: number | null;
  thinking_policy?: ThinkingPolicy;
  thinking_caps?: PlanThinkingCapabilities;
  limits?: { context_window?: number | null; max_output_tokens?: number | null };
}

export interface TierSlot {
  primary_plan_id: string | null;
  fallback_plan_id: string | null;
}

export interface FastPathConfig {
  enable_explicit_tags: boolean;
  enable_trivial_ack: boolean;
  enable_redo_upgrade: boolean;
  enable_tool_loop_sticky: boolean;
  large_context_c2_floor_tokens: number;
}

export interface RoutingConfig {
  active_mode: RoutingMode;
  pinned_plan_id: string | null;
  shadow_mode: boolean;
  failover_on_error?: boolean;
  tier_map: Record<string, TierSlot>;
  fastpath: FastPathConfig;
  cache_policy: CachePolicy;
  cache_margin: number;
  intent_new_task_threshold?: number;
  intent_redo_threshold?: number;
}

export type DriftStatus =
  | 'unbound'
  | 'clean'
  | { drifted: { reason: string } };

export interface AgentStatusView {
  id: string;
  display_name: string;
  protocol: ProtocolKind;
  supports_model_list?: boolean;
  installed: boolean;
  config_path: string;
  bound: boolean;
  drift: DriftStatus;
  follow_global: boolean;
  override_plan_id: string | null;
  smart_routing?: boolean | null;
  preview_diff: string;
}

export interface PreparedFile {
  path: string;
  filename: string;
  content: string;
}

export interface AgentMutateResponse {
  ok: boolean;
  permission_denied?: boolean;
  action?: 'bind' | 'unbind';
  agent_id: string;
  bound?: boolean;
  stash_json?: string;
  files?: PreparedFile[];
}

export interface XrayLog {
  id: string;
  ts: number;
  agent_id: string;
  session_key: string;
  query_excerpt: string;
  engine: string;
  latency_ms: number;
  intent: string;
  raw_tier: string;
  final_tier: string;
  cache_action: string;
  cost_stay: number;
  cost_switch: number;
  final_plan_id: string;
  final_model: string;
  ttft_ms: number;
  input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
  cost_usd?: number;
  baseline_cost_usd?: number;
  usage_estimated?: boolean;
  inbound_thinking?: string | null;
  outbound_thinking?: string | null;
  shadow: boolean;
  feedback: string | null;
  reason: string;
}

export interface AssetStatus {
  id: string;
  label: string;
  license: string;
  repo_or_source: string;
  ready: boolean;
  size_bytes: number;
  path: string;
}

export interface DownloadProgress {
  state: 'idle' | 'downloading' | 'ready' | 'error' | string;
  current_asset: string | null;
  progress_pct: number;
  bytes_downloaded: number;
  bytes_total: number;
  error: string | null;
}

export interface ModelsOverview {
  models_dir: string;
  active_engine: string;
  all_ready: boolean;
  runtime_ready: boolean;
  intent_ready: boolean;
  complexity_ready: boolean;
  assets: AssetStatus[];
  download: DownloadProgress;
}

export interface TokenRhythmAccountLinks {
  account?: string | null;
  usage?: string | null;
  recharge?: string | null;
}

export interface TokenRhythmAccountProfile {
  account_id: string;
  session_id: string;
  display_name: string;
  masked_phone: string;
  links?: TokenRhythmAccountLinks;
}

export interface TokenRhythmAccountWallet {
  currency: string;
  available: string;
  recharge: string;
  bonus: string;
  as_of: string;
}

export interface TokenRhythmAccountView {
  status: 'signed_out' | 'authorizing' | 'verifying' | 'signed_in' | 'reauth_required' | 'unverified' | 'error' | string;
  origin: string;
  client_id: string;
  authorize_url?: string | null;
  login_expires_at?: number | null;
  profile?: TokenRhythmAccountProfile | null;
  wallet?: TokenRhythmAccountWallet | null;
  key_ready: boolean;
  key_masked?: string | null;
  error?: string | null;
}

export interface RouteVerdict {
  intent: string;
  raw_tier: Tier;
  final_tier: Tier;
  probs: [number, number, number, number];
  intent_probs?: [number, number, number] | null;
  tier_classified?: boolean;
  confidence: number;
  thinking_mode: string;
  engine: string;
  reason: string;
  latency_ms: number;
}

export interface CacheGateResult {
  action: string;
  final_tier: Tier;
  selected_plan: Plan;
  cost_stay: number;
  cost_switch: number;
  savings_ratio: number;
  crossed_provider: boolean;
  reason: string;
}

export interface PlaygroundResponse {
  verdict: RouteVerdict;
  cache_gate: CacheGateResult | null;
  warning?: string;
}

export function isDrifted(d: DriftStatus): string | null {
  if (typeof d === 'object' && d !== null && 'drifted' in d) {
    return d.drifted.reason;
  }
  return null;
}

export function formatProtocol(p: ProtocolKind): string {
  switch (p) {
    case 'anthropic':
      return 'Anthropic Messages';
    case 'openai_responses':
      return 'OpenAI Responses';
    default:
      return 'OpenAI Chat';
  }
}

export function formatTtl(sec: number): string {
  if (sec >= 3600) return `${Math.round(sec / 3600)}h`;
  if (sec >= 60) return `${Math.round(sec / 60)}m`;
  return `${sec}s`;
}
