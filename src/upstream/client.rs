// upstream/client.rs - MiniMax 托管模型网关请求构造与 401 单次同步重试
use std::sync::Arc;

use axum::http::{header, HeaderMap};
use uuid::Uuid;

use crate::config;
use crate::upstream::Account;

pub fn sanitize_header_val(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return None;
    }
    if trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct ClientHeaderHints {
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub anthropic_version: Option<String>,
    pub anthropic_beta: Option<String>,
}

pub fn extract_client_hints(
    headers: &HeaderMap,
    forward_anthropic_headers: bool,
) -> ClientHeaderHints {
    let session_id = ["x-mavis-session-id", "x-opencode-session", "x-session-id"]
        .into_iter()
        .find_map(|name| {
            headers
                .get(name)
                .and_then(|h| h.to_str().ok())
                .and_then(|v| sanitize_header_val(v, 128))
        });
    let agent_id = headers
        .get("x-mavis-agent-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| sanitize_header_val(v, 128));
    let turn_id = headers
        .get("x-mavis-turn-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| sanitize_header_val(v, 128));
    let (anthropic_version, anthropic_beta) = if forward_anthropic_headers {
        (
            headers
                .get("anthropic-version")
                .and_then(|h| h.to_str().ok())
                .and_then(|v| sanitize_header_val(v, 64)),
            headers
                .get("anthropic-beta")
                .and_then(|h| h.to_str().ok())
                .and_then(|v| sanitize_header_val(v, 512)),
        )
    } else {
        (None, None)
    };
    ClientHeaderHints {
        session_id,
        agent_id,
        turn_id,
        anthropic_version,
        anthropic_beta,
    }
}

#[derive(Debug, Clone)]
pub struct UpstreamMeta {
    pub session_id: String,
    pub agent_id: String,
    pub turn_id: String,
    pub turn_phase: &'static str,
    pub anthropic_version: String,
    pub anthropic_beta: Option<String>,
}

fn hash_text_sample(v: &serde_json::Value, max_bytes: usize, out: &mut Vec<u8>) {
    if out.len() >= max_bytes {
        return;
    }
    match v {
        serde_json::Value::String(s) => {
            let take = (max_bytes - out.len()).min(s.len());
            out.extend_from_slice(&s.as_bytes()[..take]);
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if out.len() >= max_bytes {
                    break;
                }
                if let Some(t) = item.get("text").and_then(serde_json::Value::as_str) {
                    let take = (max_bytes - out.len()).min(t.len());
                    out.extend_from_slice(&t.as_bytes()[..take]);
                } else if let Some(s) = item.as_str() {
                    let take = (max_bytes - out.len()).min(s.len());
                    out.extend_from_slice(&s.as_bytes()[..take]);
                }
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(content) = map.get("content") {
                hash_text_sample(content, max_bytes, out);
            } else if let Some(text) = map.get("text") {
                hash_text_sample(text, max_bytes, out);
            }
        }
        _ => {}
    }
}

pub fn derive_upstream_meta(
    body: &serde_json::Value,
    hints: &ClientHeaderHints,
) -> UpstreamMeta {
    let is_iteration = body
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .map(|msgs| {
            msgs.iter().any(|m| {
                let role = m.get("role").and_then(serde_json::Value::as_str);
                if role == Some("assistant") {
                    return true;
                }
                m.get("content")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter().any(|b| {
                            b.get("type").and_then(serde_json::Value::as_str) == Some("tool_result")
                        })
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    let turn_phase = if is_iteration { "iteration" } else { "initial" };

    let session_id = if let Some(hint) = hints.session_id.clone() {
        hint
    } else {
        // 仅采样 system 与首条消息的文本（各最多 4KB，跳过 base64 图片），生成会话级稳定 UUID
        let mut seed = Vec::with_capacity(512);
        if let Some(sys) = body.get("system") {
            hash_text_sample(sys, 4096, &mut seed);
        }
        seed.push(0);
        if let Some(first_msg) = body
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
        {
            hash_text_sample(first_msg, 8192, &mut seed);
        }
        if seed.len() > 1 {
            let mut h1: u64 = 0xcbf29ce484222325;
            let mut h2: u64 = 0x9e3779b97f4a7c15;
            for &b in &seed {
                h1 = (h1 ^ b as u64).wrapping_mul(0x100000001b3);
                h2 = (h2.rotate_left(7) ^ b as u64).wrapping_mul(0xbf58476d1ce4e5b9);
            }
            let combined = ((h1 as u128) << 64) | (h2 as u128);
            uuid::Builder::from_random_bytes(combined.to_be_bytes())
                .into_uuid()
                .to_string()
        } else {
            Uuid::new_v4().to_string()
        }
    };

    let agent_id = hints
        .agent_id
        .clone()
        .unwrap_or_else(|| config::DEFAULT_AGENT_ID.to_string());
    let turn_id = hints
        .turn_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let anthropic_version = hints
        .anthropic_version
        .clone()
        .unwrap_or_else(|| config::ANTHROPIC_VERSION.to_string());

    UpstreamMeta {
        session_id,
        agent_id,
        turn_id,
        turn_phase,
        anthropic_version,
        anthropic_beta: hints.anthropic_beta.clone(),
    }
}

/// 构造上游请求（与 MiniMax Code v3.1.22 托管网关请求头对齐）
async fn send_upstream(
    http: &reqwest::Client,
    access_token: &str,
    body: &[u8],
    meta: &UpstreamMeta,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = http
        .post(config::MESSAGES_URL)
        .bearer_auth(access_token)
        .header(header::USER_AGENT, config::USER_AGENT)
        .header(header::ACCEPT, "application/json")
        .header(header::CONTENT_TYPE, "application/json")
        .header("anthropic-version", &meta.anthropic_version)
        .header("x-mavis-session-id", &meta.session_id)
        .header("x-mavis-agent-id", &meta.agent_id)
        .header("x-mavis-turn-id", &meta.turn_id)
        // 东八区 +8 = 28800 秒；按本机时区动态计算（JS getTimezoneOffset 的相反数）
        .header(
            "x-mavis-timezone-offset",
            chrono::Local::now().offset().local_minus_utc().to_string(),
        )
        .header("x-mavis-turn-phase", meta.turn_phase)
        .body(body.to_vec());
    if let Some(beta) = &meta.anthropic_beta {
        req = req.header("anthropic-beta", beta);
    }
    req.send().await
}

/// 发送上游请求；401 时只读重读桌面端凭据重试一次（未向客户端输出任何字节，安全）
pub async fn send_with_auth_retry(
    http: &reqwest::Client,
    account: &Arc<Account>,
    body: &[u8],
    meta: &UpstreamMeta,
) -> Result<reqwest::Response, String> {
    for attempt in 0..2u8 {
        let token = account
            .auth
            .access_token()
            .await
            .map_err(|e| format!("获取令牌失败: {e:#}"))?;
        let resp = send_upstream(http, &token, body, meta)
            .await
            .map_err(|e| e.to_string())?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
            if account.auth.sync_from_file().await {
                tracing::info!("上游 401，检测到桌面端凭据已更新，重试一次");
                continue;
            }
            tracing::warn!("上游 401（请保持 MiniMax Code 桌面端登录），原样返回 401");
        }
        return Ok(resp);
    }
    unreachable!("循环内必然返回")
}

#[cfg(test)]
mod tests {
    use super::{derive_upstream_meta, ClientHeaderHints};
    use serde_json::json;

    #[test]
    fn derives_stable_session_unique_turn_and_phase() {
        let hints = ClientHeaderHints {
            session_id: None,
            agent_id: None,
            turn_id: None,
            anthropic_version: None,
            anthropic_beta: None,
        };
        let b1 = json!({"system":"sys","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]});
        let b2 = json!({"system":"sys","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]},{"role":"assistant","content":[{"type":"text","text":"ok"}]}]});
        let m1 = derive_upstream_meta(&b1, &hints);
        let m2 = derive_upstream_meta(&b2, &hints);
        assert_eq!(m1.turn_phase, "initial");
        assert_eq!(m2.turn_phase, "iteration");
        assert_eq!(m1.session_id, m2.session_id);
        assert_eq!(m1.agent_id, "main");
        assert_eq!(m1.anthropic_version, "2023-06-01");
        assert!(!m1.turn_id.is_empty());
        assert_ne!(m1.turn_id, m2.turn_id);
    }
}
