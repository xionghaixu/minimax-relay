# v0.1.0

发布日期：2026-11-20

首个公开版本：把 MiniMax Code 桌面端的已登录会话，变成本机可用的 Anthropic / OpenAI 兼容网关。

## 功能

- 复用桌面端 `auth.json`，无需额外登录或 API Key（只读，不修改桌面端凭据）
- Anthropic Messages 透传（`/v1/messages`，SSE 原样转发）
- OpenAI Chat Completions（`/v1/chat/completions`）与 Responses（`/v1/responses`）协议转换
- 桌面 GUI：运行总览 / 运行日志 / 设置
- 系统托盘：显示主窗口、开机自启动、关闭时最小化到托盘、退出
- 积分与签到状态展示、今日用量统计
- 风控：并发闸门（默认 2）、最小间隔 300ms + jitter、零自动重试、429 直传
- 本地密钥校验与积分下限护栏

## 系统要求

- Windows 10 / 11 x64
- 已安装并登录 MiniMax Code 桌面端
- 需要 OpenGL 2.0+（远程桌面或无显卡驱动的虚拟机可能无法启动窗口）

## 安装

1. 解压 `minimax-relay-v0.1.0-windows-x64.zip` 到任意**可写目录**（不要放 `Program Files`，程序会在同目录写配置、日志和用量）。
2. 确认 MiniMax Code 桌面端已登录。
3. 双击 `minimax-relay.exe`，窗口出现后网关自动监听 `127.0.0.1:8399`。
4. 客户端接入：
   - Claude Code：`ANTHROPIC_BASE_URL=http://127.0.0.1:8399`
   - OpenAI 兼容：`OPENAI_BASE_URL=http://127.0.0.1:8399/v1`
   - 若设置了本地密钥，作为 `Authorization: Bearer <key>` 或 `x-api-key` 使用

详细说明见压缩包内 `README.md`，实现分析见 `docs/ARCHITECTURE.md`。

## 校验

下载后可用 `SHA256SUMS.txt` 校验压缩包完整性：

```powershell
Get-FileHash .\minimax-relay-v0.1.0-windows-x64.zip -Algorithm SHA256
```

## 已知问题

- 未做代码签名，首次运行可能出现 SmartScreen 提示
- 仅支持 x64 Windows；托盘、控制台隐藏、开机自启动均为 Windows 实现
- 依赖桌面端保持登录；桌面端令牌过期且未续期时网关返回 401
- 请求日志仅保存在内存，重启后清空
- 上游接口未公开，MiniMax 调整协议后可能需要适配

## 免责声明

本项目与 MiniMax 官方无关，仅供个人学习与自用。使用产生的任何后果（包括但不限于账号受限、积分损失）由使用者自行承担。请遵守 MiniMax 服务条款与当地法律法规。
