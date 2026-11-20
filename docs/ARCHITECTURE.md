# 架构与协议分析

本文记录 `minimax-relay` 的实现结构、上游协议细节、协议转换规则与风控取舍，供维护与二次开发参考。

## 1. 目标与边界

| 项目 | 说明 |
| --- | --- |
| 目标 | 让本机已登录的 MiniMax Code 桌面端账号，为 Claude Code / Cursor 等客户端提供 Anthropic 与 OpenAI 兼容接口 |
| 账号来源 | 仅复用桌面端 `auth.json`，不实现扫码登录，不申请新的 client |
| 协议入口 | Anthropic Messages、OpenAI Chat Completions、OpenAI Responses |
| 上游 | 桌面端同款模型网关 `agent.minimax.cn`，Anthropic Messages 协议 |
| 不做的事 | 多账号池、自动注册、自动重试风暴、修改桌面端凭据、对外公网服务 |

## 2. 模块划分

| 文件 | 职责 | 关键点 |
| --- | --- | --- |
| `main.rs` | 入口与 CLI | 无子命令 → GUI；`serve` / `status` → 终端模式 |
| `gui.rs` | 桌面窗口、托盘、开机自启动 | eframe/egui；托盘用 muda 菜单；注册表 Run 项 |
| `config.rs` | 配置、常量、桌面端模型列表 | 配置在 exe 同目录；解析 `~/.minimax/config.yaml` |
| `desktop_auth.rs` | 桌面端凭据读取与被动同步 | **只读**，不刷新、不回写 |
| `account.rs` | 并发闸门与最小间隔 | 信号量 + 互斥时间戳 + jitter |
| `server.rs` | Axum 路由、上游请求、错误映射 | 透传 + 转换入口；积分护栏；请求记录 |
| `openai.rs` | OpenAI ↔ Anthropic 转换 | Chat 与 Responses 两套请求/响应/流式转换 |
| `credits.rs` | 积分、Token Plan、签到 | `get_membership_info`、`signin/status` |
| `usage.rs` | 用量记录与积分对账 | jsonl + 异步回填 |

## 3. 凭据与登录态

### 3.1 读取

`desktop_auth::load_from` 读取：

```
%USERPROFILE%\.minimax\auth\prod\cn\mcode-public\auth.json
```

从 `records` 中筛选 `clientId == "mcode-public"` 且 `accessToken` 非空的记录，取 `expiresAtMs` 最大的一条，字段包括：

- `accessToken` / `refreshToken`
- `expiresAtMs` / `generation`
- `loginEpoch`

### 3.2 同步策略（重要）

- **只读**：网关不写 `auth.json`，不主动调用 OAuth 刷新接口，避免与桌面端争抢 refresh token。
- 内存中的令牌过期时，`access_token()` 会重新读取文件；文件中的令牌仍有效则采用，否则返回错误提示用户保持桌面端登录。
- GUI 状态循环每 15 秒调用一次 `sync_from_file()`：文件中的 `generation` 或过期时间更新时覆盖内存值。
- 上游返回 `401` 时，`send_with_auth_retry()` 再同步一次文件，若确有更新则重试一次；否则原样返回 401。此时尚未向客户端输出任何字节，因此重试是安全的。

### 3.3 为什么不做主动刷新

桌面端自身负责令牌轮换。网关若同时刷新，会触发 refresh token 轮换冲突（后刷新者使前者失效），导致桌面端掉登录。只读 + 被动同步是最稳妥的策略。

## 4. 上游协议

### 4.1 端点

| 用途 | URL |
| --- | --- |
| 模型请求 | `https://agent.minimax.cn/mavis/api/v1/llm/v1/messages` |
| 积分 | `https://agent.minimax.cn/matrix/api/v1/commerce/get_membership_info` |
| 签到 | `https://agent.minimax.cn/minimax-cloud/api/v1/signin/status` |

### 4.2 请求头

| 头 | 值 | 说明 |
| --- | --- | --- |
| `Authorization` | `Bearer <access_token>` | 桌面端令牌 |
| `user-agent` | `MiniMaxAgent` | 与桌面端一致 |
| `x-mavis-session-id` | 每请求一个新 UUID | 会话隔离 |
| `x-mavis-agent-id` | `op_group_id` | 账号级稳定，启动自检时提取 |
| `x-mavis-timezone-offset` | 本机 UTC 偏移秒数 | 东八区为 `28800` |
| `x-mavis-turn-phase` | `initial` | 单轮请求 |

请求体：Anthropic Messages JSON，原样转发；不注入、不改写字段。
响应：`200` 时按上游 `Content-Type` 原样转发字节流（SSE 不解析，避免缓冲和延迟）。

### 4.3 上游业务错误码

| 业务码 | 含义 | 本地映射 |
| --- | --- | --- |
| `50110` | 积分余额不足 | `402 Payment Required` |
| `42212` / `50111` / `50150` | 额度达限 / 限流 | `429 Too Many Requests` |
| `50151` | 集群过载 | `503 Service Unavailable` |
| 其他 | — | 按 HTTP 状态映射 |

HTTP 映射：`401/403 → 401`，`408 → 408`，`429 → 429`，`≥500 → 502`，其余 → `502`。

## 5. 协议转换

### 5.1 Anthropic Messages（`POST /v1/messages`）

纯透传：校验本地密钥 → 读取请求体（上限 64MB，剥离 UTF-8 BOM）→ 检查积分护栏 → 申请并发许可 → 带上游请求头发送 → 响应流原样返回。

客户端断开时下游流被 drop，上游连接随之中止，避免继续产生无意义计费。

### 5.2 OpenAI Chat Completions（`POST /v1/chat/completions`）

请求映射（`openai::convert_request`）：

| OpenAI | Anthropic |
| --- | --- |
| `system` / `developer` 消息 | 顶层 `system` |
| `user` 文本 | `user` + `text` 块 |
| `image_url`（data URI / http） | `image` 块（base64 或 url source） |
| `assistant.tool_calls` | `tool_use` 块 |
| `role: tool` | `user` 消息内的 `tool_result` 块 |
| `tools` / `tool_choice` | `tools` / `tool_choice` |
| `max_tokens`、`temperature`、`top_p`、`stop` | 同名或等价字段 |

响应映射：`text → content`、`thinking → reasoning_content`、`tool_use → tool_calls`；`stop_reason` 转为 `finish_reason`。

流式：把 Anthropic SSE 事件逐条转换为 OpenAI `chat.completion.chunk`，处理首包 role、增量文本/推理、工具调用参数拼接、`finish_reason`、`usage` 与 `[DONE]`。

### 5.3 OpenAI Responses（`POST /v1/responses`）

`convert_responses_request` 将 `input`（字符串或消息数组）、`instructions`、工具定义等转换为 Anthropic Messages；非流式用 `convert_responses_output` 组装 `output` 数组，流式用 `ResponsesSseTranslator` 转为 Responses 事件序列。

### 5.4 模型选择

`AppState::resolve_model`：

- `force_model = true` 或客户端未传 `model` → 使用 `default_model`
- 否则使用客户端传入的 `model`

默认模型可在「运行总览 → 模型」中切换，立即生效并持久化。

## 6. 并发、限流与护栏

### 6.1 并发闸门（`account.rs`）

- `Semaphore(max_concurrent)`，范围 1–4，默认 2；拿不到许可就排队，不硬冲。
- 最小请求间隔默认 300ms；`acquire` 时若距上次请求不足间隔，则补足并叠加 150–600ms 随机抖动。
- `SlotPermit` 采用 RAII，请求结束自动释放。

### 6.2 积分护栏

- 设置 `min_credits > 0` 时启用；积分缓存 TTL 60 秒。
- 仅当 `op_total < min_credits` **且** `tp_remains <= 0` 时返回 `402`；Token Plan 有余量时放行，与上游「先 Token Plan、后积分」的计费顺序一致。

### 6.3 重试策略

除「上游 401 + 凭据文件确有更新」外，**不做任何自动重试**。限流、超时、5xx 全部直接映射给客户端，由客户端自行决定退避，避免重试风暴放大风控风险。

## 7. 积分、用量与日志

### 7.1 积分

`credits::membership_info` 以 `Bearer + POST {}` 调用，解析：

- `op_credit_summary.total_remaining_amount`（总计）
- `free_amount` / `purchased_amount`（免费 / 购买）
- `tp_remains`（Token Plan 余量）
- `op_group_id`（作为 `x-mavis-agent-id`）
- `coding_plan.remains`（5 小时 / 周滚动窗口）

### 7.2 用量

- 每次请求结束后延迟 500ms 查询积分，最多 3 次（间隔 1.5s），非阻塞、失败不影响响应。
- 记录写入 `<exe目录>\usage\usage-YYYYMMDD.jsonl`，字段：`ts / endpoint / model / in / out / credits_after / delta`。
- `delta` 为「上一条余额 − 本次余额」，因此程序重启后的第一条记录 delta 可能为空。

### 7.3 日志

- 系统日志：内存环形缓冲 1000 行 + 按天写入 `<exe目录>\logs\`，界面展示最近 500 行。
- 请求日志：内存最近 200 条，含时间、端点、模型、模式、状态、耗时、错误摘要；重启即清空。
- 不记录 access token / refresh token。

## 8. GUI 与托盘

- 启动：单实例互斥（`minimax-relay-desktop-v1`），重复启动弹窗提示。
- 窗口 960×680（最小 760×520），中文字体优先 `msyh.ttc`。
- 三页：运行总览 / 运行日志 / 设置；顶栏显示运行状态与端口。
- 关闭行为由 `minimize_to_tray_on_close` 决定：最小化到托盘或真正退出。
- 托盘菜单：显示主窗口 / 开机自启动（勾选）/ 关闭时最小化到托盘（勾选）/ 退出。
- 开机自启动：写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值为 `"<exe>" --tray`；每次以自启动状态运行时刷新路径，避免移动 exe 后失效。
- 状态循环：每 1 秒刷新令牌剩余；每 15 秒同步凭据文件；每 60 秒刷新积分与签到；每 30 秒汇总今日用量。

## 9. 关键设计取舍

| 决策 | 原因 |
| --- | --- |
| 凭据只读、不主动刷新 | 避免 refresh token 轮换冲突导致桌面端掉登录 |
| 零自动重试 | 重试会放大上游压力，更容易触发风控；429 语义直传更诚实 |
| 请求体透传而非重建 | 保证 Anthropic 新字段（如 thinking、cache_control）不丢失 |
| SSE 原样转发 | 避免解析缓冲造成的首字延迟与事件顺序变化 |
| 配置与数据放 exe 同目录 | 便携、可整目录拷贝；避免把密钥写进用户 Roaming |
| 默认仅监听 127.0.0.1 | 降低误暴露风险；局域网需显式开启并建议配置本地密钥 |
| 请求日志仅内存 | 避免长期落盘泄露对话内容，也减少磁盘 IO |

## 10. 已知限制与改进方向

- **仅 Windows**：托盘、控制台隐藏、注册表自启动均为 Windows 实现。
- **强依赖桌面端登录**：桌面端退出登录或令牌过期且未续期时，网关无法工作。
- **单账号**：无多账号轮换；这是有意的风控选择。
- **本地密钥明文存储**：`config.json` 中为明文，请勿分享该文件。
- **请求日志不持久化**：重启后只剩系统日志与用量文件。
- **CLI 帮助文案**：`main.rs` 的 `override_usage` 提到 `refresh-token`，但该子命令已不存在（令牌刷新交由桌面端），后续可清理。
- **上游接口未公开**：端点、请求头与错误码来自实测，上游变更可能导致失效。

## 11. 代码索引

| 关注点 | 位置 |
| --- | --- |
| 路由注册 | `server.rs::router` |
| 本地密钥校验 | `server.rs::check_auth` |
| 积分护栏 | `server.rs::ensure_credits` |
| 上游请求头 | `server.rs::send_upstream` |
| 401 重试一次 | `server.rs::send_with_auth_retry` |
| 错误码映射 | `server.rs::map_error_status` |
| OpenAI 请求转换 | `openai.rs::convert_request` |
| OpenAI 流式转换 | `openai.rs::Sse2OpenAi::feed` |
| Responses 转换 | `openai.rs::convert_responses_request` / `ResponsesSseTranslator` |
| 并发与间隔 | `account.rs::Account::acquire` |
| 凭据同步 | `desktop_auth.rs::AuthHandle` |
| 托盘与自启动 | `gui.rs::create_tray` / `apply_auto_start` |
