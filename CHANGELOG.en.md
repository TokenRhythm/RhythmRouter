# Changelog

RhythmRouter follows [Semantic Versioning](https://semver.org/) and the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.

## [0.1.3] - 2026-12-29

Gateway SSE keep-alive fix, a new bilingual landing page and three new official provider presets.

### Added

- Public benchmark: `bench/run_bench.py` (a local mock upstream that measures gateway overhead and routing decisions); results in `docs/benchmark.md`.
- New provider presets: OpenAI official API, Google Gemini official API (OpenAI-compatible endpoint), MiniMax official API (China site `api.minimax.cn/v1`); `pricing.rs` gains price entries for MiniMax M3 / M3.1-Flash and OpenAI `gpt-5.4-mini` / `gpt-6.x` sub-models.
- New landing page (`docs/index.html`): Chinese / English toggle, dark / light theme, platform-aware download button, and Latest updates generated from `CHANGELOG.md` (`scripts/gen_site_updates.py` + the `site-updates` workflow).

### Fixed

- Fixed "No response from the gateway" in long-context Claude Code conversations: Anthropic streaming requests now commit to an HTTP 200 SSE response after 1.5s of waiting and send an `event: ping` keep-alive every 10 seconds; the translation layer forwards upstream `: ping` comment lines as `ping` events and reports empty streams or upstream error payloads as Anthropic `error` events instead of a `message_delta` / `message_stop` pair without `message_start`.
- Fixed the SHA256SUMS job missing nested artifact directories; releases now ship checksums for all installers (`SHA256SUMS.txt`).

### Changed

- README hero image replaced with a branded banner (`docs/images/hero.png` / `hero.zh.png`).

## [0.1.2] - 2026-12-28

Auto-update, macOS & Linux builds, bilingual console.

### Added

- English console UI: Chinese / English, following the system language on first launch and switchable instantly in Settings → Interface language without a restart; English README, landing page and demo GIF use English UI screenshots (`docs/images/en/`, `docs/images/demo.en.gif`).
- Auto-update: desktop builds check GitHub Releases under Settings → Software updates and download, install and restart in one click; update packages are verified with a minisign signature.
- macOS (universal, Apple Silicon + Intel) and Linux x64 (`.deb` / `.AppImage`) desktop installers, built by the same multi-platform workflow as the Windows installer.
- Demo GIFs (`docs/images/demo.gif` Chinese, `docs/images/demo.en.gif` English).

### Changed

- Dependency security upgrades: zip 2.6.1 → 9.10.1, resolving all Dependabot alerts; `extract_single_zip_entry` adapted to zip 9's `ZipFile::name()` return type and gained a unit test.
- Updated `THIRD_PARTY_LICENSES.txt` (zip 9.10.1, zlib-rs 0.6.10, constant_time_eq, typed-path, zeroize_derive).

### Notes

- Windows installers are still not code-signed and the macOS build is not notarized: Windows may show a SmartScreen prompt, and macOS needs right-click → Open on first launch. Code signing and notarization are on the roadmap.

## [0.1.1] - 2026-12-28

First open-source release: Windows installers (NSIS / MSI) built and published by GitHub Actions from this repository's source.

### Changed

- Open-source readiness: repository restructured, the ONNX routing model moved into `assets/models/` and shipped with both source and installers; added README, LICENSE, CONTRIBUTING, SECURITY, THIRD_PARTY_NOTICES and Issue/PR templates.
- New CI workflow: `cargo fmt --check`, `cargo test`, `cargo clippy`, web type-check and build.
- Installers are now built automatically by GitHub Actions triggered by `v*` tags, which creates a draft Release.
- Fixed automatic downgrade when an upstream rejects the thinking/reasoning parameter (redundant `true || e` logic).
- Dependency updates: tokio 1.55, serde 1.0.230, serde_json 1.0.157, chrono, uuid, tracing, thiserror and other minor bumps; web: typescript 5.9, lucide-react, @vitejs/plugin-react minor bumps.

## [0.1.0] - 2026-12

First public release.

### Added

- Local multi-agent LLM gateway (default `127.0.0.1:3425`): Anthropic Messages, OpenAI Chat Completions and OpenAI Responses entrypoints, with `/a/{agent_id}/v1/...` per-agent prefixes and streaming SSE.
- 8 agent adapters: Claude Code, Claude Desktop, Codex, DSH, OpenCode, WorkBuddy, ZCode, Antigravity. Lossless config merging, original-config stash & restore, drift detection, and model-list sync.
- Token Plan pool with three routing modes: `pinned` / `failover` (weighted scheduling, 429 cooldown & drift) / `smart` (per-query semantic routing, with a `shadow` observe mode).
- On-device semantic routing: L1 heuristic fast path + OpenSquilla dual-head ONNX model (BERT-60M INT8 intent head + BGE-small + LightGBM-380 complexity head) + post-routing guardrails; falls back to heuristics when the model is missing.
- Cache-Aware session gating and tool-loop continuation detection.
- X-Ray live inspection (SSE stream), routing feedback and a playground.
- Model capability sync: refreshes context window, max output tokens and `reasoningSupportedEfforts` from the TokenRhythm official catalog at startup and every 6 hours; each adapter writes the real limits, with output limit = `min(official, agent cap, context/4)`.
- Antigravity thinking-effort variants: one model entry per level (`@low/@medium/@high/@xhigh/@max` suffix); the gateway parses the suffix and overrides `reasoning_effort`.
- Tauri v2 desktop shell (NSIS / MSI) with the embedded web console; standalone executable mode (`rhythm.exe`).
- Gateway request body limit defaults to 32 MiB (configurable via `RHYTHM_MAX_BODY_MB`); oversized requests get a protocol-style 413 and are recorded in X-Ray.
- GitHub Actions: Windows installer build and draft Release publishing; CI (fmt / test / clippy / web build).

[Unreleased]: https://github.com/TokenRhythm/RhythmRouter/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.3
[0.1.2]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.2
[0.1.1]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.1
[0.1.0]: https://github.com/TokenRhythm/RhythmRouter/releases/tag/v0.1.0
