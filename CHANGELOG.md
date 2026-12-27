# 更新日志

本项目遵循 [语义化版本](https://semver.org/lang/zh-CN/) 与 [Keep a Changelog](https://keepachangelog.com/zh-CN/) 格式。

## [未发布]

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

[未发布]: https://github.com/openvictory/rhythm-router/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/openvictory/rhythm-router/releases/tag/v0.1.0
