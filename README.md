<div align="center">

# RhythmRouter

**一个本地网关，统一接入所有 Coding Agent —— 多源 Token Plan 池化、逐 Query 语义路由、Cache-Aware 调度。**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)
![Rust](https://img.shields.io/badge/Rust-axum%20%2B%20tokio-orange.svg)
![Tauri](https://img.shields.io/badge/Desktop-Tauri%202-24C8DB.svg)
![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)

[中文](#rhythmrouter) · [English](#english)

</div>

---

## 为什么是 RhythmRouter

同时用 Claude Code、Claude Desktop、Codex、DSH、OpenCode、WorkBuddy、ZCode、Antigravity 的人，都会遇到同一组问题：

- **每个 Agent 都要单独配一遍模型、地址和 Key**，换一家上游就得全部改一次；
- **包月 Token Plan 有好几家**，不知道哪个还有额度、哪个快限流了，只能手动切；
- **简单请求也在烧最贵的模型**，而长任务、报错重试又容易掉到太弱的档位；
- **切模型就炸上下文**：thinking 签名、`cache_control`、工具调用 ID 格式不兼容，直接 400；
- **Agent 的配置被改坏了很难还原**。

RhythmRouter 是一个跑在本机的单一入口（默认 `http://127.0.0.1:3425`）：

1. **一次配置，所有 Agent 共享同一个模型池** —— 每个 Agent 通过 `/a/{agent_id}/v1/...` 接入，配置无损合并、原配置快照留存、一键还原；
2. **多源热切换** —— 锁定单一 Plan（Pinned）/ 池化故障转移（Failover）/ 逐 Query 语义路由（Smart）三种模式，切换不需要重启任何 Agent；
3. **逐 Query 语义路由** —— 启发式快路径 + 端侧 ONNX 双头模型判定「意图 × 复杂度档位 C0–C3」，简单请求走轻量模型，难题自动升档；
4. **Cache-Aware 会话粘性** —— 识别 tool loop 续跑轮，保护热缓存不被路由击穿；
5. **跨厂商协议互转** —— Anthropic Messages ↔ OpenAI Chat Completions ↔ OpenAI Responses，自动清洗不兼容字段；
6. **X-Ray 实时透视** —— 每一次请求为什么走了这个模型、耗时、用量、缓存命中，全都看得见。

## 支持的 Agent

| Agent | ID | 接入方式 | 配置文件 |
| :--- | :--- | :--- | :--- |
| Claude Code | `claude-code` | `ANTHROPIC_BASE_URL` 指向网关 | `~/.claude/settings.json` |
| Claude Desktop | `claude-desktop` | 推理模型清单 + 网关地址 | Claude Desktop 本地配置 |
| Codex | `codex` | 模型目录 + provider 配置 | Codex 本地配置 |
| DSH（DeepSeek Harness） | `dsh` | `llm-pi-ai` provider 指向网关 | `~/.dsh/profiles/<name>/cordis.patch.yml`、`~/.dsh/.env` |
| OpenCode | `opencode` | 自定义 provider | OpenCode 本地配置 |
| WorkBuddy | `workbuddy` | `vendor: "rhythm"` 条目 | `~/.workbuddy/models.json` |
| ZCode | `zcode` | 模型规则 + 网关地址 | ZCode 本地配置 |
| Antigravity | `antigravity` | Enterprise Gateway（OpenAI wire protocol） | `~/.gemini/config/config.json` |

所有适配器都遵循同一套规则：

- **无损合并**：只改 RhythmRouter 需要的字段，其余配置原样保留；绑定前把原配置写入 stash，解绑时完整还原；
- **漂移检测**：Agent 配置被外部改动后，控制台会提示重新同步；
- **模型列表同步**：把池里的模型、官方 context / max output 上限、思考档位写成各 Agent 认识的格式；
- **思考强度对齐**：以 TokenRhythm 官方模型目录的 `reasoningSupportedEfforts` 为准，启动时与每 6 小时自动刷新。

## 架构

```mermaid
flowchart LR
    A["Agents<br/>Claude Code · Codex · DSH · Antigravity · …"] -->|"/a/:agent_id/v1/..."| B["Gateway 入口"]
    B --> C["协议解码 → Canonical IR"]
    C --> D{"运行模式"}
    D -->|"Pinned / Failover"| H["Plan 池调度 · 429 冷却与漂移"]
    D -->|"Smart"| E["Session & Query 边界提取"]
    E -->|"tool_result 续跑"| H
    E -->|"新 User Query"| F["L1 启发式快路径 · L2 端侧 ONNX 双头"]
    F --> G["Cache-Aware 门控"]
    G --> H
    H --> I["历史清洗 & 协议编码"]
    I --> J["上游 Token Plan / API"]
    J -->|"SSE + usage 回填"| E
    G -.->|"异步落库 + SSE"| K["X-Ray 实时透视"]
```

更完整的设计说明见 [docs/architecture.md](docs/architecture.md)。

### 语义路由（Smart 模式）

| 层级 | 做什么 | 延迟 |
| :--- | :--- | :--- |
| L0 Tool Loop | 工具结果续跑轮沿用当前模型（连续报错时自动升档） | 0 ms |
| L1 启发式快路径 | 显式标签 `@c0`–`@c3`、极简确认词、纠错/吐槽词 | < 1 ms |
| L2 端侧双头模型 | BERT-60M INT8 意图头（new_task / continue / redo）+ BGE-small + LightGBM-380 复杂度头（C0–C3），纯 Rust 推理、零 Python 依赖 | ~16 ms |
| 后置护栏 | 低置信回退、能力门控（图片/超长上下文）、大上下文保底、思考档位推导 | — |

模型权重未就绪时自动降级到 L1 启发式打分，网关照常工作。

## 安装

### 方式一：安装包（推荐）

从 [Releases](https://github.com/TokenRhythm/RhythmRouter/releases/latest) 下载最新 Windows 安装包（已内置 OpenSquilla 语义路由模型，判断全部在本机完成）：

- `RhythmRouter_<version>_x64-setup.exe`（NSIS，按用户安装到 `%LOCALAPPDATA%\RhythmRouter`）
- 或 `RhythmRouter_<version>_x64_en-US.msi`

> 系统要求：Windows 10 / 11 x64，WebView2 Runtime（Windows 11 已内置）。

> **安全提示**
> - 安装包**没有代码签名**，Windows 可能弹出 SmartScreen“未知发布者”提示。请只从本仓库的 Releases 页面下载，并用仓库根目录的 `SHA256SUMS.txt` 核对安装包的 SHA-256。
> - 网关默认只监听本机 `127.0.0.1:3425`；对话内容会发送给你自己配置的模型供应商。
> - 接入 Agent 时会修改它的配置文件，断开/解绑时会从快照还原。详见 [SECURITY.md](SECURITY.md)。

### 方式二：独立可执行文件

```powershell
git clone https://github.com/TokenRhythm/RhythmRouter.git router
cd router
pwsh scripts/build-release.ps1
# 产物：dist\RhythmRouter.exe + dist\models\
```

双击 `RhythmRouter.exe` 即可启动网关并自动打开控制台 `http://127.0.0.1:3425/`。

### 方式三：从源码构建

前置条件：Rust stable（MSVC 工具链）、Node.js 22+、pnpm 11+。

```powershell
# 1) 构建 Web 控制台（会被内嵌进二进制）
cd web
pnpm install
pnpm run build
cd ..

# 2) 命令行守护进程
cargo build --release --bin rhythm        # → target\release\rhythm.exe

# 3) 桌面安装包（NSIS）
npx -y @tauri-apps/cli@2 build --bundles nsis
# → src-tauri\target\release\bundle\nsis\RhythmRouter_<version>_x64-setup.exe
```

运行测试：

```powershell
cargo test
```

## 快速开始

1. **启动** RhythmRouter（桌面应用，或 `rhythm serve`），打开 `http://127.0.0.1:3425/`。
2. **添加 Plan**：在「模型池」里登录 TokenRhythm 账号，或手动添加任意 OpenAI / Anthropic 兼容端点（Base URL、API Key、模型名）。
3. **绑定 Agent**：在「Agent」页选择要接管的 Agent，点击绑定。RhythmRouter 会先快照原配置，再写入网关地址与模型清单。
4. **同步模型列表**：添加或更新 Plan 后，点一次「同步模型列表」，让各 Agent 拿到最新的模型、上下文上限与思考档位。
5. **重启 Agent**（部分 Agent 只在启动时读取配置，例如 Antigravity 桌面版），之后它的所有请求都会经过 RhythmRouter。
6. 想还原时，点「解绑」即可恢复绑定前的原始配置。

### 路由模式

| 模式 | 行为 |
| :--- | :--- |
| `pinned` | 固定使用某一个 Plan |
| `failover` | 按权重在池内调度，遇到 429 / 5xx 自动冷却并漂移 |
| `smart` | 每个新 User Query 经过语义路由选择档位与模型；可配合 `shadow` 只观察不生效 |

### 思考强度变体

对 Antigravity 这类不支持运行时调档的 Agent，RhythmRouter 会为每个思考档位生成一条模型条目（`modelId` 形如 `rhythm/<plan>@xhigh`，`displayName` 形如 `rhythm/<plan> (XHigh)`），并在网关侧解析 `@<level>` 后缀，去掉后缀按基础模型路由并覆盖 `reasoning_effort`。

## CLI

```text
rhythm [--data-dir <DIR>] <COMMAND>

serve   [--addr 127.0.0.1:3425] [--no-open]   启动网关与控制台
agents  [--gateway URL]                       查看已检测到的 Agent 及绑定状态
bind    <agent-id|all> [--gateway URL]        绑定 Agent
unbind  <agent-id|all>                        还原 Agent 原始配置
switch  <pinned|failover|smart> [--plan ID] [--shadow true|false]
status                                        查看当前模式与已配置的 Plan
models  [status|download] [--mirror URL]      查看 / 下载端侧 ONNX 路由模型
```

## 环境变量

| 变量 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `RHYTHM_DATA_DIR` | `~/.rhythm-router` | 数据目录（`rhythm.redb`、用户模型等），也可用 `--data-dir` |
| `RHYTHM_MAX_BODY_MB` | `32` | 网关请求体上限（MiB）。Agent 每轮都会重发完整历史并内联图片，默认值远高于 axum 的 2 MB；超限返回协议风格 413 并记入 X-Ray |
| `RUST_LOG` | `info` | 日志级别（tracing `EnvFilter` 语法） |
| `ORT_DYLIB_PATH` | — | 手动指定 ONNX Runtime 动态库路径 |
| `TOKENRHYTHM_ORIGIN` | `https://tokenrhythm.studio` | 仅开发/测试用：覆盖 TokenRhythm 上游地址 |

## 仓库结构

```text
router/
├── src/                  # Rust 核心：adapter / gateway / protocol / pool / semantic / session / store / api
├── src-tauri/            # Tauri v2 桌面壳（NSIS / MSI 打包）
├── web/                  # React + Vite + Tailwind 控制台（构建后内嵌进二进制）
├── assets/models/        # 端侧 ONNX 路由模型 + ONNX Runtime（打包进安装包）
├── docs/architecture.md  # 架构与接口设计
├── scripts/              # 发布脚本、模型导出脚本
└── tests/                # 端到端与适配器测试
```

## 贡献

欢迎 Issue 和 PR！开始之前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告，不要直接开公开 Issue。

## 许可

[MIT](LICENSE)。第三方组件与模型见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)；随安装包分发的全部 Rust 依赖许可原文见 [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)。

RhythmRouter 是独立开源项目，与 Anthropic、OpenAI、Google 及其他被接入的 Agent / 模型厂商无关联，相关名称与商标归各自所有者所有。

---

## English

**RhythmRouter** is a local-first, multi-agent LLM gateway and semantic router for Windows. One endpoint (`http://127.0.0.1:3425`) sits between your coding agents (Claude Code, Claude Desktop, Codex, DSH, OpenCode, WorkBuddy, ZCode, Antigravity) and your upstream Token Plans / API keys.

- **Bind once, share one pool** — lossless config merge, stashed snapshots, one-click restore, drift detection, model-list sync.
- **Hot-switch routing modes** — `pinned`, `failover` (weighted pool with 429 cooldown), `smart` (per-query semantic routing with an on-device ONNX dual-head model: intent + complexity tier C0–C3, ~16 ms, zero Python), plus `shadow` mode.
- **Cache-aware session gating** — tool-loop turns stay on the current model to keep prompt caches hot.
- **Protocol translation** — Anthropic Messages ↔ OpenAI Chat Completions ↔ OpenAI Responses, with cross-vendor history sanitization.
- **X-Ray observability** — see why every request was routed where it was, with latency, usage and cache hits.

**Quick start:** download the installer from Releases → open the console → add a plan → bind your agents → sync model lists → restart the agent.

**Build from source:** Rust stable + Node 20 + pnpm 9. `cd web && pnpm install && pnpm run build`, then `cargo build --release --bin rhythm` or `npx -y @tauri-apps/cli@2 build --bundles nsis`.

Licensed under [MIT](LICENSE).
