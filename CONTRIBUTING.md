# 贡献指南

感谢你愿意为 RhythmRouter 做贡献！无论是修 bug、加一个 Agent 适配器、改进文档还是报告问题，都很有价值。

## 开发环境

- Windows 10 / 11 x64
- Rust stable（MSVC 工具链）：<https://rustup.rs>
- Node.js 22+ 与 pnpm 11+
- 可选：`npx -y @tauri-apps/cli@2` 用于桌面壳打包

```powershell
# 安装 Web 依赖并构建（结果会被 rust-embed 内嵌进二进制）
cd web
pnpm install
pnpm run build
cd ..

# 运行命令行守护进程（自动打开 http://127.0.0.1:3425/）
cargo run -- serve --no-open

# 运行全部测试
cargo test

# 格式化与静态检查
cargo fmt --all
cargo clippy --all-targets
```

> 提示：本地开发时建议用 `--data-dir` 或 `RHYTHM_DATA_DIR` 指向一个临时目录，避免污染 `~/.rhythm-router` 里的真实数据，也避免和已安装的 RhythmRouter 抢占 3425 端口（`--addr 127.0.0.1:3426`）。

## 提交 PR 之前

1. `cargo fmt --all -- --check` 通过；
2. `cargo test` 全部通过（CI 也会在 `windows-latest` 上跑）；
3. `cargo clippy --all-targets` 没有新增警告；
4. `cd web && pnpm run build` 通过（包含 `tsc --noEmit` 类型检查）；
5. 行为变化请补充对应的测试，并在 [CHANGELOG.md](CHANGELOG.md) 的「未发布」一节加一行说明。

## 新增一个 Agent 适配器

所有适配器都在 `src/adapter/` 下，实现 `AgentAdapter` trait：

- `detect` / `check_drift`：检测安装状态与配置是否被外部改动；
- `prepare_bind_with_plans` / `prepare_unbind`：**只渲染、不落盘**的预览版本，供 `preview_diff_with_plans` 展示 diff；
- `bind_with_plans` / `unbind`：真正写入前必须把原始配置存入 stash，解绑时无损还原；
- `supports_model_list`：是否支持向 Agent 同步模型清单；
- 模型条目中的上下文窗口 / 最大输出请使用 `plan_limits` / `auto_limits`（见 `src/adapter/mod.rs`），不要写死；
- 在 `AgentRegistry::default_with_home` 中注册，并在 `tests/agent_limits.rs` 添加渲染断言；
- 同步更新 `docs/architecture.md` 的 Agent 表格和 README 的「支持的 Agent」表格。

## 提交信息与分支

- 分支命名：`feat/<topic>`、`fix/<topic>`、`docs/<topic>`；
- 提交信息建议使用 Conventional Commits（`feat:` / `fix:` / `docs:` / `refactor:` / `test:` / `chore:`）；
- 一个 PR 尽量只做一件事，描述里写清楚「改了什么、为什么、怎么验证」。

## 代码风格

- Rust 以 `rustfmt` 为准；注释和用户可见文案以中文为主，标识符用英文；
- 前端遵循现有 React + TypeScript + Tailwind 写法，不引入重型状态管理库；
- 不提交 `target/`、`dist/`、`web/dist`、`.rhythm-router/`、`refs/` 等本地产物（已在 `.gitignore` 中忽略）；
- 不要提交任何真实的 API Key、Cookie、请求日志或带个人路径的抓包样本。

## 行为准则

参与本项目即表示你同意遵守 [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)。
