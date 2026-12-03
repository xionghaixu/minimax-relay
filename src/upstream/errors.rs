// upstream/errors.rs - 上游业务错误码与 HTTP 状态映射（对齐 MiniMax Code v3.1.22 llm-error-classifier）
use axum::http::StatusCode;

use crate::config;

/// MiniMax 后台限制用户发消息（非整号封禁，不可重试，应立即熔断）
pub const CODE_USER_SEND_RESTRICTED: i64 = 40320;

/// 从上游 JSON 响应体中抽取非零业务码（兼容 status_code / code / base_resp.status_code / error.*）
pub fn extract_business_code(body: &str) -> Option<i64> {
    let v = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let as_i64 = |val: &serde_json::Value| -> Option<i64> {
        val.as_i64()
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    };
    for cand in [
        v.get("status_code"),
        v.get("code"),
        v.get("errorCode"),
        v.get("base_resp").and_then(|b| b.get("status_code")),
        v.get("error").and_then(|e| e.get("status_code")),
        v.get("error").and_then(|e| e.get("code")),
    ] {
        if let Some(c) = cand.and_then(as_i64).filter(|&n| n != 0) {
            return Some(c);
        }
    }
    None
}

/// 判断业务码或 HTTP 状态是否属于限流 / 额度达限
pub fn is_rate_limit_signal(http_status: u16, code: Option<i64>) -> bool {
    http_status == 429 || matches!(code, Some(42212 | 50111 | 50150 | 2056 | 2067))
}

/// 上游错误 → 本地 HTTP 状态（只映射不重试）
pub fn map_error_status(http_status: u16, body: &str) -> StatusCode {
    if let Some(code) = extract_business_code(body) {
        return match code {
            // 用户被后台限制发消息
            CODE_USER_SEND_RESTRICTED => StatusCode::FORBIDDEN,
            // 余额不足（daemon 50110 / MiniMax 内部码 1400010161 / provider code 1008）
            50110 | 1400010161 | 1008 => StatusCode::PAYMENT_REQUIRED,
            // 额度达限 / 限流（42212 / 50111 / 50150 / MiniMax 2056 / 2067）
            42212 | 50111 | 50150 | 2056 | 2067 => StatusCode::TOO_MANY_REQUESTS,
            // 集群过载
            50151 => StatusCode::SERVICE_UNAVAILABLE,
            // MiniMax 请求处理超时
            2066 => StatusCode::GATEWAY_TIMEOUT,
            // MiniMax 参数/上下文/媒体超限
            2013 => StatusCode::BAD_REQUEST,
            _ => map_http(http_status),
        };
    }
    map_http(http_status)
}

pub fn map_http(http_status: u16) -> StatusCode {
    match http_status {
        400 => StatusCode::BAD_REQUEST,
        401 => StatusCode::UNAUTHORIZED,
        402 => StatusCode::PAYMENT_REQUIRED,
        403 => StatusCode::FORBIDDEN,
        404 => StatusCode::NOT_FOUND,
        408 => StatusCode::REQUEST_TIMEOUT,
        413 => StatusCode::PAYLOAD_TOO_LARGE,
        422 => StatusCode::UNPROCESSABLE_ENTITY,
        429 => StatusCode::TOO_MANY_REQUESTS,
        503 | 529 => StatusCode::SERVICE_UNAVAILABLE,
        504 => StatusCode::GATEWAY_TIMEOUT,
        s if s >= 500 => StatusCode::BAD_GATEWAY,
        _ => StatusCode::BAD_GATEWAY,
    }
}

pub fn extract_upstream_message(status: reqwest::StatusCode, text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .or_else(|| v.get("base_resp").and_then(|b| b.get("status_msg")))
                .or_else(|| v.get("message"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| {
            format!(
                "上游错误 HTTP {status}: {}",
                config::truncate_str(text, 200)
            )
        })
}

#[cfg(test)]
mod tests {
    use super::map_error_status;
    use axum::http::StatusCode;

    #[test]
    fn maps_minimax_v3_error_codes() {
        assert_eq!(
            map_error_status(400, r#"{"error":{"message":"bad"}}"#),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            map_error_status(429, r#"{"code":50111}"#),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            map_error_status(500, r#"{"status_code":1400010161}"#),
            StatusCode::PAYMENT_REQUIRED
        );
        assert_eq!(
            map_error_status(500, r#"{"status_code":1008}"#),
            StatusCode::PAYMENT_REQUIRED
        );
        assert_eq!(
            map_error_status(400, r#"{"base_resp":{"status_code":2056}}"#),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            map_error_status(400, r#"{"base_resp":{"status_code":2067}}"#),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            map_error_status(500, r#"{"status_code":2066}"#),
            StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            map_error_status(529, r#"{"error":{"message":"overloaded"}}"#),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            map_error_status(403, r#"{"error":{"message":"forbidden"}}"#),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            map_error_status(200, r#"{"errorCode":40320}"#),
            StatusCode::FORBIDDEN
        );
    }
}
