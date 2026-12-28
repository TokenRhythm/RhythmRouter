import { useEffect, useState } from 'react';
import { Copy, Download, Languages, Monitor, Moon, RefreshCw, Sun } from 'lucide-react';
import { IS_TAURI, tauriInvoke } from '../api';
import { L, setLang, useLang, type Lang } from '../i18n';
import type { ModelsOverview, Plan, RoutingConfig } from '../types';

interface UpdateInfo {
  available: boolean;
  currentVersion: string;
  version?: string | null;
  notes?: string | null;
  date?: string | null;
}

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
  const [appVersion, setAppVersion] = useState<string | null>(null);
  const [updateState, setUpdateState] = useState<
    'idle' | 'checking' | 'latest' | 'available' | 'installing' | 'error'
  >('idle');
  const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);

  useEffect(() => {
    if (!IS_TAURI) return;
    tauriInvoke<string>('app_version')
      .then(setAppVersion)
      .catch(() => {});
  }, []);

  const checkUpdate = async () => {
    setUpdateState('checking');
    setUpdateError(null);
    try {
      const info = await tauriInvoke<UpdateInfo>('check_update');
      setUpdateInfo(info);
      if (info.currentVersion) setAppVersion(info.currentVersion);
      setUpdateState(info.available ? 'available' : 'latest');
    } catch (e) {
      setUpdateError((e as Error).message || String(e));
      setUpdateState('error');
    }
  };

  const installUpdate = async () => {
    setUpdateState('installing');
    setUpdateError(null);
    try {
      await tauriInvoke('install_update');
    } catch (e) {
      setUpdateError((e as Error).message || String(e));
      setUpdateState('error');
    }
  };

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

        {IS_TAURI && (
          <div className="p-4 flex items-center justify-between gap-4">
            <div className="min-w-0">
              <div className="font-semibold">
                {L('软件更新', 'Software updates')}
                {appVersion && (
                  <span className="font-mono text-[11px] text-[var(--muted-foreground)] ml-1.5">
                    v{appVersion}
                  </span>
                )}
              </div>
              <div className="text-[var(--muted-foreground)] mt-0.5 break-words">
                {updateState === 'idle' &&
                  L(
                    '通过 GitHub Releases 检查新版本，下载并安装后自动重启',
                    'Check GitHub Releases for a newer build; download, install and restart automatically',
                  )}
                {updateState === 'checking' && L('正在检查更新...', 'Checking for updates...')}
                {updateState === 'latest' &&
                  L('已是最新版本。', "You're on the latest version.")}
                {updateState === 'available' && (
                  <>
                    {L(
                      `发现新版本 v${updateInfo?.version || ''}`,
                      `New version v${updateInfo?.version || ''} is available`,
                    )}
                    {updateInfo?.notes ? ` — ${updateInfo.notes}` : ''}
                  </>
                )}
                {updateState === 'installing' &&
                  L(
                    '正在下载并安装，完成后应用会自动重启...',
                    'Downloading and installing — the app will restart automatically...',
                  )}
                {updateState === 'error' &&
                  L(`检查更新失败：${updateError || ''}`, `Update failed: ${updateError || ''}`)}
              </div>
            </div>
            <div className="shrink-0">
              {updateState === 'available' ? (
                <button
                  onClick={installUpdate}
                  className="h-8 px-3 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] font-medium inline-flex items-center gap-1.5 hover:opacity-90 cursor-pointer"
                >
                  <Download className="w-3.5 h-3.5" />
                  {L('下载并安装', 'Download & install')}
                </button>
              ) : (
                <button
                  onClick={checkUpdate}
                  disabled={updateState === 'checking' || updateState === 'installing'}
                  className="h-8 px-3 rounded-lg border border-[var(--border)] hover:bg-[var(--secondary)] font-medium inline-flex items-center gap-1.5 shrink-0 cursor-pointer disabled:opacity-50"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 ${
                      updateState === 'checking' || updateState === 'installing'
                        ? 'animate-spin'
                        : ''
                    }`}
                  />
                  {L('检查更新', 'Check for updates')}
                </button>
              )}
            </div>
          </div>
        )}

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
