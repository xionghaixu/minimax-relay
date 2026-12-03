// gateway/handlers.rs - HTTP 路由处理器（编排鉴权、风控守卫、积分护栏、协议转换与上游转发）
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::config;
use crate::domain::risk::DriftLevel;
use crate::gateway::auth::{
    check_auth, ensure_credits, ensure_risk_guard, err_response, oai_err_response, proto_err,
};
use crate::gateway::streaming::{
    forward_anthropic_stream, stream_openai_chat, stream_openai_responses,
};
use crate::gateway::AppState;
use crate::protocol::anthropic::extract_anthropic_usage;
use crate::protocol::openai_chat::{self, OaiRequest};
use crate::protocol::openai_responses::{self, ResponsesRequest};
use crate::telemetry::spawn_credit_backfill;
use crate::upstream::client::{
    derive_upstream_meta, extract_client_hints, sanitize_header_val, send_with_auth_retry,
};
use crate::upstream::errors::{extract_business_code, extract_upstream_message, map_error_status};

async fn read_body_limited(req: Request, oai_style: bool) -> Result<axum::body::Bytes, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|e| {
            proto_err(
                oai_style,
                StatusCode::BAD_REQUEST,
                &format!("读取请求体失败: {e}"),
                "invalid_request",
            )
        })?;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Ok(bytes.slice(3..))
    } else {
        Ok(bytes)
    }
}

async fn handle_upstream_error(
    state: &AppState,
    endpoint: &str,
    model: &str,
    is_stream: bool,
    started: std::time::Instant,
    resp: reqwest::Response,
    oai_style: bool,
) -> Response {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let biz_code = extract_business_code(&text);
    let mapped = map_error_status(status.as_u16(), &text);
    let ms = started.elapsed().as_millis() as u64;
    let msg = extract_upstream_message(status, &text);
    state
        .risk_guard
        .record_upstream_error(mapped.as_u16(), biz_code, &msg);
    tracing::warn!(
        "POST {} model={} {} ({}ms): {}",
        endpoint,
        model,
        mapped.as_u16(),
        ms,
        msg
    );
    state.push_request(endpoint, model, mapped.as_u16(), ms, is_stream, msg.clone());
    proto_err(oai_style, mapped, &msg, "upstream_error")
}

/// GET /health：返回令牌剩余时间 + 桌面端风控漂移/熔断守卫状态
pub async fn health(State(state): State<Arc<AppState>>) -> Response {
    let mut remaining = state.account.auth.snapshot().await.remaining_secs();
    if remaining <= 0 && state.account.auth.sync_from_file().await {
        remaining = state.account.auth.snapshot().await.remaining_secs();
    }
    let guard = state.risk_guard.snapshot();
    let drift_level = match guard.probe.level {
        DriftLevel::Safe => "safe",
        DriftLevel::VersionChanged => "version_changed",
        DriftLevel::RiskDrift => "risk_drift",
    };
    let ok = remaining > 0 && guard.block_reason.is_none();
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        axum::Json(serde_json::json!({
            "ok": ok,
            "token_remaining_sec": remaining.max(0),
            "desktop_version": guard.probe.installed_version,
            "baseline_version": guard.probe.baseline_version,
            "drift_level": drift_level,
            "guard_blocked": guard.block_reason.is_some(),
            "guard_reason": guard.block_reason,
        })),
    )
        .into_response()
}

/// GET /v1/models：从桌面端 ~/.minimax/config.yaml 动态读取模型列表
pub async fn models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !check_auth(&state, &headers) {
        return oai_err_response(
            StatusCode::UNAUTHORIZED,
            "无效的本地密钥",
            "invalid_api_key",
        );
    }
    let (mut list, _) = config::load_desktop_models();
    if let Ok(cur) = state.default_model.read() {
        let cur = cur.trim();
        if !cur.is_empty() && !list.iter().any(|id| id == cur) {
            list.insert(0, cur.to_string());
        }
    }
    let data: Vec<serde_json::Value> = list
        .iter()
        .map(|id| {
            serde_json::json!({
                "id": id,
                "object": "model",
                "created": 1700000000u64,
                "owned_by": "minimax"
            })
        })
        .collect();
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "object": "list", "data": data })),
    )
        .into_response()
}

/// POST /v1/messages：Anthropic Messages 协议透传
pub async fn messages(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request(
            "/v1/messages",
            "",
            401,
            started.elapsed().as_millis() as u64,
            false,
            "无效的本地密钥".into(),
        );
        return err_response(StatusCode::UNAUTHORIZED, "无效的本地密钥");
    }
    let hints = extract_client_hints(req.headers(), true);
    let body = match read_body_limited(req, false).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let (forward_body, model, is_stream, meta) =
        match serde_json::from_slice::<serde_json::Value>(&body) {
            Ok(mut v) => {
                let is_stream = v.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
                let client_model = v
                    .get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                let resolved = state.resolve_model(&client_model);
                let meta = derive_upstream_meta(&v, &hints);
                if resolved != client_model {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert(
                            "model".to_string(),
                            serde_json::Value::String(resolved.clone()),
                        );
                    }
                    (
                        axum::body::Bytes::from(v.to_string()),
                        resolved,
                        is_stream,
                        meta,
                    )
                } else {
                    (body, resolved, is_stream, meta)
                }
            }
            Err(e) => {
                state.push_request(
                    "/v1/messages",
                    "",
                    400,
                    started.elapsed().as_millis() as u64,
                    false,
                    format!("请求体非法: {e}"),
                );
                return err_response(StatusCode::BAD_REQUEST, &format!("请求体非法: {e}"));
            }
        };
    if let Err((resp, reason)) = ensure_risk_guard(&state, false) {
        state.push_request(
            "/v1/messages",
            &model,
            503,
            started.elapsed().as_millis() as u64,
            is_stream,
            reason,
        );
        return resp;
    }
    if let Err(resp) = ensure_credits(&state, false).await {
        state.push_request(
            "/v1/messages",
            &model,
            resp.status().as_u16(),
            started.elapsed().as_millis() as u64,
            is_stream,
            "积分不足或触发护栏".into(),
        );
        return resp;
    }
    let slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request(
                "/v1/messages",
                &model,
                503,
                started.elapsed().as_millis() as u64,
                is_stream,
                format!("闸门: {e}"),
            );
            return err_response(StatusCode::SERVICE_UNAVAILABLE, &format!("闸门: {e}"));
        }
    };

    match send_with_auth_retry(&state.http, &state.account, &forward_body, &meta).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            state.risk_guard.record_success();
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!(
                "POST /v1/messages model={} stream={} 200 ({}ms)",
                model,
                is_stream,
                ms
            );
            state.push_request("/v1/messages", &model, 200, ms, is_stream, String::new());
            if is_stream {
                forward_anthropic_stream(state, resp, model, slot).await
            } else {
                let text = resp.text().await.unwrap_or_default();
                drop(slot);
                let (in_tok, out_tok) = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .map(|v| extract_anthropic_usage(&v))
                    .unwrap_or((0, 0));
                spawn_credit_backfill(&state, "/v1/messages".into(), model, in_tok, out_tok);
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    text,
                )
                    .into_response()
            }
        }
        Ok(resp) => {
            drop(slot);
            handle_upstream_error(
                &state,
                "/v1/messages",
                &model,
                is_stream,
                started,
                resp,
                false,
            )
            .await
        }
        Err(e) => {
            drop(slot);
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!("POST /v1/messages model={} 502 ({}ms): {e}", model, ms);
            state.push_request("/v1/messages", &model, 502, ms, is_stream, e.clone());
            err_response(StatusCode::BAD_GATEWAY, &format!("上游请求失败: {e}"))
        }
    }
}

/// POST /v1/chat/completions：OpenAI Chat Completions → Anthropic 上游
pub async fn chat_completions(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request(
            "/v1/chat/completions",
            "",
            401,
            started.elapsed().as_millis() as u64,
            false,
            "无效的本地密钥".into(),
        );
        return oai_err_response(
            StatusCode::UNAUTHORIZED,
            "无效的本地密钥",
            "invalid_api_key",
        );
    }
    let hints = extract_client_hints(req.headers(), false);
    let body = match read_body_limited(req, true).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let mut oai: OaiRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            state.push_request(
                "/v1/chat/completions",
                "",
                400,
                started.elapsed().as_millis() as u64,
                false,
                format!("请求体非法: {e}"),
            );
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("请求体非法: {e}"),
                "invalid_request",
            );
        }
    };
    oai.model = state.resolve_model(&oai.model);
    if let Err((resp, reason)) = ensure_risk_guard(&state, true) {
        state.push_request(
            "/v1/chat/completions",
            &oai.model,
            503,
            started.elapsed().as_millis() as u64,
            oai.stream,
            reason,
        );
        return resp;
    }
    if let Err(resp) = ensure_credits(&state, true).await {
        state.push_request(
            "/v1/chat/completions",
            &oai.model,
            resp.status().as_u16(),
            started.elapsed().as_millis() as u64,
            oai.stream,
            "积分不足或触发护栏".into(),
        );
        return resp;
    }
    let (anthropic_body, meta) = match openai_chat::convert_request(&oai) {
        Ok(v) => {
            let meta = derive_upstream_meta(&v, &hints);
            (v.to_string().into_bytes(), meta)
        }
        Err(e) => {
            state.push_request(
                "/v1/chat/completions",
                &oai.model,
                400,
                started.elapsed().as_millis() as u64,
                oai.stream,
                format!("协议转换失败: {e}"),
            );
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("协议转换失败: {e}"),
                "invalid_request",
            );
        }
    };
    let slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request(
                "/v1/chat/completions",
                &oai.model,
                503,
                started.elapsed().as_millis() as u64,
                oai.stream,
                format!("闸门: {e}"),
            );
            return oai_err_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("闸门: {e}"),
                "server_busy",
            );
        }
    };

    match send_with_auth_retry(&state.http, &state.account, &anthropic_body, &meta).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            state.risk_guard.record_success();
            let request_model = oai.model.clone();
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!(
                "POST /v1/chat/completions model={} stream={} 200 ({}ms)",
                request_model,
                oai.stream,
                ms
            );
            state.push_request(
                "/v1/chat/completions",
                &request_model,
                200,
                ms,
                oai.stream,
                String::new(),
            );
            if oai.stream {
                stream_openai_chat(state, resp, request_model, slot).await
            } else {
                let text = resp.text().await.unwrap_or_default();
                drop(slot);
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(up) => {
                        let (in_tok, out_tok) = extract_anthropic_usage(&up);
                        spawn_credit_backfill(
                            &state,
                            "/v1/chat/completions".into(),
                            request_model.clone(),
                            in_tok,
                            out_tok,
                        );
                        let out = openai_chat::convert_response(&up, &request_model);
                        (StatusCode::OK, axum::Json(out)).into_response()
                    }
                    Err(_) => oai_err_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("上游响应非法: {}", config::truncate_str(&text, 200)),
                        "upstream_error",
                    ),
                }
            }
        }
        Ok(resp) => {
            drop(slot);
            handle_upstream_error(
                &state,
                "/v1/chat/completions",
                &oai.model,
                oai.stream,
                started,
                resp,
                true,
            )
            .await
        }
        Err(e) => {
            drop(slot);
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!(
                "POST /v1/chat/completions model={} 502 ({}ms): {e}",
                oai.model,
                ms
            );
            state.push_request(
                "/v1/chat/completions",
                &oai.model,
                502,
                ms,
                oai.stream,
                e.clone(),
            );
            oai_err_response(
                StatusCode::BAD_GATEWAY,
                &format!("上游请求失败: {e}"),
                "bad_gateway",
            )
        }
    }
}

/// POST /v1/responses：OpenAI Responses API → Anthropic 上游
pub async fn responses(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request(
            "/v1/responses",
            "",
            401,
            started.elapsed().as_millis() as u64,
            false,
            "无效的本地密钥".into(),
        );
        return oai_err_response(
            StatusCode::UNAUTHORIZED,
            "无效的本地密钥",
            "invalid_api_key",
        );
    }
    let mut hints = extract_client_hints(req.headers(), false);
    let body = match read_body_limited(req, true).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let mut rr: ResponsesRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            state.push_request(
                "/v1/responses",
                "",
                400,
                started.elapsed().as_millis() as u64,
                false,
                format!("请求体非法: {e}"),
            );
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("请求体非法: {e}"),
                "invalid_request",
            );
        }
    };
    rr.model = state.resolve_model(&rr.model);
    if let Err((resp, reason)) = ensure_risk_guard(&state, true) {
        state.push_request(
            "/v1/responses",
            &rr.model,
            503,
            started.elapsed().as_millis() as u64,
            rr.stream,
            reason,
        );
        return resp;
    }
    if let Err(resp) = ensure_credits(&state, true).await {
        state.push_request(
            "/v1/responses",
            &rr.model,
            resp.status().as_u16(),
            started.elapsed().as_millis() as u64,
            rr.stream,
            "积分不足或触发护栏".into(),
        );
        return resp;
    }
    if hints.session_id.is_none() {
        hints.session_id = rr
            .previous_response_id
            .as_deref()
            .and_then(|v| sanitize_header_val(v, 128));
    }
    let (anthropic_body, req_history, meta) =
        match openai_responses::convert_responses_request_with_history(&rr) {
            Ok((v, hist)) => {
                let meta = derive_upstream_meta(&v, &hints);
                (v.to_string().into_bytes(), hist, meta)
            }
            Err(e) => {
                state.push_request(
                    "/v1/responses",
                    &rr.model,
                    400,
                    started.elapsed().as_millis() as u64,
                    rr.stream,
                    format!("协议转换失败: {e}"),
                );
                return oai_err_response(
                    StatusCode::BAD_REQUEST,
                    &format!("协议转换失败: {e}"),
                    "invalid_request",
                );
            }
        };
    let slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request(
                "/v1/responses",
                &rr.model,
                503,
                started.elapsed().as_millis() as u64,
                rr.stream,
                format!("闸门: {e}"),
            );
            return oai_err_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("闸门: {e}"),
                "server_busy",
            );
        }
    };

    match send_with_auth_retry(&state.http, &state.account, &anthropic_body, &meta).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            state.risk_guard.record_success();
            let request_model = rr.model.clone();
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!(
                "POST /v1/responses model={} stream={} 200 ({}ms)",
                request_model,
                rr.stream,
                ms
            );
            state.push_request(
                "/v1/responses",
                &request_model,
                200,
                ms,
                rr.stream,
                String::new(),
            );
            if rr.stream {
                stream_openai_responses(state, resp, request_model, req_history, slot).await
            } else {
                let text = resp.text().await.unwrap_or_default();
                drop(slot);
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(up) => {
                        let (in_tok, out_tok) = extract_anthropic_usage(&up);
                        spawn_credit_backfill(
                            &state,
                            "/v1/responses".into(),
                            request_model.clone(),
                            in_tok,
                            out_tok,
                        );
                        let out = openai_responses::convert_responses_output_with_history(
                            &up,
                            &request_model,
                            &req_history,
                        );
                        (StatusCode::OK, axum::Json(out)).into_response()
                    }
                    Err(_) => oai_err_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("上游响应非法: {}", config::truncate_str(&text, 200)),
                        "upstream_error",
                    ),
                }
            }
        }
        Ok(resp) => {
            drop(slot);
            handle_upstream_error(
                &state,
                "/v1/responses",
                &rr.model,
                rr.stream,
                started,
                resp,
                true,
            )
            .await
        }
        Err(e) => {
            drop(slot);
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!("POST /v1/responses model={} 502 ({}ms): {e}", rr.model, ms);
            state.push_request("/v1/responses", &rr.model, 502, ms, rr.stream, e.clone());
            oai_err_response(
                StatusCode::BAD_GATEWAY,
                &format!("上游请求失败: {e}"),
                "bad_gateway",
            )
        }
    }
}
