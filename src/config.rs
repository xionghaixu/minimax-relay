// config.rs - 路径、常量与桌面配置持久化
#![allow(dead_code)] // 部分常量在 GUI/CLI 中未全部使用
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const USER_AGENT: &str = "MiniMaxAgent";

// 上游端点（均为实测验证过的最小形式）
pub const OAUTH_TOKEN_URL: &str = "https://account.minimax.cn/oauth2/token";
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

/// 从 MiniMax 桌面端 ~/.minimax/config.yaml 读取可用模型列表与默认模型
pub fn load_desktop_models() -> (Vec<String>, Option<String>) {
    let path = minimax_home().join("config.yaml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return (Vec::new(), None);
    };
    parse_desktop_models_yaml(&raw)
}

fn parse_desktop_models_yaml(raw: &str) -> (Vec<String>, Option<String>) {
    let mut models_keys = Vec::new();
    let mut model_order = Vec::new();
    let mut whitelist = Vec::new();
    let mut default_model: Option<String> = None;

    let mut in_provider = false;
    let mut in_minimax = false;
    let mut section = ""; // "models" | "model_order" | "whitelist" | ""

    for line in raw.lines() {
        let trimmed_end = line.trim_end();
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();

        if indent == 0 {
            in_provider = trimmed == "provider:";
            in_minimax = false;
            section = "";
            if let Some(rest) = trimmed.strip_prefix("defaultModel:") {
                let val = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                let val = val.strip_prefix("minimax/").unwrap_or(val);
                if !val.is_empty() {
                    default_model = Some(val.to_string());
                }
            }
            continue;
        }

        if !in_provider {
            continue;
        }

        if indent == 2 {
            in_minimax = trimmed == "minimax:";
            section = "";
            continue;
        }

        if !in_minimax {
            continue;
        }

        if indent == 4 {
            section = match trimmed {
                "models:" => "models",
                "model_order:" => "model_order",
                "whitelist:" => "whitelist",
                _ => "",
            };
            continue;
        }

        if indent == 6 {
            match section {
                "models" => {
                    if let Some(key) = trimmed.strip_suffix(':') {
                        let key = key.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !key.is_empty() {
                            models_keys.push(key.to_string());
                        }
                    }
                }
                "model_order" => {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let item = item.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !item.is_empty() {
                            model_order.push(item.to_string());
                        }
                    }
                }
                "whitelist" => {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let item = item.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !item.is_empty() {
                            whitelist.push(item.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut result = Vec::new();
    for id in model_order
        .into_iter()
        .chain(whitelist)
        .chain(models_keys)
    {
        if !result.contains(&id) {
            result.push(id);
        }
    }
    (result, default_model)
}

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

/// 统一的 HTTP 客户端（UA 与桌面端一致）
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("构建 http client")
}

/// 桌面端 GUI 配置：持久化到程序同目录 config.json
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
}

#[cfg(test)]
mod tests {
    use super::parse_desktop_models_yaml;

    #[test]
    fn parses_desktop_config_yaml_models() {
        let sample = r#"
logLevel: info
provider:
  minimax:
    name: MiniMax
    models:
      MiniMax-M3:
        name: M3
      MiniMax-M3.1-Flash:
        name: M3.1-Flash
    model_order:
      - MiniMax-M3.1-Flash
      - MiniMax-M3
    whitelist:
      - MiniMax-M2.7-highspeed
      - MiniMax-M2.7
      - MiniMax-M3
      - MiniMax-M3.1-Flash
defaultModel: minimax/MiniMax-M3.1-Flash
"#;
        let (models, def) = parse_desktop_models_yaml(sample);
        assert_eq!(
            models,
            vec![
                "MiniMax-M3.1-Flash",
                "MiniMax-M3",
                "MiniMax-M2.7-highspeed",
                "MiniMax-M2.7"
            ]
        );
        assert_eq!(def.as_deref(), Some("MiniMax-M3.1-Flash"));
    }
}
