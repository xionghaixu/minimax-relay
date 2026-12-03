// domain/risk.rs - 桌面端升级漂移检测与运行时风控熔断领域模型（无 IO）
use std::time::{Duration, Instant};

/// 桌面端兼容性/风控漂移级别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftLevel {
    /// 版本与协议指纹完全匹配基线
    Safe,
    /// 桌面端版本发生变化，但关键协议头 / UA / baseURL / auth 结构未发现漂移
    VersionChanged,
    /// 检测到高危协议或风控漂移（新增未知 X-Mavis-* 头、UA 变更、网关地址变更、auth schema 变更或核心文件缺失）
    RiskDrift,
}

/// 单次桌面端探针报告（供 GUI、CLI status、/health 与 RiskGuard 共享）
#[derive(Debug, Clone)]
pub struct DesktopProbeReport {
    pub level: DriftLevel,
    pub installed_version: Option<String>,
    pub baseline_version: String,
    pub detected_user_agent: Option<String>,
    pub detected_base_url: Option<String>,
    pub detected_headers: Vec<String>,
    /// 非阻断提示（例如版本号升级、未找到本地安装目录等）
    pub warnings: Vec<String>,
    /// 高危漂移项（一旦非空，level 必然为 RiskDrift）
    pub drift_items: Vec<String>,
    pub checked_at: Option<Instant>,
}

impl Default for DesktopProbeReport {
    fn default() -> Self {
        Self {
            level: DriftLevel::Safe,
            installed_version: None,
            baseline_version: crate::config::BASELINE_DESKTOP_VERSION.to_string(),
            detected_user_agent: None,
            detected_base_url: None,
            detected_headers: Vec::new(),
            warnings: Vec::new(),
            drift_items: Vec::new(),
            checked_at: None,
        }
    }
}

/// 运行时风控熔断状态
#[derive(Debug, Clone)]
pub enum CircuitState {
    Closed,
    /// 临时冷却（例如连续触发 3 次 429/额度限制后自动冷却 5 分钟）
    Cooldown {
        reason: String,
        until: Instant,
    },
    /// 硬熔断（例如上游返回 40320 禁发消息或 HTTP 403，必须人工确认后恢复）
    HardTripped {
        reason: String,
    },
}

impl CircuitState {
    pub fn active_block_reason(&self) -> Option<String> {
        match self {
            CircuitState::Closed => None,
            CircuitState::Cooldown { reason, until } => {
                let now = Instant::now();
                if now < *until {
                    let secs = until.saturating_duration_since(now).as_secs().max(1);
                    Some(format!("{reason}（冷却剩余 {secs}s）"))
                } else {
                    None
                }
            }
            CircuitState::HardTripped { reason } => Some(reason.clone()),
        }
    }

    pub fn cooldown_remaining(&self) -> Option<Duration> {
        match self {
            CircuitState::Cooldown { until, .. } => {
                let now = Instant::now();
                if now < *until {
                    Some(until.saturating_duration_since(now))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// 风控守卫汇总快照（供 UI 横幅与 /health 展示）
#[derive(Debug, Clone)]
pub struct GuardSnapshot {
    pub probe: DesktopProbeReport,
    pub circuit: CircuitState,
    pub drift_bypassed: bool,
    pub block_reason: Option<String>,
}
