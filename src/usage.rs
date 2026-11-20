// usage.rs - 用量记录（jsonl）+ 请求后异步积分对账（单工作线程 + 去重 + 不阻塞响应；对账失败有界重试）
//
// 记录文件：<程序目录>\usage\usage-YYYYMMDD.jsonl
// 行格式：{"ts":..., "endpoint":..., "model":..., "in":..., "out":..., "credits_after":..., "delta":...}
// delta = 上次记录余额 - 本次余额（消耗为正；签到等场景可能为负）
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct UsageRecord {
    pub endpoint: String,
    pub model: String,
    pub in_tok: i64,
    pub out_tok: i64,
    pub credits_after: Option<f64>,
}

pub struct UsageLogger {
    tx: mpsc::UnboundedSender<UsageRecord>,
}

impl UsageLogger {
    /// 启动单工作线程；返回记录器。失败时返回 None（记录是非关键路径）
    pub fn start() -> Option<Self> {
        let dir = usage_dir()?;
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("创建用量目录失败 {dir:?}: {e}");
            return None;
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<UsageRecord>();
        let mut last_credits: Option<f64> = None;
        tokio::spawn(async move {
            while let Some(rec) = rx.recv().await {
                // 余额对账：消耗取上次记录 - 本次
                let delta = match (last_credits, rec.credits_after) {
                    (Some(prev), Some(after)) => {
                        Some(((prev - after) * 1000.0).round() / 1000.0)
                    }
                    _ => None,
                };
                if rec.credits_after.is_some() {
                    last_credits = rec.credits_after;
                }
                let line = serde_json::json!({
                    "ts": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    "endpoint": rec.endpoint,
                    "model": rec.model,
                    "in": rec.in_tok,
                    "out": rec.out_tok,
                    "credits_after": rec.credits_after,
                    "delta": delta,
                });
                let path = dir.join(format!(
                    "usage-{}.jsonl",
                    chrono::Local::now().format("%Y%m%d")
                ));
                use std::io::Write;
                let ok = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .and_then(|mut f| writeln!(f, "{line}"));
                if let Err(e) = ok {
                    tracing::warn!("写用量记录失败 {path:?}: {e}");
                }
            }
        });
        Some(Self { tx })
    }

    /// 入队一条记录（非阻塞；无 logger 时静默丢弃）
    pub fn log(&self, rec: UsageRecord) {
        let _ = self.tx.send(rec);
    }
}

fn usage_dir() -> Option<PathBuf> {
    Some(crate::config::usage_dir())
}

/// 今日用量汇总（GUI 展示）
#[derive(Debug, Clone, Default)]
pub struct UsageSummary {
    pub requests: u64,
    pub in_tok: i64,
    pub out_tok: i64,
    /// 今日累计消耗的 OP 积分（delta 求和）
    pub credits_used: f64,
}

/// 读取今日 jsonl 汇总；文件不存在时返回全 0
pub fn today_summary() -> UsageSummary {
    let Some(dir) = usage_dir() else {
        return UsageSummary::default();
    };
    let path = dir.join(format!(
        "usage-{}.jsonl",
        chrono::Local::now().format("%Y%m%d")
    ));
    let Ok(text) = std::fs::read_to_string(path) else {
        return UsageSummary::default();
    };
    let mut s = UsageSummary::default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        s.requests += 1;
        s.in_tok += v.get("in").and_then(serde_json::Value::as_i64).unwrap_or(0);
        s.out_tok += v.get("out").and_then(serde_json::Value::as_i64).unwrap_or(0);
        s.credits_used += v
            .get("delta")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
    }
    s
}

/// 请求完成后异步积分对账（500ms 延迟 + 有界重试 3 次；只读查询）
pub fn spawn_credit_backfill(
    state: &std::sync::Arc<crate::server::AppState>,
    endpoint: String,
    model: String,
    in_tok: i64,
    out_tok: i64,
) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        for _ in 0..3 {
            let token = match state.account.auth.access_token().await {
                Ok(t) => t,
                Err(_) => return,
            };
            match crate::credits::membership_info(&state.http, &token).await {
                Ok(snap) => {
                    // 顺带刷新积分护栏缓存
                    *state.credits_cache.lock().await = Some((
                        std::time::Instant::now(),
                        snap.clone(),
                    ));
                    if let Some(logger) = &state.usage {
                        logger.log(UsageRecord {
                            endpoint,
                            model,
                            in_tok,
                            out_tok,
                            credits_after: Some(snap.op_total),
                        });
                    }
                    return;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(1500)).await,
            }
        }
    });
}
