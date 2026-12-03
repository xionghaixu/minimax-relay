// domain/credits.rs - 积分、Token Plan 实时配额、签到状态与护栏领域规则（无 IO）

#[derive(Debug, Clone, Default)]
pub struct CodingPlanQuota {
    pub interval_remaining_percent: f64,
    pub interval_remains_ms: u64,
    pub interval_unlimited: bool,
    pub weekly_remaining_percent: f64,
    pub weekly_unlimited: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CreditSnapshot {
    pub op_total: f64,
    pub op_free: f64,
    pub op_purchased: f64,
    pub tp_remains: f64,
    /// OpenPlatform 账户组 ID（用于 coding_plan/remains 的 X-Group-Id）
    pub op_group_id: String,
    /// 5 小时 / 周滚动窗口实时配额（来自 coding_plan/remains）
    pub coding_plan: Option<CodingPlanQuota>,
}

impl CreditSnapshot {
    /// 判断 Token Plan 当前是否仍有可用额度：
    /// 有实时 coding_plan 时严格以 5 小时且周窗口为准（避免 tp_remains 历史余额旁路护栏）；
    /// 仅在 coding_plan 不可用时回退 tp_remains。
    pub fn has_remaining_token_plan(&self) -> bool {
        match &self.coding_plan {
            Some(c) => {
                let interval_ok = c.interval_unlimited || c.interval_remaining_percent > 0.0;
                let weekly_ok = c.weekly_unlimited || c.weekly_remaining_percent > 0.0;
                interval_ok && weekly_ok
            }
            None => self.tp_remains > 0.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SigninStatus {
    pub signed_today: bool,
    pub cycle_day: Option<u64>,
    pub cycle_len: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::{CodingPlanQuota, CreditSnapshot};

    #[test]
    fn token_plan_guardrail_respects_zero_5h_quota_even_when_tp_remains_positive() {
        let snap = CreditSnapshot {
            op_total: 10.0,
            tp_remains: 738547.7,
            coding_plan: Some(CodingPlanQuota {
                interval_remaining_percent: 0.0,
                interval_remains_ms: 600_000,
                interval_unlimited: false,
                weekly_remaining_percent: 63.0,
                weekly_unlimited: false,
            }),
            ..Default::default()
        };
        assert!(!snap.has_remaining_token_plan());

        let snap_ok = CreditSnapshot {
            tp_remains: 0.0,
            coding_plan: Some(CodingPlanQuota {
                interval_remaining_percent: 50.0,
                interval_remains_ms: 600_000,
                interval_unlimited: false,
                weekly_remaining_percent: 63.0,
                weekly_unlimited: false,
            }),
            ..Default::default()
        };
        assert!(snap_ok.has_remaining_token_plan());
    }
}
