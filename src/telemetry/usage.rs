// telemetry/usage.rs - 用量记录（jsonl）+ 冷却去重异步积分对账
//
// 记录文件：<程序目录>\usage\usage-YYYYMMDD.jsonl
// 行格式：{"ts":..., "endpoint":..., "model":..., "in":..., "out":..., "credits_after":..., "delta":...}
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::gateway::AppState;
use crate::upstream::billing;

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

    pub fn log(&self, rec: UsageRecord) {
        let _ = self.tx.send(rec);
    }
}

fn usage_dir() -> Option<PathBuf> {
    Some(crate::config::usage_dir())
}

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

/// 请求完成后记录用量，并在 30s 冷却窗口外低频触发一次轻量 OP 积分对账（仅查 get_membership_info）
pub fn spawn_credit_backfill(
    state: &Arc<AppState>,
    endpoint: String,
    model: String,
    in_tok: i64,
    out_tok: i64,
) {
    if !state.try_acquire_backfill_slot(Duration::from_secs(30)) {
        if let Some(logger) = &state.usage {
            logger.log(UsageRecord {
                endpoint,
                model,
                in_tok,
                out_tok,
                credits_after: None,
            });
        }
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        let mut credits_after = None;
        for attempt in 0..2 {
            let token = match state.account.auth.access_token().await {
                Ok(t) => t,
                Err(_) => break,
            };
            match billing::membership_info_only(&state.http, &token).await {
                Ok(mut snap) => {
                    let mut cache = state.credits_cache.lock().await;
                    if let Some((_, prev)) = &*cache {
                        snap.coding_plan = prev.coding_plan.clone();
                    }
                    credits_after = Some(snap.op_total);
                    *cache = Some((std::time::Instant::now(), snap));
                    break;
                }
                Err(_) if attempt == 0 => tokio::time::sleep(Duration::from_millis(1500)).await,
                Err(_) => break,
            }
        }
        if let Some(logger) = &state.usage {
            logger.log(UsageRecord {
                endpoint,
                model,
                in_tok,
                out_tok,
                credits_after,
            });
        }
    });
}
