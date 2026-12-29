<div align="center">

<img src="docs/images/hero.zh.png" alt="RhythmRouter — 一个本地网关，统一接入所有 Coding Agent" width="100%" />

# RhythmRouter

**一个本地网关，统一接入所有 Coding Agent —— 多源 Token Plan 池化、逐 Query 语义路由、Cache-Aware 调度。**

[![CI](https://github.com/TokenRhythm/RhythmRouter/actions/workflows/ci.yml/badge.svg)](https://github.com/TokenRhythm/RhythmRouter/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/TokenRhythm/RhythmRouter?color=blue)](https://github.com/TokenRhythm/RhythmRouter/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)
![Rust](https://img.shields.io/badge/Rust-axum%20%2B%20tokio-orange.svg)
![Tauri](https://img.shields.io/badge/Desktop-Tauri%202-24C8DB.svg)

[English](README.md) · [简体中文](README.zh-CN.md)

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

## 截图

**演示** —— 在路由试跑台里输入一个问题，再到 X-Ray 里看它如何决策：

![演示 — 路由试跑台与 X-Ray](docs/images/demo.gif)

> 界面支持中文 / English 双语，可在「设置 → 界面语言」即时切换；英文版 README 与落地页使用英文界面截图（`docs/images/en/`）与英文演示 GIF（`docs/images/demo.en.gif`）。

<table>
<tr>
<td width="50%"><img src="docs/images/plans.png" alt="统一模型池" /><br/><sub><b>统一模型池</b> — 按端点聚合、优先级、权重与故障顺延</sub></td>
<td width="50%"><img src="docs/images/studio.png" alt="智能语义路由" /><br/><sub><b>智能语义路由</b> — C0–C3 档位绑定、快路径规则、Cache-Aware 门控、实时试跑</sub></td>
</tr>
<tr>
<td colspan="2"><img src="docs/images/xray.png" alt="实时透视 X-Ray" /><br/><sub><b>X-Ray</b> — 每次请求的路由判定、档位分布、费用与缓存核算、校准反馈</sub></td>
</tr>
</table>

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

## 与其他方案的区别

RhythmRouter 专注「Agent 侧」问题——把多个 Agent 绑到同一个池——并在此之上做逐 Query 语义路由。它不是通用云端 LLM 网关。

| | **RhythmRouter** | LiteLLM | claude-code-router | cc-switch | OpenRouter |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 形态 | 本地网关 + 桌面应用 | Python 代理 / SDK | 本地代理 | 桌面配置切换器 | 托管云路由 |
| 本地运行 | ✅ | ✅ | ✅ | ✅ | ❌ |
| 多 Agent 配置绑定 | **8 个 Agent，快照可还原** | —（需手动配置客户端） | 仅 Claude Code | 切换 provider 配置 | — |
| 多 Plan 池化与故障转移 | ✅（权重、429 冷却） | ✅（virtual key、fallback） | — | — | 云端 |
| 逐 Query 语义路由 | **意图 + C0–C3 复杂度，端侧 ONNX** | 按成本 / 延迟 / 权重 | 自定义 JS 路由 | — | 由客户端选模型 |
| Cache-Aware 会话门控 | ✅ | — | — | — | — |
| 协议互转 | Anthropic ↔ OpenAI Chat ↔ Responses | 多 provider | Claude ↔ OpenAI | — | OpenAI 兼容 |
| 模型上限 / 档位同步到 Agent | ✅ | — | — | — | — |

<sub>对比基于撰写时（2026 年 12 月）各项目的公开文档，仅供参考；如有出入欢迎 PR 指正。</sub>

网关开销与路由决策由 [`bench/run_bench.py`](bench/run_bench.py) 在固定提示集上测量；最新数据与说明见 [docs/benchmark.md](docs/benchmark.md)。

## 安装

### 方式一：安装包（推荐）

从 [Releases](https://github.com/TokenRhythm/RhythmRouter/releases/latest) 下载最新 Windows 安装包（已内置 OpenSquilla 语义路由模型，判断全部在本机完成）：

- **Windows x64**：`RhythmRouter_<version>_x64-setup.exe`（NSIS，按用户安装到 `%LOCALAPPDATA%\RhythmRouter`）或 `RhythmRouter_<version>_x64_en-US.msi`
- **macOS（universal，Apple Silicon + Intel）**：`RhythmRouter_<version>_universal.dmg`
- **Linux x64**：`RhythmRouter_<version>_amd64.deb` 或 `RhythmRouter_<version>_amd64.AppImage`

> 系统要求：Windows 10 / 11 x64（WebView2 Runtime，Windows 11 已内置）或 macOS 10.15+。
> 桌面端内置自动更新：在「设置 → 软件更新」中检查 GitHub Releases，一键下载、校验签名、安装并重启。

> **安全提示**
> - 安装包**没有代码签名**，macOS 构建也尚未公证：Windows 可能弹出 SmartScreen“未知发布者”提示，macOS 首次打开需右键 → 打开。请只从本仓库的 Releases 页面下载，并用仓库根目录的 `SHA256SUMS.txt` 核对安装包的 SHA-256。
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

## 常见问题

<details>
<summary><b>必须用 TokenRhythm 账号吗？</b></summary>

不需要。TokenRhythm 只是默认的模型上限与思考档位目录来源，你可以手动添加任意 OpenAI / Anthropic 兼容端点，把 RhythmRouter 当纯本地网关用。
</details>

<details>
<summary><b>支持哪些平台？</b></summary>

Windows 10/11 x64、macOS（universal 构建，同时支持 Apple Silicon 与 Intel，10.15+）和 Linux x64（`.deb` / `.AppImage`），均由同一套多平台工作流从同一份源码构建。macOS 构建暂未公证（首次打开需右键 → 打开），Linux 构建的测试覆盖不如 Windows；欢迎反馈问题。
</details>

<details>
<summary><b>会把我的数据发到哪里吗？</b></summary>

没有遥测。请求只会发给你自己配置的上游端点。本地数据库 `~/.rhythm-router/rhythm.redb` 保存设置、API Key 和 X-Ray 日志（含请求片段），请像保护 Key 一样保护它。
</details>

<details>
<summary><b>为什么 Windows 会弹安全警告？</b></summary>

安装包还没有代码签名。请用仓库里的 `SHA256SUMS.txt` 校验下载文件；代码签名在路线图上。
</details>

<details>
<summary><b>Antigravity 里模型数量比池里少？</b></summary>

Antigravity 对自定义网关模型有 32 条上限。RhythmRouter 会把每个 Plan 按思考档位展开成多条条目，Plan 很多时可能超出上限被截断。遇到时减少 Plan 数量或档位数即可。
</details>

<details>
<summary><b>能把 RhythmRouter 部署到服务器吗？</b></summary>

它是面向本机单用户的工具，默认只监听 `127.0.0.1`。把控制面 API 暴露到网络等于把 API Key 交给任何能访问它的人，请不要在没有任何鉴权层的情况下这样做。
</details>

## 路线图

- [x] macOS / Linux 构建（macOS universal dmg、Linux deb / AppImage；尚未签名与公证）
- [x] 控制台英文界面 / i18n（中 / 英双语，首次启动跟随系统语言，可在「设置 → 界面语言」即时切换）
- [x] Tauri 自动更新（minisign 签名的更新包，「设置 → 软件更新」）
- [ ] 代码签名与 macOS 公证
- [ ] 更多 Agent 适配器（欢迎告诉我们你在用哪个）
- [x] 公开网关基准测试（[`bench/run_bench.py`](bench/run_bench.py)，结果见 [docs/benchmark.md](docs/benchmark.md)）
- [ ] 文档站

## 贡献

欢迎 Issue 和 PR！开始之前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告，不要直接开公开 Issue。中英文贡献都可以。

## 许可

[MIT](LICENSE)。第三方组件与模型见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)；随安装包分发的全部 Rust 依赖许可原文见 [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)。

RhythmRouter 是独立开源项目，与 Anthropic、OpenAI、Google 及其他被接入的 Agent / 模型厂商无关联，相关名称与商标归各自所有者所有。
