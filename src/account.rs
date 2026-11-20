// account.rs - 账号闸门：并发槽 + 最小请求间隔（风控核心约束）
//
// 风控约束：
// - 单账号并发槽（默认 1），拿不到就排队而不是硬冲
// - 最小请求间隔（默认 300ms），acquire 时统一执行 jitter 延迟
// - 模型请求零自动重试：429/50110/42212 等错误直接映射给客户端
#![allow(dead_code)] // M2 serve 接入后启用
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::config;
use crate::desktop_auth::AuthHandle;

pub struct Account {
    pub auth: Arc<AuthHandle>,
    slots: Arc<Semaphore>,
    last_request: Arc<Mutex<Instant>>,
    min_interval_ms: u64,
}

impl Account {
    pub fn new(auth: Arc<AuthHandle>, max_concurrent: usize, min_interval_ms: u64) -> Self {
        Self {
            auth,
            slots: Arc::new(Semaphore::new(max_concurrent.max(1))),
            last_request: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(3600))),
            min_interval_ms,
        }
    }

    pub fn from_load() -> anyhow::Result<Self> {
        Self::from_load_with(
            config::DEFAULT_MAX_CONCURRENT,
            config::DEFAULT_MIN_INTERVAL_MS,
        )
    }

    /// 按 GUI 配置构造（并发槽 + 最小间隔可自定义）
    pub fn from_load_with(max_concurrent: usize, min_interval_ms: u64) -> anyhow::Result<Self> {
        Ok(Self::new(
            AuthHandle::from_load()?,
            max_concurrent,
            min_interval_ms,
        ))
    }

    /// 获取请求许可：并发槽 + 距上次请求的最小间隔（含 150~600ms jitter）
    /// 调用方用完必须 drop permit（RAII 自动释放）。
    pub async fn acquire(&self) -> anyhow::Result<SlotPermit> {
        // acquire_owned：permit 绑定 Arc，生命周期 'static
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("并发闸门已关闭"))?;

        let mut last = self.last_request.lock().await;
        let elapsed = last.elapsed();
        let min_gap = Duration::from_millis(self.min_interval_ms);
        if elapsed < min_gap {
            // 基础间隔 + jitter（伪随机由系统时间熵提供，M1 不引入额外依赖）
            let jitter = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos() as u64)
                % 450
                + 150;
            tokio::time::sleep(min_gap - elapsed + Duration::from_millis(jitter)).await;
        }
        *last = Instant::now();
        drop(last);

        Ok(SlotPermit { _permit: permit })
    }
}

/// 请求许可：drop 时自动释放并发槽
pub struct SlotPermit {
    _permit: OwnedSemaphorePermit,
}
