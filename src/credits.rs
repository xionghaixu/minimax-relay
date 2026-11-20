// credits.rs - 积分查询（OP credits）+ 签到状态
//
// 实测事实：
// - 积分体系是 OP credits（账号 is_migrated_to_op=true），旧接口 token_plan_credit 恒为 0
// - get_membership_info 无需 query 参数，Bearer + POST {} 即可
// - 响应字段：op_credit_summary.total_remaining_amount（字符串）、tp_remains（Token Plan）
use anyhow::{Context, Result};

use crate::config;

#[derive(Debug, Clone, Default)]
pub struct CodingPlanQuota {
    pub interval_remaining_percent: f64,
    pub interval_remains_ms: u64,
    pub interval_unlimited: bool,
    pub weekly_remaining_percent: f64,
    pub weekly_remains_ms: u64,
    pub weekly_unlimited: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CreditSnapshot {
    pub op_total: f64,
    pub op_free: f64,
    pub op_purchased: f64,
    pub tp_remains: f64,
    /// 账号级稳定 ID，用作 x-mavis-agent-id（实测即 membership_info 的 op_group_id）
    pub agent_id: String,
    /// 5 小时 / 周滚动窗口实时配额（来自 coding_plan/remains）
    pub coding_plan: Option<CodingPlanQuota>,
}

impl CreditSnapshot {
    #[allow(dead_code)] // M2 积分护栏用
    pub fn min_for_guard(&self) -> f64 {
        self.op_total
    }
}

/// 宽松解析：数字或字符串形式的浮点
fn num(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 查询积分与 Token Plan 余额
pub async fn membership_info(http: &reqwest::Client, access_token: &str) -> Result<CreditSnapshot> {
    let resp = http
        .post(config::MEMBERSHIP_INFO_URL)
        .bearer_auth(access_token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("请求 get_membership_info 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("get_membership_info HTTP {status}: {}", truncate(&body, 300));
    }
    let root: serde_json::Value =
        serde_json::from_str(&body).context("get_membership_info 响应非法 JSON")?;
    let op = root
        .get("op_credit_summary")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let agent_id = root
        .get("op_group_id")
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let coding_plan = if !agent_id.is_empty() {
        coding_plan_remains(http, access_token, &agent_id).await.ok()
    } else {
        None
    };
    Ok(CreditSnapshot {
        op_total: num(op.get("total_remaining_amount").unwrap_or(&serde_json::Value::Null))
            .unwrap_or(0.0),
        op_free: num(op.get("free_remaining_amount").unwrap_or(&serde_json::Value::Null))
            .unwrap_or(0.0),
        op_purchased: num(op.get("purchased_remaining_amount").unwrap_or(&serde_json::Value::Null))
            .unwrap_or(0.0),
        tp_remains: num(root.get("tp_remains").unwrap_or(&serde_json::Value::Null)).unwrap_or(0.0),
        agent_id,
        coding_plan,
    })
}

/// 查询 Token Plan 5 小时 / 周滚动窗口实时配额（与桌面端同源）
pub async fn coding_plan_remains(
    http: &reqwest::Client,
    access_token: &str,
    group_id: &str,
) -> Result<CodingPlanQuota> {
    let resp = http
        .get(config::CODING_PLAN_REMAINS_URL)
        .query(&[("business", "Agent"), ("device_platform", "desktop")])
        .bearer_auth(access_token)
        .header("X-Group-Id", group_id)
        .header("Accept", "application/json")
        .send()
        .await
        .context("请求 coding_plan/remains 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("coding_plan/remains HTTP {status}: {}", truncate(&body, 300));
    }
    parse_coding_plan_remains(&body).context("coding_plan/remains 响应缺少有效配额条目")
}

fn parse_coding_plan_remains(body: &str) -> Option<CodingPlanQuota> {
    let root: serde_json::Value = serde_json::from_str(body).ok()?;
    let list = root.get("model_remains")?.as_array()?;
    let item = list
        .iter()
        .find(|e| e.get("model_name").and_then(|v| v.as_str()) == Some("general"))
        .or_else(|| {
            list.iter()
                .find(|e| e.get("model_name").and_then(|v| v.as_str()) != Some("video"))
        })
        .or_else(|| list.first())?;
    Some(CodingPlanQuota {
        interval_remaining_percent: num(item
            .get("current_interval_remaining_percent")
            .unwrap_or(&serde_json::Value::Null))
        .unwrap_or(0.0),
        interval_remains_ms: item
            .get("remains_time")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        interval_unlimited: item
            .get("current_interval_status")
            .and_then(|v| v.as_u64())
            == Some(3),
        weekly_remaining_percent: num(item
            .get("current_weekly_remaining_percent")
            .unwrap_or(&serde_json::Value::Null))
        .unwrap_or(0.0),
        weekly_remains_ms: item
            .get("weekly_remains_time")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        weekly_unlimited: item
            .get("current_weekly_status")
            .and_then(|v| v.as_u64())
            == Some(3),
    })
}

#[derive(Debug, Clone, Default)]
pub struct SigninStatus {
    pub signed_today: bool,
    pub cycle_day: Option<u64>,
    pub cycle_len: Option<u64>,
    #[allow(dead_code)] // 调试用：接口失败时保留原始响应摘要
    pub raw_status: String,
}

/// 签到状态（7 天周期，每天 400 分，第 4/7 天 1000 分）
pub async fn signin_status(http: &reqwest::Client, access_token: &str) -> SigninStatus {
    let resp = http
        .get(config::SIGNIN_STATUS_URL)
        .query(&[("timezone_id", "Asia/Shanghai")])
        .bearer_auth(access_token)
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let body = r.text().await.unwrap_or_default();
            parse_signin(&body)
        }
        Ok(r) => SigninStatus {
            raw_status: format!("HTTP {}", r.status()),
            ..Default::default()
        },
        Err(e) => SigninStatus {
            raw_status: format!("err: {e}"),
            ..Default::default()
        },
    }
}

/// 执行每日签到（仅在用户开启自动签到且今日未签时调用）
pub async fn claim_signin(http: &reqwest::Client, access_token: &str) -> Result<SigninStatus> {
    let resp = http
        .post(config::SIGNIN_CLAIM_URL)
        .query(&[("timezone_id", "Asia/Shanghai")])
        .bearer_auth(access_token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("请求 signin/claim 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("signin/claim HTTP {status}: {}", truncate(&body, 300));
    }
    let root: serde_json::Value =
        serde_json::from_str(&body).context("signin/claim 响应非法 JSON")?;
    let code = root
        .get("base_resp")
        .and_then(|b| b.get("status_code"))
        .and_then(|c| c.as_i64())
        .unwrap_or(0);
    if code != 0 {
        let msg = root
            .get("base_resp")
            .and_then(|b| b.get("status_msg"))
            .and_then(|m| m.as_str())
            .unwrap_or("unknown");
        anyhow::bail!("signin/claim 返回错误 {code}: {msg}");
    }
    Ok(parse_signin(&body))
}

fn parse_signin(body: &str) -> SigninStatus {
    let mut st = SigninStatus {
        raw_status: truncate(body, 200),
        ..Default::default()
    };
    if let Ok(root) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(days) = root
            .get("data")
            .and_then(|d| d.get("days"))
            .and_then(serde_json::Value::as_array)
        {
            st.cycle_len = Some(days.len() as u64);
            if let Some(today) = days.iter().find(|d| {
                d.get("is_today")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            }) {
                st.cycle_day = today.get("day_no").and_then(serde_json::Value::as_u64);
                let status = today
                    .get("status")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                // status: 1=未签, 3=已签
                st.signed_today = status == 3;
            }
        }
    }
    st
}

#[cfg(test)]
mod tests {
    use super::{parse_coding_plan_remains, parse_signin};

    #[test]
    fn parses_real_signin_status() {
        let body = r#"{"data":{"scene":2,"days":[{"day_no":1,"points":400,"status":3,"is_today":false},{"day_no":2,"points":400,"status":3,"is_today":true},{"day_no":3,"points":400,"status":1,"is_today":false}]},"base_resp":{"status_code":0,"status_msg":"ok"}}"#;
        let st = parse_signin(body);
        assert!(st.signed_today);
        assert_eq!(st.cycle_day, Some(2));
        assert_eq!(st.cycle_len, Some(3));
    }

    #[test]
    fn parses_real_coding_plan_remains() {
        let body = r#"{"model_remains":[{"remains_time":13742821,"model_name":"general","weekly_remains_time":272942821,"current_interval_status":1,"current_interval_remaining_percent":81,"current_weekly_status":1,"current_weekly_remaining_percent":66},{"remains_time":13742821,"model_name":"video","current_interval_status":3,"current_interval_remaining_percent":100,"current_weekly_status":3,"current_weekly_remaining_percent":100}],"base_resp":{"status_code":0,"status_msg":"success"}}"#;
        let q = parse_coding_plan_remains(body).expect("coding_plan");
        assert!((q.interval_remaining_percent - 81.0).abs() < 1e-6);
        assert_eq!(q.interval_remains_ms, 13742821);
        assert!(!q.interval_unlimited);
        assert!((q.weekly_remaining_percent - 66.0).abs() < 1e-6);
        assert_eq!(q.weekly_remains_ms, 272942821);
        assert!(!q.weekly_unlimited);
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}...", &s[..n])
    }
}
