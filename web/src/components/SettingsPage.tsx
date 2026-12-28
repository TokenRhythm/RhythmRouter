import { Copy, Moon, Sun, Monitor, Languages } from 'lucide-react';
import { L, setLang, useLang, type Lang } from '../i18n';
import type { ModelsOverview, Plan, RoutingConfig } from '../types';

export type ThemeMode = 'system' | 'light' | 'dark';

interface Props {
  theme: ThemeMode;
  setTheme: (t: ThemeMode) => void;
  config: RoutingConfig;
  plans: Plan[];
  models: ModelsOverview | null;
  onToast: (msg: string) => void;
}

export function SettingsPage({
  theme,
  setTheme,
  config,
  plans,
  models,
  onToast,
}: Props) {
  const lang = useLang();
  const origin = window.location.origin;

  const copyText = async (txt: string, label: string) => {
    try {
      await navigator.clipboard.writeText(txt);
      onToast(L(`已复制 ${label}`, `Copied ${label}`));
    } catch {
      onToast(L('复制失败，请手动选中复制', 'Copy failed — select and copy manually'));
    }
  };

  const exportConfig = () => {
    const payload = {
      exported_at: new Date().toISOString(),
      routing_config: config,
      plans: plans.map((p) => ({ ...p, api_key: p.api_key ? '***REDACTED***' : '' })),
    };
    const blob = new Blob([JSON.stringify(payload, null, 2)], {
      type: 'application/json',
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'rhythm-router-config.json';
    a.click();
    URL.revokeObjectURL(url);
    onToast(
      L(
        '已导出 rhythm-router-config.json（已脱敏 API Key）',
        'Exported rhythm-router-config.json (API keys redacted)',
      ),
    );
  };

  return (
    <div className="max-w-2xl space-y-4 text-xs">
      <div className="rounded-xl border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--card-border)]">
        <div className="p-4 flex items-center justify-between gap-4">
          <div>
            <div className="font-semibold">{L('界面语言', 'Language')}</div>
            <div className="text-[var(--muted-foreground)] mt-0.5">
              {L('控制台界面语言，立即生效', 'Console interface language, applied immediately')}
            </div>
          </div>
          <div className="inline-flex p-0.5 rounded-lg surface-subtle">
            {(
              [
                ['zh', '中文'],
                ['en', 'English'],
              ] as const
            ).map(([k, label]) => (
              <button
                key={k}
                onClick={() => setLang(k as Lang)}
                className={`h-7 px-2.5 rounded-md inline-flex items-center gap-1 cursor-pointer ${
                  lang === k
                    ? 'seg-active font-semibold text-[var(--foreground)]'
                    : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                }`}
              >
                <Languages className="w-3.5 h-3.5" />
                <span>{label}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="p-4 flex items-center justify-between gap-4">
          <div>
            <div className="font-semibold">{L('界面主题', 'Appearance')}</div>
            <div className="text-[var(--muted-foreground)] mt-0.5">
              {L(
                '遵循桌面端极简中性配色（Light / Dark）',
                'Minimal neutral palette, matching the desktop shell (Light / Dark)',
              )}
            </div>
          </div>
          <div className="inline-flex p-0.5 rounded-lg surface-subtle">
            {(
              [
                ['system', L('跟随系统', 'System'), Monitor],
                ['light', L('浅色', 'Light'), Sun],
                ['dark', L('深色', 'Dark'), Moon],
              ] as const
            ).map(([k, label, Icon]) => (
              <button
                key={k}
                onClick={() => setTheme(k)}
                className={`h-7 px-2.5 rounded-md inline-flex items-center gap-1 cursor-pointer ${
                  theme === k
                    ? 'seg-active font-semibold text-[var(--foreground)]'
                    : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                }`}
              >
                <Icon className="w-3.5 h-3.5" />
                <span>{label}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="p-4 space-y-2">
          <div className="font-semibold">
            {L(
              '通用 Agent 接入端点（支持任意 OpenAI / Anthropic 客户端）',
              'Generic agent endpoints (any OpenAI / Anthropic client)',
            )}
          </div>
          <div className="space-y-1.5 font-mono">
            {[
              ['Anthropic Base URL', `${origin}`],
              ['OpenAI Chat Base URL', `${origin}/v1`],
              [L('自定义 Agent 前缀示例', 'Custom agent prefix example'), `${origin}/a/my-agent/v1`],
            ].map(([label, val]) => (
              <div
                key={label}
                className="flex items-center justify-between gap-2 rounded-lg surface-subtle border border-[var(--card-border)] px-3 py-2"
              >
                <span className="text-[var(--muted-foreground)]">{label}</span>
                <div className="flex items-center gap-2 min-w-0">
                  <code className="truncate text-[var(--foreground)]">{val}</code>
                  <button
                    onClick={() => copyText(val, label)}
                    className="text-[var(--muted-foreground)] hover:text-[var(--foreground)] cursor-pointer shrink-0"
                    title={L('复制', 'Copy')}
                  >
                    <Copy className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>

        <div className="p-4 flex items-center justify-between gap-4">
          <div>
            <div className="font-semibold">{L('本地存储与模型目录', 'Local storage & model directory')}</div>
            <div className="text-[var(--muted-foreground)] mt-0.5 font-mono break-all">
              {models?.models_dir || '~/.rhythm-router/models'} ·{' '}
              {L(
                '纯 Rust redb ACID 落盘 · 零云端遥测',
                'pure-Rust redb ACID storage · zero cloud telemetry',
              )}
            </div>
          </div>
          <button
            onClick={exportConfig}
            className="h-8 px-3 rounded-lg border border-[var(--border)] hover:bg-[var(--secondary)] font-medium shrink-0 cursor-pointer"
          >
            {L('导出配置', 'Export config')}
          </button>
        </div>
      </div>
    </div>
  );
}
