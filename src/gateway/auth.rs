// gateway/auth.rs - 本地密钥校验、风控守卫闸门与积分护栏检查
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::gateway::AppState;
use crate::protocol::openai_chat;
use crate::upstream::billing;

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 本地密钥校验：接受 Authorization: Bearer <key>（不区分大小写）、x-api-key 或 api-key
pub fn check_auth(state: &AppState, headers: &HeaderMap) -> bool {
    let key = state.local_key.read().ok().and_then(|g| g.clone());
    let Some(key) = key else {
        return true;
    };
    let key = key.as_str();
    let bearer_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let trimmed = v.trim();
            if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
                Some(trimmed[7..].trim())
            } else {
                None
            }
        })
        .map(|v| constant_time_eq(v, key))
        .unwrap_or(false);
    let xapi_ok = headers
        .get("x-api-key")
        .or_else(|| headers.get("api-key"))
        .and_then(|v| v.to_str().ok())
        .map(|v| constant_time_eq(v.trim(), key))
        .unwrap_or(false);
    bearer_ok || xapi_ok
}

pub fn err_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(serde_json::json!({
            "type": "error",
            "error": { "type": "api_error", "message": message }
        })),
    )
        .into_response()
}

pub fn oai_err_response(status: StatusCode, message: &str, code: &str) -> Response {
    (status, axum::Json(openai_chat::error_body(message, code))).into_response()
}

pub fn proto_err(oai_style: bool, status: StatusCode, message: &str, code: &str) -> Response {
    if oai_style {
        oai_err_response(status, message, code)
    } else {
        err_response(status, message)
    }
}

/// 风控与版本漂移守卫：桌面端协议漂移或运行时触发 40320/403/连续限流熔断时拦截转发
pub fn ensure_risk_guard(state: &AppState, oai_style: bool) -> Result<(), (Response, String)> {
    if let Err(reason) = state.risk_guard.check_allowed() {
        let resp = proto_err(
            oai_style,
            StatusCode::SERVICE_UNAVAILABLE,
            &reason,
            "risk_guard_blocked",
        );
        return Err((resp, reason));
    }
    Ok(())
}

/// 积分护栏：min_credits>0 时生效；OP 积分低于阈值且 5 小时/周 Token Plan 耗尽 → 402
pub async fn ensure_credits(state: &AppState, oai_style: bool) -> Result<(), Response> {
    let min_credits = state.min_credits.read().map(|g| *g).unwrap_or(0.0);
    if min_credits <= 0.0 {
        return Ok(());
    }
    const TTL: std::time::Duration = std::time::Duration::from_secs(60);
    let mut cache = state.credits_cache.lock().await;
    let snap = match &*cache {
        Some((t, s)) if t.elapsed() < TTL => s.clone(),
        _ => {
            let token = state
                .account
                .auth
                .access_token()
                .await
                .map_err(|e| {
                    proto_err(
                        oai_style,
                        StatusCode::UNAUTHORIZED,
                        &format!("获取令牌失败: {e:#}"),
                        "invalid_api_key",
                    )
                })?;
            let s = billing::membership_info(&state.http, &token)
                .await
                .map_err(|e| {
                    proto_err(
                        oai_style,
                        StatusCode::BAD_GATEWAY,
                        &format!("查询积分失败: {e:#}"),
                        "upstream_error",
                    )
                })?;
            *cache = Some((std::time::Instant::now(), s.clone()));
            s
        }
    };
    if snap.op_total < min_credits && !snap.has_remaining_token_plan() {
        return Err(proto_err(
            oai_style,
            StatusCode::PAYMENT_REQUIRED,
            &format!(
                "积分不足（OP={:.3} < 下限 {:.3} 且 Token Plan 耗尽），请签到或充值",
                snap.op_total, min_credits
            ),
            "insufficient_quota",
        ));
    }
    Ok(())
}
