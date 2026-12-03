// minimax-relay - MiniMax 桌面端本地中转（标准分层架构）
//
// 模块分层（单向依赖）：
//   config/     路径、协议基线常量、config.json 与桌面端 config.yaml 读取
//   domain/     纯领域模型（积分、额度、签到、桌面端漂移与风控熔断状态）
//   desktop/    MiniMax Code 桌面端只读适配层（auth.json / app.asar / 版本漂移探针）
//   protocol/   协议翻译层（Anthropic / OpenAI Chat / OpenAI Responses / SSE 帧解析）
//   upstream/   上游通信与风控层（并发节流 / 风控守卫 / 错误码映射 / 请求头构造 / 账单）
//   telemetry/  异步 JSONL 用量落盘、今日汇总与积分对账
//   gateway/    本地 HTTP 网关层（Axum 路由、鉴权、风控闸门、流式转发）
//   ui/         桌面端表现层（eframe/egui 窗口、系统托盘、后台状态与升级巡检）
mod config;
mod desktop;
mod domain;
mod gateway;
mod protocol;
mod telemetry;
mod ui;
mod upstream;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::domain::risk::DriftLevel;

#[derive(Parser)]
#[command(
    name = "minimax-relay",
    about = "MiniMax 桌面端本地中转（GUI + 网关）",
    override_usage = "minimax-relay.exe [--tray] [serve|status]（无子命令 = 桌面窗口）"
)]
struct Cli {
    /// 启动后隐藏到系统托盘（GUI 模式）
    #[arg(long)]
    tray: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 显示桌面端版本/风控巡检结果、凭据状态、积分与签到信息
    Status,
    /// 仅启动本地网关：/v1/messages Anthropic 透传 + OpenAI 兼容
    Serve {
        /// 监听地址（默认 127.0.0.1）
        #[arg(long, default_value = None)]
        bind: Option<String>,
        /// 监听端口（默认 8399）
        #[arg(long, default_value = None)]
        port: Option<u16>,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        None => {
            if let Err(e) = ui::run(cli.tray) {
                eprintln!("启动失败: {e:#}");
                std::process::exit(1);
            }
        }
        Some(cmd) => {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("创建 tokio 运行时失败: {e}");
                    std::process::exit(1);
                }
            };
            if let Err(e) = rt.block_on(run_cli(cmd)) {
                eprintln!("\n错误: {e:#}");
                eprintln!("\n按回车键退出...");
                let mut buf = String::new();
                let _ = std::io::stdin().read_line(&mut buf);
                std::process::exit(1);
            }
        }
    }
}

async fn run_cli(cmd: Cmd) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match cmd {
        Cmd::Status => cmd_status().await,
        Cmd::Serve { bind, port } => cmd_serve(bind, port).await,
    }
}

async fn cmd_status() -> Result<()> {
    let cfg = config::AppConfig::load();
    let probe = desktop::probe_desktop(cfg.effective_baseline_version());
    println!("桌面端巡检:");
    if let Some(dir) = desktop::probe::detect_install_dir() {
        println!("  安装目录    = {}", dir.display());
    }
    println!(
        "  安装版本    = {}（已验证基线 {}）",
        probe.installed_version.as_deref().unwrap_or("未检测到"),
        probe.baseline_version
    );
    let level_text = match probe.level {
        DriftLevel::Safe => "Safe（与基线一致）",
        DriftLevel::VersionChanged => "VersionChanged（版本已升级，关键协议头暂未漂移）",
        DriftLevel::RiskDrift => "RiskDrift（检测到协议/风控漂移！）",
    };
    println!("  检测结果    = {level_text}");
    if let Some(ua) = &probe.detected_user_agent {
        println!("  托管 UA     = {ua}");
    }
    if let Some(url) = &probe.detected_base_url {
        println!("  网关地址    = {url}");
    }
    if !probe.detected_headers.is_empty() {
        println!("  X-Mavis 头  = {}", probe.detected_headers.join(", "));
    }
    for d in &probe.drift_items {
        println!("  [漂移] {d}");
    }
    for w in &probe.warnings {
        println!("  [提示] {w}");
    }

    let auth = desktop::AuthHandle::from_load().context("加载桌面端凭据失败")?;
    let snap = auth.snapshot().await;
    let remaining_min = snap.remaining_secs() / 60;

    println!("凭据: {}", config::auth_json_path().display());
    println!(
        "  clientId    = {}  scopes={} audience={}",
        snap.client_id,
        config::SCOPE,
        config::AUDIENCE
    );
    println!("  generation  = {}", snap.generation);
    println!(
        "  access_token= {}（剩余 {} 分钟）",
        config::truncate_str(&snap.access_token, 10),
        remaining_min
    );
    if snap.expired() {
        println!("  ⚠ 令牌已过期，请在 MiniMax Code 桌面端保持登录或重新登录");
    }

    let http = config::http_client();
    let token = auth.access_token().await.context("获取有效令牌失败")?;

    let credits = upstream::billing::membership_info(&http, &token)
        .await
        .context("查询积分失败")?;
    println!("积分 (OP credits):");
    println!("  总计     = {:.3}", credits.op_total);
    println!("  免费     = {:.3}", credits.op_free);
    println!("  购买     = {:.3}", credits.op_purchased);
    println!("Token Plan 余量 = {:.2}", credits.tp_remains);
    if let Some(cp) = &credits.coding_plan {
        println!(
            "5小时额度 = {:.0}% 剩余（{} 分钟后重置）· 周额度 = {:.0}% 剩余",
            cp.interval_remaining_percent,
            cp.interval_remains_ms / 60_000,
            cp.weekly_remaining_percent
        );
    }

    let signin = upstream::billing::signin_status(&http, &token).await;
    println!("签到:");
    println!("  今日已签 = {}", signin.signed_today);
    if let (Some(d), Some(l)) = (signin.cycle_day, signin.cycle_len) {
        println!("  周期     = 第 {d}/{l} 天");
    }
    Ok(())
}

async fn cmd_serve(bind: Option<String>, port: Option<u16>) -> Result<()> {
    let cfg = config::AppConfig::load();
    let bind = bind.filter(|b| !b.trim().is_empty()).unwrap_or_else(|| {
        if cfg.bind.trim().is_empty() {
            config::DEFAULT_BIND.to_string()
        } else {
            cfg.bind.clone()
        }
    });
    let port = port.unwrap_or(cfg.port);

    let baseline = cfg.effective_baseline_version().to_string();
    let initial_probe = desktop::probe_desktop(&baseline);
    let risk_guard = Arc::new(upstream::RiskGuard::new(
        initial_probe.clone(),
        cfg.block_on_risk_drift,
        cfg.strict_version_guard,
    ));

    let account = Arc::new(
        upstream::Account::from_load_with(
            cfg.max_concurrent.clamp(1, 4),
            cfg.min_interval_ms.min(10_000),
        )
        .context("加载桌面端凭据失败")?,
    );
    let local_key = std::env::var("MINIMAX_RELAY_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| {
            let k = cfg.local_key.trim();
            if k.is_empty() {
                None
            } else {
                Some(k.to_string())
            }
        });
    let min_credits = std::env::var("MINIMAX_RELAY_MIN_CREDITS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(cfg.min_credits)
        .max(0.0);

    let state = Arc::new(gateway::AppState::new(
        account.clone(),
        config::http_client(),
        risk_guard.clone(),
    ));
    state.set_local_key(local_key.clone());
    state.set_min_credits(min_credits);
    state.set_model_policy(cfg.default_model.clone(), cfg.force_model);

    // 后台任务 1：每 30s 被动同步桌面端 auth.json
    let auth_sync = account.auth.clone();
    let sync_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.tick().await;
        loop {
            interval.tick().await;
            auth_sync.sync_from_file().await;
        }
    });

    // 后台任务 2：每 60s 监控桌面端 app.asar / config.yaml / auth.json 升级与风控漂移
    let watch_guard = risk_guard.clone();
    let watch_baseline = baseline.clone();
    let probe_task = tokio::spawn(async move {
        let mut last_stamp = desktop::ProbeStamp::current();
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await;
        loop {
            interval.tick().await;
            let cur_stamp = desktop::ProbeStamp::current();
            if cur_stamp != last_stamp {
                last_stamp = cur_stamp;
                let b = watch_baseline.clone();
                if let Ok(report) =
                    tokio::task::spawn_blocking(move || desktop::probe_desktop(&b)).await
                {
                    match report.level {
                        DriftLevel::Safe => tracing::info!(
                            "桌面端文件变化巡检正常: v{}",
                            report.installed_version.as_deref().unwrap_or("unknown")
                        ),
                        DriftLevel::VersionChanged => tracing::warn!(
                            "检测到 MiniMax 桌面端升级: {} -> {}（暂未发现协议漂移）",
                            report.baseline_version,
                            report.installed_version.as_deref().unwrap_or("unknown")
                        ),
                        DriftLevel::RiskDrift => tracing::error!(
                            "检测到 MiniMax 桌面端协议/风控漂移，已自动拦截转发: {}",
                            report.drift_items.join(" | ")
                        ),
                    }
                    watch_guard.update_probe(report);
                }
            }
        }
    });

    let snap = state.bootstrap().await.context("启动自检失败")?;
    let mut handle = gateway::start(state.clone(), &bind, port)
        .await
        .with_context(|| format!("绑定 {bind}:{port} 失败"))?;

    println!("minimax-relay 网关已启动");
    println!("  监听        = http://{}", handle.addr);
    println!(
        "  桌面端版本  = {}（基线 {} · {:?}）",
        initial_probe
            .installed_version
            .as_deref()
            .unwrap_or("未检测到"),
        initial_probe.baseline_version,
        initial_probe.level
    );
    if let Some(reason) = risk_guard.snapshot().block_reason {
        println!("  ⚠ 风控暂停  = {reason}");
    }
    println!(
        "  本地密钥    = {}",
        if local_key.is_some() {
            "已启用"
        } else {
            "未启用（仅监听本机回环时可留空）"
        }
    );
    println!("  OP 积分     = {:.3}", snap.op_total);
    if let Some(cp) = &snap.coding_plan {
        println!(
            "  5小时额度   = {:.0}% 剩余（{} 分钟后重置）· 周额度 = {:.0}% 剩余",
            cp.interval_remaining_percent,
            cp.interval_remains_ms / 60_000,
            cp.weekly_remaining_percent
        );
    } else {
        println!("  Token Plan  = {:.2}", snap.tp_remains);
    }
    println!("  端点        = POST /v1/messages | POST /v1/chat/completions | POST /v1/responses | GET /v1/models | GET /health");
    if min_credits > 0.0 {
        println!("  积分护栏    = OP 积分下限 {:.3}", min_credits);
    }
    println!("  用量记录    = {}", config::usage_dir().display());
    println!("  Ctrl+C 退出");

    let _ = tokio::signal::ctrl_c().await;
    println!("\n正在退出...");
    sync_task.abort();
    probe_task.abort();
    handle.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(())
}
