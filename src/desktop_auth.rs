// desktop_auth.rs - 只读读取桌面端 auth.json（绝不修改桌面端凭据文件，绝不主动刷新）
//
// - auth.json 是明文 JSON：records.{key} 内含 accessToken/refreshToken/expiresAtMs/generation
// - 本程序只做被动读取与同步，令牌刷新完全由 MiniMax Code 桌面端自身负责
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config;

#[derive(Debug, Clone)]
pub struct DesktopCredentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub generation: u64,
    pub login_epoch: String,
    pub client_id: String,
    /// 在 records 对象中的 key（写回时定位用）
    pub record_key: String,
}

impl DesktopCredentials {
    pub fn remaining_secs(&self) -> i64 {
        let now = chrono::Utc::now().timestamp_millis();
        (self.expires_at_ms - now) / 1000
    }
    pub fn expired(&self) -> bool {
        self.remaining_secs() <= 0
    }
}

/// 从 auth.json 读取凭据：过滤 clientId=mcode-public，取 expiresAtMs 最大的记录
pub fn load_from(path: &Path) -> Result<DesktopCredentials> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取 auth.json 失败: {}", path.display()))?;
    let root: Value = serde_json::from_str(&raw).context("auth.json 不是合法 JSON")?;
    let records = root
        .get("records")
        .and_then(Value::as_object)
        .context("auth.json 缺少 records 对象")?;

    let mut best: Option<DesktopCredentials> = None;
    for (key, rec) in records {
        let client_id = rec.get("clientId").and_then(Value::as_str).unwrap_or("");
        if client_id != config::CLIENT_ID {
            continue;
        }
        let access_token = rec
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if access_token.is_empty() {
            continue;
        }
        let cred = DesktopCredentials {
            access_token,
            refresh_token: rec
                .get("refreshToken")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            expires_at_ms: rec.get("expiresAtMs").and_then(Value::as_i64).unwrap_or(0),
            generation: rec.get("generation").and_then(Value::as_u64).unwrap_or(0),
            login_epoch: rec
                .get("loginEpoch")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            client_id: client_id.to_string(),
            record_key: key.clone(),
        };
        if best.as_ref().map(|b| cred.expires_at_ms > b.expires_at_ms).unwrap_or(true) {
            best = Some(cred);
        }
    }
    best.with_context(|| format!("auth.json 中无 clientId={} 的有效记录", config::CLIENT_ID))
}

pub fn load() -> Result<DesktopCredentials> {
    load_from(&config::auth_json_path())
}

/// 账号句柄（只读同步桌面端 auth.json）
#[derive(Debug)]
pub struct AuthHandle {
    path: PathBuf,
    cred: Mutex<DesktopCredentials>,
}

impl AuthHandle {
    pub fn new(path: PathBuf, cred: DesktopCredentials) -> Self {
        Self {
            path,
            cred: Mutex::new(cred),
        }
    }

    pub fn from_load() -> Result<Arc<Self>> {
        let cred = load()?;
        Ok(Arc::new(Self::new(config::auth_json_path(), cred)))
    }

    /// 取当前有效 access_token；若内存中已过期则被动重读 auth.json（绝不主动请求上游刷新）
    pub async fn access_token(&self) -> Result<String> {
        let mut guard = self.cred.lock().await;
        if !guard.expired() {
            return Ok(guard.access_token.clone());
        }
        if let Ok(file_cred) = load_from(&self.path) {
            if !file_cred.expired() {
                *guard = file_cred;
                return Ok(guard.access_token.clone());
            }
        }
        bail!("桌面端令牌已过期，请在 MiniMax Code 桌面端保持登录或重新登录")
    }

    pub async fn snapshot(&self) -> DesktopCredentials {
        self.cred.lock().await.clone()
    }

    /// 被动同步桌面端 auth.json：若文件中有更新的凭据则采用，绝不主动请求上游刷新
    pub async fn sync_from_file(&self) -> bool {
        if let Ok(file_cred) = load_from(&self.path) {
            let mut guard = self.cred.lock().await;
            if file_cred.generation > guard.generation
                || file_cred.expires_at_ms > guard.expires_at_ms
            {
                *guard = file_cred;
                return true;
            }
        }
        false
    }
}
