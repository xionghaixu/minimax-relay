// upstream/billing.rs - 积分查询（OP credits）+ Token Plan 5 小时/周实时额度 + 每日签到接口
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config;
use crate::domain::credits::{CodingPlanQuota, CreditSnapshot, SigninStatus};

const META_TIMEOUT: Duration = Duration::from_secs(15);

/// 宽松解析：数字或字符串形式的浮点
fn num(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 仅查询 OP 积分与基础会员信息（单次请求，供请求后低频对账，避免重复拉取 coding_plan/remains）
pub async fn membership_info_only(
    http: &reqwest::Client,
    access_token: &str,
) -> Result<CreditSnapshot> {
    let resp = http
        .post(config::MEMBERSHIP_INFO_URL)
        .timeout(META_TIMEOUT)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("请求 get_membership_info 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(
            "get_membership_info HTTP {status}: {}",
            config::truncate_str(&body, 200)
        );
    }
    let root: serde_json::Value =
        serde_json::from_str(&body).context("get_membership_info 响应非法 JSON")?;
    let op = root
        .get("op_credit_summary")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let op_group_id = root
        .get("op_group_id")
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    Ok(CreditSnapshot {
        op_total: num(op
            .get("total_remaining_amount")
            .unwrap_or(&serde_json::Value::Null))
        .unwrap_or(0.0),
        op_free: num(op
            .get("free_remaining_amount")
            .unwrap_or(&serde_json::Value::Null))
        .unwrap_or(0.0),
        op_purchased: num(op
            .get("purchased_remaining_amount")
            .unwrap_or(&serde_json::Value::Null))
        .unwrap_or(0.0),
        tp_remains: num(root.get("tp_remains").unwrap_or(&serde_json::Value::Null)).unwrap_or(0.0),
        op_group_id,
        coding_plan: None,
    })
}

/// 查询积分与 Token Plan 5 小时/周实时配额
pub async fn membership_info(http: &reqwest::Client, access_token: &str) -> Result<CreditSnapshot> {
    let mut snap = membership_info_only(http, access_token).await?;
    if !snap.op_group_id.is_empty() {
        snap.coding_plan = coding_plan_remains(http, access_token, &snap.op_group_id)
            .await
            .ok();
    }
    Ok(snap)
}

/// 查询 Token Plan 5 小时 / 周滚动窗口实时配额（与桌面端同源）
pub async fn coding_plan_remains(
    http: &reqwest::Client,
    access_token: &str,
    group_id: &str,
) -> Result<CodingPlanQuota> {
    let resp = http
        .get(config::CODING_PLAN_REMAINS_URL)
        .timeout(META_TIMEOUT)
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
        anyhow::bail!(
            "coding_plan/remains HTTP {status}: {}",
            config::truncate_str(&body, 200)
        );
    }
    parse_coding_plan_remains(&body).context("coding_plan/remains 响应缺少有效配额条目")
}

fn parse_coding_plan_remains(body: &str) -> Option<CodingPlanQuota> {
    let root: serde_json::Value = serde_json::from_str(body).ok()?;
    let list = root
        .get("data")
        .and_then(|d| d.get("model_remains"))
        .or_else(|| root.get("model_remains"))?
        .as_array()?;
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
        weekly_unlimited: item
            .get("current_weekly_status")
            .and_then(|v| v.as_u64())
            == Some(3),
    })
}

/// 签到状态（7 天周期，每天 400 分，第 4/7 天 1000 分）
pub async fn signin_status(http: &reqwest::Client, access_token: &str) -> SigninStatus {
    let resp = http
        .get(config::SIGNIN_STATUS_URL)
        .timeout(META_TIMEOUT)
        .query(&[("timezone_id", "Asia/Shanghai")])
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let body = r.text().await.unwrap_or_default();
            parse_signin(&body)
        }
        Ok(r) => {
            tracing::debug!("signin/status HTTP {}", r.status());
            SigninStatus::default()
        }
        Err(e) => {
            tracing::debug!("signin/status 请求失败: {e}");
            SigninStatus::default()
        }
    }
}

/// 执行每日签到（仅在用户开启自动签到且今日未签时调用）
pub async fn claim_signin(http: &reqwest::Client, access_token: &str) -> Result<SigninStatus> {
    let resp = http
        .post(config::SIGNIN_CLAIM_URL)
        .timeout(META_TIMEOUT)
        .query(&[("timezone_id", "Asia/Shanghai")])
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("请求 signin/claim 失败")?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(
            "signin/claim HTTP {status}: {}",
            config::truncate_str(&body, 200)
        );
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
    let mut st = SigninStatus::default();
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
        assert!(!q.weekly_unlimited);
    }
}
