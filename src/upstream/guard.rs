// upstream/guard.rs - 桌面端升级漂移阻断 + 运行时风控熔断守卫
//
// 职责：
// 1. 接入 DesktopProbeReport：当检测到桌面端协议/风控漂移（新增 X-Mavis-* 头、UA/URL/auth 变更）时自动阻断转发；
//    开启 strict_version_guard 时，仅版本号升级也会暂停直到人工确认。
// 2. 运行时风控熔断：
//    - 上游返回 40320（禁发消息）或 HTTP 403 → 立即硬熔断，停止继续调用
//    - 连续 3 次 429 / 42212 / 2056 / 2067 → 自动冷却 5 分钟，避免继续撞限流
// 3. 支持人工确认放行与恢复，并向 GUI / /health 输出完整状态快照。
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::domain::risk::{CircuitState, DesktopProbeReport, DriftLevel, GuardSnapshot};
use crate::upstream::errors::{is_rate_limit_signal, CODE_USER_SEND_RESTRICTED};

const RATE_LIMIT_TRIP_THRESHOLD: u32 = 3;
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(300);

struct Inner {
    probe: DesktopProbeReport,
    block_on_risk_drift: bool,
    strict_version_guard: bool,
    drift_bypassed: bool,
    circuit: CircuitState,
    consecutive_rate_limits: u32,
}

pub struct RiskGuard {
    inner: Mutex<Inner>,
}

impl RiskGuard {
    pub fn new(
        initial_probe: DesktopProbeReport,
        block_on_risk_drift: bool,
        strict_version_guard: bool,
    ) -> Self {
        Self {
            inner: Mutex::new(Inner {
                probe: initial_probe,
                block_on_risk_drift,
                strict_version_guard,
                drift_bypassed: false,
                circuit: CircuitState::Closed,
                consecutive_rate_limits: 0,
            }),
        }
    }

    pub fn set_policy(&self, block_on_risk_drift: bool, strict_version_guard: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.block_on_risk_drift = block_on_risk_drift;
            g.strict_version_guard = strict_version_guard;
        }
    }

    /// 更新桌面端探针结果；若出现新的高危漂移，自动撤销旧的临时放行标记
    pub fn update_probe(&self, report: DesktopProbeReport) {
        if let Ok(mut g) = self.inner.lock() {
            let drift_changed = g.probe.drift_items != report.drift_items
                || g.probe.installed_version != report.installed_version;
            if drift_changed && report.level != DriftLevel::Safe {
                g.drift_bypassed = false;
            }
            g.probe = report;
        }
    }

    pub fn set_drift_bypass(&self, bypassed: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.drift_bypassed = bypassed;
        }
    }

    pub fn clear_circuit(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.circuit = CircuitState::Closed;
            g.consecutive_rate_limits = 0;
        }
    }

    /// 请求成功时复位连续限流计数（若临时冷却已过也顺带恢复 Closed）
    pub fn record_success(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.consecutive_rate_limits = 0;
            if matches!(g.circuit, CircuitState::Cooldown { .. })
                && g.circuit.cooldown_remaining().is_none()
            {
                g.circuit = CircuitState::Closed;
            }
        }
    }

    /// 记录上游失败，按风控信号触发硬熔断或冷却
    pub fn record_upstream_error(&self, http_status: u16, business_code: Option<i64>, msg: &str) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        if business_code == Some(CODE_USER_SEND_RESTRICTED) {
            let reason = format!(
                "上游返回 40320（账号被限制发消息），已自动熔断暂停转发：{}",
                crate::config::truncate_str(msg, 120)
            );
            tracing::error!("{reason}");
            g.circuit = CircuitState::HardTripped { reason };
            return;
        }
        if http_status == 403 {
            let reason = format!(
                "上游返回 HTTP 403，疑似风控或协议头变更，已自动熔断暂停转发：{}",
                crate::config::truncate_str(msg, 120)
            );
            tracing::error!("{reason}");
            g.circuit = CircuitState::HardTripped { reason };
            return;
        }
        if is_rate_limit_signal(http_status, business_code) {
            g.consecutive_rate_limits = g.consecutive_rate_limits.saturating_add(1);
            if g.consecutive_rate_limits >= RATE_LIMIT_TRIP_THRESHOLD {
                let reason = format!(
                    "连续 {} 次触发上游限流/额度拒绝，自动冷却保护避免继续撞风控",
                    g.consecutive_rate_limits
                );
                tracing::warn!("{reason}");
                g.circuit = CircuitState::Cooldown {
                    reason,
                    until: Instant::now() + RATE_LIMIT_COOLDOWN,
                };
                g.consecutive_rate_limits = 0;
            }
        }
    }

    /// 放行前检查：返回 Err(阻断原因) 时网关拒绝转发模型请求
    pub fn check_allowed(&self) -> Result<(), String> {
        let Ok(mut g) = self.inner.lock() else {
            return Ok(());
        };
        if let Some(reason) = g.circuit.active_block_reason() {
            return Err(reason);
        }
        if matches!(g.circuit, CircuitState::Cooldown { .. }) {
            g.circuit = CircuitState::Closed;
        }
        if let Some(reason) = Self::drift_block_reason(&g) {
            return Err(reason);
        }
        Ok(())
    }

    pub fn snapshot(&self) -> GuardSnapshot {
        let Ok(mut g) = self.inner.lock() else {
            return GuardSnapshot {
                probe: DesktopProbeReport::default(),
                circuit: CircuitState::Closed,
                drift_bypassed: false,
                block_reason: None,
            };
        };
        if matches!(g.circuit, CircuitState::Cooldown { .. })
            && g.circuit.cooldown_remaining().is_none()
        {
            g.circuit = CircuitState::Closed;
        }
        let block_reason = g
            .circuit
            .active_block_reason()
            .or_else(|| Self::drift_block_reason(&g));
        GuardSnapshot {
            probe: g.probe.clone(),
            circuit: g.circuit.clone(),
            drift_bypassed: g.drift_bypassed,
            block_reason,
        }
    }

    fn drift_block_reason(g: &Inner) -> Option<String> {
        if g.drift_bypassed {
            return None;
        }
        match g.probe.level {
            DriftLevel::RiskDrift if g.block_on_risk_drift => Some(format!(
                "检测到 MiniMax 桌面端协议/风控漂移，已自动暂停转发：{}",
                g.probe.drift_items.join("；")
            )),
            DriftLevel::VersionChanged if g.strict_version_guard => Some(format!(
                "严格版本保护已开启：检测到 MiniMax 桌面端从 {} 升级到 {}，请确认后继续",
                g.probe.baseline_version,
                g.probe.installed_version.as_deref().unwrap_or("unknown")
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RiskGuard;
    use crate::domain::risk::{DesktopProbeReport, DriftLevel};

    #[test]
    fn blocks_on_risk_drift_and_allows_explicit_bypass() {
        let report = DesktopProbeReport {
            level: DriftLevel::RiskDrift,
            installed_version: Some("3.2.0".into()),
            drift_items: vec!["桌面端新增未适配的请求头：X-Mavis-Sig".into()],
            ..Default::default()
        };
        let guard = RiskGuard::new(report, true, false);
        assert!(guard.check_allowed().is_err());
        guard.set_drift_bypass(true);
        assert!(guard.check_allowed().is_ok());
    }

    #[test]
    fn hard_trips_on_40320_and_403_and_cools_down_on_burst_429() {
        let guard = RiskGuard::new(DesktopProbeReport::default(), true, false);
        assert!(guard.check_allowed().is_ok());

        guard.record_upstream_error(429, Some(50111), "rate limit");
        guard.record_upstream_error(429, Some(50111), "rate limit");
        assert!(guard.check_allowed().is_ok());
        guard.record_upstream_error(429, Some(50111), "rate limit");
        assert!(guard.check_allowed().is_err());
        guard.clear_circuit();
        assert!(guard.check_allowed().is_ok());

        guard.record_upstream_error(200, Some(40320), "restricted");
        assert!(guard.check_allowed().is_err());
        guard.clear_circuit();
        guard.record_upstream_error(403, None, "forbidden");
        assert!(guard.check_allowed().is_err());
    }
}
