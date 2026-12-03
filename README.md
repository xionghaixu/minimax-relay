# minimax-relay

把 **MiniMax Code 桌面端** 的已登录会话，变成本机可用的 **Anthropic / OpenAI 兼容网关**。

Rust 编写，单个 `exe`，带桌面窗口、系统托盘与开机自启动；Claude Code、Cursor 等客户端可以直接把 Base URL 指向本机端口。

> **仅供个人学习与自用。** 本项目复用你本机已登录的桌面端账号，所有请求仍然消耗该账号的 Token Plan / OP 积分，并受上游限流与风控约束。请勿用于共享账号、商业转售或其他违反 MiniMax 服务条款的场景。

---

## 特性

- **复用桌面端登录**：只读 `~/.minimax/auth/prod/cn/mcode-public/auth.json`，无需额外登录、无需申请 API Key
- **两种协议**：Anthropic Messages 原样透传；OpenAI Chat Completions / Responses 双向转换（含流式 SSE）
- **桌面 GUI**：运行总览、请求/系统日志、设置三页；托盘常驻，关闭窗口可最小化到托盘
- **开机自启动**：写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，随 Windows 启动并隐藏到托盘
- **积分与额度可视化**：OP 积分、Token Plan 5 小时 / 周滚动窗口实时剩余与重置倒计时、签到状态（可选定时自动签到）、今日用量与消耗
- **风控纪律与自动漂移保护**：并发闸门（默认 2，覆盖完整流式生命周期）、最小请求间隔 300ms + jitter、请求头与 MiniMax Code v3.1.22 对齐（含 `X-Mavis-Turn-Id` / `X-Mavis-Turn-Phase` / `anthropic-version`）、零自动重试；内置**桌面端版本与协议/风控漂移探针**（只读巡检 `app.asar`、`config.yaml` 与 `auth.json`，检测到新增风控头/UA/网关变更时自动暂停转发）与**运行时风控熔断**（遇 `40320` 禁发或 `403` 立即硬熔断，连续 3 次 `429` 自动冷却 5 分钟）
- **本地安全**：默认只监听 `127.0.0.1`；可选本地密钥校验与积分下限保护

---

## 工作原理

```
┌──────────────────┐        Anthropic / OpenAI 协议        ┌──────────────────┐
│ Claude Code      │ ────────────────────────────────────▶ │                  │
│ Cursor / 其他客户端 │                                      │  minimax-relay   │
└──────────────────┘ ◀──────────────────────────────────── │  127.0.0.1:8399  │
                          SSE / JSON                       └────────┬─────────┘
                                                                   │ Bearer + Mavis 请求头
                                                                   ▼
                                             ┌──────────────────────────────────┐
                                             │ agent.minimax.cn                 │
                                             │ /mavis/api/v1/llm/v1/messages    │
                                             └──────────────────────────────────┘
                                                                   ▲
                                             ┌─────────────────────┴────────────┐
                                             │ MiniMax Code 桌面端（已登录）     │
                                             │ 维护并刷新 auth.json 中的令牌     │
                                             └──────────────────────────────────┘
```

1. 启动时从桌面端 `auth.json` 读取 `clientId=mcode-public` 的有效凭据（只读，不会改写桌面端文件）。
2. 客户端请求进入本机网关；网关校验本地密钥（如启用）、检查积分下限，然后获取并发许可。
3. 按目标协议处理：
   - `/v1/messages`：请求体原样转发，SSE 原样回传；
   - `/v1/chat/completions`、`/v1/responses`：转换为 Anthropic Messages 后转发，再把响应/流式事件转回 OpenAI 格式。
4. 上游返回后转发给客户端；请求结束异步查询一次积分，写入当日用量文件。
5. 桌面端令牌过期或轮换时，网关从 `auth.json` 被动同步；上游 `401` 且检测到凭据更新时最多重试一次。

---

## 环境要求

- Windows 10 / 11（x64）
- 已安装并登录 **MiniMax Code 桌面端**
- 构建需要 Rust 工具链（stable）

## 构建

```powershell
cargo build --release
```

产物：`target\release\minimax-relay.exe`（无控制台弹窗；配置、日志、用量都写在 exe 同目录）。exe 已嵌入图标与版本信息。

## 构建发布包

```powershell
.\scripts\package-release.ps1
```

生成 `dist\minimax-relay-v<版本>-windows-x64.zip`（含 exe、README、LICENSE、Release Notes 与架构文档）、暂存目录和 `SHA256SUMS.txt`。打包脚本不会包含 `config.json`、`logs/`、`usage/` 等运行时数据。

## 运行

| 方式 | 说明 |
| --- | --- |
| 双击 `minimax-relay.exe` | 打开桌面窗口，并创建托盘图标 |
| `minimax-relay.exe --tray` | 启动后直接隐藏到托盘（开机自启动使用该参数） |
| `minimax-relay.exe serve` | 无 GUI，仅启动网关，`Ctrl+C` 退出 |
| `minimax-relay.exe status` | 终端打印凭据状态、积分与签到信息 |

托盘菜单：**显示主窗口 / 开机自启动 / 关闭时最小化到托盘 / 退出**。

## 客户端接入

默认地址 `http://127.0.0.1:8399`。如果设置了本地密钥，请把示例中的 `sk-...` 换成你的密钥；未设置时任意占位值即可。

### Claude Code（Anthropic 协议）

```powershell
$env:ANTHROPIC_BASE_URL="http://127.0.0.1:8399"
$env:ANTHROPIC_AUTH_TOKEN="sk-minimax-..."
$env:ANTHROPIC_MODEL="MiniMax-M3.1-Flash"
```

### OpenAI 兼容客户端（Cursor / Cherry Studio / OpenAI SDK 等）

```powershell
$env:OPENAI_BASE_URL="http://127.0.0.1:8399/v1"
$env:OPENAI_API_KEY="sk-minimax-..."
```

模型名来自桌面端 `~/.minimax/config.yaml`，也可在「运行总览 → 模型」中切换。

### 直接调用

```powershell
# OpenAI Chat
curl http://127.0.0.1:8399/v1/chat/completions `
  -H "Authorization: Bearer sk-minimax-..." `
  -H "Content-Type: application/json" `
  -d '{"model":"MiniMax-M3.1-Flash","messages":[{"role":"user","content":"你好"}],"stream":true}'

# Anthropic Messages
curl http://127.0.0.1:8399/v1/messages `
  -H "x-api-key: sk-minimax-..." `
  -H "anthropic-version: 2023-06-01" `
  -H "Content-Type: application/json" `
  -d '{"model":"MiniMax-M3.1-Flash","max_tokens":1024,"messages":[{"role":"user","content":"你好"}]}'
```

## 端点

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/health` | 健康检查；返回桌面端版本、漂移级别与风控状态，令牌过期或风控暂停/熔断时返回 `503` |
| `GET` | `/v1/models` | 模型列表（读取桌面端配置） |
| `POST` | `/v1/messages` | Anthropic Messages，透传 + SSE |
| `POST` | `/v1/chat/completions` | OpenAI Chat Completions，协议转换 |
| `POST` | `/v1/responses` | OpenAI Responses API，协议转换 |

鉴权：`Authorization: Bearer <key>`、`x-api-key: <key>` 或 `api-key: <key>`（仅在设置本地密钥后校验）。

## 配置

配置文件：**exe 同目录 `config.json`**（首次保存设置时生成）。设置页修改后点击「保存配置」，涉及端口/并发的改动会自动重启网关；CLI `serve` 模式同样自动读取 `config.json`，并可由命令行参数或环境变量覆盖。

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `bind` | `127.0.0.1` | 监听地址；`0.0.0.0` 表示允许局域网 |
| `port` | `8399` | 监听端口 |
| `default_model` | `MiniMax-M3.1-Flash` | 缺省模型 |
| `force_model` | `false` | 强制用默认模型覆盖客户端请求里的 `model` |
| `local_key` | 空 | 本地访问密钥；空 = 不校验 |
| `min_credits` | `0` | OP 积分下限；低于下限且 5 小时/周 Token Plan 耗尽时返回 `402` |
| `max_concurrent` | `2` | 并发上限（1–4） |
| `min_interval_ms` | `300` | 两次请求的最小间隔（0–10000ms，额外叠加 150–600ms 随机抖动） |
| `auto_start_on_boot` | `false` | 开机自启动 |
| `minimize_to_tray_on_close` | `true` | 关闭窗口时最小化到托盘 |
| `start_minimized` | `false` | 启动时直接隐藏到托盘 |
| `auto_signin` | `false` | 每日到达设定时间后若未签到则自动领取签到积分 |
| `auto_signin_time` | `08:00` | 自动签到触发时间（本地时间 `HH:MM`） |
| `block_on_risk_drift` | `true` | 检测到桌面端新增未适配请求头/UA/网关/auth 结构变更时自动暂停转发（推荐开启） |
| `strict_version_guard` | `false` | 严格版本模式：桌面端升级版本号即暂停转发直至人工确认 |
| `acknowledged_desktop_version` | 空 | 最近人工确认的桌面端基线版本（空 = 使用内置基线 `3.1.22`） |

环境变量：

| 变量 | 说明 |
| --- | --- |
| `MINIMAX_HOME` | 覆盖桌面端数据目录（默认 `~/.minimax`） |
| `MINIMAX_INSTALL_DIR` | 覆盖 MiniMax Code 安装目录（用于探测 `resources/app.asar`） |
| `MINIMAX_RELAY_HOME` | 覆盖本程序数据目录（默认 exe 同目录） |
| `MINIMAX_RELAY_KEY` | CLI `serve` 模式下的本地密钥 |
| `MINIMAX_RELAY_MIN_CREDITS` | CLI `serve` 模式下的积分下限 |

## 数据与日志

| 路径 | 内容 |
| --- | --- |
| `<exe目录>\config.json` | 程序配置（可能含本地密钥，请勿提交/分享） |
| `<exe目录>\logs\minimax-relay-YYYYMMDD.log` | 系统日志（按天滚动） |
| `<exe目录>\usage\usage-YYYYMMDD.jsonl` | 每条请求的 token 与积分消耗 |

界面里的请求记录只保存在内存中（最近 200 条），不落盘。

## 风控与安全

- **桌面端升级与风控漂移自动探针**：零依赖只读巡检 `app.asar`、`~/.minimax/config.yaml` 与 `auth.json`（启动检测 + 后台每 60 秒轻量巡检）；检测到新增未适配 `X-Mavis-*` 头、UA、网关地址或凭据结构变更时，默认自动暂停转发（`503`）并在界面弹出明细告警，避免桌面端升级调整风控后盲目继续调用
- **运行时风控熔断**：上游返回 `40320`（账号被限制发消息）或 HTTP `403` 时立即硬熔断暂停转发，需人工核查桌面端后手动恢复；连续 3 次触发 `429` / 额度拒绝时自动冷却 5 分钟
- 单账号并发闸门 + 最小请求间隔，并发许可覆盖完整流式生命周期，避免突发流量触发上游限流
- 模型请求**零自动重试**；`429`、`50111`、`42212`、`50150`、`2056`、`2067` 直接映射为 `429`，`50110`、`1400010161`、`1008`（余额不足）映射为 `402`，`40320` 映射为 `403` 并触发硬熔断，`50151` / `529` 映射为 `503`，`2066` 映射为 `504`
- 唯一的重试：上游 `401` 且检测到桌面端 `auth.json` 已更新时，重试一次（此时尚未向客户端输出任何字节）
- 后台账单/额度对账带 30 秒冷却去重，前台/托盘轮询降频且已签到日期持久化，当天不再重复轮询签到接口
- 默认仅监听回环地址；局域网模式请自行评估风险并务必配置本地密钥
- 日志脱敏：不打印 access token，且不将 `refreshToken` 读入内存
- 桌面端凭据只读，不会修改或主动刷新，避免与桌面端争抢 refresh token

## 卸载（绿色免安装）

本程序为单目录便携版，不向 `Program Files` 或 `AppData` 写入文件。如需彻底卸载：
1. 若曾开启「开机自启动」，先在托盘菜单或设置页取消勾选（会自动清理注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `MiniMax Relay` 项）；
2. 退出程序后，直接删除程序所在目录即可，零残留。

## 目录结构

```
minimax-relay/
├─ src/
│  ├─ main.rs          # 入口：GUI / CLI 双模式装配
│  ├─ config/          # 路径、协议基线常量、config.json 与桌面端 config.yaml 解析
│  ├─ domain/          # 纯领域模型（积分、5h/周额度、签到、漂移与熔断状态）
│  ├─ desktop/         # 桌面端只读适配层（auth.json 同步 / app.asar 解析 / 漂移探针）
│  ├─ protocol/        # 协议翻译层（Anthropic / OpenAI Chat / Responses / SSE）
│  ├─ upstream/        # 上游通信与风控层（并发闸门 / RiskGuard 熔断 / 错误码 / 请求头 / 账单）
│  ├─ telemetry/       # 异步 JSONL 用量落盘、今日汇总与 30s 冷却积分对账
│  ├─ gateway/         # 本地 HTTP 网关层（Axum 路由、鉴权、风控检查、流式转发）
│  └─ ui/              # 桌面表现层（egui 页面与告警横幅、主题、系统托盘、60s 升级巡检）
├─ docs/ARCHITECTURE.md
├─ Cargo.toml
└─ config.json         # 运行时生成，不提交
```

## 常见问题

**Q：提示「未读取到桌面端凭据」？**
先启动并登录 MiniMax Code 桌面端，确认 `%USERPROFILE%\.minimax\auth\prod\cn\mcode-public\auth.json` 存在，然后点击界面里的「重新读取凭据」。

**Q：返回 401？**
桌面端令牌已过期。保持桌面端在线登录，网关会在后台同步；仍失败时在桌面端重新登录，再点「重新读取凭据」。

**Q：返回 429 / 402？**
`429` 表示上游限流或额度达限，请降低并发、增大间隔，或等待额度窗口重置；`402` 表示 OP 积分不足且 Token Plan 耗尽，请签到/充值，或调低积分下限。

**Q：端口被占用？**
在「设置 → 服务与网络」修改端口并保存，网关会自动重启；也可用 `netstat -ano | findstr :8399` 查找占用进程。

**Q：开机自启动无效？**
确认托盘菜单或设置页中的「开机自启动」已勾选；程序会写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `MiniMax Relay` 项。移动 exe 后重新启动一次程序即可刷新路径。

**Q：会封号吗？**
本项目按单账号低并发设计并保持零重试，但无法保证上游策略变化。请控制使用频率，不要共享账号或对外提供服务。

## 免责声明

本项目与 MiniMax 官方无关，未获得官方授权。使用本项目产生的任何后果（包括但不限于账号受限、积分损失）由使用者自行承担。请遵守 MiniMax 的服务条款与当地法律法规。
