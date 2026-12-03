// config/mod.rs - 路径、协议基线常量与程序配置持久化
pub mod desktop_yaml;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use desktop_yaml::{load_desktop_models, load_desktop_yaml};

// ---------- MiniMax Code 桌面端已验证基线契约（升级维护只需核对本区块） ----------
pub const BASELINE_DESKTOP_VERSION: &str = "3.1.22";
pub const EXPECTED_MANAGED_BASE_URL: &str = "https://agent.minimax.cn/mavis/api/v1/llm/v1";
pub const USER_AGENT: &str = "MiniMaxAgent";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
pub const DEFAULT_AGENT_ID: &str = "main";
pub const AUTH_SCHEMA_VERSION: u64 = 1;

// 上游端点（与 MiniMax Code v3.1.22 对齐）
pub const MEMBERSHIP_INFO_URL: &str =
    "https://agent.minimax.cn/matrix/api/v1/commerce/get_membership_info";
pub const CODING_PLAN_REMAINS_URL: &str =
    "https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains";
pub const SIGNIN_STATUS_URL: &str = "https://agent.minimax.cn/minimax-cloud/api/v1/signin/status";
pub const SIGNIN_CLAIM_URL: &str = "https://agent.minimax.cn/minimax-cloud/api/v1/signin/claim";
pub const MESSAGES_URL: &str = "https://agent.minimax.cn/mavis/api/v1/llm/v1/messages";

// 桌面端 OAuth client（与 auth.json 中记录一致）
pub const CLIENT_ID: &str = "mcode-public";
pub const SCOPE: &str = "agent.default";
pub const AUDIENCE: &str = "agent-backend";

// 风控默认值：并发 2、最小请求间隔 300ms
pub const DEFAULT_MAX_CONCURRENT: usize = 2;
pub const DEFAULT_MIN_INTERVAL_MS: u64 = 300;

// 本地网关默认值
pub const DEFAULT_BIND: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8399;
pub const DEFAULT_MODEL: &str = "MiniMax-M3.1-Flash";

/// 本程序数据目录：与可执行文件同目录（可通过 MINIMAX_RELAY_HOME 覆盖）
pub fn app_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MINIMAX_RELAY_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn logs_dir() -> PathBuf {
    app_dir().join("logs")
}

pub fn usage_dir() -> PathBuf {
    app_dir().join("usage")
}

/// MiniMax 桌面端数据目录：默认 ~/.minimax，可用环境变量 MINIMAX_HOME 覆盖
pub fn minimax_home() -> PathBuf {
    if let Ok(p) = std::env::var("MINIMAX_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let mut p = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    p.push(".minimax");
    p
}

/// auth.json 路径
pub fn auth_json_path() -> PathBuf {
    minimax_home()
        .join("auth")
        .join("prod")
        .join("cn")
        .join("mcode-public")
        .join("auth.json")
}

/// 统一的 HTTP 客户端（UA 与桌面端一致；不设全局读取超时以免中断长 SSE 流）
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("构建 http client")
}

/// 桌面端 GUI / CLI 共享配置：持久化到程序同目录 config.json
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub bind: String,
    pub port: u16,
    /// 默认模型（用于总览快捷接入与缺省模型回退）
    pub default_model: String,
    /// 是否强制使用 default_model 覆盖客户端请求中的 model 字段
    pub force_model: bool,
    /// 空字符串 = 不校验本地密钥
    pub local_key: String,
    /// OP 积分下限（0 = 护栏关闭）
    pub min_credits: f64,
    pub max_concurrent: usize,
    pub min_interval_ms: u64,
    /// 开机自启动（写入 HKCU Run 项）
    pub auto_start_on_boot: bool,
    /// 关闭窗口时最小化到托盘（而不是退出）
    pub minimize_to_tray_on_close: bool,
    /// 启动时直接隐藏到托盘
    pub start_minimized: bool,
    /// 每日未签到时自动领取签到积分
    pub auto_signin: bool,
    /// 自动签到触发时间（本地时间 HH:MM，默认 08:00；到达该时间后若未签则自动签到）
    pub auto_signin_time: String,
    /// 最近确认已签到的本地日期（YYYY-MM-DD），重启后当天不再重复查询签到状态
    pub last_signin_date: String,
    /// 检测到桌面端协议/风控漂移时自动暂停转发（强烈建议开启）
    pub block_on_risk_drift: bool,
    /// 严格版本模式：桌面端只要版本号变动（即便协议指纹未变）也暂停转发直到人工确认
    pub strict_version_guard: bool,
    /// 用户最近一次已确认的桌面端版本号（空 = 使用编译期基线 BASELINE_DESKTOP_VERSION）
    pub acknowledged_desktop_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_string(),
            port: DEFAULT_PORT,
            default_model: DEFAULT_MODEL.to_string(),
            force_model: false,
            local_key: String::new(),
            min_credits: 0.0,
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            min_interval_ms: DEFAULT_MIN_INTERVAL_MS,
            auto_start_on_boot: false,
            minimize_to_tray_on_close: true,
            start_minimized: false,
            auto_signin: false,
            auto_signin_time: "08:00".to_string(),
            last_signin_date: String::new(),
            block_on_risk_drift: true,
            strict_version_guard: false,
            acknowledged_desktop_version: String::new(),
        }
    }
}

/// 解析 "HH:MM" 为 (小时, 分钟)，格式非法时回退 (8, 0)
pub fn parse_hhmm(s: &str) -> (u32, u32) {
    let mut parts = s.trim().split(':');
    if let (Some(h), Some(m), None) = (parts.next(), parts.next(), parts.next()) {
        if let (Ok(hh), Ok(mm)) = (h.parse::<u32>(), m.parse::<u32>()) {
            if hh < 24 && mm < 60 {
                return (hh, mm);
            }
        }
    }
    (8, 0)
}

pub fn normalize_hhmm(s: &str) -> String {
    let (h, m) = parse_hhmm(s);
    format!("{h:02}:{m:02}")
}

impl AppConfig {
    pub fn path() -> PathBuf {
        app_dir().join("config.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn effective_baseline_version(&self) -> &str {
        let ack = self.acknowledged_desktop_version.trim();
        if ack.is_empty() {
            BASELINE_DESKTOP_VERSION
        } else {
            ack
        }
    }
}

/// UTF-8 安全字符串截断（按字符数截断，绝不在多字节字符中间切片 panic）
pub fn truncate_str(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}...", &s[..idx]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::truncate_str;

    #[test]
    fn truncate_str_handles_multibyte_utf8_safely() {
        let s = "上游返回中文错误消息：额度超限";
        assert_eq!(truncate_str(s, 6), "上游返回中文...");
        assert_eq!(truncate_str("abc", 10), "abc");
    }
}
