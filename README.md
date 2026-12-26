# RhythmRouter

跑在自己电脑上的模型网关：模型配置一次，多个 Agent 共用。

支持 Claude Code、Claude Desktop、Codex、DeepSeek Harness、OpenCode、ZCode、WorkBuddy 和 Antigravity。

## 下载
在 [Releases](https://github.com/TokenRhythm/RhythmRouter/releases/latest) 页面下载 `RhythmRouter_0.1.0_x64-setup-full.exe`（Windows x64，约 87 MB）。

- 已内置 OpenSquilla 语义路由模型，经模型方授权随安装包分发，判断在本机完成。
- 安装包没有代码签名，Windows 可能弹出安全提示。请只从本页下载，并用 `SHA256SUMS.txt` 核对。
- 网关默认只监听本机。对话内容会发给你自己配置的模型供应商。
- 接入 Agent 时会修改它的配置文件，断开时还原。

本仓库只提供安装包，不含源代码。第三方组件许可见 `THIRD_PARTY_LICENSES.txt`。
