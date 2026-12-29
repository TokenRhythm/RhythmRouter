# 更新日志

本项目遵循 [语义化版本](https://semver.org/lang/zh-CN/) 与 [Keep a Changelog](https://keepachangelog.com/zh-CN/) 格式。

## [0.1.3] - 2026-12-29

网关 SSE 保活修复、全新双语落地页与三个新官方供应商预设。

### 新增

- 公开基准测试：`bench/run_bench.py`（本地 mock 上游，测量网关开销与路由决策），结果见 `docs/benchmark.md`。
- 新增供应商预设：OpenAI 官方 API、Google Gemini 官方 API（OpenAI 兼容端点）、MiniMax 官方 API（国内站 `api.minimax.cn/v1`）；`pricing.rs` 补齐 MiniMax M3 / M3.1-Flash 与 OpenAI `gpt-5.4-mini` / `gpt-6.x` 等子型号价目。
- 全新落地页（`docs/index.html`）：中英双语切换、深色 / 浅色主题、按系统显示下载按钮，Latest updates 由 `CHANGELOG.md` 自动生成（`scripts/gen_site_updates.py` + `site-updates` 工作流）。

### 修复

- 修复 Claude Code 长上下文对话时出现「No response from the gateway」：Anthropic 流式请求等待上游超过 1.5 秒后立即返回 200 SSE 并每 10 秒发送 `event: ping` 保活；翻译层把上游 `: ping` 注释行转成 `ping` 事件透传，空流或上游错误载荷改为返回 Anthropic `error` 事件，不再发送缺少 `message_start` 的 `message_delta` / `message_stop`。
- 修复 SHA256SUMS 任务找不到嵌套构建产物目录的问题，Release 附带全部安装包的校验和（`SHA256SUMS.txt`）。

### 变更

- README 首图换成品牌横幅（`docs/images/hero.png` / `hero.zh.png`）。

## [0.1.2] - 2026-12-28

桌面端自动更新、macOS 与 Linux 安装包、中英双语控制台。

### 新增

- 控制台英文界面：中 / 英双语，首次启动跟随系统语言，可在「设置 → 界面语言」即时切换，无需重启；英文 README、落地页与演示 GIF 改用英文界面截图（`docs/images/en/`、`docs/images/demo.en.gif`）。
- 自动更新：桌面端「设置 → 软件更新」检查 GitHub Releases，一键下载、安装并重启；更新包使用 minisign 签名校验。
- macOS（universal，Apple Silicon + Intel）与 Linux x64（`.deb` / `.AppImage`）桌面安装包，与 Windows 安装包由同一套多平台工作流构建。
- 新增演示 GIF（`docs/images/demo.gif` 中文、`docs/images/demo.en.gif` 英文）。

### 变更

- 依赖安全升级：zip 2.6.1 → 9.10.1，修复全部 Dependabot 告警；`extract_single_zip_entry` 适配 zip 9 的 `ZipFile::name()` 返回值并新增单元测试。
- 更新 `THIRD_PARTY_LICENSES.txt`（zip 9.10.1、zlib-rs 0.6.10、constant_time_eq、typed-path、zeroize_derive）。

### 说明

- Windows 安装包仍未做代码签名，macOS 构建未做公证：Windows 可能弹 SmartScreen 提示，macOS 首次打开需右键 → 打开；代码签名与公证在路线图上。

## [0.1.1] - 2026-12-28

首个开源源码版本：从本仓库源码经 GitHub Actions 构建并发布 Windows 安装包（NSIS / MSI）。

### 变更

- 开源就绪：仓库结构整理，ONNX 路由模型移入 `assets/models/`，随源码与安装包分发；新增 README、LICENSE、CONTRIBUTING、SECURITY、THIRD_PARTY_NOTICES 与 Issue/PR 模板。
- 新增 CI 工作流：`cargo fmt --check`、`cargo test`、`cargo clippy`、Web 类型检查与构建。
- 安装包改为由 `v*` tag 触发的 GitHub Actions 自动构建，并创建 Release 草稿。
- 修复上游拒绝思考/推理参数时的自动降级逻辑（`true || e` 逻辑冗余）。
- 依赖更新：tokio 1.55、serde 1.0.230、serde_json 1.0.157、chrono、uuid、tracing、thiserror 等小版本；Web 端 typescript 5.9、lucide-react、@vitejs/plugin-react 小版本。

## [0.1.0] - 2026-12

首个公开版本。

### 新增

- 本地多 Agent LLM 网关（默认 `127.0.0.1:3425`）：Anthropic Messages、OpenAI Chat Completions、OpenAI Responses 入口，支持 `/a/{agent_id}/v1/...` 按 Agent 前缀与流式 SSE。
- 8 个 Agent 适配器：Claude Code、Claude Desktop、Codex、DSH、OpenCode、WorkBuddy、ZCode、Antigravity。无损配置合并、原配置 stash 还原、漂移检测、模型清单同步。
- Token Plan 池与三种路由模式：`pinned` / `failover`（权重调度、429 冷却与漂移）/ `smart`（逐 Query 语义路由，支持 `shadow` 观察模式）。
- 端侧语义路由：L1 启发式快路径 + OpenSquilla 双头 ONNX 模型（BERT-60M INT8 意图头 + BGE-small + LightGBM-380 复杂度头）+ 后置护栏；模型缺失时自动降级到启发式。
- Cache-Aware 会话门控与 tool loop 续跑识别。
- X-Ray 实时透视（SSE 流）、路由反馈与 Playground。
- 模型能力同步：启动时及每 6 小时从 TokenRhythm 官方目录刷新 context window、max output tokens 与 `reasoningSupportedEfforts`；各适配器按真实上限写入，输出上限取 `min(官方, Agent 上限, context/4)`。
- Antigravity 思考强度变体：每个档位生成一条模型条目（`@low/@medium/@high/@xhigh/@max` 后缀），网关解析后缀并覆盖 `reasoning_effort`。
- Tauri v2 桌面壳（NSIS / MSI）与内嵌 Web 控制台；独立可执行文件模式（`rhythm.exe`）。
- 网关请求体上限默认 32 MiB（`RHYTHM_MAX_BODY_MB` 可配），超限返回协议风格 413 并写入 X-Ray。
- GitHub Actions：Windows 安装包构建与 Release 草稿发布、CI（fmt / test / clippy / web build）。

[未发布]: https://github.com/TokenRhythm/RhythmRouter/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.3
[0.1.2]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.2
[0.1.1]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.1
[0.1.0]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.0
