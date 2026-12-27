# RhythmRouter — 精简架构与接口设计文档（v0.1）

> **定位**：面向个人开发者的轻量级本地多 Agent 模型统一接入与语义路由中枢。  
> **核心理念**：内核借鉴 `magpie`（Gateway-first、协议互转、Cache-Aware 粘性），语义路由复刻 `OpenSquilla`（启发式快路径 + 双头状态机 + 6 阶段护栏，底层替换纯开源 ONNX、零 Python），前端采用 `cc-switch` v7 桌面端极简视觉语言。

---

## 1. 目标与边界

### 核心目标
1. **统一 Agent 接入**：首批原生支持 `Claude Code`、`dsh`（DeepSeek Harness）、`WorkBuddy`（外加通用本地端点），一次配置多源 Token Plan，全部 Agent 共享统一池。
2. **多源一键热切换**：纳管多家包月 Token Plan 与按量 API，支持 **锁定单一 Plan（Pinned）/ 池化兜底（Failover）/ 智能语义路由（Smart）** 三模式秒级热切，无需重启任何 Agent。
3. **逐 Query 语义智能路由 + Cache-Aware**：每个新 User Query 经「启发式快路径 + 纯开源端侧 ONNX」判定 `intent` 与 `C0–C3` 档位，经 Cache-Aware 门控防击穿热缓存后落位最优 Plan。

### 明确 Non-Goals（反膨胀红线）
* 不做 MCP 管理、Skills 市场、System Prompt 编辑器。
* 不做本地隐私脱敏大模型、图像/视频生成、WebDAV 同步、多租户商业计费。
* 不强绑重型桌面壳（采用常驻 Daemon + 内嵌单页 WebUI + 轻系统托盘）。

---

## 2. 技术栈与目录结构

* **后端（纯 Rust 单二进制、零 C/C++ 编译依赖）**：`axum` + `tokio` + `reqwest`（`native-tls`）+ `redb`（嵌入式 ACID KV）+ `ort`（`load-dynamic` 运行时动态加载 ONNX Runtime）+ 纯 Rust `HfTokenizer`（WordPiece / BPE / Unigram）+ `rust-embed`（内嵌 WebUI）。
* **前端**：React + Vite + Tailwind CSS v4 + Lucide Icons（复刻已确认的 `cc-switch` v7 视觉语言，编译后直接内嵌进 `rhythm` 单二进制）。

```text
router/
├── docs/architecture.md          # 本文档
├── Cargo.toml                    # Rust 工作区 / 单 crate (rhythm-router, bin: rhythm)
├── src/
│   ├── main.rs                   # Daemon / CLI (serve, bind, unbind, switch, status)
│   ├── adapter/                  # Agent 接线器: claude.rs / dsh.rs / workbuddy.rs / stash.rs
│   ├── gateway/                  # HTTP/SSE 代理入口 (/a/{agent_id}/v1/...)
│   ├── protocol/                 # Canonical IR + Anthropic ↔ OpenAI 双向流式转换与历史清洗
│   ├── session/                  # 会话指纹、Tool Loop 边界、Cache-Aware 成本评估
│   ├── semantic/                 # 启发式快路径 + OpenSquilla 状态机 + ONNX 双头引擎 + 护栏
│   ├── pool/                     # Token Plan / API 凭证池、稀缺度权重、429 冷却与故障转移
│   ├── store/                    # SQLite DAO (5 张表)
│   └── api/                      # 控制面 REST + SSE (/api/*) + 内嵌静态 WebUI
└── web/                          # React + Tailwind 前端控制台
```

---

## 3. 系统架构与请求流水线

```mermaid
flowchart LR
    A["Agents (Claude Code / dsh / WorkBuddy)"] -->|/a/:agent_id/v1/...| B["Gateway 入口"]
    B --> C["Protocol Decode -> Canonical IR"]
    C --> D{"运行模式?"}
    D -->|Pinned / Failover| H["Pool 调度 & 429 漂移"]
    D -->|Smart / Shadow| E["Session & Query 边界提取"]
    E -->|tool_result 续跑| H
    E -->|新 User Query| F["L1 启发式快路径 (<1ms) -> L2 纯开源 ONNX 双头 (~16ms) + 护栏"]
    F --> G["Cache-Aware 门控 (保守 / 经济)"]
    G --> H
    H --> I["History Sanitize & Protocol Encode"]
    I --> J["Upstream Token Plans / APIs"]
    J -->|SSE Stream + Usage 回填| E
    G -.->|异步落库 + SSE| K["X-Ray 实时透视 & 反馈"]
```

---

## 4. 核心模块与接口契约

### 4.1 Agent Adapter 接口（统一接线）

每个 Agent 实现统一 Trait，所有改写前必须落盘原配置快照（`stash`），退出/断开时无损还原：

```rust
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &'static str;                  // "claude-code" | "dsh" | "workbuddy"
    fn detect(&self) -> AgentDetectResult;         // 是否安装、配置文件路径、当前是否被接管
    fn check_drift(&self) -> DriftStatus;          // Clean | Drifted(reason) | Unbound
    fn bind(&self, gateway_base: &str) -> Result<BindReceipt>;
    fn unbind(&self) -> Result<()>;                // 从 stash 还原原始配置
}
```

**首批 3 个 Agent 精确接线规范（对照 `refs/magpie` 源码验证）**：

| Agent | 协议 | 目标配置文件 | 注入内容 | 原生 Session 头 |
| :--- | :--- | :--- | :--- | :--- |
| **Claude Code** | Anthropic Messages | `~/.claude/settings.json` | `env.ANTHROPIC_BASE_URL=http://127.0.0.1:3425/a/claude-code`、`ANTHROPIC_AUTH_TOKEN=rhythm-claude-code` 及 tier 模型别名 | `x-claude-code-session-id` / `metadata.user_id` |
| **dsh** | OpenAI Chat / Pi-AI | `~/.dsh/profiles/<name>/cordis.patch.yml` + `~/.dsh/.env` | 在 `llm-pi-ai` 增加 `rhythm` provider 指向 `http://127.0.0.1:3425/a/dsh/v1` 及 `RHYTHM_GATEWAY_KEY` | 首轮消息指纹 |
| **WorkBuddy** | OpenAI Chat | `~/.workbuddy/models.json` | 写入 `vendor: "rhythm"` 条目，`url=http://127.0.0.1:3425/a/workbuddy/v1/chat/completions`，`apiKey: "rhythm-workbuddy"` | `X-Conversation-ID` |
| **Antigravity** | OpenAI Chat（`gateway.wireProtocol=openai`） | `~/.gemini/config/config.json` | 顶层 `gateway` 指向 `http://127.0.0.1:3425/a/antigravity`（`apiKey=rhythm-antigravity`），`models.list` 写 `modelId`/`displayName`/`maxTokens`/`maxOutputTokens`；其余设置原样保留 | 首轮消息指纹 |

---

### 4.2 Canonical IR 与跨厂商历史清洗（Protocol）

* **入口协议**：`/v1/messages`（Anthropic Messages）、`/v1/chat/completions`（OpenAI Chat）、按需补 `/v1/responses`。
* **统一中间表示（`CanonicalRequest`）**：`agent_id`、`session_key`、`system_blocks`、`messages`（`user`/`assistant`/`tool_call`/`tool_result`/`thinking`）、`tools`、`stream`、`thinking_budget`、`has_images`。
* **跨厂商切模型清洗规则（History Sanitization）**：
  1. 跨 Provider 切换时，剥离目标厂商不识别的 `thinking.signature` / `redacted_thinking`（保留纯文本推理或降级为普通文本避免 400）；
  2. 剥离非 Anthropic 上游不支持的 `cache_control` 断点字段；
  3. 规范化 `tool_use.id` ↔ `tool_calls[].id` 长度与字符集；
  4. 响应侧将 `model` 字段按客户端预期回写，并在流式 SSE 中持续解析 `usage`（含 `cache_read_input_tokens` / `cache_creation_input_tokens`）回填给 Session 状态机。

---

### 4.3 语义路由引擎接口（复刻 OpenSquilla + 快路径）

```rust
pub struct RouterInput {
    pub current_request: String,             // 已剥离 <system-reminder> 等噪音的纯净 User Query
    pub task_anchor: String,                 // 本会话首轮任务描述
    pub history_user: Vec<String>,           // 最近 4 轮用户消息
    pub previous_answer: String,             // 上一轮助手回复摘要（截断至 512 chars）
    pub active_tier: Option<Tier>,           // 上一轮最终生效档位 C0..C3
    pub context_tokens_est: usize,           // 当前上下文估算 Token 数
    pub has_images: bool,
    pub is_tool_result_turn: bool,           // 是否为 Agent 工具调用续跑轮
    pub recent_tool_errors: u8,              // 最近连续工具报错次数
}

pub struct RouteVerdict {
    pub intent: Intent,                      // NewTask | Continue | Redo | ToolLoop
    pub raw_tier: Tier,                      // C0 | C1 | C2 | C3
    pub probs: [f32; 4],                     // C0..C3 概率分布
    pub confidence: f32,
    pub thinking_mode: ThinkingMode,         // T0 (None) | T1 (Low) | T2 (Medium) | T3 (High)
    pub engine: RouteEngine,                 // FastPath | OnnxDualHead | Fallback
    pub reason: String,                      // 给 X-Ray 展示的可解释原因
}

pub trait SemanticRouter: Send + Sync {
    fn classify(&self, input: &RouterInput) -> RouteVerdict;
}
```

**三段决策顺序**：
1. **L0 Tool Loop 识别**：`is_tool_result_turn == true` → 除非 `recent_tool_errors >= 2` 触发自动升档，否则直接 `Intent::ToolLoop` 沿用当前模型（0ms）。
2. **L1 启发式快路径（<1ms）**：
   * 显式标签 `@c0`–`@c3` → 强制覆写；
   * 极简确认词（`ok`/`收到`/`好的`/`谢谢` 且长度 ≤ 10）→ `C0` + `T0`；
   * 短吐槽/纠错词（`不对`/`改错了`/`还是报错`/`panic`）→ `Intent::Redo`，在 `active_tier` 上直接 `+1`（封顶 `C3`）。
3. **L2 OpenSquilla 授权端侧双头引擎（`router-bert60-int8-intent-lightgbm-tier-v1`，纯 Rust 零 Python 依赖，权重未同步时自动降级到 L1 启发式打分）**：
   * **多段意图分类头（Intent Head）**：`BERT-60M INT8`（59.8MB）联合三段式上下文 `[1, 3, 128]`（`current_request` / `recent_history` / `previous_answer`）与 `StandardScaler` 归一化的 88 维结构特征（`rules48` + `route_history16` + `previous_signals19` + `context5`），经温度校准（$T = 1.3493$）精确输出 `new_task` / `continue` / `redo`；
   * **复杂度判档头（Tier Head）**：共享 `bge-small-zh-v1.5` ONNX 编码器（512-dim CLS + L2）经冻结 `PCA64` 投影，与 `char_wb` (2..4)-gram `TF-IDF` + `SVD100` 字符特征及 `rules48` 拼成 380 维特征向量，送入纯 Rust 实现的 8,000 棵树 `LightGBM` 多分类器并经温度校准（$T = 1.0909$）输出 `C0–C3` 概率分布；
   * **OpenSquilla 同款后置护栏**：`confidence_gate`（低置信回退默认档）→ `capability_gate`（含图/超窗口自动向上找支持模型）→ `large_context_floor`（大上下文保底 `C2/C3`）→ 推导 `thinking_mode`。

---

### 4.4 Cache-Aware 门控与 Session 状态机

* **Session 指纹**：优先取 Agent 原生会话头，否则 `sha256(agent_id + system_prefix_512 + first_user_msg_256)`。
* **各厂商实测 Cache TTL 默认值**（可按 Plan 覆盖）：
  * Anthropic：`5m`（若检测到 `ephemeral_1h` 写入则自动延长至 `1h`）
  * ChatGPT/Codex：`1h` | DeepSeek API：`1h` | 其他 OpenAI 兼容：`5m`
* **四条门控法则**：
  1. **档位一致**：直接复用热缓存；
  2. **向上升档（`raw_tier > prev_tier` 或 `Redo`）**：**质量优先，允许破缓存升档**（并触发跨模型历史清洗）；
  3. **缓存已冷（`now - last_ts > ttl` 或 `cached_tokens < 1024`）**：无缓存损耗，直接按 `raw_tier` 切；
  4. **热缓存内准备降档（`raw_tier < prev_tier`）**：
     * **保守模式**：沿用 OpenSquilla `anti_downgrade`，直接拦截留守原模型；
     * **经济模式**：用各 Plan 的稀缺度权重 $W$ 计算等效成本，仅当净省比例 $\ge \text{margin}$（默认 `25%`）时才切：
       $$Cost_{\text{stay}} = T_{\text{cache}} \cdot 0.1 W_{\text{prev}} + T_{\text{new}} \cdot W_{\text{prev}}, \quad Cost_{\text{switch}} = (T_{\text{cache}} + T_{\text{new}}) \cdot W_{\text{cand}}$$
* **影子模式（Shadow Mode）**：上述全流程照常运行并记录 `xray_logs`，但最终转发强制使用默认主力 Plan，且标明 `shadow = true`。

---

## 5. 数据存储设计（SQLite 精简 5 表）

| 表名 | 用途 | 关键字段 |
| :--- | :--- | :--- |
| `plans` | 多家 Token Plan 与 API 凭证池 | `id, name, protocol, base_url, api_key_enc, model_id, kind, weight, cache_ttl_sec, cooldown_until, enabled, sort_order` |
| `agent_bindings` | Agent 接管状态与原配置快照 | `agent_id, bound, stash_json, follow_global, override_plan_id, updated_at` |
| `routing_config` | 全局模式、C0–C3 映射与门控参数 | `active_mode, pinned_plan_id, shadow_mode, tier_map_json, fastpath_json, cache_policy, cache_margin` |
| `session_affinity` | 跨重启持久化的会话缓存状态 | `session_key, agent_id, last_plan_id, last_tier, last_ts, cached_tokens, cache_ttl_sec, task_anchor` |
| `xray_logs` | 实时透视记录与用户校准反馈 | `id, ts, agent_id, session_key, query_excerpt, engine, latency_ms, intent, raw_tier, final_tier, cache_action, cost_stay, cost_switch, final_plan_id, ttft_ms, feedback` |

---

## 6. 控制面 HTTP / SSE API（供前端与托盘调用）

| 分组 | 接口 | 说明 |
| :--- | :--- | :--- |
| **全局切换** | `GET /api/mode` / `PUT /api/mode` | 获取或热切换 `{ active_mode, pinned_plan_id, shadow_mode }` |
| **Agent 接入** | `GET /api/agents` | 列出 `claude-code`/`dsh`/`workbuddy` 检测与漂移状态 |
| | `POST /api/agents/:id/bind` \| `unbind` \| `repair` | 一键无损接管、还原或修复配置漂移 |
| | `PUT /api/agents/:id/override` | 设置跟随全局或单独锁定 Plan |
| **凭证池** | `GET/POST /api/plans`、`PUT/DELETE /api/plans/:id` | 增删改查 Token Plan、拖拽排序、启用/禁用 |
| | `POST /api/plans/:id/test` | 连通性与 TTFT 测速 |
| **语义路由** | `GET/PUT /api/routing/config` | 读写 `C0–C3` 映射、启发式快路径、Cache-Aware 策略 |
| | `POST /api/routing/playground` | 输入 Query + 模拟缓存上下文，实时试跑返回完整决策链 |
| | `GET /api/routing/models`、`POST /api/routing/models/download` | 查询/一键下载纯开源 ONNX 权重（SSE 推送下载进度） |
| **透视 X-Ray** | `GET /api/xray/logs`、`GET /api/xray/stream` (SSE) | 历史分页查询 + 实时决策流推送 + 今日统计 KPI |
| | `POST /api/xray/:id/feedback` | 提交 `{ feedback: "too_low" \| "ok" \| "too_high" }` |

---

## 7. 分阶段实施路线（MVP → 完整版）

1. **Phase 1 — 统一接入与一键切源底座**：搭建本地网关、SQLite 存储、`Claude Code / dsh / WorkBuddy` 3 个 Adapter（含 stash 备份还原）、Anthropic ↔ OpenAI 流式互转、Pinned / Failover 模式。
2. **Phase 2 — 启发式快路径 + Cache-Aware + 影子模式**：实现 Session 指纹与 Tool Loop 识别、L1 快路径、Cache-Aware 双策略门控、跨厂商历史清洗、`xray_logs` 落库。
3. **Phase 3 — 端侧纯开源 ONNX 双头集成**：接入 `bge-small-zh-v1.5` + `multilingual-prompt-task-complexity-small`（支持按需下载与优雅降级）+ OpenSquilla 后置 6 阶段护栏 + Playground 接口。
4. **Phase 4 — `cc-switch` v7 风格前端 + 托盘**：落地 React 单页控制台（内嵌进二进制）+ 轻量系统托盘菜单。
