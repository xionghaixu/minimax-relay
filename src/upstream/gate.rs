// upstream/gate.rs - 账号闸门：并发槽 + 最小请求间隔（风控核心约束）
//
// 风控约束：
// - 单账号并发槽（默认 2，可在设置中调整 1~4），拿不到就排队而不是硬冲
// - 最小请求间隔（默认 300ms），acquire 时统一执行 jitter 延迟
// - RAII SlotPermit 覆盖完整流式生命周期，流结束或断开时释放并刷新活跃时刻
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::desktop::AuthHandle;

pub struct Account {
    pub auth: Arc<AuthHandle>,
    slots: Arc<Semaphore>,
    pace_lock: Arc<Mutex<()>>,
    last_active: Arc<std::sync::Mutex<Instant>>,
    min_interval_ms: u64,
}

impl Account {
    pub fn new(auth: Arc<AuthHandle>, max_concurrent: usize, min_interval_ms: u64) -> Self {
        Self {
            auth,
            slots: Arc::new(Semaphore::new(max_concurrent.max(1))),
            pace_lock: Arc::new(Mutex::new(())),
            last_active: Arc::new(std::sync::Mutex::new(
                Instant::now() - Duration::from_secs(3600),
            )),
            min_interval_ms,
        }
    }

    /// 按配置构造（并发槽 + 最小间隔可自定义）
    pub fn from_load_with(max_concurrent: usize, min_interval_ms: u64) -> anyhow::Result<Self> {
        Ok(Self::new(
            AuthHandle::from_load()?,
            max_concurrent,
            min_interval_ms,
        ))
    }

    /// 获取请求许可：并发槽 + 距上次请求开始/结束的最小间隔（含 150~600ms jitter）
    /// 调用方（含流式响应体）用完必须 drop permit（RAII 自动释放并刷新完成时刻）。
    pub async fn acquire(&self) -> anyhow::Result<SlotPermit> {
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("并发闸门已关闭"))?;

        let _pace = self.pace_lock.lock().await;
        let elapsed = self
            .last_active
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_else(|_| Duration::from_secs(3600));
        let min_gap = Duration::from_millis(self.min_interval_ms);
        if elapsed < min_gap {
            let jitter = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos() as u64)
                % 450
                + 150;
            tokio::time::sleep(min_gap - elapsed + Duration::from_millis(jitter)).await;
        }
        if let Ok(mut t) = self.last_active.lock() {
            *t = Instant::now();
        }
        drop(_pace);

        Ok(SlotPermit {
            last_active: self.last_active.clone(),
            _permit: permit,
        })
    }
}

/// 请求许可：流或请求结束 drop 时自动刷新最后活跃时刻并释放并发槽
pub struct SlotPermit {
    last_active: Arc<std::sync::Mutex<Instant>>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for SlotPermit {
    fn drop(&mut self) {
        if let Ok(mut t) = self.last_active.lock() {
            *t = Instant::now();
        }
    }
}
