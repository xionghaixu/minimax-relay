# Release Notes

## v0.2.0

发布日期：2026-12-03

全面对齐 **MiniMax Code 桌面端 `v3.1.22`**，新增桌面端升级/风控漂移自动检测与运行时风控熔断保护，重构为标准 8 层架构，并修复多项协议转换与托盘窗口体验问题。

### 新特性与风控增强

- **桌面端版本与协议/风控漂移自动探针（严格只读）**：
  - 零外部依赖只读解析桌面端 `resources/app.asar`、`~/.minimax/config.yaml` 与 `auth.json`（启动检测 + GUI / CLI `serve` 后台每 60 秒按文件指纹轻量巡检）；
  - 当检测到新增未适配的 `X-Mavis-*` 请求头、托管 UA、网关地址或凭据结构变更时，默认自动暂停模型转发（返回 `503`）并在 GUI 顶栏/总览页弹出告警横幅；
  - 仅版本号变化而协议契约未漂移时默认给出升级提醒并支持一键「确认新版本」更新本地基线，亦可在设置页开启「严格版本模式」；
  - `GET /health` 与 `minimax-relay status` 新增桌面端版本、基线版本、漂移级别与风控阻断状态输出。
- **运行时风控熔断守卫（`RiskGuard`）**：
  - 上游返回 `40320`（账号被后台限制发消息）或 HTTP `403` 时立即硬熔断暂停转发，需人工检查桌面端后点击「解除熔断并恢复」；
  - 连续 3 次触发限流/额度拒绝（`429` / `2056` / `2067` / `42212` / `50111` / `50150`）时自动冷却 5 分钟。
- **对齐 MiniMax Code v3.1.22 协议细节**：
  - 补齐 `X-Mavis-Turn-Id`、`X-Mavis-Turn-Phase`（自动识别 `initial` / `iteration` / `compaction`）、稳定 `X-Mavis-Session-Id` 与 `anthropic-version`；
  - 同步 5 小时 / 周滚动窗口 Coding Plan 余量展示、定时自动签到（已签到日期持久化 + 失败 15 分钟退避）与更完整的错误码映射（`40320` / `1400010161` / `1008` / `2056` / `2067` / `2066` / `2013` / `529`）。
- **标准 8 层架构重构**：
  - 将原平铺单文件拆分为 `config/`、`domain/`、`desktop/`、`protocol/`、`upstream/`、`telemetry/`、`gateway/`、`ui/` 单向依赖分层，后期适配桌面端升级只需改动 `config/`、`desktop/` 与 `upstream/`。

### 修复与体验优化

- **修复最小化到托盘后任务栏图标残留且点击无反应的问题**：隐藏到托盘与 `--tray` / 开机自启动时清除 `WS_EX_APPWINDOW` 并切换 `WS_EX_TOOLWINDOW`，彻底移除任务栏与 `Alt+Tab` 残留图标，同时保持后台 0% CPU 占用；
- **修复多处托盘窗口边界问题**：统一在 UI 主线程执行 Win32 窗口切换、窗口仅普通最小化时点托盘平滑前置不闪任务栏、直接关闭退出时立即销毁托盘图标避免幽灵残留；
- **协议转换与稳定性修复**：并发闸门覆盖完整 SSE 流式生命周期、修复多字节 UTF-8 分片与工具调用链清洗、OpenAI Responses 支持 `previous_response_id` 历史拼接与 `incomplete` 事件、后台积分对账增加 30 秒冷却去重。

### 安装与升级（绿色免安装）

1. 解压 `minimax-relay-v0.2.0-windows-x64.zip` 到任意**可写目录**（从旧版升级时直接替换 `minimax-relay.exe` 即可，原有 `config.json`、`logs/`、`usage/` 完全兼容）。
2. 确认 MiniMax Code 桌面端已登录。
3. 双击 `minimax-relay.exe` 启动，网关默认监听 `127.0.0.1:8399`。
4. 卸载时若开启过「开机自启动」，先在托盘或设置页取消勾选，退出后直接删除整个目录即可。

下载后可用 `SHA256SUMS.txt` 校验压缩包完整性：

```powershell
Get-FileHash .\minimax-relay-v0.2.0-windows-x64.zip -Algorithm SHA256
```

---

## v0.1.0

发布日期：2026-11-20

首个公开版本：把 MiniMax Code 桌面端的已登录会话，变成本机可用的 Anthropic / OpenAI 兼容网关。

- 复用桌面端 `auth.json`（只读，不修改桌面端凭据）
- Anthropic Messages 透传（`/v1/messages`，SSE 原样转发）
- OpenAI Chat Completions（`/v1/chat/completions`）与 Responses（`/v1/responses`）协议转换
- 桌面 GUI（运行总览 / 运行日志 / 设置）与系统托盘、开机自启动
- 积分与签到状态展示、今日用量统计、并发闸门与本地密钥校验

---

## 已知限制

- 未做代码签名，首次运行可能出现 SmartScreen 提示
- 仅支持 x64 Windows；托盘、控制台隐藏、开机自启动均为 Windows 实现
- 依赖桌面端保持登录；桌面端令牌过期且未续期时网关返回 `401`
- 请求日志仅保存在内存，重启后清空
- 上游接口未公开，MiniMax 调整协议后如触发漂移告警请等待版本适配

## 免责声明

本项目与 MiniMax 官方无关，仅供个人学习与自用。使用产生的任何后果（包括但不限于账号受限、积分损失）由使用者自行承担。请遵守 MiniMax 服务条款与当地法律法规。
