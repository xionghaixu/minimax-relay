// minimax-relay - MiniMax 桌面端本地中转
//
// 默认（无参数 / 双击）启动桌面窗口 + 系统托盘。
// 子命令保留命令行用法：
//   status        显示桌面端凭据状态 + 积分 + 签到
//   serve         仅启动本地网关（127.0.0.1:8399，Anthropic 透传 + OpenAI 兼容）
mod account;
mod config;
mod credits;
mod desktop_auth;
mod gui;
mod openai;
mod server;
mod usage;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "minimax-relay",
    about = "MiniMax 桌面端本地中转（GUI + 网关）",
    override_usage = "minimax-relay.exe [--tray] [serve|status|refresh-token]（无子命令 = 桌面窗口）"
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
    /// 显示凭据状态、积分、签到信息
    Status,
    /// 仅启动本地网关：/v1/messages Anthropic 透传 + SSE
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
        // 无子命令（双击启动）→ GUI 桌面窗口
        None => {
            if let Err(e) = gui::run(cli.tray) {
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
    let auth = desktop_auth::AuthHandle::from_load().context("加载桌面端凭据失败")?;
    let snap = auth.snapshot().await;
    let remaining_min = snap.remaining_secs() / 60;

    println!("凭据: {}", config::auth_json_path().display());
    println!(
        "  clientId    = {}  scopes={} audience={}",
        snap.client_id, config::SCOPE, config::AUDIENCE
    );
    println!("  generation  = {}", snap.generation);
    println!(
        "  access_token= {}...（剩余 {} 分钟）",
        &snap.access_token[..snap.access_token.len().min(10)],
        remaining_min
    );
    if snap.expired() {
        println!("  ⚠ 令牌已过期，将自动刷新或运行 refresh-token");
    }

    let http = config::http_client();
    let token = auth.access_token().await.context("获取有效令牌失败")?;

    let credits = credits::membership_info(&http, &token)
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

    let signin = credits::signin_status(&http, &token).await;
    println!("签到:");
    println!("  今日已签 = {}", signin.signed_today);
    if let (Some(d), Some(l)) = (signin.cycle_day, signin.cycle_len) {
        println!("  周期     = 第 {d}/{l} 天");
    }
    Ok(())
}

async fn cmd_serve(bind: Option<String>, port: Option<u16>) -> Result<()> {
    let bind = bind.unwrap_or_else(|| config::DEFAULT_BIND.to_string());
    let port = port.unwrap_or(config::DEFAULT_PORT);

    let account = Arc::new(
        account::Account::from_load_with(
            config::DEFAULT_MAX_CONCURRENT,
            config::DEFAULT_MIN_INTERVAL_MS,
        )
        .context("加载桌面端凭据失败")?,
    );
    let local_key = std::env::var("MINIMAX_RELAY_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty());
    let min_credits = std::env::var("MINIMAX_RELAY_MIN_CREDITS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);

    let cfg = config::AppConfig::load();
    let state = Arc::new(server::AppState::new(account, config::http_client()));
    state.set_local_key(local_key.clone());
    state.set_min_credits(min_credits);
    state.set_model_policy(cfg.default_model, cfg.force_model);

    // 启动自检：凭据 + 积分 + agent_id 提取
    let snap = state.bootstrap().await.context("启动自检失败")?;
    let mut handle = server::start(state.clone(), &bind, port)
        .await
        .with_context(|| format!("绑定 {bind}:{port} 失败"))?;

    println!("minimax-relay 网关已启动");
    println!("  监听        = http://{}", handle.addr);
    println!(
        "  本地密钥    = {}",
        if local_key.is_some() {
            "已启用 (MINIMAX_RELAY_KEY)"
        } else {
            "未启用（仅监听 127.0.0.1）"
        }
    );
    println!("  OP 积分     = {:.3}", snap.op_total);
    println!("  Token Plan  = {:.2}", snap.tp_remains);
    if snap.agent_id.is_empty() {
        println!("  agent_id    = 未提取到（请求将不带 x-mavis-agent-id）");
    }
    println!("  端点        = POST /v1/messages | POST /v1/chat/completions | GET /v1/models | GET /health");
    if min_credits > 0.0 {
        println!("  积分护栏    = OP 积分下限 {:.3}", min_credits);
    }
    println!("  用量记录    = {}", config::usage_dir().display());
    println!("  Ctrl+C 退出");

    let _ = tokio::signal::ctrl_c().await;
    println!("\n正在退出...");
    handle.stop();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    Ok(())
}
