// gui.rs - 桌面窗口（eframe/egui）+ 系统托盘
//
// 原生窗口常驻 + 托盘图标；关闭窗口默认最小化到托盘。
// 保留控制台子系统：仅在“双击启动（控制台里只有本进程）”时隐藏控制台。
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::account::Account;
use crate::config::{self, AppConfig};
use crate::credits::{self, CreditSnapshot};
use crate::server;
use crate::usage::{self, UsageSummary};

const ACCENT: egui::Color32 = egui::Color32::from_rgb(14, 159, 110);
const TEXT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
const MUTED: egui::Color32 = egui::Color32::from_rgb(100, 116, 139);
const BORDER: egui::Color32 = egui::Color32::from_rgb(226, 232, 240);
const INPUT_BG: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);
const INPUT_BORDER: egui::Color32 = egui::Color32::from_rgb(203, 213, 225);
const BG: egui::Color32 = egui::Color32::from_rgb(245, 247, 249);
const CARD: egui::Color32 = egui::Color32::WHITE;
const OK_COLOR: egui::Color32 = egui::Color32::from_rgb(14, 159, 110);
const WARN_COLOR: egui::Color32 = egui::Color32::from_rgb(217, 119, 6);
const ERR_COLOR: egui::Color32 = egui::Color32::from_rgb(220, 38, 38);

// ---------- 日志环形缓冲 ----------

#[derive(Clone, Default)]
pub struct LogBuffer {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl LogBuffer {
    fn tail(&self, n: usize) -> Vec<String> {
        let q = match self.lines.lock() {
            Ok(q) => q,
            Err(_) => return Vec::new(),
        };
        let start = q.len().saturating_sub(n);
        q.iter().skip(start).cloned().collect()
    }

    fn clear(&self) {
        if let Ok(mut q) = self.lines.lock() {
            q.clear();
        }
    }
}

pub struct LogWriter {
    lines: Arc<Mutex<VecDeque<String>>>,
    pending: String,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            lines: self.lines.clone(),
            pending: String::new(),
        }
    }
}

fn append_log_file(line: &str) {
    let dir = config::logs_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!(
        "minimax-relay-{}.log",
        chrono::Local::now().format("%Y%m%d")
    ));
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let _ = writeln!(f, "{ts} {line}");
    }
}

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.push_str(&String::from_utf8_lossy(buf));
        while let Some(pos) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=pos).collect();
            let line = line.trim_end().to_string();
            if !line.is_empty() {
                append_log_file(&line);
                if let Ok(mut q) = self.lines.lock() {
                    q.push_back(line);
                    while q.len() > 1000 {
                        q.pop_front();
                    }
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.trim().is_empty() {
            let line = self.pending.trim_end().to_string();
            self.pending.clear();
            append_log_file(&line);
            if let Ok(mut q) = self.lines.lock() {
                q.push_back(line);
                while q.len() > 1000 {
                    q.pop_front();
                }
            }
        }
        Ok(())
    }
}

// ---------- 共享状态 ----------

#[derive(Clone, Default)]
struct StatusSnapshot {
    token_remaining_sec: i64,
    generation: u64,
    expired: bool,
    credits: Option<CreditSnapshot>,
    signin: Option<credits::SigninStatus>,
    credits_error: Option<String>,
    credits_at: Option<Instant>,
    usage_today: UsageSummary,
}

struct Shared {
    status: Mutex<StatusSnapshot>,
    account: Mutex<Option<Arc<Account>>>,
    http: reqwest::Client,
    auto_signin: std::sync::atomic::AtomicBool,
    auto_signin_time: Mutex<String>,
}

enum TrayMsg {
    Show,
    Menu(MenuId),
}

struct TrayHandles {
    show: MenuId,
    auto_start: MenuId,
    minimize: MenuId,
    quit: MenuId,
    auto_start_item: CheckMenuItem,
    minimize_item: CheckMenuItem,
}

enum Action {
    RetryGateway,
    SaveConfig,
    RefreshCredits,
    ReloadAuth,
    Copy(String),
    Quit,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Overview,
    Logs,
    Settings,
}

struct EditBuf {
    bind: String,
    port: u16,
    default_model: String,
    force_model: bool,
    local_key: String,
    min_credits: f64,
    max_concurrent: usize,
    min_interval_ms: u64,
    auto_start_on_boot: bool,
    minimize_to_tray_on_close: bool,
    start_minimized: bool,
    auto_signin: bool,
    auto_signin_time: String,
}

impl EditBuf {
    fn from_config(c: &AppConfig) -> Self {
        Self {
            bind: c.bind.clone(),
            port: c.port,
            default_model: c.default_model.clone(),
            force_model: c.force_model,
            local_key: c.local_key.clone(),
            min_credits: c.min_credits,
            max_concurrent: c.max_concurrent,
            min_interval_ms: c.min_interval_ms,
            auto_start_on_boot: c.auto_start_on_boot,
            minimize_to_tray_on_close: c.minimize_to_tray_on_close,
            start_minimized: c.start_minimized,
            auto_signin: c.auto_signin,
            auto_signin_time: c.auto_signin_time.clone(),
        }
    }
}

// ---------- 启动入口 ----------

pub fn run(start_in_tray: bool) -> anyhow::Result<()> {
    hide_console_if_own();

    let instance = single_instance::SingleInstance::new("minimax-relay-desktop-v1")
        .map_err(|e| anyhow::anyhow!("单实例检测失败: {e}"))?;
    if !instance.is_single() {
        message_box("MiniMax Relay", "程序已在运行中。\n请在系统托盘中查看。");
        return Ok(());
    }

    let config = AppConfig::load();
    let logs = LogBuffer::default();
    init_logging(&logs);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let rt_handle = rt.handle().clone();

    let start_hidden = start_in_tray || config.start_minimized;
    let icon = make_icon(128);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MiniMax Relay")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(Arc::new(icon))
            .with_visible(!start_hidden),
        ..Default::default()
    };

    tracing::info!(
        "MiniMax Relay 启动（配置 {}）",
        AppConfig::path().display()
    );

    eframe::run_native(
        "MiniMax Relay",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, rt_handle, config, logs, start_hidden)))),
    )
    .map_err(|e| anyhow::anyhow!("创建窗口失败: {e}"))?;

    drop(rt);
    Ok(())
}

fn init_logging(logs: &LogBuffer) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,eframe=warn,egui=warn,winit=warn")
    });
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_writer(logs.clone())
        .with_env_filter(filter)
        .try_init();
}

// ---------- App ----------

struct App {
    rt: tokio::runtime::Handle,
    config: AppConfig,
    edit: EditBuf,
    logs: LogBuffer,
    log_warn_only: bool,
    log_view_requests: bool,
    endpoint_protocol: u8, // 0=Anthropic, 1=OpenAI Chat, 2=OpenAI Responses
    shared: Arc<Shared>,
    auth_error: Option<String>,
    gateway_error: Option<String>,
    desktop_models: Vec<String>,
    state: Option<Arc<server::AppState>>,
    server: Option<server::ServerHandle>,
    starting: bool,
    start_rx: Option<
        tokio::sync::oneshot::Receiver<
            Result<(Arc<server::AppState>, server::ServerHandle), String>,
        >,
    >,
    status: StatusSnapshot,
    tab: Tab,
    toast: Option<(String, Instant)>,
    pending_copy: Option<String>,
    tray: Option<TrayIcon>,
    tray_ids: Option<TrayHandles>,
    tray_events: Arc<Mutex<Vec<TrayMsg>>>,
    allow_close: bool,
    quit_pending: bool,
    auto_started: bool,
    restart_at: Option<Instant>,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        rt: tokio::runtime::Handle,
        config: AppConfig,
        logs: LogBuffer,
        _start_hidden: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        install_style(&cc.egui_ctx);

        let http = config::http_client();
        let shared = Arc::new(Shared {
            status: Mutex::new(StatusSnapshot::default()),
            account: Mutex::new(None),
            http,
            auto_signin: std::sync::atomic::AtomicBool::new(config.auto_signin),
            auto_signin_time: Mutex::new(config.auto_signin_time.clone()),
        });

        let mut auth_error = None;
        match Account::from_load_with(config.max_concurrent, config.min_interval_ms) {
            Ok(a) => {
                if let Ok(mut g) = shared.account.lock() {
                    *g = Some(Arc::new(a));
                }
                tracing::info!("已读取桌面端凭据: {}", config::auth_json_path().display());
            }
            Err(e) => {
                auth_error = Some(format!("{e:#}"));
                tracing::warn!("读取桌面端凭据失败: {e:#}");
            }
        }

        // 已开启自启动时刷新注册表路径（程序移动后仍能正确拉起）
        if config.auto_start_on_boot {
            apply_auto_start(true);
        }

        let (tray, tray_ids) = match create_tray(&config) {
            Some((t, ids)) => {
                tracing::info!("系统托盘已创建");
                (Some(t), Some(ids))
            }
            None => {
                tracing::warn!("系统托盘创建失败（关闭窗口将直接退出）");
                (None, None)
            }
        };

        let tray_events = Arc::new(Mutex::new(Vec::new()));
        if tray.is_some() {
            spawn_tray_poller(tray_events.clone(), cc.egui_ctx.clone());
        }

        spawn_status_loop(rt.clone(), shared.clone());

        let (desktop_models, desktop_default) = config::load_desktop_models();
        let mut config = config;
        if !AppConfig::path().exists() {
            if let Some(m) = desktop_default {
                config.default_model = m;
            }
        }
        let edit = EditBuf::from_config(&config);
        Self {
            rt,
            config,
            edit,
            logs,
            log_warn_only: false,
            log_view_requests: true,
            endpoint_protocol: 0,
            shared,
            auth_error,
            gateway_error: None,
            desktop_models,
            state: None,
            server: None,
            starting: false,
            start_rx: None,
            status: StatusSnapshot::default(),
            tab: Tab::Overview,
            toast: None,
            pending_copy: None,
            tray,
            tray_ids,
            tray_events,
            allow_close: false,
            quit_pending: false,
            auto_started: false,
            restart_at: None,
        }
    }

    // ----- 网关生命周期 -----

    fn start_gateway(&mut self) {
        if self.starting || self.server.is_some() {
            return;
        }
        let account = self.shared.account.lock().ok().and_then(|g| g.clone());
        let Some(account) = account else {
            self.toast = Some((
                "桌面端凭据未就绪，请先登录 MiniMax Code 桌面端".into(),
                Instant::now(),
            ));
            return;
        };
        let cfg = self.config.clone();
        self.starting = true;
        self.gateway_error = None;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.start_rx = Some(rx);
        tracing::info!("正在启动网关 {}:{}", cfg.bind, cfg.port);

        self.rt.spawn(async move {
            let result = async {
                let state = Arc::new(server::AppState::new(account, config::http_client()));
                state.set_local_key(Some(cfg.local_key.clone()));
                state.set_min_credits(cfg.min_credits);
                state.set_model_policy(cfg.default_model.clone(), cfg.force_model);
                let handle = server::start(state.clone(), &cfg.bind, cfg.port)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                tracing::info!("网关已监听 http://{}", handle.addr);
                if let Err(e) = state.bootstrap().await {
                    tracing::warn!("启动自检失败（不影响服务）: {e:#}");
                } else {
                    tracing::info!("启动自检完成（凭据 / 积分 / agent_id）");
                }
                Ok::<_, String>((state, handle))
            }
            .await;
            let _ = tx.send(result);
        });
    }

    fn poll_gateway_start(&mut self) {
        let Some(rx) = self.start_rx.as_mut() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((state, handle))) => {
                self.state = Some(state);
                self.server = Some(handle);
                self.starting = false;
                self.gateway_error = None;
                self.start_rx = None;
                self.toast = Some(("网关已就绪".into(), Instant::now()));
            }
            Ok(Err(e)) => {
                self.starting = false;
                self.start_rx = None;
                self.gateway_error = Some(e.clone());
                tracing::warn!("启动网关失败: {e}");
                self.toast = Some((format!("启动失败: {e}"), Instant::now()));
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                self.starting = false;
                self.start_rx = None;
            }
        }
    }

    fn stop_gateway(&mut self) {
        if let Some(mut h) = self.server.take() {
            h.stop();
            self.state = None;
            tracing::info!("网关已停止");
            self.toast = Some(("网关已停止".into(), Instant::now()));
        }
        self.starting = false;
        self.start_rx = None;
    }

    fn restart_gateway(&mut self) {
        self.stop_gateway();
        self.restart_at = Some(Instant::now() + Duration::from_millis(400));
    }

    fn maybe_restart(&mut self) {
        if let Some(t) = self.restart_at {
            if Instant::now() >= t {
                self.restart_at = None;
                if self.server.is_none() && !self.starting {
                    self.start_gateway();
                }
            }
        }
    }

    fn maybe_auto_start(&mut self) {
        if self.auto_started {
            return;
        }
        self.auto_started = true;
        let has_account = self.shared.account.lock().map(|g| g.is_some()).unwrap_or(false);
        if has_account {
            self.start_gateway();
        }
    }

    // ----- 配置 / 凭据 / 额度 -----

    fn collect_config(&self) -> AppConfig {
        let mut c = self.config.clone();
        c.bind = if self.edit.bind.trim().is_empty() {
            config::DEFAULT_BIND.to_string()
        } else {
            self.edit.bind.trim().to_string()
        };
        c.port = self.edit.port;
        c.default_model = if self.edit.default_model.trim().is_empty() {
            config::DEFAULT_MODEL.to_string()
        } else {
            self.edit.default_model.trim().to_string()
        };
        c.force_model = self.edit.force_model;
        c.local_key = self.edit.local_key.trim().to_string();
        c.min_credits = self.edit.min_credits.max(0.0);
        c.max_concurrent = self.edit.max_concurrent.clamp(1, 4);
        c.min_interval_ms = self.edit.min_interval_ms.min(10_000);
        c.auto_start_on_boot = self.edit.auto_start_on_boot;
        c.minimize_to_tray_on_close = self.edit.minimize_to_tray_on_close;
        c.start_minimized = self.edit.start_minimized;
        c.auto_signin = self.edit.auto_signin;
        c.auto_signin_time = config::normalize_hhmm(&self.edit.auto_signin_time);
        c
    }

    fn save_config(&mut self) -> bool {
        let prev = self.config.clone();
        self.config = self.collect_config();
        self.edit.auto_signin_time = self.config.auto_signin_time.clone();
        let need_restart = prev.bind != self.config.bind
            || prev.port != self.config.port
            || prev.max_concurrent != self.config.max_concurrent
            || prev.min_interval_ms != self.config.min_interval_ms;

        if need_restart {
            if let Ok(a) = Account::from_load_with(self.config.max_concurrent, self.config.min_interval_ms) {
                if let Ok(mut g) = self.shared.account.lock() {
                    *g = Some(Arc::new(a));
                }
            }
        }

        match self.config.save() {
            Ok(_) => {
                if self.config.auto_start_on_boot != prev.auto_start_on_boot {
                    apply_auto_start(self.config.auto_start_on_boot);
                }
                self.shared.auto_signin.store(
                    self.config.auto_signin,
                    std::sync::atomic::Ordering::Relaxed,
                );
                if let Ok(mut t) = self.shared.auto_signin_time.lock() {
                    *t = self.config.auto_signin_time.clone();
                }
                self.sync_tray_checks();
                if self.config.auto_signin
                    && (!prev.auto_signin || prev.auto_signin_time != self.config.auto_signin_time)
                {
                    self.refresh_credits();
                }
                if let Some(st) = &self.state {
                    st.set_local_key(Some(self.config.local_key.clone()));
                    st.set_min_credits(self.config.min_credits);
                    st.set_model_policy(self.config.default_model.clone(), self.config.force_model);
                }
                tracing::info!("配置已保存: {}", AppConfig::path().display());
                if need_restart {
                    self.restart_gateway();
                    self.toast = Some(("配置已保存，正在重启网关".into(), Instant::now()));
                } else {
                    self.toast = Some(("配置已保存".into(), Instant::now()));
                }
                true
            }
            Err(e) => {
                tracing::warn!("保存配置失败: {e:#}");
                self.toast = Some((format!("保存配置失败: {e:#}"), Instant::now()));
                false
            }
        }
    }

    fn save_model_policy_live(&mut self) {
        self.config.default_model = if self.edit.default_model.trim().is_empty() {
            config::DEFAULT_MODEL.to_string()
        } else {
            self.edit.default_model.trim().to_string()
        };
        self.config.force_model = self.edit.force_model;
        if let Some(st) = &self.state {
            st.set_model_policy(self.config.default_model.clone(), self.config.force_model);
        }
        if let Err(e) = self.config.save() {
            tracing::warn!("保存模型配置失败: {e:#}");
        } else {
            self.toast = Some((
                format!("已切换默认模型: {}", self.config.default_model),
                Instant::now(),
            ));
        }
    }

    fn reload_auth(&mut self) {
        let (models, _) = config::load_desktop_models();
        self.desktop_models = models;
        match Account::from_load_with(self.config.max_concurrent, self.config.min_interval_ms) {
            Ok(a) => {
                if let Ok(mut g) = self.shared.account.lock() {
                    *g = Some(Arc::new(a));
                }
                self.auth_error = None;
                tracing::info!("已重新读取桌面端凭据");
                if self.server.is_none() && !self.starting {
                    self.toast = Some(("已重新读取凭据，正在启动网关".into(), Instant::now()));
                    self.start_gateway();
                } else {
                    self.refresh_credits_with_toast("已同步凭据，正在刷新额度...");
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.auth_error = Some(msg.clone());
                tracing::warn!("读取凭据失败: {msg}");
                self.toast = Some((format!("读取凭据失败: {msg}"), Instant::now()));
            }
        }
    }

    fn refresh_credits(&mut self) {
        self.refresh_credits_with_toast("正在刷新额度...");
    }

    fn refresh_credits_with_toast(&mut self, toast_msg: &str) {
        let has_account = self
            .shared
            .account
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|_| ()))
            .is_some();
        if !has_account {
            self.toast = Some(("未读取到桌面端凭据，无法刷新额度".into(), Instant::now()));
            return;
        }
        self.toast = Some((toast_msg.into(), Instant::now()));
        let shared = self.shared.clone();
        self.rt.spawn(async move {
            let account = shared.account.lock().ok().and_then(|g| g.clone());
            let Some(acc) = account else {
                return;
            };
            let res = fetch_credits_and_signin(&shared, &acc).await;
            if let Ok(mut st) = shared.status.lock() {
                match res {
                    Ok((c, si)) => {
                        st.credits = Some(c);
                        st.signin = Some(si);
                        st.credits_error = None;
                        st.credits_at = Some(Instant::now());
                    }
                    Err(e) => st.credits_error = Some(format!("{e:#}")),
                }
            }
        });
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::RetryGateway => {
                if self.server.is_none() && !self.starting {
                    self.start_gateway();
                }
            }
            Action::SaveConfig => {
                self.save_config();
            }
            Action::RefreshCredits => self.refresh_credits(),
            Action::ReloadAuth => self.reload_auth(),
            Action::Copy(text) => self.pending_copy = Some(text),
            Action::Quit => self.quit_pending = true,
        }
    }

    // ----- 托盘 / 窗口 -----

    fn pump_tray(&mut self, ctx: &egui::Context) {
        let msgs: Vec<TrayMsg> = {
            let mut q = match self.tray_events.lock() {
                Ok(q) => q,
                Err(_) => return,
            };
            std::mem::take(&mut *q)
        };
        for msg in msgs {
            match msg {
                TrayMsg::Show => self.show_window(ctx),
                TrayMsg::Menu(id) => {
                    let Some(t) = self.tray_ids.as_ref() else {
                        continue;
                    };
                    let (show, auto_start, minimize, quit) = (
                        t.show.clone(),
                        t.auto_start.clone(),
                        t.minimize.clone(),
                        t.quit.clone(),
                    );
                    if id == show {
                        self.show_window(ctx);
                    } else if id == auto_start {
                        self.set_auto_start_on_boot(!self.config.auto_start_on_boot);
                    } else if id == minimize {
                        self.set_minimize_to_tray(!self.config.minimize_to_tray_on_close);
                    } else if id == quit {
                        self.quit_pending = true;
                    }
                }
            }
        }
    }

    /// 托盘「开机自启动」：更新配置、注册表与菜单勾选态
    fn set_auto_start_on_boot(&mut self, enabled: bool) {
        self.config.auto_start_on_boot = enabled;
        self.edit.auto_start_on_boot = enabled;
        apply_auto_start(enabled);
        self.sync_tray_checks();
        if let Err(e) = self.config.save() {
            tracing::warn!("保存配置失败: {e:#}");
        }
        tracing::info!("开机自启动已{}", if enabled { "开启" } else { "关闭" });
        self.toast = Some((
            if enabled {
                "已开启开机自启动".to_string()
            } else {
                "已关闭开机自启动".to_string()
            },
            Instant::now(),
        ));
    }

    /// 托盘「关闭时最小化到托盘」：即时生效并持久化
    fn set_minimize_to_tray(&mut self, enabled: bool) {
        self.config.minimize_to_tray_on_close = enabled;
        self.edit.minimize_to_tray_on_close = enabled;
        self.sync_tray_checks();
        if let Err(e) = self.config.save() {
            tracing::warn!("保存配置失败: {e:#}");
        }
        self.toast = Some((
            if enabled {
                "关闭窗口时将最小化到托盘".to_string()
            } else {
                "关闭窗口时将直接退出".to_string()
            },
            Instant::now(),
        ));
    }

    fn sync_tray_checks(&self) {
        if let Some(t) = &self.tray_ids {
            t.auto_start_item
                .set_checked(self.config.auto_start_on_boot);
            t.minimize_item
                .set_checked(self.config.minimize_to_tray_on_close);
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        let minimize = self.config.minimize_to_tray_on_close && self.tray.is_some();
        if self.allow_close || !minimize {
            return; // 真正退出
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        tracing::info!("窗口已最小化到系统托盘");
    }

    // ----- 绘制 -----

    fn ui_header(&mut self, ui: &mut egui::Ui) {
        let toast = self
            .toast
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(4))
            .map(|(msg, _)| msg.clone());
        let mut action: Option<Action> = None;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("MiniMax Relay")
                    .size(17.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(18.0);
            for (tab, label) in [
                (Tab::Overview, "运行总览"),
                (Tab::Logs, "运行日志"),
                (Tab::Settings, "设置"),
            ] {
                if tab_button(ui, self.tab == tab, label).clicked() {
                    self.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, color) = if self.starting {
                    ("启动中…".to_string(), WARN_COLOR)
                } else if self.server.is_some() {
                    (
                        format!("运行中 · {}:{}", self.config.bind, self.config.port),
                        OK_COLOR,
                    )
                } else if self.auth_error.is_some() {
                    ("凭据未就绪".to_string(), ERR_COLOR)
                } else if self.gateway_error.is_some() {
                    ("端口绑定失败".to_string(), ERR_COLOR)
                } else {
                    ("准备中".to_string(), MUTED)
                };
                status_pill(ui, &text, color);
                if self.gateway_error.is_some() && !self.starting {
                    ui.add_space(6.0);
                    if ghost_button(ui, "重试").clicked() {
                        action = Some(Action::RetryGateway);
                    }
                }
                if let Some(msg) = toast {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(msg).size(11.5).color(ACCENT));
                }
            });
        });
        ui.add_space(4.0);
        ui.separator();
        if let Some(a) = action {
            self.apply(a);
        }
    }

    fn ui_logs(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "运行日志", "");
        egui::Frame::NONE
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(ui.available_height());
                ui.horizontal(|ui| {
                    if model_chip(ui, self.log_view_requests, "代理请求").clicked() {
                        self.log_view_requests = true;
                    }
                    if model_chip(ui, !self.log_view_requests, "系统日志").clicked() {
                        self.log_view_requests = false;
                    }
                    ui.add_space(10.0);
                    if self.log_view_requests {
                        let count = self
                            .state
                            .as_ref()
                            .map(|s| s.snapshot_requests().len())
                            .unwrap_or(0);
                        ui.label(
                            egui::RichText::new(format!("最近 {} 条", count))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ghost_button(ui, "清空请求").clicked() {
                                if let Some(s) = &self.state {
                                    s.clear_requests();
                                }
                            }
                        });
                    } else {
                        let all_lines = self.logs.tail(500);
                        let count = if self.log_warn_only {
                            all_lines
                                .iter()
                                .filter(|l| l.contains("WARN") || l.contains("ERROR"))
                                .count()
                        } else {
                            all_lines.len()
                        };
                        ui.label(
                            egui::RichText::new(format!("显示 {} 条", count))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut self.log_warn_only, "仅看警告/错误");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ghost_button(ui, "清空视图").clicked() {
                                self.logs.clear();
                            }
                        });
                    }
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                if self.log_view_requests {
                    let reqs = self
                        .state
                        .as_ref()
                        .map(|s| s.snapshot_requests())
                        .unwrap_or_default();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if reqs.is_empty() {
                                ui.label(
                                    egui::RichText::new("暂无通过反代的请求")
                                        .size(12.0)
                                        .color(MUTED),
                                );
                            } else {
                                egui::Grid::new("grid_requests")
                                    .num_columns(7)
                                    .spacing([14.0, 8.0])
                                    .striped(true)
                                    .show(ui, |ui| {
                                        for h in ["时间", "端点", "模型", "模式", "状态", "耗时", "详情"] {
                                            ui.label(
                                                egui::RichText::new(h)
                                                    .size(11.5)
                                                    .strong()
                                                    .color(MUTED),
                                            );
                                        }
                                        ui.end_row();
                                        for r in &reqs {
                                            ui.label(
                                                egui::RichText::new(&r.ts)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                            ui.label(
                                                egui::RichText::new(&r.endpoint)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(TEXT),
                                            );
                                            let m = if r.model.is_empty() { "—" } else { &r.model };
                                            ui.label(
                                                egui::RichText::new(m)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(TEXT),
                                            );
                                            ui.label(
                                                egui::RichText::new(if r.stream { "流式" } else { "非流式" })
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                            let st_color = if r.status == 200 {
                                                OK_COLOR
                                            } else if r.status == 429 || r.status == 402 {
                                                WARN_COLOR
                                            } else {
                                                ERR_COLOR
                                            };
                                            ui.label(
                                                egui::RichText::new(r.status.to_string())
                                                    .monospace()
                                                    .size(11.5)
                                                    .strong()
                                                    .color(st_color),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!("{} ms", r.duration_ms))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                            let detail = if r.detail.is_empty() { "—" } else { &r.detail };
                                            ui.label(
                                                egui::RichText::new(detail)
                                                    .size(11.5)
                                                    .color(if r.status == 200 { MUTED } else { ERR_COLOR }),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            }
                        });
                } else {
                    let all_lines = self.logs.tail(500);
                    let lines: Vec<String> = if self.log_warn_only {
                        all_lines
                            .into_iter()
                            .filter(|l| l.contains("WARN") || l.contains("ERROR"))
                            .collect()
                    } else {
                        all_lines
                    };
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if lines.is_empty() {
                                ui.label(
                                    egui::RichText::new("暂无日志")
                                        .size(12.0)
                                        .color(MUTED),
                                );
                            } else {
                                for line in &lines {
                                    let color = if line.contains("ERROR") {
                                        ERR_COLOR
                                    } else if line.contains("WARN") {
                                        WARN_COLOR
                                    } else {
                                        TEXT
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(color),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                        });
                }
            });
    }

    fn ui_overview(&mut self, ui: &mut egui::Ui) {
        let st = self.status.clone();
        let auth_error = self.auth_error.clone();
        let gateway_error = self.gateway_error.clone();
        let base = format!("http://{}:{}", self.config.bind, self.config.port);
        let key_enabled = !self.config.local_key.trim().is_empty();
        let key = if key_enabled {
            self.config.local_key.clone()
        } else {
            "minimax-relay".to_string()
        };
        let active_model = self.config.default_model.clone();
        let mut action: Option<Action> = None;
        let mut model_changed = false;

        page_title(ui, "运行总览", "");

        if let Some(err) = &auth_error {
            error_banner(
                ui,
                "未读取到桌面端凭据",
                err,
                "请先登录 MiniMax Code 桌面端，再点击重新读取。",
                "重新读取凭据",
                Action::ReloadAuth,
                &mut action,
            );
        }

        if let Some(err) = &gateway_error {
            error_banner(
                ui,
                "本地网关启动失败",
                err,
                "请检查端口是否被占用，或在偏好设置中更换端口。",
                "重试启动",
                Action::RetryGateway,
                &mut action,
            );
        }

        card(ui, "", |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("MiniMax Code 桌面端")
                        .size(16.0)
                        .strong()
                        .color(TEXT),
                );
                if let Some(si) = &st.signin {
                    let (si_text, si_color) = if si.signed_today {
                        match (si.cycle_day, si.cycle_len) {
                            (Some(d), Some(l)) => (format!("今日已签 · {d}/{l}"), OK_COLOR),
                            _ => ("今日已签".to_string(), OK_COLOR),
                        }
                    } else {
                        ("今日未签".to_string(), WARN_COLOR)
                    };
                    ui.add_space(6.0);
                    badge(ui, &si_text, si_color);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "刷新").clicked() {
                        action = Some(Action::ReloadAuth);
                    }
                });
            });
            ui.add_space(12.0);
            ui.columns(4, |cols| {
                let (status_text, status_color) = if auth_error.is_some() {
                    ("● 未就绪", ERR_COLOR)
                } else if self.server.is_some() {
                    ("● 正常", OK_COLOR)
                } else {
                    ("● 启动中", WARN_COLOR)
                };
                metric(&mut cols[0], "状态", status_text, "", status_color);

                let (op, op_sub) = match &st.credits {
                    Some(c) => (
                        format!("{:.2}", c.op_total),
                        format!("免费 {:.0} · 购买 {:.0}", c.op_free, c.op_purchased),
                    ),
                    None => (
                        "—".to_string(),
                        if st.credits_error.is_some() {
                            "获取失败".to_string()
                        } else {
                            "获取中…".to_string()
                        },
                    ),
                };
                metric(&mut cols[1], "OP 积分", &op, &op_sub, TEXT);

                let (tp_val, tp_sub) = match &st.credits {
                    Some(c) => match &c.coding_plan {
                        Some(cp) => {
                            let val = if cp.interval_unlimited {
                                "无限".to_string()
                            } else {
                                format!("{:.0}%", cp.interval_remaining_percent)
                            };
                            let reset = fmt_remaining((cp.interval_remains_ms / 1000) as i64);
                            let sub = if cp.weekly_unlimited {
                                format!("{reset}重置")
                            } else {
                                format!("{reset}重置 · 周余{:.0}%", cp.weekly_remaining_percent)
                            };
                            (val, sub)
                        }
                        None => {
                            let val = if c.tp_remains <= 0.0 {
                                "0M".to_string()
                            } else {
                                format!("{:.2}M", c.tp_remains / 1_000_000.0)
                            };
                            (val, "会员余量".to_string())
                        }
                    },
                    None => ("—".to_string(), "".to_string()),
                };
                metric(&mut cols[2], "5小时额度", &tp_val, &tp_sub, TEXT);

                let tok_color = if st.expired { WARN_COLOR } else { TEXT };
                metric(
                    &mut cols[3],
                    "令牌剩余",
                    &fmt_remaining(st.token_remaining_sec),
                    if st.expired { "已过期" } else { "" },
                    tok_color,
                );
            });
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);
            let u = &st.usage_today;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("今日用量").size(12.0).color(MUTED));
                ui.label(
                    egui::RichText::new(format!(
                        "{} 次 · {} / {} tokens · {:.2} 积分",
                        u.requests, u.in_tok, u.out_tok, u.credits_used
                    ))
                    .size(12.0)
                    .strong()
                    .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(t) = st.credits_at {
                        ui.label(
                            egui::RichText::new(format!("{}s 前", t.elapsed().as_secs()))
                                .size(11.0)
                                .color(MUTED),
                        );
                    }
                });
            });
        });

        card(ui, "", |ui| {
            ui.horizontal(|ui| {
                field_label(ui, "模型");
                if self.desktop_models.is_empty() {
                    ui.add(singleline_input(&mut self.edit.default_model, 220.0, true));
                    if ghost_button(ui, "应用").clicked() {
                        model_changed = true;
                    }
                } else {
                    egui::ComboBox::from_id_salt("model_select")
                        .selected_text(
                            egui::RichText::new(&self.edit.default_model)
                                .monospace()
                                .size(12.5),
                        )
                        .width(230.0)
                        .height(28.0)
                        .show_ui(ui, |ui| {
                            for id in &self.desktop_models {
                                let selected = self.edit.default_model == *id;
                                if ui
                                    .selectable_label(
                                        selected,
                                        egui::RichText::new(id).monospace().size(12.5),
                                    )
                                    .clicked()
                                    && !selected
                                {
                                    self.edit.default_model = id.clone();
                                    model_changed = true;
                                }
                            }
                        });
                }
                ui.add_space(4.0);
                if ghost_button(ui, "复制").clicked() {
                    let m = self.edit.default_model.trim();
                    let copy_val = if m.is_empty() {
                        active_model.clone()
                    } else {
                        m.to_string()
                    };
                    action = Some(Action::Copy(copy_val));
                }
                ui.add_space(10.0);
                if ui
                    .checkbox(&mut self.edit.force_model, "覆盖客户端请求")
                    .changed()
                {
                    model_changed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "刷新").clicked() {
                        let (models, _) = config::load_desktop_models();
                        self.desktop_models = models;
                        self.toast = Some(("已刷新模型列表".into(), Instant::now()));
                    }
                });
            });
        });

        card(ui, "", |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("本地端点").size(13.5).strong().color(TEXT));
                ui.add_space(10.0);
                if mini_tab(ui, self.endpoint_protocol == 0, "Anthropic 兼容").clicked() {
                    self.endpoint_protocol = 0;
                }
                if mini_tab(ui, self.endpoint_protocol == 1, "OpenAI Chat").clicked() {
                    self.endpoint_protocol = 1;
                }
                if mini_tab(ui, self.endpoint_protocol == 2, "OpenAI Responses").clicked() {
                    self.endpoint_protocol = 2;
                }
                let snippet = match self.endpoint_protocol {
                    0 => anthropic_snippet(&base, &key, &active_model),
                    2 => openai_responses_snippet(&base, &key, &active_model),
                    _ => openai_chat_snippet(&base, &key, &active_model),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "复制配置").clicked() {
                        action = Some(Action::Copy(snippet));
                    }
                });
            });
            ui.add_space(10.0);
            let endpoint = match self.endpoint_protocol {
                0 => format!("{base}/v1/messages"),
                2 => format!("{base}/v1/responses"),
                _ => format!("{base}/v1/chat/completions"),
            };
            let ep_copy = endpoint.clone();
            ui.horizontal(|ui| {
                field_label(ui, "端点");
                let w = (ui.available_width() - 80.0).max(160.0);
                let mut ep_view = endpoint.as_str();
                ui.add(singleline_input(&mut ep_view, w, true));
                if ghost_button(ui, "复制").clicked() {
                    action = Some(Action::Copy(ep_copy));
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                field_label(ui, "密钥");
                let mut key_view = key.as_str();
                let w = (ui.available_width() - 80.0).max(160.0);
                ui.add(singleline_input(&mut key_view, w, true));
                if ghost_button(ui, "复制").clicked() {
                    action = Some(Action::Copy(key.clone()));
                }
            });
        });

        if let Some(err) = &st.credits_error {
            ui.label(
                egui::RichText::new(format!("额度刷新失败: {err}"))
                    .size(11.5)
                    .color(WARN_COLOR),
            );
        }

        if model_changed {
            self.save_model_policy_live();
        }
        if let Some(a) = action {
            self.apply(a);
        }
    }

    fn ui_settings_page(&mut self, ui: &mut egui::Ui) {
        let st = self.status.clone();
        let auth_error = self.auth_error.clone();
        let mut action: Option<Action> = None;

        page_title(ui, "设置", "");

        card(ui, "", |ui| {
            section_title(ui, "服务与网络");
            egui::Grid::new("grid_service")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    grid_label(ui, "监听地址");
                    ui.horizontal(|ui| {
                        ui.add(singleline_input(&mut self.edit.bind, 160.0, true));
                        let mut lan = self.edit.bind.trim() == "0.0.0.0";
                        if ui.checkbox(&mut lan, "允许局域网 (0.0.0.0)").changed() {
                            self.edit.bind = if lan {
                                "0.0.0.0".to_string()
                            } else {
                                config::DEFAULT_BIND.to_string()
                            };
                        }
                    });
                    ui.end_row();

                    grid_label(ui, "端口");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.port).range(1024..=65535u16),
                    );
                    ui.end_row();
                });

            section_divider(ui);
            section_title(ui, "风控与并发");
            egui::Grid::new("grid_ratelimit")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    grid_label(ui, "并发上限");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.max_concurrent).range(1..=4usize),
                    );
                    ui.end_row();

                    grid_label(ui, "最小间隔 (ms)");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.min_interval_ms).range(0..=5000u64),
                    );
                    ui.end_row();

                    grid_label(ui, "积分下限");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.min_credits)
                            .speed(0.1)
                            .range(0.0..=10000.0f64),
                    );
                    ui.end_row();
                });

            section_divider(ui);
            section_title(ui, "本地密钥");
            ui.horizontal(|ui| {
                ui.add(
                    singleline_input(&mut self.edit.local_key, 300.0, true)
                        .hint_text("留空 = 不校验"),
                );
                if ghost_button(ui, "随机生成").clicked() {
                    let raw = uuid::Uuid::new_v4().simple().to_string();
                    self.edit.local_key = format!("sk-minimax-{}", &raw[..20]);
                }
                if !self.edit.local_key.is_empty() && ghost_button(ui, "清空").clicked() {
                    self.edit.local_key.clear();
                }
            });

            section_divider(ui);
            section_title(ui, "启动与托盘");
            ui.checkbox(&mut self.edit.auto_start_on_boot, "开机自启动");
            ui.checkbox(
                &mut self.edit.minimize_to_tray_on_close,
                "关闭窗口时最小化到托盘",
            );
            ui.checkbox(&mut self.edit.start_minimized, "启动时隐藏到托盘");
            ui.checkbox(&mut self.edit.auto_signin, "自动签到（每日到达设定时间后自动领取积分）");
            if self.edit.auto_signin {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.label(egui::RichText::new("签到时间").size(12.0).color(MUTED));
                    ui.add(
                        singleline_input(&mut self.edit.auto_signin_time, 72.0, true)
                            .hint_text("08:00"),
                    );
                    let status_text = match &st.signin {
                        Some(si) if si.signed_today => "今日已签".to_string(),
                        Some(_) => format!(
                            "今日未签，将在 {} 后自动签到",
                            config::normalize_hhmm(&self.edit.auto_signin_time)
                        ),
                        None => "等待查询签到状态".to_string(),
                    };
                    ui.label(egui::RichText::new(status_text).size(11.5).color(MUTED));
                });
            }

            section_divider(ui);
            section_title(ui, "桌面端凭据");
            if let Some(err) = &auth_error {
                ui.label(
                    egui::RichText::new("未读取到桌面端凭据")
                        .color(ERR_COLOR)
                        .strong(),
                );
                ui.label(egui::RichText::new(err).size(11.5).color(MUTED));
            } else {
                egui::Grid::new("grid_auth")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        grid_label(ui, "账号类型");
                        ui.label(
                            egui::RichText::new("MiniMax Code 桌面端 · mcode-public")
                                .size(12.5),
                        );
                        ui.end_row();

                        grid_label(ui, "generation");
                        ui.label(egui::RichText::new(st.generation.to_string()).size(12.5));
                        ui.end_row();

                        grid_label(ui, "令牌剩余");
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(fmt_remaining(st.token_remaining_sec))
                                    .size(12.5),
                            );
                            if st.expired {
                                ui.label(
                                    egui::RichText::new("已过期，等待桌面端更新")
                                        .size(11.5)
                                        .color(WARN_COLOR),
                                );
                            }
                        });
                        ui.end_row();

                        grid_label(ui, "凭据路径");
                        ui.label(
                            egui::RichText::new(config::auth_json_path().display().to_string())
                                .size(11.5)
                                .color(MUTED),
                        );
                        ui.end_row();
                    });
            }
            ui.add_space(6.0);
            if ghost_button(ui, "重新读取凭据").clicked() {
                action = Some(Action::ReloadAuth);
            }
        });

        ui.horizontal(|ui| {
            if primary_button(ui, "保存配置").clicked() {
                action = Some(Action::SaveConfig);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if danger_ghost_button(ui, "退出程序").clicked() {
                    action = Some(Action::Quit);
                }
            });
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!("数据目录: {}", config::app_dir().display()))
                .size(11.0)
                .color(MUTED),
        );
        ui.add_space(8.0);

        if let Some(a) = action {
            self.apply(a);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.status = self
            .shared
            .status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        self.pump_tray(ctx);
        self.poll_gateway_start();
        self.handle_close(ctx);
        self.maybe_auto_start();
        self.maybe_restart();

        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(CARD)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show(ctx, |ui| self.ui_header(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(24, 14)),
            )
            .show(ctx, |ui| match self.tab {
                Tab::Overview => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.ui_overview(ui));
                }
                Tab::Logs => self.ui_logs(ui),
                Tab::Settings => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.ui_settings_page(ui));
                }
            });

        if let Some(text) = self.pending_copy.take() {
            ctx.copy_text(text.clone());
            self.toast = Some((format!("已复制：{}", first_line(&text)), Instant::now()));
        }
        if self.quit_pending {
            self.quit_pending = false;
            self.allow_close = true;
            self.stop_gateway();
            self.tray.take();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            std::process::exit(0);
        }
        if let Some((_, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(4) {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

// ---------- 后台任务 ----------

async fn fetch_credits_and_signin(
    shared: &Shared,
    acc: &Account,
) -> anyhow::Result<(CreditSnapshot, credits::SigninStatus)> {
    let token = acc.auth.access_token().await?;
    let mut c = credits::membership_info(&shared.http, &token).await?;
    let mut si = credits::signin_status(&shared.http, &token).await;
    let auto = shared
        .auto_signin
        .load(std::sync::atomic::Ordering::Relaxed);
    let time_reached = if auto {
        let target_str = shared
            .auto_signin_time
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "08:00".to_string());
        let (h, m) = config::parse_hhmm(&target_str);
        let now = chrono::Local::now().time();
        let target = chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default();
        now >= target
    } else {
        false
    };
    if auto && time_reached && si.cycle_len.is_some() && !si.signed_today {
        match credits::claim_signin(&shared.http, &token).await {
            Ok(updated) => {
                si = updated;
                tracing::info!("自动签到成功");
                if let Ok(refreshed) = credits::membership_info(&shared.http, &token).await {
                    c = refreshed;
                }
            }
            Err(e) => tracing::warn!("自动签到失败: {e:#}"),
        }
    }
    Ok((c, si))
}

fn spawn_status_loop(rt: tokio::runtime::Handle, shared: Arc<Shared>) {
    rt.spawn(async move {
        let mut tick: u64 = 0;
        loop {
            let account = shared.account.lock().ok().and_then(|g| g.clone());
            if let Some(acc) = account {
                if tick % 15 == 0 {
                    acc.auth.sync_from_file().await;
                }
                let snap = acc.auth.snapshot().await;
                if let Ok(mut st) = shared.status.lock() {
                    st.token_remaining_sec = snap.remaining_secs();
                    st.generation = snap.generation;
                    st.expired = snap.expired();
                }
                if tick % 60 == 0 {
                    let res = fetch_credits_and_signin(&shared, &acc).await;
                    if let Ok(mut st) = shared.status.lock() {
                        match res {
                            Ok((c, si)) => {
                                st.credits = Some(c);
                                st.signin = Some(si);
                                st.credits_error = None;
                                st.credits_at = Some(Instant::now());
                            }
                            Err(e) => st.credits_error = Some(format!("{e:#}")),
                        }
                    }
                }
            }
            if tick % 30 == 0 {
                let summary = usage::today_summary();
                if let Ok(mut st) = shared.status.lock() {
                    st.usage_today = summary;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            tick = tick.wrapping_add(1);
        }
    });
}

fn spawn_tray_poller(queue: Arc<Mutex<Vec<TrayMsg>>>, ctx: egui::Context) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        let mut any = false;
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                if let Ok(mut q) = queue.lock() {
                    q.push(TrayMsg::Show);
                }
                any = true;
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if let Ok(mut q) = queue.lock() {
                q.push(TrayMsg::Menu(ev.id));
            }
            any = true;
        }
        if any {
            ctx.request_repaint();
        }
    });
}

// ---------- 卡片 ----------

fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if !title.is_empty() {
                ui.label(
                    egui::RichText::new(title)
                        .size(13.5)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(10.0);
            }
            add(ui);
        });
    ui.add_space(12.0);
}

fn error_banner(
    ui: &mut egui::Ui,
    title: &str,
    err: &str,
    hint_text: &str,
    btn_label: &str,
    btn_action: Action,
    action: &mut Option<Action>,
) {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgb(253, 243, 243))
        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(240, 205, 205)))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(title).color(ERR_COLOR).strong());
                    ui.label(egui::RichText::new(err).size(11.0).color(MUTED));
                    ui.label(egui::RichText::new(hint_text).size(11.0).color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, btn_label).clicked() {
                        *action = Some(btn_action);
                    }
                });
            });
        });
    ui.add_space(12.0);
}

fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 22);
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).strong().color(color));
        });
}

fn model_chip(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (fill, stroke, text_color) = if selected {
        (
            egui::Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 24),
            egui::Stroke::new(1.5_f32, ACCENT),
            ACCENT,
        )
    } else {
        (CARD, egui::Stroke::new(1.0_f32, BORDER), TEXT)
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(12.5).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(8))
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

fn tab_button(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let font = egui::FontId::proportional(13.5);
    let measured = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE);
    let size = egui::vec2(measured.size().x + 24.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let color = if selected {
        TEXT
    } else if response.hovered() {
        egui::Color32::from_rgb(60, 74, 78)
    } else {
        MUTED
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, color);
    if selected {
        let underline = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 10.0, rect.bottom() - 2.0),
            egui::pos2(rect.right() - 10.0, rect.bottom()),
        );
        ui.painter()
            .rect_filled(underline, egui::CornerRadius::same(1), ACCENT);
    }
    response
}

fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(13.0).color(egui::Color32::WHITE))
            .fill(ACCENT)
            .stroke(egui::Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(TEXT))
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

fn danger_ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(ERR_COLOR))
            .fill(egui::Color32::from_rgb(254, 242, 242))
            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(254, 202, 202)))
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

fn status_pill(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!("● {text}"))
                    .size(12.0)
                    .strong()
                    .color(color),
            );
        });
}

fn page_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(title).size(23.0).strong().color(TEXT));
    if !subtitle.is_empty() {
        ui.add_space(2.0);
        ui.label(egui::RichText::new(subtitle).size(11.5).color(MUTED));
    }
    ui.add_space(14.0);
}

fn metric(ui: &mut egui::Ui, label: &str, value: &str, sub: &str, color: egui::Color32) {
    egui::Frame::NONE
        .fill(INPUT_BG)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(64.0);
            ui.label(egui::RichText::new(label).size(11.5).color(MUTED));
            ui.add_space(3.0);
            ui.label(egui::RichText::new(value).size(19.0).strong().color(color));
            ui.add_space(2.0);
            let sub_text = if sub.is_empty() { " " } else { sub };
            ui.label(egui::RichText::new(sub_text).size(10.5).color(MUTED));
        });
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.add_sized(
        [68.0, 28.0],
        egui::Label::new(egui::RichText::new(text).size(12.5).color(MUTED)),
    );
}

fn singleline_input<'a>(
    text: &'a mut dyn egui::TextBuffer,
    width: f32,
    interactive: bool,
) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(text)
        .interactive(interactive)
        .font(egui::TextStyle::Monospace)
        .margin(egui::Margin::symmetric(10, 6))
        .desired_width(width)
}

fn grid_label(ui: &mut egui::Ui, text: &str) {
    ui.add_sized(
        [110.0, 28.0],
        egui::Label::new(egui::RichText::new(text).size(12.5).color(MUTED)),
    );
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(13.0).strong().color(TEXT));
    ui.add_space(8.0);
}

fn section_divider(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(12.0);
}

fn client_row(ui: &mut egui::Ui, name: &str, desc: &str, snippet: &str, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [116.0, 28.0],
            egui::Label::new(egui::RichText::new(name).size(12.5).strong().color(TEXT)),
        );
        ui.label(egui::RichText::new(desc).size(11.5).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ghost_button(ui, "复制配置").clicked() {
                *action = Some(Action::Copy(snippet.to_string()));
            }
        });
    });
}

fn anthropic_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "$env:ANTHROPIC_BASE_URL=\"{base}\"\n$env:ANTHROPIC_AUTH_TOKEN=\"{key}\"\n$env:ANTHROPIC_MODEL=\"{model}\""
    )
}

fn mini_tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (fill, stroke, text_color) = if selected {
        (
            egui::Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 24),
            egui::Stroke::new(1.0_f32, ACCENT),
            ACCENT,
        )
    } else {
        (INPUT_BG, egui::Stroke::new(1.0_f32, BORDER), MUTED)
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(11.5).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

fn openai_chat_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "$env:OPENAI_BASE_URL=\"{base}/v1\"\n$env:OPENAI_API_KEY=\"{key}\"\n$env:OPENAI_MODEL=\"{model}\""
    )
}

fn openai_responses_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "POST {base}/v1/responses\nAuthorization: Bearer {key}\n{{\"model\":\"{model}\",\"input\":\"hello\"}}"
    )
}

// ---------- 工具函数 ----------

fn fmt_remaining(sec: i64) -> String {
    if sec <= 0 {
        return "已过期".to_string();
    }
    let days = sec / 86400;
    let hours = (sec % 86400) / 3600;
    let mins = (sec % 3600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时")
    } else if hours > 0 {
        format!("{hours} 小时 {mins} 分")
    } else {
        format!("{mins} 分")
    }
}

fn first_line(text: &str) -> String {
    let line: String = text.lines().next().unwrap_or("").chars().take(46).collect();
    if text.lines().next().unwrap_or("").chars().count() > 46 {
        format!("{line}…")
    } else {
        line
    }
}

fn install_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
    ];
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = false;
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes).into());
            loaded = true;
            break;
        }
    }
    if !loaded {
        tracing::warn!("未找到中文字体（msyh.ttc / simhei.ttf），中文可能显示为方块");
        return;
    }
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "cjk".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("cjk".to_owned());
    ctx.set_fonts(fonts);
}

fn install_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::light();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = INPUT_BG;
    v.faint_bg_color = INPUT_BG;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = INPUT_BG;
    v.widgets.inactive.weak_bg_fill = INPUT_BG;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, INPUT_BORDER);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(242, 247, 245);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(242, 247, 245);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(232, 244, 240);
    v.widgets.active.weak_bg_fill = egui::Color32::from_rgb(232, 244, 240);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.widgets.open.bg_fill = CARD;
    v.widgets.open.weak_bg_fill = CARD;
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 5.0);
    style.spacing.interact_size.y = 26.0;
    ctx.set_style(style);
}

fn make_icon(size: u32) -> egui::IconData {
    egui::IconData {
        rgba: make_icon_rgba(size),
        width: size,
        height: size,
    }
}

/// 程序化生成图标：紫色圆角方块 + 白色 “M”
fn make_icon_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    for y in 0..size {
        for x in 0..size {
            let fx = (x as f32 + 0.5) / s;
            let fy = (y as f32 + 0.5) / s;

            // 圆角矩形 SDF（半边长 0.5，圆角 0.24）
            let r = 0.24f32;
            let qx = (fx - 0.5).abs() - (0.5 - r);
            let qy = (fy - 0.5).abs() - (0.5 - r);
            let dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt()
                + qx.max(qy).min(0.0)
                - r;
            if dist > 0.0 {
                continue;
            }

            // 竖向渐变绿
            let t = fy.clamp(0.0, 1.0);
            let mut cr = (31.0 + (10.0 - 31.0) * t) as u8;
            let mut cg = (186.0 + (125.0 - 186.0) * t) as u8;
            let mut cb = (134.0 + (88.0 - 134.0) * t) as u8;

            // 白色 M
            if dist_to_m(fx, fy) < 0.062 {
                cr = 255;
                cg = 255;
                cb = 255;
            }

            let i = ((y * size + x) * 4) as usize;
            rgba[i] = cr;
            rgba[i + 1] = cg;
            rgba[i + 2] = cb;
            rgba[i + 3] = 255;
        }
    }
    rgba
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let c1 = vx * wx + vy * wy;
    let c2 = vx * vx + vy * vy;
    let t = if c2 <= f32::EPSILON {
        0.0
    } else {
        (c1 / c2).clamp(0.0, 1.0)
    };
    let dx = px - (ax + vx * t);
    let dy = py - (ay + vy * t);
    (dx * dx + dy * dy).sqrt()
}

fn dist_to_m(x: f32, y: f32) -> f32 {
    let pts = [
        (0.32f32, 0.70f32),
        (0.32, 0.33),
        (0.50, 0.55),
        (0.68, 0.33),
        (0.68, 0.70),
    ];
    let mut d = f32::MAX;
    for w in pts.windows(2) {
        d = d.min(seg_dist(x, y, w[0].0, w[0].1, w[1].0, w[1].1));
    }
    d
}

fn create_tray(config: &AppConfig) -> Option<(TrayIcon, TrayHandles)> {
    let icon = tray_icon::Icon::from_rgba(make_icon_rgba(32), 32, 32).ok()?;
    let menu = Menu::new();
    let show = MenuItem::new("显示主窗口", true, None);
    let auto_start = CheckMenuItem::new(
        "开机自启动",
        true,
        config.auto_start_on_boot,
        None,
    );
    let minimize = CheckMenuItem::new(
        "关闭时最小化到托盘",
        true,
        config.minimize_to_tray_on_close,
        None,
    );
    let quit = MenuItem::new("退出", true, None);
    let sep1 = tray_icon::menu::PredefinedMenuItem::separator();
    let sep2 = tray_icon::menu::PredefinedMenuItem::separator();
    let _ = menu.append(&show);
    let _ = menu.append(&sep1);
    let _ = menu.append(&auto_start);
    let _ = menu.append(&minimize);
    let _ = menu.append(&sep2);
    let _ = menu.append(&quit);
    let handles = TrayHandles {
        show: show.id().clone(),
        auto_start: auto_start.id().clone(),
        minimize: minimize.id().clone(),
        quit: quit.id().clone(),
        auto_start_item: auto_start,
        minimize_item: minimize,
    };
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("MiniMax Relay")
        .with_icon(icon)
        .build()
        .ok()?;
    Some((tray, handles))
}

/// 写入/删除 HKCU Run 项，实现开机自启动（启动时隐藏到托盘）
#[cfg(windows)]
fn apply_auto_start(enabled: bool) {
    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "MiniMax Relay";
    if enabled {
        let exe = std::env::current_exe().unwrap_or_default();
        let value = format!("\"{}\" --tray", exe.display());
        match std::process::Command::new("reg")
            .args([
                "add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &value, "/f",
            ])
            .output()
        {
            Ok(o) if o.status.success() => {
                tracing::info!("已写入开机自启动: {value}");
            }
            Ok(o) => {
                tracing::warn!(
                    "写入开机自启动失败: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            Err(e) => tracing::warn!("写入开机自启动失败: {e}"),
        }
    } else {
        let _ = std::process::Command::new("reg")
            .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
            .output();
        tracing::info!("已移除开机自启动");
    }
}

#[cfg(not(windows))]
fn apply_auto_start(_enabled: bool) {}

// ---------- Windows：控制台隐藏 / MessageBox ----------

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetConsoleWindow() -> isize;
        pub fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        pub fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        pub fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
}

#[cfg(windows)]
fn hide_console_if_own() {
    const SW_HIDE: i32 = 0;
    unsafe {
        let hwnd = win::GetConsoleWindow();
        if hwnd == 0 {
            return;
        }
        let mut pids = [0u32; 2];
        let n = win::GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        // 只有当前进程 = 双击启动，隐藏控制台；从终端启动则保留
        if n <= 1 {
            win::ShowWindow(hwnd, SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
fn hide_console_if_own() {}

#[cfg(windows)]
fn message_box(title: &str, text: &str) {
    const MB_ICONINFORMATION: u32 = 0x40;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0u16)).collect() };
    let t = wide(text);
    let c = wide(title);
    unsafe {
        win::MessageBoxW(0, t.as_ptr(), c.as_ptr(), MB_ICONINFORMATION);
    }
}

#[cfg(not(windows))]
fn message_box(_title: &str, _text: &str) {}
