// gateway/streaming.rs - 三种协议的流式响应桥接（全程持有 SlotPermit，流结束记录真实用量）
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;

use crate::gateway::auth::{err_response, oai_err_response};
use crate::gateway::AppState;
use crate::protocol::openai_chat::{self, OaiMessage, Sse2OpenAi};
use crate::protocol::openai_responses::ResponsesSseTranslator;
use crate::protocol::sse::drain_sse_frame;
use crate::telemetry::spawn_credit_backfill;
use crate::upstream::SlotPermit;

/// Anthropic Messages 透传流：原样转发字节，旁路提取 usage 并在流结束后记账
pub async fn forward_anthropic_stream(
    state: Arc<AppState>,
    resp: reqwest::Response,
    model: String,
    slot: SlotPermit,
) -> Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::OK);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("text/event-stream"));
    let mut upstream = resp.bytes_stream();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);

    tokio::spawn(async move {
        let _hold_slot = slot;
        let mut tap_buf: Vec<u8> = Vec::new();
        let mut in_tok: i64 = 0;
        let mut out_tok: i64 = 0;

        let parse_usage = |ev: &str, data: &str, in_tok: &mut i64, out_tok: &mut i64| {
            if ev != "message_start" && ev != "message_delta" {
                return;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
                return;
            };
            if ev == "message_start" {
                if let Some(i) = v
                    .get("message")
                    .and_then(|m| m.get("usage"))
                    .and_then(|u| u.get("input_tokens"))
                    .and_then(serde_json::Value::as_i64)
                {
                    *in_tok = i;
                }
            } else if ev == "message_delta" {
                if let Some(u) = v.get("usage") {
                    if let Some(i) = u.get("input_tokens").and_then(serde_json::Value::as_i64) {
                        *in_tok = i;
                    }
                    if let Some(o) = u.get("output_tokens").and_then(serde_json::Value::as_i64) {
                        *out_tok = o;
                    }
                }
            }
        };

        while let Some(item) = upstream.next().await {
            match item {
                Ok(bytes) => {
                    if tap_buf.len() < 1024 * 1024 {
                        tap_buf.extend_from_slice(&bytes);
                        while let Some((ev, data)) = drain_sse_frame(&mut tap_buf, false) {
                            parse_usage(&ev, &data, &mut in_tok, &mut out_tok);
                        }
                    } else {
                        tap_buf.clear();
                    }
                    if tx.send(Ok(bytes)).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("Anthropic 上游流错误: {e}");
                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                    break;
                }
            }
        }
        while let Some((ev, data)) = drain_sse_frame(&mut tap_buf, true) {
            parse_usage(&ev, &data, &mut in_tok, &mut out_tok);
        }
        spawn_credit_backfill(&state, "/v1/messages".into(), model, in_tok, out_tok);
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|e| {
            err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("流构建失败: {e}"),
            )
        })
}

/// OpenAI Chat Completions 流式响应转换
pub async fn stream_openai_chat(
    state: Arc<AppState>,
    resp: reqwest::Response,
    request_model: String,
    slot: SlotPermit,
) -> Response {
    let mut upstream = resp.bytes_stream();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let model_for_log = request_model.clone();

    tokio::spawn(async move {
        let _hold_slot = slot;
        let mut conv = Sse2OpenAi::new(&request_model);
        let mut buf: Vec<u8> = Vec::new();
        let mut saw_stop = false;
        let mut stream_err: Option<String> = None;

        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(bytes) => buf.extend_from_slice(&bytes),
                Err(e) => {
                    tracing::warn!("OpenAI 上游流错误: {e}");
                    stream_err = Some(format!("上游连接中断: {e}"));
                    break;
                }
            }
            while let Some((ev, data)) = drain_sse_frame(&mut buf, false) {
                if ev == "message_stop" || ev == "error" {
                    saw_stop = true;
                }
                let parsed: serde_json::Value =
                    serde_json::from_str(&data).unwrap_or(serde_json::json!({}));
                let chunks = conv.feed(&ev, &parsed);
                if !chunks.is_empty() {
                    let mut payload = chunks.join("\n\n");
                    payload.push_str("\n\n");
                    if tx.send(Ok(Bytes::from(payload))).await.is_err() {
                        return;
                    }
                }
            }
        }
        if stream_err.is_none() {
            while let Some((ev, data)) = drain_sse_frame(&mut buf, true) {
                if ev == "message_stop" || ev == "error" {
                    saw_stop = true;
                }
                let parsed: serde_json::Value =
                    serde_json::from_str(&data).unwrap_or(serde_json::json!({}));
                let chunks = conv.feed(&ev, &parsed);
                if !chunks.is_empty() {
                    let mut payload = chunks.join("\n\n");
                    payload.push_str("\n\n");
                    if tx.send(Ok(Bytes::from(payload))).await.is_err() {
                        return;
                    }
                }
            }
        }
        if let Some(err_msg) = stream_err {
            let payload = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                openai_chat::error_body(&err_msg, "upstream_error")
            );
            let _ = tx.send(Ok(Bytes::from(payload))).await;
        } else if !saw_stop {
            let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
        }

        let (in_tok, out_tok) = conv.usage();
        spawn_credit_backfill(
            &state,
            "/v1/chat/completions".into(),
            model_for_log,
            in_tok,
            out_tok,
        );
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|e| {
            oai_err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("流构建失败: {e}"),
                "internal",
            )
        })
}

/// OpenAI Responses API 流式响应转换
pub async fn stream_openai_responses(
    state: Arc<AppState>,
    resp: reqwest::Response,
    model: String,
    req_history: Vec<OaiMessage>,
    slot: SlotPermit,
) -> Response {
    let mut upstream = resp.bytes_stream();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let model_for_log = model.clone();

    tokio::spawn(async move {
        let _hold_slot = slot;
        let mut trans = ResponsesSseTranslator::new_with_history(model, req_history);
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream_err: Option<String> = None;
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(bytes) => raw_buf.extend_from_slice(&bytes),
                Err(e) => {
                    tracing::warn!("Responses 上游流错误: {e}");
                    stream_err = Some(format!("上游连接中断: {e}"));
                    break;
                }
            }
            while let Some((event, data_str)) = drain_sse_frame(&mut raw_buf, false) {
                for out_frame in trans.on_event(&event, &data_str) {
                    let bytes = Bytes::from(format!("{out_frame}\n\n"));
                    if tx.send(Ok(bytes)).await.is_err() {
                        return;
                    }
                }
            }
        }
        if stream_err.is_none() {
            while let Some((event, data_str)) = drain_sse_frame(&mut raw_buf, true) {
                for out_frame in trans.on_event(&event, &data_str) {
                    let bytes = Bytes::from(format!("{out_frame}\n\n"));
                    if tx.send(Ok(bytes)).await.is_err() {
                        return;
                    }
                }
            }
        }
        if !trans.is_completed() {
            let msg =
                stream_err.unwrap_or_else(|| "上游流提前结束（未收到完成事件）".to_string());
            let fail = trans.fail_frame(&msg);
            let _ = tx.send(Ok(Bytes::from(format!("{fail}\n\n")))).await;
        }
        let (in_tok, out_tok) = trans.usage();
        spawn_credit_backfill(
            &state,
            "/v1/responses".into(),
            model_for_log,
            in_tok,
            out_tok,
        );
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|e| {
            oai_err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("流构建失败: {e}"),
                "internal_error",
            )
        })
}
