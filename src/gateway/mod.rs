// gateway/mod.rs - 本地 HTTP 网关层（AppState、ServerHandle 与路由装配）
pub mod auth;
pub mod handlers;
pub mod streaming;

use std::sync::Arc;

use axum::routing::{get, post};
use axum::Router;

use crate::config;
use crate::domain::credits::CreditSnapshot;
use crate::telemetry::UsageLogger;
use crate::upstream::{billing, Account, RiskGuard};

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
    /// 桌面端升级漂移与运行时风控熔断守卫（与 GUI 共享）
    pub risk_guard: Arc<RiskGuard>,
    /// 本地访问密钥（空 = 不校验）；GUI 可实时修改
    pub local_key: Arc<std::sync::RwLock<Option<String>>>,
    /// 积分护栏缓存（Instant, snapshot），TTL 60s
    pub credits_cache: tokio::sync::Mutex<Option<(std::time::Instant, CreditSnapshot)>>,
    /// 上一次异步积分对账时刻（用于 30s 冷却去重）
    last_backfill: std::sync::Mutex<Option<std::time::Instant>>,
    /// OP 积分下限（0 = 护栏关闭）；GUI 可实时修改
    pub min_credits: Arc<std::sync::RwLock<f64>>,
    /// 默认模型（缺省或强制覆盖时使用）；GUI 可实时修改
    pub default_model: Arc<std::sync::RwLock<String>>,
    /// 是否强制使用 default_model 覆盖客户端请求的模型
    pub force_model: Arc<std::sync::RwLock<bool>>,
    /// 最近通过反代的请求记录（仅内存保留）
    pub recent_requests: Arc<std::sync::Mutex<std::collections::VecDeque<RequestLogEntry>>>,
    pub usage: Option<UsageLogger>,
}

impl AppState {
    pub fn new(
        account: Arc<Account>,
        http: reqwest::Client,
        risk_guard: Arc<RiskGuard>,
    ) -> Self {
        Self {
            account,
            http,
            risk_guard,
            local_key: Arc::new(std::sync::RwLock::new(None)),
            credits_cache: tokio::sync::Mutex::new(None),
            last_backfill: std::sync::Mutex::new(None),
            min_credits: Arc::new(std::sync::RwLock::new(0.0)),
            default_model: Arc::new(std::sync::RwLock::new(config::DEFAULT_MODEL.to_string())),
            force_model: Arc::new(std::sync::RwLock::new(false)),
            recent_requests: Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::with_capacity(200),
            )),
            usage: UsageLogger::start(),
        }
    }

    pub fn try_acquire_backfill_slot(&self, cooldown: std::time::Duration) -> bool {
        let Ok(mut guard) = self.last_backfill.lock() else {
            return false;
        };
        let now = std::time::Instant::now();
        if let Some(prev) = *guard {
            if now.duration_since(prev) < cooldown {
                return false;
            }
        }
        *guard = Some(now);
        true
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

    /// 启动自检：验证凭据可用并预热积分缓存
    pub async fn bootstrap(&self) -> anyhow::Result<CreditSnapshot> {
        let token = self.account.auth.access_token().await?;
        let snap = billing::membership_info(&self.http, &token).await?;
        *self.credits_cache.lock().await = Some((std::time::Instant::now(), snap.clone()));
        Ok(snap)
    }
}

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
        .route("/health", get(handlers::health))
        .route("/v1/models", get(handlers::models))
        .route("/v1/messages", post(handlers::messages))
        .route("/v1/chat/completions", post(handlers::chat_completions))
        .route("/v1/responses", post(handlers::responses))
        .with_state(state)
}
