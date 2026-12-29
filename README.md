<div align="center">

<img src="docs/images/hero.png" alt="RhythmRouter — one local gateway for all your coding agents" width="100%" />

# RhythmRouter

**One local gateway for all your coding agents — pool multiple Token Plans, route every query semantically, keep prompt caches hot.**

[![CI](https://github.com/TokenRhythm/RhythmRouter/actions/workflows/ci.yml/badge.svg)](https://github.com/TokenRhythm/RhythmRouter/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/TokenRhythm/RhythmRouter?color=blue)](https://github.com/TokenRhythm/RhythmRouter/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)
![Rust](https://img.shields.io/badge/Rust-axum%20%2B%20tokio-orange.svg)
![Tauri](https://img.shields.io/badge/Desktop-Tauri%202-24C8DB.svg)

[English](README.md) · [简体中文](README.zh-CN.md)

</div>

---

## The problem

If you run more than one coding agent — Claude Code, Claude Desktop, Codex, Antigravity, DSH, OpenCode, WorkBuddy, ZCode — you already know the drill:

- **Every agent needs its own model, endpoint and key**, and switching upstreams means editing every one of them.
- **You have several monthly Token Plans** and no idea which one still has quota, which is rate-limited, or which is cheapest for the current task.
- **Trivial requests burn your most expensive model**, while hard ones (debugging, architecture) end up on a model that's too weak.
- **Switching models mid-session breaks the context**: thinking signatures, cache breakpoints and tool-call ID formats are not portable, and you get a 400.
- **An agent's config gets mangled** and you have no clean way to get back to where you were.

## What RhythmRouter does

RhythmRouter is a single local endpoint (default `http://127.0.0.1:3425`) that sits between your agents and your upstream providers:

1. **Bind once, share one pool.** Each agent talks to `/a/{agent_id}/v1/...`. Configs are merged losslessly, the original is snapshotted, and unbinding restores it exactly.
2. **Hot-switch routing.** `pinned` (one plan), `failover` (weighted pool with 429 cooldown and drift), or `smart` (per-query semantic routing, with a `shadow` observe-only mode).
3. **Route every query.** A heuristic fast path plus an on-device ONNX dual-head model classify intent (`new_task` / `continue` / `redo`) and complexity (`C0`–`C3`) in ~16 ms — no Python, no cloud call.
4. **Keep caches hot.** Cache-aware session gating detects tool-loop turns and keeps them on the current model instead of breaking the prompt cache.
5. **Translate protocols.** Anthropic Messages ↔ OpenAI Chat Completions ↔ OpenAI Responses, with cross-vendor history sanitization.
6. **See every decision.** X-Ray shows why a request went where it went: engine, tier probabilities, latency, tokens, cost, and cache actions.

## Screenshots

**Demo** — try a query in the routing playground and watch X-Ray log the decisions:

![Demo — routing playground and X-Ray](docs/images/demo.en.gif)

<table>
<tr>
<td width="50%"><img src="docs/images/en/plans.png" alt="Unified model pool" /><br/><sub><b>Unified model pool</b> — plans pooled by endpoint, priority order, weights, failover</sub></td>
<td width="50%"><img src="docs/images/en/studio.png" alt="Semantic routing" /><br/><sub><b>Semantic routing</b> — C0–C3 tier bindings, fast-path rules, Cache-Aware gate, live playground</sub></td>
</tr>
<tr>
<td colspan="2"><img src="docs/images/en/xray.png" alt="X-Ray" /><br/><sub><b>X-Ray</b> — per-request route verdict, tier distribution, cost and cache accounting, calibration feedback</sub></td>
</tr>
</table>

> The desktop console is a local web UI embedded in the binary. It ships in English and Simplified Chinese: the interface follows your system language on first launch, and you can switch it anytime under **Settings → Language**.

## Supported agents

| Agent | ID | How it connects | Config file |
| :--- | :--- | :--- | :--- |
| Claude Code | `claude-code` | `ANTHROPIC_BASE_URL` points at the gateway | `~/.claude/settings.json` |
| Claude Desktop | `claude-desktop` | inference model list + gateway URL | Claude Desktop local config |
| Codex | `codex` | model catalog + provider config | Codex local config |
| DSH (DeepSeek Harness) | `dsh` | `llm-pi-ai` provider points at the gateway | `~/.dsh/profiles/<name>/cordis.patch.yml`, `~/.dsh/.env` |
| OpenCode | `opencode` | custom provider | OpenCode local config |
| WorkBuddy | `workbuddy` | `vendor: "rhythm"` entry | `~/.workbuddy/models.json` |
| ZCode | `zcode` | model rules + gateway URL | ZCode local config |
| Antigravity | `antigravity` | Enterprise Gateway (OpenAI wire protocol) | `~/.gemini/config/config.json` |

Every adapter follows the same rules:

- **Lossless merge** — only the fields RhythmRouter needs are touched; everything else is preserved. The previous config is stashed before binding and restored on unbind.
- **Drift detection** — if an agent's config changes outside RhythmRouter, the console flags it so you can re-sync.
- **Model list & limits sync** — models, context windows, max output tokens and reasoning efforts are written in the format each agent understands.
- **Thinking-effort alignment** — effort levels come from TokenRhythm's public model catalog (`reasoningSupportedEfforts`), refreshed at startup and every 6 hours.

## How it works

```mermaid
flowchart LR
    A["Agents<br/>Claude Code · Codex · DSH · Antigravity · …"] -->|"/a/:agent_id/v1/..."| B["Gateway entry"]
    B --> C["Protocol decode → Canonical IR"]
    C --> D{"Routing mode"}
    D -->|"Pinned / Failover"| H["Plan pool · 429 cooldown & drift"]
    D -->|"Smart"| E["Session & query boundary"]
    E -->|"tool_result continuation"| H
    E -->|"new user query"| F["L1 heuristic fast path · L2 on-device ONNX dual head"]
    F --> G["Cache-Aware gate"]
    G --> H
    H --> I["History sanitize & protocol encode"]
    I --> J["Upstream Token Plans / APIs"]
    J -->|"SSE + usage feedback"| E
    G -.->|"async persist + SSE"| K["X-Ray"]
```

### Semantic routing (Smart mode)

| Layer | What it does | Latency |
| :--- | :--- | :--- |
| L0 Tool loop | Continuation turns stay on the current model (auto-upgrade after repeated tool errors) | 0 ms |
| L1 heuristic fast path | Explicit tags `@c0`–`@c3`, trivial acknowledgements, "redo / that's wrong" detection | < 1 ms |
| L2 on-device dual head | BERT-60M INT8 intent head (`new_task` / `continue` / `redo`) + BGE-small + LightGBM-380 complexity head (`C0`–`C3`), pure Rust inference, zero Python | ~16 ms |
| Post-guards | low-confidence fallback, capability gate (images / oversized context), large-context floor, thinking-mode derivation | — |

If the model weights are missing, RhythmRouter degrades to the L1 heuristics — the gateway keeps working.

## How it compares

RhythmRouter focuses on the *agent-side* problem — binding many agents to one pool — while adding semantic per-query routing. It is not a general-purpose cloud LLM gateway.

| | **RhythmRouter** | LiteLLM | claude-code-router | cc-switch | OpenRouter |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Form factor | Local gateway + desktop app | Python proxy / SDK | Local proxy | Desktop config switcher | Hosted cloud router |
| Runs locally | Yes | Yes | Yes | Yes | No |
| Multi-agent config binding | **8 agents, stashed & restorable** | — (clients configured manually) | Claude Code only | Switches provider configs | — |
| Multi-plan pool & failover | Yes (weights, 429 cooldown) | Yes (virtual keys, fallbacks) | — | — | Cloud-side |
| Per-query semantic routing | **Intent + C0–C3 complexity, on-device ONNX** | Cost / latency / weight based | Custom JS router | — | Model selection by client |
| Cache-aware session gating | Yes | — | — | — | — |
| Protocol translation | Anthropic ↔ OpenAI Chat ↔ Responses | Many providers | Claude ↔ OpenAI | — | OpenAI-compatible |
| Model limits & effort sync to agents | Yes | — | — | — | — |

<sub>Comparison reflects public documentation at the time of writing (December 2026), for orientation only. Corrections are welcome via PR.</sub>

Gateway overhead and routing decisions on a fixed prompt set are measured by [`bench/run_bench.py`](bench/run_bench.py); the latest numbers and caveats are in [docs/benchmark.md](docs/benchmark.md).

## Install

### Option 1 — Installer (recommended)

Download from [Releases](https://github.com/TokenRhythm/RhythmRouter/releases/latest):

- **Windows x64**: `RhythmRouter_<version>_x64-setup.exe` (NSIS, per-user install into `%LOCALAPPDATA%\RhythmRouter`) or `RhythmRouter_<version>_x64_en-US.msi`
- **macOS (universal, Apple Silicon + Intel)**: `RhythmRouter_<version>_universal.dmg`
- **Linux x64**: `RhythmRouter_<version>_amd64.deb` or `RhythmRouter_<version>_amd64.AppImage`

> Windows requires Windows 10 / 11 x64 with the WebView2 runtime (preinstalled on Windows 11); macOS requires 10.15+.
> Desktop builds include an auto-updater: **Settings → Software updates** checks GitHub Releases, downloads, verifies the signature and restarts.

> **Security notes**
> - Installers are **not code-signed** yet and the macOS build is not notarized: Windows SmartScreen may warn about an unknown publisher, and on macOS you need to right-click → Open the first time. Download only from this repository's Releases page and verify the SHA-256 against [`SHA256SUMS.txt`](SHA256SUMS.txt).
> - The gateway binds to `127.0.0.1:3425` only. Conversations go to the providers *you* configure.
> - Binding an agent modifies its config file; unbinding restores the stashed original. See [SECURITY.md](SECURITY.md).

### Option 2 — Standalone executable

```powershell
git clone https://github.com/TokenRhythm/RhythmRouter.git router
cd router
pwsh scripts/build-release.ps1
# output: dist\RhythmRouter.exe + dist\models\
```

Double-click `RhythmRouter.exe` — it starts the gateway and opens the console at `http://127.0.0.1:3425/`.

### Option 3 — Build from source

Prerequisites: Rust stable (MSVC toolchain), Node.js 22+, pnpm 11+.

```powershell
# 1) Build the web console (it gets embedded into the binary)
cd web
pnpm install
pnpm run build
cd ..

# 2) CLI daemon
cargo build --release --bin rhythm        # → target\release\rhythm.exe

# 3) Desktop installer (NSIS)
npx -y @tauri-apps/cli@2 build --bundles nsis
# → src-tauri\target\release\bundle\nsis\RhythmRouter_<version>_x64-setup.exe
```

Run the tests:

```powershell
cargo test
```

## Quick start

1. **Start RhythmRouter** (desktop app, or `rhythm serve`) and open `http://127.0.0.1:3425/`.
2. **Add a plan.** Sign in to TokenRhythm in the console, or add any OpenAI / Anthropic compatible endpoint manually (base URL, API key, model).
3. **Bind your agents.** Pick an agent on the Agents page and bind it. RhythmRouter snapshots the original config, then writes the gateway URL and model list.
4. **Sync model lists** after adding or changing plans, so each agent picks up the latest models, context limits and reasoning efforts.
5. **Restart the agent** if it only reads its config at launch (e.g. Antigravity desktop), and from then on all of its requests flow through RhythmRouter.
6. Unbind at any time to restore the original config.

### Routing modes

| Mode | Behavior |
| :--- | :--- |
| `pinned` | Always use one plan |
| `failover` | Weighted scheduling across the pool, with 429 / 5xx cooldown and drift |
| `smart` | Semantic per-query routing by tier and model; combine with `shadow` for observe-only |

### Thinking-effort variants

For agents that can't switch reasoning effort at runtime (such as Antigravity), RhythmRouter lists one model entry per effort level (`modelId` like `rhythm/<plan>@xhigh`, `displayName` like `rhythm/<plan> (XHigh)`). The gateway parses the `@<level>` suffix, strips it before routing, and overrides `reasoning_effort` upstream.

## CLI

```text
rhythm [--data-dir <DIR>] <COMMAND>

serve   [--addr 127.0.0.1:3425] [--no-open]   Start the gateway and console
agents  [--gateway URL]                       Show detected agents and binding status
bind    <agent-id|all> [--gateway URL]        Bind agents to the gateway
unbind  <agent-id|all>                        Restore original agent configs
switch  <pinned|failover|smart> [--plan ID] [--shadow true|false]
status                                        Show routing mode and configured plans
models  [status|download] [--mirror URL]      Inspect / download on-device ONNX routing models
```

## Environment variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `RHYTHM_DATA_DIR` | `~/.rhythm-router` | Data directory (`rhythm.redb`, user models). Also `--data-dir` |
| `RHYTHM_MAX_BODY_MB` | `32` | Gateway request body limit in MiB. Agents resend the full history with inline images every turn, so the default is far above axum's 2 MB; oversized requests get a protocol-shaped 413 and an X-Ray entry |
| `RUST_LOG` | `info` | Log level (tracing `EnvFilter` syntax) |
| `ORT_DYLIB_PATH` | — | Override the ONNX Runtime dynamic library path |
| `TOKENRHYTHM_ORIGIN` | `https://tokenrhythm.studio` | Development / testing only: override the TokenRhythm upstream |

## FAQ

<details>
<summary><b>Do I need a TokenRhythm account?</b></summary>

No. TokenRhythm is the default catalog used for model limits and reasoning-effort metadata, but you can add any OpenAI / Anthropic compatible endpoint manually and use RhythmRouter purely as a local gateway.
</details>

<details>
<summary><b>Which platforms are supported?</b></summary>

Windows 10/11 x64, macOS (universal build for Apple Silicon and Intel, 10.15+) and Linux x64 (`.deb` / `.AppImage`) — all built from the same source by one multi-platform workflow. The macOS build is not notarized yet (right-click → Open on first launch) and the Linux build has received less testing than Windows; issues are welcome.
</details>

<details>
<summary><b>Does RhythmRouter send my data anywhere?</b></summary>

No telemetry. Requests go only to the upstream endpoints you configure. The local database (`~/.rhythm-router/rhythm.redb`) stores your settings, API keys and X-Ray logs (which include request excerpts) — protect that file like you protect your keys.
</details>

<details>
<summary><b>Why does Windows SmartScreen warn me?</b></summary>

The installers are not code-signed yet. Verify the download against `SHA256SUMS.txt` from this repository; code signing is on the roadmap.
</details>

<details>
<summary><b>Is the console UI available in English?</b></summary>

Yes. The console ships in English and Simplified Chinese. It follows your system language on first launch, and you can switch instantly under **Settings → Language** — no restart needed. Routing itself is language-agnostic.
</details>

<details>
<summary><b>Antigravity shows fewer models than my pool?</b></summary>

Antigravity caps custom gateway models (32 entries). RhythmRouter expands each plan into one entry per effort level, so very large pools can exceed that cap and get truncated by Antigravity. Use fewer plans or fewer effort levels if you hit it.
</details>

<details>
<summary><b>Can I run it on a server?</b></summary>

It's designed as a local single-user tool and binds to `127.0.0.1` by default. Exposing the control-plane API to a network gives anyone who can reach it access to your keys — don't do that without an auth layer in front.
</details>

## Roadmap

- [x] macOS and Linux builds (universal macOS dmg, Linux deb/AppImage — unsigned, not notarized yet)
- [x] English UI / i18n (English + Simplified Chinese, switchable in Settings)
- [x] Tauri auto-update (minisign-signed updater artifacts, Settings → Software updates)
- [ ] Code signing and macOS notarization
- [ ] More agent adapters (tell us which one you use)
- [x] Public gateway benchmark ([`bench/run_bench.py`](bench/run_bench.py), results in [docs/benchmark.md](docs/benchmark.md))
- [ ] Docs site

## Contributing

Issues and PRs are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md). For security issues, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.

Contributions in English or Chinese are both fine.

## License

[MIT](LICENSE). Third-party components and models: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md); full Rust dependency license texts: [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).

RhythmRouter is an independent open-source project, not affiliated with Anthropic, OpenAI, Google or any other agent / model vendor. All product names and trademarks belong to their respective owners.
