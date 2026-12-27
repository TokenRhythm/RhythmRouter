# 第三方组件与模型声明

RhythmRouter 本体以 [MIT](LICENSE) 许可发布。以下组件随仓库或安装包分发，或作为参考实现被借鉴，其许可归各自作者所有。

## 随包分发的二进制与模型（`assets/models/`）

| 组件 | 位置 | 来源 | 许可 |
| :--- | :--- | :--- | :--- |
| ONNX Runtime 1.20.1（Windows x64 动态库） | `assets/models/runtime/onnxruntime.dll` | Microsoft.ML.OnnxRuntime（NuGet 包提取） | MIT |
| OpenSquilla 路由权重 · Intent Head（BERT-60M INT8 + Numeric88） | `assets/models/opensquilla/intent/model.int8.onnx` 等 | `router-bert60-int8-intent-lightgbm-tier-v1`（导出脚本：`scripts/export_opensquilla_bundle.py`） | 源自 OpenSquilla（Apache-2.0） |
| OpenSquilla 路由权重 · Tier Head（bge-small-zh-v1.5 + LightGBM-380） | `assets/models/opensquilla/bge/model.onnx`、`tier/model.txt.gz` 等 | 同上 | 源自 OpenSquilla（Apache-2.0）；bge-small-zh-v1.5 来自 BAAI（MIT） |
| OpenSquilla 预处理特征包 | `assets/models/opensquilla/preprocess/opensquilla_preprocess.bin`、`assets/opensquilla/opensquilla_preprocess.bin` | 由 OpenSquilla 冻结的 `.joblib` 工件导出 | 源自 OpenSquilla（Apache-2.0） |

> 如果你计划再分发安装包或模型文件，请一并保留上述来源与许可说明。

## 设计参考（不包含其源码）

| 项目 | 许可 | 借鉴内容 |
| :--- | :--- | :--- |
| [OpenSquilla](https://github.com/)（`refs/opensquilla`） | Apache-2.0 | 语义路由的状态机、双头模型与护栏设计；模型权重来源 |
| magpie（`refs/magpie`） | MIT | Gateway-first、协议互转、Cache-Aware 粘性的内核思路 |
| cc-switch（`refs/cc-switch`） | MIT | 桌面端视觉语言与交互参考 |

## Rust / 前端依赖

Rust 依赖（见 `Cargo.lock`）与前端依赖（见 `web/pnpm-lock.yaml`）均为 MIT / Apache-2.0 / BSD 等宽松许可。完整清单可通过 `cargo install cargo-license && cargo license` 与 `pnpm licenses list` 生成。
