// server.rs - M2/M3：本地网关
//
// 端点：
//   POST /v1/messages          Anthropic 协议透传（SSE 原样转发）
//   POST /v1/chat/completions  OpenAI 协议 → 转换为 Anthropic 上游（流式/非流式）
//   GET  /v1/models            模型列表
//   GET  /health
//
// 设计纪律（本项目风控约束）：
// - 零自动重试（除 401 刷新后重试一次——此时未向客户端发出任何字节，安全）
// - 上游错误码映射：50110→402、42212/429/50111/50150→429、50151→503、401→401
// - 客户端断开时流被 drop，上游连接随之中止（停止无意义计费）
// - 每请求独立 x-mavis-session-id；x-mavis-agent-id 账号级稳定（op_group_id）
// - 每请求后异步积分对账（usage.rs 单工作线程）
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use uuid::Uuid;

use crate::account::Account;
use crate::config;
use crate::credits::{self, CreditSnapshot};
use crate::openai;
use crate::usage;

#[derive(Debug, Clone)]
pub struct RequestLogEntry {
    pub ts: String,
    pub endpoint: String,
    pub model: String,
    pub status: u16,
    pub duration_ms: u64,
    pub stream: bool,
    pub detail: String,
}

pub struct AppState {
    pub account: Arc<Account>,
    pub http: reqwest::Client,
    /// 本地访问密钥（空 = 不校验）；GUI 可实时修改
    pub local_key: Arc<std::sync::RwLock<Option<String>>>,
    /// 账号级 agent id（op_group_id），启动时从 membership_info 提取
    pub agent_id: tokio::sync::RwLock<Option<String>>,
    /// 积分护栏缓存（Instant, snapshot），TTL 60s
    pub credits_cache: tokio::sync::Mutex<Option<(std::time::Instant, CreditSnapshot)>>,
    /// OP 积分下限（0 = 护栏关闭）；GUI 可实时修改
    pub min_credits: Arc<std::sync::RwLock<f64>>,
    /// 默认模型（缺省或强制覆盖时使用）；GUI 可实时修改
    pub default_model: Arc<std::sync::RwLock<String>>,
    /// 是否强制使用 default_model 覆盖客户端请求的模型
    pub force_model: Arc<std::sync::RwLock<bool>>,
    /// 最近通过反代的请求记录（仅内存保留）
    pub recent_requests: Arc<std::sync::Mutex<std::collections::VecDeque<RequestLogEntry>>>,
    pub usage: Option<usage::UsageLogger>,
}

impl AppState {
    pub fn new(account: Arc<Account>, http: reqwest::Client) -> Self {
        Self {
            account,
            http,
            local_key: Arc::new(std::sync::RwLock::new(None)),
            agent_id: tokio::sync::RwLock::new(None),
            credits_cache: tokio::sync::Mutex::new(None),
            min_credits: Arc::new(std::sync::RwLock::new(0.0)),
            default_model: Arc::new(std::sync::RwLock::new(config::DEFAULT_MODEL.to_string())),
            force_model: Arc::new(std::sync::RwLock::new(false)),
            recent_requests: Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::with_capacity(200),
            )),
            usage: usage::UsageLogger::start(),
        }
    }

    pub fn push_request(
        &self,
        endpoint: &str,
        model: &str,
        status: u16,
        duration_ms: u64,
        stream: bool,
        detail: String,
    ) {
        let entry = RequestLogEntry {
            ts: chrono::Local::now().format("%H:%M:%S").to_string(),
            endpoint: endpoint.to_string(),
            model: model.to_string(),
            status,
            duration_ms,
            stream,
            detail,
        };
        if let Ok(mut q) = self.recent_requests.lock() {
            q.push_front(entry);
            while q.len() > 200 {
                q.pop_back();
            }
        }
    }

    pub fn snapshot_requests(&self) -> Vec<RequestLogEntry> {
        self.recent_requests
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_requests(&self) {
        if let Ok(mut q) = self.recent_requests.lock() {
            q.clear();
        }
    }

    pub fn set_local_key(&self, key: Option<String>) {
        if let Ok(mut w) = self.local_key.write() {
            *w = key.filter(|k| !k.trim().is_empty());
        }
    }

    pub fn set_min_credits(&self, v: f64) {
        if let Ok(mut w) = self.min_credits.write() {
            *w = v.max(0.0);
        }
    }

    pub fn set_model_policy(&self, default_model: String, force_model: bool) {
        let m = default_model.trim();
        let m = if m.is_empty() {
            config::DEFAULT_MODEL.to_string()
        } else {
            m.to_string()
        };
        if let Ok(mut w) = self.default_model.write() {
            *w = m;
        }
        if let Ok(mut w) = self.force_model.write() {
            *w = force_model;
        }
    }

    pub fn resolve_model(&self, client_model: &str) -> String {
        let force = self.force_model.read().map(|g| *g).unwrap_or(false);
        let default = self
            .default_model
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| config::DEFAULT_MODEL.to_string());
        if force || client_model.trim().is_empty() {
            default
        } else {
            client_model.trim().to_string()
        }
    }

    /// 健康检查 + 启动自检：验证凭据可用并提取 agent_id
    pub async fn bootstrap(&self) -> anyhow::Result<CreditSnapshot> {
        let token = self.account.auth.access_token().await?;
        let snap = credits::membership_info(&self.http, &token).await?;
        *self.agent_id.write().await = if snap.agent_id.is_empty() {
            None
        } else {
            Some(snap.agent_id.clone())
        };
        *self.credits_cache.lock().await = Some((std::time::Instant::now(), snap.clone()));
        Ok(snap)
    }
}

/// 运行中的网关句柄：drop 或 stop() 触发优雅关闭
pub struct ServerHandle {
    pub addr: std::net::SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    _join: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// 后台启动网关（不阻塞 GUI 线程）
pub async fn start(
    state: Arc<AppState>,
    bind: &str,
    port: u16,
) -> anyhow::Result<ServerHandle> {
    let app = router(state);
    let listener = tokio::net::TcpListener::bind((bind, port))
        .await
        .map_err(|e| anyhow::anyhow!("绑定 {bind}:{port} 失败: {e}"))?;
    let addr = listener.local_addr()?;
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    Ok(ServerHandle {
        addr,
        shutdown: Some(tx),
        _join: join,
    })
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/messages", post(messages))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/responses", post(responses))
        .with_state(state)
}

// ---------- 鉴权 / 护栏 ----------

/// 本地密钥校验：接受 Authorization: Bearer <key> 或 x-api-key: <key>
fn check_auth(state: &AppState, headers: &HeaderMap) -> bool {
    let key = state
        .local_key
        .read()
        .ok()
        .and_then(|g| g.clone());
    let Some(key) = key else {
        return true;
    };
    let key = key.as_str();
    let bearer_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v == key)
        .unwrap_or(false);
    let xapi_ok = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == key)
        .unwrap_or(false);
    bearer_ok || xapi_ok
}

fn err_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(serde_json::json!({
            "type": "error",
            "error": { "type": "api_error", "message": message }
        })),
    )
        .into_response()
}

fn oai_err_response(status: StatusCode, message: &str, code: &str) -> Response {
    (status, axum::Json(openai::error_body(message, code))).into_response()
}

/// 积分护栏：min_credits>0 时生效；OP 积分低于阈值且 Token Plan 耗尽 → 402
async fn ensure_credits(state: &AppState) -> Result<(), Response> {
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
                .map_err(|e| err_response(StatusCode::UNAUTHORIZED, &format!("获取令牌失败: {e:#}")))?;
            let s = credits::membership_info(&state.http, &token)
                .await
                .map_err(|e| err_response(StatusCode::BAD_GATEWAY, &format!("查询积分失败: {e:#}")))?;
            *cache = Some((std::time::Instant::now(), s.clone()));
            s
        }
    };
    if snap.op_total < min_credits && snap.tp_remains <= 0.0 {
        return Err(err_response(
            StatusCode::PAYMENT_REQUIRED,
            &format!(
                "积分不足（OP={:.3} < 下限 {:.3} 且 Token Plan 耗尽），请签到或充值",
                snap.op_total, min_credits
            ),
        ));
    }
    Ok(())
}

// ---------- 路由处理器 ----------

async fn health(State(state): State<Arc<AppState>>) -> Response {
    match state.account.auth.snapshot().await.remaining_secs() {
        s if s > 0 => (
            StatusCode::OK,
            axum::Json(serde_json::json!({
                "ok": true,
                "token_remaining_sec": s
            })),
        )
            .into_response(),
        _ => err_response(StatusCode::SERVICE_UNAVAILABLE, "桌面端令牌已过期"),
    }
}

/// 模型列表（从桌面端 ~/.minimax/config.yaml 动态读取）
async fn models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !check_auth(&state, &headers) {
        return err_response(StatusCode::UNAUTHORIZED, "无效的本地密钥");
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

/// /v1/messages：Anthropic 协议透传（流式与非流式统一处理）
async fn messages(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request("/v1/messages", "", 401, started.elapsed().as_millis() as u64, false, "无效的本地密钥".into());
        return err_response(StatusCode::UNAUTHORIZED, "无效的本地密钥");
    }
    let body = match read_body_limited(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    if let Err(resp) = ensure_credits(&state).await {
        state.push_request("/v1/messages", "", resp.status().as_u16(), started.elapsed().as_millis() as u64, false, "积分不足或触发护栏".into());
        return resp;
    }
    let _slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request("/v1/messages", "", 503, started.elapsed().as_millis() as u64, false, format!("闸门: {e}"));
            return err_response(StatusCode::SERVICE_UNAVAILABLE, &format!("闸门: {e}"));
        }
    };

    // 解析模型名并在需要时应用默认/强制模型策略
    let (forward_body, model, is_stream) = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(mut v) => {
            let is_stream = v.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
            let client_model = v
                .get("model")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let resolved = state.resolve_model(&client_model);
            if resolved != client_model {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("model".to_string(), serde_json::Value::String(resolved.clone()));
                }
                (axum::body::Bytes::from(v.to_string()), resolved, is_stream)
            } else {
                (body, resolved, is_stream)
            }
        }
        Err(_) => (body, state.resolve_model(""), false),
    };

    match send_with_auth_retry(&state, &forward_body).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!("POST /v1/messages model={} stream={} 200 ({}ms)", model, is_stream, ms);
            state.push_request("/v1/messages", &model, 200, ms, is_stream, String::new());
            usage::spawn_credit_backfill(&state, "/v1/messages".into(), model, 0, 0);
            forward_response(resp).await
        }
        Ok(resp) => {
            let code = resp.status().as_u16();
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!("POST /v1/messages model={} stream={} {} ({}ms)", model, is_stream, code, ms);
            state.push_request("/v1/messages", &model, code, ms, is_stream, format!("HTTP {code}"));
            forward_response(resp).await
        }
        Err(e) => {
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!("POST /v1/messages model={} 502 ({}ms): {e}", model, ms);
            state.push_request("/v1/messages", &model, 502, ms, is_stream, e.clone());
            err_response(StatusCode::BAD_GATEWAY, &format!("上游请求失败: {e}"))
        }
    }
}

/// /v1/chat/completions：OpenAI 协议 → Anthropic 上游（含流式转换）
async fn chat_completions(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request("/v1/chat/completions", "", 401, started.elapsed().as_millis() as u64, false, "无效的本地密钥".into());
        return oai_err_response(StatusCode::UNAUTHORIZED, "无效的本地密钥", "invalid_api_key");
    }
    let body = match read_body_limited(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let mut oai: openai::OaiRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            state.push_request("/v1/chat/completions", "", 400, started.elapsed().as_millis() as u64, false, format!("请求体非法: {e}"));
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("请求体非法: {e}"),
                "invalid_request",
            )
        }
    };
    oai.model = state.resolve_model(&oai.model);
    if let Err(resp) = ensure_credits(&state).await {
        state.push_request("/v1/chat/completions", &oai.model, resp.status().as_u16(), started.elapsed().as_millis() as u64, oai.stream, "积分不足或触发护栏".into());
        return resp;
    }
    let anthropic_body = match openai::convert_request(&oai) {
        Ok(v) => v.to_string().into_bytes(),
        Err(e) => {
            state.push_request("/v1/chat/completions", &oai.model, 400, started.elapsed().as_millis() as u64, oai.stream, format!("协议转换失败: {e}"));
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("协议转换失败: {e}"),
                "invalid_request",
            )
        }
    };
    let _slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request("/v1/chat/completions", &oai.model, 503, started.elapsed().as_millis() as u64, oai.stream, format!("闸门: {e}"));
            return oai_err_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("闸门: {e}"),
                "server_busy",
            )
        }
    };

    match send_with_auth_retry(&state, &anthropic_body).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            let request_model = oai.model.clone();
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!("POST /v1/chat/completions model={} stream={} 200 ({}ms)", request_model, oai.stream, ms);
            state.push_request("/v1/chat/completions", &request_model, 200, ms, oai.stream, String::new());
            if oai.stream {
                stream_openai_response(state, resp, request_model).await
            } else {
                // 非流式：读完整响应后转换
                let text = resp.text().await.unwrap_or_default();
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(up) => {
                        let in_tok = up
                            .get("usage")
                            .and_then(|u| u.get("input_tokens"))
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(0);
                        let out_tok = up
                            .get("usage")
                            .and_then(|u| u.get("output_tokens"))
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(0);
                        usage::spawn_credit_backfill(
                            &state,
                            "/v1/chat/completions".into(),
                            request_model.clone(),
                            in_tok,
                            out_tok,
                        );
                        let out = openai::convert_response(&up, &request_model);
                        (StatusCode::OK, axum::Json(out)).into_response()
                    }
                    Err(_) => oai_err_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("上游响应非法: {}", truncate(&text, 200)),
                        "upstream_error",
                    ),
                }
            }
        }
        Ok(resp) => {
            // 上游错误 → OpenAI 错误形状
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let mapped = map_error_status(status.as_u16(), &text);
            let ms = started.elapsed().as_millis() as u64;
            let msg = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(serde_json::Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| format!("上游错误 HTTP {status}: {}", truncate(&text, 200)));
            tracing::warn!("POST /v1/chat/completions model={} {} ({}ms): {}", oai.model, mapped.as_u16(), ms, msg);
            state.push_request("/v1/chat/completions", &oai.model, mapped.as_u16(), ms, oai.stream, msg.clone());
            oai_err_response(mapped, &msg, "upstream_error")
        }
        Err(e) => {
            let ms = started.elapsed().as_millis() as u64;
            tracing::warn!("POST /v1/chat/completions model={} 502 ({}ms): {e}", oai.model, ms);
            state.push_request("/v1/chat/completions", &oai.model, 502, ms, oai.stream, e.clone());
            oai_err_response(
                StatusCode::BAD_GATEWAY,
                &format!("上游请求失败: {e}"),
                "bad_gateway",
            )
        }
    }
}

/// /v1/responses：OpenAI Responses API → Anthropic 上游（含流式转换）
async fn responses(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let started = std::time::Instant::now();
    if !check_auth(&state, req.headers()) {
        state.push_request("/v1/responses", "", 401, started.elapsed().as_millis() as u64, false, "无效的本地密钥".into());
        return oai_err_response(StatusCode::UNAUTHORIZED, "无效的本地密钥", "invalid_api_key");
    }
    let body = match read_body_limited(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let mut rr: openai::ResponsesRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            state.push_request("/v1/responses", "", 400, started.elapsed().as_millis() as u64, false, format!("请求体非法: {e}"));
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("请求体非法: {e}"),
                "invalid_request",
            );
        }
    };
    rr.model = state.resolve_model(&rr.model);
    if let Err(resp) = ensure_credits(&state).await {
        state.push_request("/v1/responses", &rr.model, resp.status().as_u16(), started.elapsed().as_millis() as u64, rr.stream, "积分不足或触发护栏".into());
        return resp;
    }
    let anthropic_body = match openai::convert_responses_request(&rr) {
        Ok(v) => v.to_string().into_bytes(),
        Err(e) => {
            state.push_request("/v1/responses", &rr.model, 400, started.elapsed().as_millis() as u64, rr.stream, format!("协议转换失败: {e}"));
            return oai_err_response(
                StatusCode::BAD_REQUEST,
                &format!("协议转换失败: {e}"),
                "invalid_request",
            );
        }
    };
    let _slot = match state.account.acquire().await {
        Ok(p) => p,
        Err(e) => {
            state.push_request("/v1/responses", &rr.model, 503, started.elapsed().as_millis() as u64, rr.stream, format!("闸门: {e}"));
            return oai_err_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("闸门: {e}"),
                "server_busy",
            );
        }
    };

    match send_with_auth_retry(&state, &anthropic_body).await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            let request_model = rr.model.clone();
            let ms = started.elapsed().as_millis() as u64;
            tracing::info!("POST /v1/responses model={} stream={} 200 ({}ms)", request_model, rr.stream, ms);
            state.push_request("/v1/responses", &request_model, 200, ms, rr.stream, String::new());
            if rr.stream {
                stream_responses_response(state, resp, request_model).await
            } else {
                let text = resp.text().await.unwrap_or_default();
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(up) => {
                        let in_tok = up
                            .get("usage")
                            .and_then(|u| u.get("input_tokens"))
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(0);
                        let out_tok = up
                            .get("usage")
                            .and_then(|u| u.get("output_tokens"))
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(0);
                        usage::spawn_credit_backfill(
                            &state,
                            "/v1/responses".into(),
                            request_model.clone(),
                            in_tok,
                            out_tok,
                        );
                        let out = openai::convert_responses_output(&up, &request_model);
                        (StatusCode::OK, axum::Json(out)).into_response()
                    }
                    Err(_) => oai_err_response(
                        StatusCode::BAD_GATEWAY,
                        &format!("上游响应非法: {}", truncate(&text, 200)),
                        "upstream_error",
                    ),
                }
            }
        }
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let mapped = map_error_status(status.as_u16(), &text);
            let ms = started.elapsed().as_millis() as u64;
            let msg = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(serde_json::Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| format!("上游错误 HTTP {status}: {}", truncate(&text, 200)));
            tracing::warn!("POST /v1/responses model={} {} ({}ms): {}", rr.model, mapped.as_u16(), ms, msg);
            state.push_request("/v1/responses", &rr.model, mapped.as_u16(), ms, rr.stream, msg.clone());
            oai_err_response(mapped, &msg, "upstream_error")
        }
        Err(e) => {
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

async fn stream_responses_response(
    state: Arc<AppState>,
    resp: reqwest::Response,
    model: String,
) -> Response {
    use bytes::Bytes;
    use futures_util::StreamExt;

    let mut upstream = resp.bytes_stream();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let model_for_log = model.clone();

    tokio::spawn(async move {
        let mut trans = openai::ResponsesSseTranslator::new(model);
        let mut buf = String::new();
        while let Some(chunk) = upstream.next().await {
            let Ok(bytes) = chunk else {
                break;
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            let normalized = buf.replace("\r\n", "\n");
            if normalized.len() != buf.len() {
                buf = normalized;
            }
            while let Some(pos) = buf.find("\n\n") {
                let frame: String = buf.drain(..pos + 2).collect();
                let mut event = "message";
                let mut data_lines: Vec<&str> = Vec::new();
                for line in frame.lines() {
                    if let Some(e) = line.strip_prefix("event:") {
                        event = e.trim();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.trim_start());
                    }
                }
                if data_lines.is_empty() {
                    continue;
                }
                let data_str = data_lines.join("\n");
                for out_frame in trans.on_event(event, &data_str) {
                    let bytes = Bytes::from(format!("{out_frame}\n\n"));
                    if tx.send(Ok(bytes)).await.is_err() {
                        return;
                    }
                }
            }
        }
        let (in_tok, out_tok) = trans.usage();
        usage::spawn_credit_backfill(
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

// ---------- 上游发送（401 → 重读并重试一次） ----------

async fn read_body_limited(req: Request) -> Result<axum::body::Bytes, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, &format!("读取请求体失败: {e}")))?;
    // 容错：剥掉 UTF-8 BOM（某些 Windows 客户端/工具会带上）
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Ok(bytes.slice(3..))
    } else {
        Ok(bytes)
    }
}

/// 构造上游请求（桌面端模型网关，Anthropic 协议）
async fn send_upstream(
    state: &AppState,
    access_token: &str,
    body: &[u8],
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = state
        .http
        .post(config::MESSAGES_URL)
        .bearer_auth(access_token)
        .header(header::USER_AGENT, config::USER_AGENT)
        .header("x-mavis-session-id", Uuid::new_v4().to_string())
        // 东八区 +8 = 28800 秒；按本机时区动态计算（JS getTimezoneOffset 的相反数）
        .header(
            "x-mavis-timezone-offset",
            chrono::Local::now().offset().local_minus_utc().to_string(),
        )
        .header("x-mavis-turn-phase", "initial")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec());
    if let Some(agent_id) = state.agent_id.read().await.clone() {
        req = req.header("x-mavis-agent-id", agent_id);
    }
    req.send().await
}

/// 发送上游请求；401 时刷新令牌并重试一次（未向客户端输出任何字节，安全）
async fn send_with_auth_retry(
    state: &Arc<AppState>,
    body: &[u8],
) -> Result<reqwest::Response, String> {
    for attempt in 0..2u8 {
        let token = state
            .account
            .auth
            .access_token()
            .await
            .map_err(|e| format!("获取令牌失败: {e:#}"))?;
        let resp = send_upstream(state, &token, body)
            .await
            .map_err(|e| e.to_string())?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
            if state.account.auth.sync_from_file().await {
                tracing::info!("上游 401，检测到桌面端凭据已更新，重试一次");
                continue;
            }
            tracing::warn!("上游 401（请保持 MiniMax Code 桌面端登录），原样返回 401");
        }
        return Ok(resp);
    }
    unreachable!("循环内必然返回")
}

// ---------- 响应转发 ----------

/// 上游 200 响应 → 客户端响应（Anthropic SSE 原样转发）
async fn forward_response(resp: reqwest::Response) -> Response {
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|e| {
            err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("流构建失败: {e}"),
            )
        })
}

/// 上游 200 → OpenAI 流式响应（SSE 事件转换）
async fn stream_openai_response(
    state: Arc<AppState>,
    resp: reqwest::Response,
    request_model: String,
) -> Response {
    let model = request_model.clone();
    let state2 = state.clone();
    // 上游字节流 → SSE 事件行缓冲 → Sse2OpenAi 转换 → OpenAI chunk 字节流
    let stream = futures_util::stream::unfold(
        (resp.bytes_stream(), String::new(), openai::Sse2OpenAi::new(&model), false),
        move |(mut upstream, mut buf, mut conv, mut done)| async move {
            if done {
                return None;
            }
            loop {
                use futures_util::StreamExt;
                // 先消费已缓冲的完整 SSE 事件
                while let Some(pos) = buf.find("\n\n") {
                    let block: String = buf.drain(..pos + 2).collect();
                    let mut ev = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(v) = line.strip_prefix("event:") {
                            ev = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("data:") {
                            data = v.trim().to_string();
                        }
                    }
                    if ev.is_empty() && data.is_empty() {
                        continue;
                    }
                    let parsed: serde_json::Value = serde_json::from_str(&data)
                        .unwrap_or(serde_json::json!({}));
                    let chunks = conv.feed(&ev, &parsed);
                    if !chunks.is_empty() {
                        let mut payload = chunks.join("\n\n");
                        payload.push_str("\n\n");
                        let finished = ev == "message_stop" || ev == "error";
                        if finished {
                            done = true;
                        }
                        return Some((
                            Ok::<axum::body::Bytes, std::io::Error>(
                                axum::body::Bytes::from(payload)
                            ),
                            (upstream, buf, conv, done),
                        ));
                    }
                }
                // 缓冲不足：读更多上游字节
                match upstream.next().await {
                    Some(Ok(bytes)) => {
                        // 上游可能用 \r\n 行尾，统一归一化保证事件分隔符 \n\n 可匹配
                        buf.push_str(&String::from_utf8_lossy(&bytes).replace("\r\n", "\n"));
                    }
                    Some(Err(e)) => {
                        tracing::warn!("上游流错误: {e}");
                        let payload = format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            openai::error_body("上游连接中断", "upstream_error")
                        );
                        return Some((
                            Ok(axum::body::Bytes::from(payload)),
                            (upstream, buf, conv, true),
                        ));
                    }
                    None => {
                        // 上游结束但没等到 message_stop：补 [DONE]
                        let payload = "data: [DONE]\n\n".to_string();
                        return Some((
                            Ok(axum::body::Bytes::from(payload)),
                            (upstream, buf, conv, true),
                        ));
                    }
                }
            }
        },
    );
    // 记录一次流式对账（tokens 在转换器内才知道，这里只记余额）
    usage::spawn_credit_backfill(&state2, "/v1/chat/completions".into(), model, 0, 0);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header("cache-control", "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|e| {
            oai_err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("流构建失败: {e}"),
                "internal",
            )
        })
}

/// 上游错误 → 本地 HTTP 状态（只映射不重试，429 语义直传客户端）
fn map_error_status(http_status: u16, body: &str) -> StatusCode {
    // 优先看业务错误码（上游 JSON body 里的 code 字段）
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        return match code {
            50110 => StatusCode::PAYMENT_REQUIRED, // 积分余额不足
            42212 | 50111 | 50150 => StatusCode::TOO_MANY_REQUESTS, // 额度达限/限流
            50151 => StatusCode::SERVICE_UNAVAILABLE,               // 集群过载
            _ => map_http(http_status),
        };
    }
    map_http(http_status)
}

fn map_http(http_status: u16) -> StatusCode {
    match http_status {
        401 | 403 => StatusCode::UNAUTHORIZED,
        408 => StatusCode::REQUEST_TIMEOUT,
        429 => StatusCode::TOO_MANY_REQUESTS,
        s if s >= 500 => StatusCode::BAD_GATEWAY,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}...", &s[..n])
    }
}
