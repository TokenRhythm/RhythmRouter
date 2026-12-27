import { useEffect } from 'react';
import { RefreshCw, X } from 'lucide-react';
import { AgentLogo } from './AgentLogo';

export type AgentRestartAction = 'bind' | 'repair' | 'sync' | 'unbind' | 'override';

export interface AgentRestartNotice {
  agentId: string;
  agentName: string;
  configPath?: string;
  action: AgentRestartAction;
  detail?: string;
}

interface RestartGuide {
  steps: string[];
  tip?: string;
}

const AGENT_RESTART_GUIDES: Record<string, RestartGuide> = {
  'claude-desktop': {
    steps: [
      '右键系统托盘中的 Claude 图标选择「退出（Quit）」，确保后台进程完全关闭（仅关闭窗口不会重载配置）。',
      '重新打开 Claude Desktop，即可加载最新网关配置与模型下拉列表。',
    ],
    tip: '以后仅在 RhythmRouter 中调整模型优先级、API Key 或故障顺延策略时，无需重启 Claude Desktop。',
  },
  'claude-code': {
    steps: [
      '在当前终端中退出正在运行的 claude 会话（输入 /exit 或按 Ctrl + C）。',
      '重新执行 claude 命令启动新会话，即可读取最新的 settings.json 环境变量。',
    ],
    tip: 'Claude Code CLI 完成本次接管后，后续在 RhythmRouter 中增删模型、改优先级或开关语义路由都会实时生效，无需再次重启。',
  },
  codex: {
    steps: [
      '退出当前运行中的 Codex 会话（终端输入 /exit 或按 Ctrl + C；若使用桌面端/插件请完全退出）。',
      '重新启动 codex，即可自动加载 [model_providers.rhythm] 与同步的模型目录（输入 /model 可自由切换 RhythmRouter Auto 或模型池中的任意模型）。',
    ],
    tip: '仅在首次接管、还原或模型列表增删时需要重启 Codex；平时调整模型池优先级、思考档位或路由策略均实时生效。',
  },
  workbuddy: {
    steps: [
      '完全退出当前运行中的 WorkBuddy 客户端。',
      '重新打开 WorkBuddy，即可在模型选择器中看到同步后的最新模型列表。',
    ],
    tip: '仅在首次接管、还原或模型列表发生增删时才需要重启；平时调整优先级与路由规则均实时生效。',
  },
  dsh: {
    steps: [
      '关闭当前运行中的 DSH 进程或会话窗口。',
      '重新启动 DSH，即可自动加载更新后的 .env 与模型配置补丁。',
    ],
    tip: '平时调整模型池优先级或路由策略均在本地网关实时生效，无需重复重启。',
  },
  opencode: {
    steps: [
      '退出当前运行中的 OpenCode（桌面端请完全退出，CLI 端请退出并重新启动）。',
      '重新打开 OpenCode，在模型选择菜单中即可看到 RhythmRouter 供应商及其同步的模型列表。',
    ],
    tip: '仅在首次接管、还原或模型列表发生增删时需要重启；平时调整优先级与路由策略均实时生效。',
  },
  antigravity: {
    steps: [
      '完全退出当前运行中的 Antigravity（右键托盘图标退出，确保后台进程全部关闭；桌面版只在启动时读取网关配置）。',
      '重新打开 Antigravity，在模型选择器中即可看到 RhythmRouter Auto 及同步的模型列表。',
    ],
    tip: '仅在首次接管、还原或模型列表增删时需要重启；平时调整优先级与路由规则均在本地网关实时生效。',
  },
  zcode: {
    steps: [
      '右键系统托盘中的 ZCode 图标选择「退出」，确保后台进程完全关闭。',
      '重新打开 ZCode，在模型选择器中即可看到 RhythmRouter 供应商下的 RhythmRouter Auto 及全部启用模型。',
    ],
    tip: '仅在首次接管、还原或模型列表增删时需要重启；平时调整优先级、API Key 或故障顺延均实时生效。',
  },
};

function actionHeadline(action: AgentRestartAction, agentName: string): string {
  switch (action) {
    case 'bind':
      return `已接管 ${agentName} · 请重启以生效`;
    case 'repair':
      return `已修复 ${agentName} 配置漂移 · 请重启以生效`;
    case 'sync':
      return `已同步 ${agentName} 模型列表 · 请重启以刷新菜单`;
    case 'override':
      return `已更新 ${agentName} 模型配置 · 请重启以刷新菜单`;
    case 'unbind':
      return `已还原 ${agentName} 原始配置 · 请重启以生效`;
  }
}

interface Props {
  notice: AgentRestartNotice | null;
  onClose: () => void;
}

export function AgentRestartModal({ notice, onClose }: Props) {
  useEffect(() => {
    if (!notice) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' || e.key === 'Enter') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [notice, onClose]);

  if (!notice) return null;

  const guide = AGENT_RESTART_GUIDES[notice.agentId] ?? {
    steps: [
      `完全退出当前正在运行的 ${notice.agentName} 客户端或终端会话。`,
      `重新启动 ${notice.agentName}，使写入的新配置立即生效。`,
    ],
  };

  return (
    <div
      className="fixed inset-0 z-50 bg-black/45 backdrop-blur-[2px] flex items-center justify-center p-4"
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="agent-restart-modal-title"
        className="w-full max-w-md rounded-2xl border border-[var(--border)] bg-[var(--card)] shadow-2xl overflow-hidden text-xs"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-5 py-4 border-b border-[var(--border)] flex items-start justify-between gap-3">
          <div className="flex items-start gap-2.5 min-w-0">
            <div className="w-8 h-8 rounded-lg surface-subtle flex items-center justify-center shrink-0 mt-0.5">
              <AgentLogo agentId={notice.agentId} size={22} />
            </div>
            <div className="min-w-0">
              <h3
                id="agent-restart-modal-title"
                className="text-[14px] font-semibold tracking-tight text-[var(--foreground)]"
              >
                {actionHeadline(notice.action, notice.agentName)}
              </h3>
              <p className="text-[var(--muted-foreground)] mt-0.5 leading-relaxed">
                {notice.detail || '本地配置文件已无损原子写入完成。'}
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭"
            className="w-7 h-7 rounded-md text-[var(--muted-foreground)] hover:text-[var(--foreground)] hover:bg-[var(--secondary)] flex items-center justify-center shrink-0 cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="px-5 py-4 space-y-3.5">
          <div className="rounded-xl border border-[color-mix(in_srgb,var(--warning)_35%,var(--border))] bg-[color-mix(in_srgb,var(--warning)_8%,var(--card))] p-3.5 space-y-2">
            <div className="flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
              <RefreshCw className="w-3.5 h-3.5 text-[var(--warning)] shrink-0" />
              <span>需要重启 {notice.agentName} 才能生效</span>
            </div>
            <ol className="space-y-1.5 text-[var(--muted-foreground)] leading-relaxed list-decimal list-inside">
              {guide.steps.map((step, i) => (
                <li key={i}>{step}</li>
              ))}
            </ol>
          </div>

          {notice.configPath && (
            <div className="flex items-center gap-2 text-[11px] text-[var(--muted-foreground)]">
              <span className="shrink-0">已写入：</span>
              <code className="px-1.5 py-0.5 rounded bg-[var(--secondary)] text-[var(--foreground)] font-mono truncate">
                {notice.configPath}
              </code>
            </div>
          )}

          {guide.tip && (
            <div className="text-[11px] text-[var(--muted-foreground)] leading-relaxed">
              提示：{guide.tip}
            </div>
          )}
        </div>

        <div className="px-5 py-3 border-t border-[var(--border)] bg-[var(--background)]/50 flex justify-end">
          <button
            type="button"
            onClick={onClose}
            className="h-8 px-4 rounded-lg bg-[var(--primary)] text-[var(--primary-foreground)] hover:opacity-90 font-medium cursor-pointer"
          >
            我知道了
          </button>
        </div>
      </div>
    </div>
  );
}
