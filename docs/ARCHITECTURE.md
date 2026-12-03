# 架构与协议分析

本文记录 `minimax-relay` 的标准分层架构、MiniMax Code 桌面端历代风控演进、自动升级/漂移检测与运行时熔断机制，以及上游协议与转换细节，供后续版本升级维护与二次开发参考。

## 1. 目标与边界

| 项目 | 说明 |
| --- | --- |
| 目标 | 让本机已登录的 MiniMax Code 桌面端账号，为 Claude Code / Cursor 等客户端提供 Anthropic 与 OpenAI 兼容接口 |
| 账号来源 | 仅只读复用桌面端 `auth.json`，不实现扫码登录，不申请新 client，不触碰 refresh token |
| 协议入口 | Anthropic Messages (`/v1/messages`)、OpenAI Chat Completions (`/v1/chat/completions`)、OpenAI Responses (`/v1/responses`) |
| 上游 | 桌面端同款托管模型网关 `agent.minimax.cn`，Anthropic Messages 协议（已对齐基线 `v3.1.22`） |
| 不做的事 | 多账号池、自动注册、自动重试风暴、修改桌面端文件、绕过风控、对外公网服务 |

## 2. 标准分层架构（单向依赖）

项目按职责拆分为 8 个标准层次，严格遵循单向依赖原则；后期 MiniMax Code 桌面端升级时，只需定位修改 `config/`、`desktop/` 或 `upstream/`，不影响协议翻译、网关路由和 UI：

```text
main.rs（CLI / GUI 入口装配）
  ├─ ui/            表现层：eframe/egui 窗口、告警横幅、系统托盘、后台巡检
  │   ├─ mod.rs       App 状态机、网关生命周期、60s 桌面端升级监控
  │   ├─ pages.rs     运行总览（含风控漂移/熔断横幅）、运行日志、设置页
  │   ├─ theme.rs     配色、字体、样式、图标与通用组件
  │   └─ tray.rs      系统托盘、按天日志落盘、开机自启动与 Windows 窗口隐藏
  ├─ gateway/       本地 HTTP 网关层：Axum 路由、鉴权、风控闸门、流式转发
  │   ├─ mod.rs       AppState、ServerHandle、路由装配
  │   ├─ auth.rs      本地密钥校验、RiskGuard 放行检查、积分护栏
  │   ├─ handlers.rs  /health /v1/models /v1/messages /v1/chat/completions /v1/responses
  │   └─ streaming.rs Anthropic 透传流、OpenAI Chat/Responses 流式翻译
  ├─ protocol/      协议翻译层（纯函数，无网络 IO）
  │   ├─ sse.rs             UTF-8 安全的 SSE 帧解析器
  │   ├─ anthropic.rs       消息清洗、tool_use/tool_result 链修复、usage 提取
  │   ├─ openai_chat.rs     OpenAI Chat ↔ Anthropic 双向转换与流式状态机
  │   └─ openai_responses.rs OpenAI Responses ↔ Anthropic 转换与 64 轮历史缓存
  ├─ upstream/      上游网关通信与风控层（升级维护核心层）
  │   ├─ gate.rs      单账号并发信号量 + 最小请求间隔 + 随机 jitter
  │   ├─ guard.rs     桌面端漂移阻断 + 运行时风控熔断守卫（RiskGuard）
  │   ├─ errors.rs    上游错误码与 HTTP 状态映射（含 40320 禁发检测）
  │   ├─ client.rs    托管网关请求头构造、会话/轮次派发与 401 单次同步重试
  │   └─ billing.rs   OP 积分、5 小时/周 Coding Plan 余量、每日签到接口
  ├─ desktop/       MiniMax Code 桌面端只读适配层（升级维护核心层）
  │   ├─ auth.rs      只读同步 ~/.minimax/auth/prod/cn/mcode-public/auth.json
  │   ├─ asar.rs      零依赖只读 Electron app.asar 索引读取器
  │   └─ probe.rs     桌面端版本、UA、X-Mavis-* 请求头、baseURL、auth schema 漂移探针
  ├─ telemetry/     用量可观测层（异步 JSONL 落盘、今日汇总、30s 冷却积分对账）
  ├─ domain/        纯领域模型层（无 IO：credits / quota / signin / drift / circuit）
  └─ config/        配置与协议基线契约层（BASELINE_DESKTOP_VERSION、AppConfig、desktop config.yaml）
```

> **升级维护指引**：当 MiniMax Code 桌面端发布新版本并触发漂移告警时，只需按序检查：
> 1. `config/mod.rs` 顶部的「基线契约常量」区块（`BASELINE_DESKTOP_VERSION`、`EXPECTED_MANAGED_BASE_URL`、`USER_AGENT`、`AUTH_SCHEMA_VERSION`）；
> 2. `desktop/probe.rs` 的 `KNOWN_MAVIS_HEADERS` 与探针路径；
> 3. `upstream/client.rs` 的请求头构造与 `upstream/errors.rs` 的错误码表。

## 3. 桌面端升级漂移检测与运行时熔断

MiniMax Code 桌面端更新频繁（45 天内实测迭代 14 个版本，从 `3.1.3` 到 `3.1.22`），且历代风控逐步增强（从早期 `token` 头迁移至 OAuth2 Bearer，后续依次引入 `X-Mavis-Turn-Phase`、`X-Mavis-Turn-Id` 审核字段、以及 `40320` 禁发消息限制码）。为避免桌面端静默更新调整风控后本程序仍盲目调用，项目内置两道保护机制：

### 3.1 静态/文件变化巡检（`desktop/probe.rs` + `desktop/asar.rs`）

启动时执行一次，后台（GUI 与 CLI `serve` 均生效）每 60 秒比对 `app.asar` / `~/.minimax/config.yaml` / `auth.json` 的大小与修改时间（`ProbeStamp`）；仅在文件发生变化时才通过零依赖只读 `AsarReader` 解析：

| 检查项 | 来源 | 触发级别 |
| --- | --- | --- |
| 桌面端版本号 | `app.asar` → `package.json` (`version`) | 仅版本号变化 → `VersionChanged`（黄色提示；开启 `strict_version_guard` 时暂停转发） |
| 托管请求 UA | `app.asar` → `model-resolver-helpers.js` (`MANAGED_PROVIDER_USER_AGENT`) | 与 `MiniMaxAgent` 不一致 → `RiskDrift`（红色阻断） |
| 托管自定义头 | `model-resolver-helpers.js` 内所有 `X-Mavis-*` / `X-Minimax-*` / `X-MCode-*` | 出现未适配的新头（或核心文件被重构移动）→ `RiskDrift`（红色阻断） |
| 托管网关地址 | `~/.minimax/config.yaml` (`provider.minimax.options.baseURL`) | 域名或路径偏离基线 → `RiskDrift`（红色阻断） |
| 凭据结构版本 | `auth.json` (`schemaVersion` / `clientId`) | `schemaVersion != 1` → `RiskDrift`（红色阻断） |

- 默认 `block_on_risk_drift = true`：一旦判定为 `RiskDrift`，网关立即返回 `503 Service Unavailable` 暂停模型转发，同时在 GUI 顶部栏与总览页展示详细漂移项；用户可在核实后选择「重新检测」或「临时放行（自担风险）」。
- 若仅版本号升级（`VersionChanged`）而关键协议头/UA/网关地址均未变化：默认不中断使用，仅在总览页展示升级提醒与「确认新版本」按钮；若希望最保守策略，可在设置页开启 `strict_version_guard`。

### 3.2 运行时风控熔断（`upstream/guard.rs`）

即使静态探针未发现变更，若上游在运行中返回明确风控信号，`RiskGuard` 会立即介入：

| 运行时信号 | 处理动作 | 恢复方式 |
| --- | --- | --- |
| 上游业务码 `40320`（账号被限制发消息） | 立即**硬熔断**（`HardTripped`），暂停所有模型转发 | 人工在桌面端确认状态后，点击「解除熔断并恢复」 |
| 上游 HTTP `403`（疑似新风控拦截或协议头拒绝） | 立即**硬熔断**（`HardTripped`） | 人工核查桌面端与日志后手动解除 |
| 连续 3 次触发限流/额度拒绝（HTTP `429` 或 `2056` / `2067` / `42212` / `50111` / `50150`） | 自动进入 **5 分钟冷却**（`Cooldown`），避免继续撞限流 | 5 分钟后自动恢复，或手动解除 |

`GET /health` 会实时返回 `desktop_version`、`desktop_baseline`、`drift_level`、`guard_blocked` 与 `guard_reason`，方便外部监控脚本感知状态。

## 4. 凭据与登录态（只读策略）

`desktop/auth.rs` 只读解析：

```text
%USERPROFILE%\.minimax\auth\prod\cn\mcode-public\auth.json
```

筛选 `clientId == "mcode-public"` 且 `accessToken` 非空、过期时间最晚的记录，且**不将 `refreshToken` 读入内存**。

- **绝不主动刷新**：桌面端自身负责 OAuth token 轮换；代理侧绝不写入 `auth.json` 或发起 refresh 请求，避免 refresh token 轮换冲突导致桌面端掉登录。
- **被动同步**：GUI 每 15 秒 / CLI `serve` 每 30 秒检查文件变更；上游返回 `401` 时最多同步一次文件并在令牌确有更新时重试一次（此时尚未向客户端输出任何字节）。

## 5. 上游协议与错误映射

### 5.1 端点（`config/mod.rs`）

| 用途 | URL |
| --- | --- |
| 模型请求 | `https://agent.minimax.cn/mavis/api/v1/llm/v1/messages` |
| 会员与 OP 积分 | `https://agent.minimax.cn/matrix/api/v1/commerce/get_membership_info` |
| 5 小时 / 周额度 | `https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains` |
| 签到状态 / 领取 | `https://agent.minimax.cn/minimax-cloud/api/v1/signin/status` / `claim` |

### 5.2 托管模型请求头（`upstream/client.rs`）

| 头 | 值 | 说明 |
| --- | --- | --- |
| `Authorization` | `Bearer <access_token>` | 桌面端 OAuth 令牌 |
| `User-Agent` | `MiniMaxAgent` | 与桌面端 `MANAGED_PROVIDER_USER_AGENT` 一致 |
| `anthropic-version` | `2023-06-01` | 若客户端传入合法值则透传，否则补齐默认值 |
| `X-Mavis-Session-Id` | 稳定会话 UUID | 优先复用客户端会话头或基于首条消息派生，避免每轮随机 |
| `X-Mavis-Agent-Id` | `main` | 与桌面端主代理默认 ID 一致 |
| `X-Mavis-Timezone-Offset` | 本机 UTC 偏移秒数 | 东八区为 `28800` |
| `X-Mavis-Turn-Id` | 每请求唯一 UUID | 对应桌面端每轮审核与诊断 ID |
| `X-Mavis-Turn-Phase` | `initial` / `iteration` / `compaction` | 根据消息历史是否包含 `tool_result` 或上下文摘要自动判定 |

### 5.3 上游业务错误码（`upstream/errors.rs`）

| 业务码 / 状态 | 含义 | 本地映射 |
| --- | --- | --- |
| `40320` | 账号被后台限制发消息（不可重试） | `403 Forbidden` + **触发硬熔断** |
| `1400010161` / `1008` / `50110` | 余额或积分不足 | `402 Payment Required` |
| `2056` / `2067` / `42212` / `50111` / `50150` | Token Plan 达限 / 速率限制 | `429 Too Many Requests`（连续 3 次触发 5 分钟冷却） |
| `50151` / HTTP `529` | 集群过载 | `503 Service Unavailable` |
| `2066` | 上游请求超时 | `504 Gateway Timeout` |
| `2013` | 参数非法 / 上下文超限 / 媒体异常 | `400 Bad Request` |

## 6. 并发、积分护栏与用量

- **并发闸门（`upstream/gate.rs`）**：`Semaphore(max_concurrent)`（1–4，默认 2），RAII `SlotPermit` 覆盖完整 SSE 流式生命周期；每次请求强制间隔 `min_interval_ms`（默认 300ms）+ 150–600ms 随机 jitter。
- **积分护栏（`gateway/auth.rs`）**：当 `min_credits > 0` 时启用（60s 缓存）；仅当 `op_total < min_credits` **且** 5 小时/周 Token Plan 均无余量时返回 `402`。
- **用量与对账（`telemetry/usage.rs`）**：流结束写入 `<exe目录>\usage\usage-YYYYMMDD.jsonl`，后台积分对账带 30 秒冷却去重；每日已签到日期持久化到 `config.json`，重启后当天不再重复查询签到状态。
- **零自动重试**：除 `401` 且检测到 `auth.json` 确有更新外，不对限流/超时/5xx 自动重试。

## 7. 关键代码索引

| 关注点 | 位置 |
| --- | --- |
| 协议基线与常量 | `src/config/mod.rs` |
| 桌面端 `app.asar` 解析 | `src/desktop/asar.rs` |
| 版本与风控漂移探针 | `src/desktop/probe.rs` |
| 凭据只读同步 | `src/desktop/auth.rs` |
| 运行时风控熔断守卫 | `src/upstream/guard.rs` |
| 并发闸门与最小间隔 | `src/upstream/gate.rs` |
| 上游请求头与 401 重试 | `src/upstream/client.rs` |
| 错误码映射 | `src/upstream/errors.rs` |
| 协议转换（Chat / Responses / SSE） | `src/protocol/` |
| 本地路由与流式转发 | `src/gateway/` |
| GUI 告警横幅与 60s 巡检 | `src/ui/pages.rs` / `src/ui/mod.rs` |
