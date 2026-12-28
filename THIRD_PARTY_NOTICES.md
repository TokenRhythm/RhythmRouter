# 第三方组件与模型声明

RhythmRouter 本体以 [MIT](LICENSE) 许可发布。以下组件随仓库或安装包分发，或作为设计参考被借鉴，其许可归各自作者所有。

## 随包分发的二进制与模型（`assets/models/`）

语义路由权重来自 OpenSquilla 上游开源仓库 **[TokenRhythm/opensquilla](https://github.com/TokenRhythm/opensquilla)**（Apache License 2.0），经 [导出脚本](scripts/export_opensquilla_bundle.py) 从上游仓库的 `src/opensquilla/squilla_router/` 打包为本项目使用的紧凑格式。上游对这些权重使用 Git LFS 托管，如需重新生成或核对，请克隆上游仓库并拉取 LFS 资产。

上游来源：
- `src/opensquilla/squilla_router/lightgbm_model/assets/`（`model_manifest.json`、intent / tier 模型与校准文件）
- `src/opensquilla/squilla_router/models/v4.2_phase3_inference/bge_onnx/`（`model.onnx`、`tokenizer.json`）
- 上游的第三方声明见 [opensquilla 的 THIRD_PARTY_NOTICES.md](https://github.com/TokenRhythm/opensquilla/blob/main/THIRD_PARTY_NOTICES.md)

| 组件 | 位置 | 来源 | 许可 |
| :--- | :--- | :--- | :--- |
| ONNX Runtime 1.20.1（Windows x64 动态库） | `assets/models/runtime/onnxruntime.dll` | Microsoft.ML.OnnxRuntime（NuGet 包提取） | MIT |
| OpenSquilla 路由权重 · Intent Head（BERT-60M INT8 + Numeric88） | `assets/models/opensquilla/intent/model.int8.onnx`、`intent/calibration.json` | [TokenRhythm/opensquilla](https://github.com/TokenRhythm/opensquilla)（模型集 `router-bert60-int8-intent-lightgbm-tier-v1`） | Apache-2.0 |
| OpenSquilla 路由权重 · Tier Head（bge-small-zh-v1.5 + LightGBM-380） | `assets/models/opensquilla/bge/model.onnx`、`bge/tokenizer.json`、`tier/model.txt.gz`、`tier/calibration.json` | [TokenRhythm/opensquilla](https://github.com/TokenRhythm/opensquilla)；bge-small-zh-v1.5 来自 BAAI（MIT） | Apache-2.0 / MIT |
| OpenSquilla 预处理特征包 | `assets/models/opensquilla/preprocess/opensquilla_preprocess.bin`、`assets/opensquilla/opensquilla_preprocess.bin` | 由 OpenSquilla 冻结的 `.joblib` 工件导出（纯 Rust 推理，不依赖 Python） | Apache-2.0 |
| 模型清单 | `assets/models/opensquilla/model_manifest.json` | 上游模型集 `router-bert60-int8-intent-lightgbm-tier-v1` | Apache-2.0 |

> 如果你计划再分发安装包或模型文件，请一并保留上述来源与许可说明，并遵循 Apache-2.0 与 MIT 的署名要求。

## 设计参考（不包含其源码）

| 项目 | 许可 | 借鉴内容 |
| :--- | :--- | :--- |
| [TokenRhythm/opensquilla](https://github.com/TokenRhythm/opensquilla) | Apache-2.0 | 语义路由的状态机、双头模型与护栏设计；路由权重来源 |
| [yetone/magpie](https://github.com/yetone/magpie) | MIT | Gateway-first、协议互转、Cache-Aware 粘性的内核思路 |
| [farion1231/cc-switch](https://github.com/farion1231/cc-switch) | MIT | 桌面端视觉语言与交互参考 |

## Rust / 前端依赖

Rust 依赖（见 `Cargo.lock`）与前端依赖（见 `web/pnpm-lock.yaml`）均为 MIT / Apache-2.0 / BSD 等宽松许可。随安装包分发的 Rust 依赖许可原文已汇总在仓库根目录的 [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)；完整清单可通过 `cargo install cargo-license && cargo license` 与 `pnpm licenses list` 重新生成。
