// ui/mod.rs - 桌面应用控制层（eframe/egui 状态机、网关生命周期与后台轮询/升级监控）
pub mod pages;
pub mod theme;
pub mod tray;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tray_icon::TrayIcon;

use crate::config::{self, AppConfig};
use crate::desktop::{self, ProbeStamp};
use crate::domain::credits::{CreditSnapshot, SigninStatus};
use crate::domain::risk::{DriftLevel, GuardSnapshot};
use crate::gateway;
use crate::telemetry::{self, UsageSummary};
use crate::ui::theme::{install_fonts, install_style, make_icon, BG, CARD};
use crate::ui::tray::{
    apply_auto_start, create_tray, hide_console_if_own, init_logging, message_box,
    spawn_tray_poller, win_bring_to_front, win_is_tray_hidden, win_set_tray_hidden, LogBuffer,
    TrayHandles, TrayMsg,
};
use crate::upstream::{billing, Account, RiskGuard};

const SIGNIN_RETRY_BACKOFF: Duration = Duration::from_secs(900);

#[derive(Clone, Default)]
pub(super) struct StatusSnapshot {
    pub token_remaining_sec: i64,
    pub generation: u64,
    pub expired: bool,
    pub credits: Option<CreditSnapshot>,
    pub signin: Option<SigninStatus>,
    pub credits_error: Option<String>,
    pub credits_at: Option<Instant>,
    pub usage_today: UsageSummary,
}

pub(super) struct Shared {
    pub status: Mutex<StatusSnapshot>,
    pub account: Mutex<Option<Arc<Account>>>,
    pub http: reqwest::Client,
    pub risk_guard: Arc<RiskGuard>,
    pub baseline_version: Mutex<String>,
    pub auto_signin: AtomicBool,
    pub auto_signin_time: Mutex<String>,
    pub hidden_to_tray: AtomicBool,
    /// 已确认今日已签的本地日期（避免当天剩余时间重复轮询 signin/status）
    pub signed_date: Mutex<Option<chrono::NaiveDate>>,
    /// 自动签到失败后的退避截止时间（15 分钟）
    pub signin_retry_after: Mutex<Option<Instant>>,
}

pub(super) enum Action {
    RetryGateway,
    SaveConfig,
    ReloadAuth,
    ReprobeDesktop,
    AckDesktopVersion,
    BypassDrift,
    ClearCircuit,
    Copy(String),
    Quit,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Tab {
    Overview,
    Logs,
    Settings,
}

pub(super) struct EditBuf {
    pub bind: String,
    pub port: u16,
    pub default_model: String,
    pub force_model: bool,
    pub local_key: String,
    pub min_credits: f64,
    pub max_concurrent: usize,
    pub min_interval_ms: u64,
    pub auto_start_on_boot: bool,
    pub minimize_to_tray_on_close: bool,
    pub start_minimized: bool,
    pub auto_signin: bool,
    pub auto_signin_time: String,
    pub block_on_risk_drift: bool,
    pub strict_version_guard: bool,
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
            block_on_risk_drift: c.block_on_risk_drift,
            strict_version_guard: c.strict_version_guard,
        }
    }
}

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
    #[allow(unused_mut)]
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("MiniMax Relay")
        .with_inner_size([960.0, 680.0])
        .with_min_inner_size([760.0, 520.0])
        .with_icon(Arc::new(icon));
    #[cfg(not(windows))]
    {
        viewport = viewport.with_visible(!start_hidden);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    tracing::info!("MiniMax Relay 启动（配置 {}）", AppConfig::path().display());

    eframe::run_native(
        "MiniMax Relay",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                cc,
                rt_handle,
                config,
                logs,
                start_hidden,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("创建窗口失败: {e}"))?;

    drop(rt);
    Ok(())
}

pub(super) struct App {
    pub rt: tokio::runtime::Handle,
    pub config: AppConfig,
    pub edit: EditBuf,
    pub logs: LogBuffer,
    pub log_warn_only: bool,
    pub log_view_requests: bool,
    pub endpoint_protocol: u8, // 0=Anthropic, 1=OpenAI Chat, 2=OpenAI Responses
    pub shared: Arc<Shared>,
    pub auth_error: Option<String>,
    pub gateway_error: Option<String>,
    pub desktop_models: Vec<String>,
    pub state: Option<Arc<gateway::AppState>>,
    pub server: Option<gateway::ServerHandle>,
    pub starting: bool,
    start_rx: Option<
        tokio::sync::oneshot::Receiver<
            Result<(Arc<gateway::AppState>, gateway::ServerHandle), String>,
        >,
    >,
    pub status: StatusSnapshot,
    pub guard_snap: GuardSnapshot,
    pub tab: Tab,
    pub toast: Option<(String, Instant)>,
    pub pending_copy: Option<String>,
    tray: Option<TrayIcon>,
    tray_ids: Option<TrayHandles>,
    tray_events: Arc<Mutex<Vec<TrayMsg>>>,
    allow_close: bool,
    hidden_to_tray: bool,
    /// --tray / start_minimized 启动后在首几帧复核隐藏态，防止 eframe 首帧结束后把窗口重新显示到任务栏
    initial_tray_hide_checks: u8,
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
        start_hidden: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        install_style(&cc.egui_ctx);

        let baseline = config.effective_baseline_version().to_string();
        let initial_probe = desktop::probe_desktop(&baseline);
        log_probe_report("启动巡检", &initial_probe);
        let risk_guard = Arc::new(RiskGuard::new(
            initial_probe,
            config.block_on_risk_drift,
            config.strict_version_guard,
        ));
        let guard_snap = risk_guard.snapshot();

        let initial_signed_date =
            chrono::NaiveDate::parse_from_str(config.last_signin_date.trim(), "%Y-%m-%d").ok();

        let http = config::http_client();
        let shared = Arc::new(Shared {
            status: Mutex::new(StatusSnapshot::default()),
            account: Mutex::new(None),
            http,
            risk_guard,
            baseline_version: Mutex::new(baseline),
            auto_signin: AtomicBool::new(config.auto_signin),
            auto_signin_time: Mutex::new(config.auto_signin_time.clone()),
            hidden_to_tray: AtomicBool::new(false),
            signed_date: Mutex::new(initial_signed_date),
            signin_retry_after: Mutex::new(None),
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
        let hidden_to_tray = start_hidden && tray.is_some();
        let mut app = Self {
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
            guard_snap,
            tab: Tab::Overview,
            toast: None,
            pending_copy: None,
            tray,
            tray_ids,
            tray_events,
            allow_close: false,
            hidden_to_tray,
            initial_tray_hide_checks: if hidden_to_tray { 5 } else { 0 },
            quit_pending: false,
            auto_started: false,
            restart_at: None,
        };
        if app.hidden_to_tray {
            app.shared.hidden_to_tray.store(true, Ordering::Relaxed);
            // 提前置透明防启动闪屏；首帧 update() 会再补一次确保 winit 显示窗口后移除任务栏按钮
            win_set_tray_hidden(true);
            tracing::info!("已隐藏到系统托盘启动");
        }
        app.maybe_auto_start();
        app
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
        let risk_guard = self.shared.risk_guard.clone();
        self.starting = true;
        self.gateway_error = None;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.start_rx = Some(rx);
        tracing::info!("正在启动网关 {}:{}", cfg.bind, cfg.port);

        self.rt.spawn(async move {
            let result = async {
                let state = Arc::new(gateway::AppState::new(
                    account,
                    config::http_client(),
                    risk_guard,
                ));
                state.set_local_key(Some(cfg.local_key.clone()));
                state.set_min_credits(cfg.min_credits);
                state.set_model_policy(cfg.default_model.clone(), cfg.force_model);
                let handle = gateway::start(state.clone(), &cfg.bind, cfg.port)
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                tracing::info!("网关已监听 http://{}", handle.addr);
                if let Err(e) = state.bootstrap().await {
                    tracing::warn!("启动自检失败（不影响服务）: {e:#}");
                } else {
                    tracing::info!("启动自检完成（凭据 / 积分）");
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
        let has_account = self
            .shared
            .account
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        if has_account {
            self.start_gateway();
        }
    }

    // ----- 配置 / 凭据 / 风控检测 -----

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
        c.block_on_risk_drift = self.edit.block_on_risk_drift;
        c.strict_version_guard = self.edit.strict_version_guard;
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
            if let Ok(a) =
                Account::from_load_with(self.config.max_concurrent, self.config.min_interval_ms)
            {
                if let Ok(mut g) = self.shared.account.lock() {
                    *g = Some(Arc::new(a));
                }
            }
        }

        self.shared.risk_guard.set_policy(
            self.config.block_on_risk_drift,
            self.config.strict_version_guard,
        );

        match self.config.save() {
            Ok(_) => {
                if self.config.auto_start_on_boot != prev.auto_start_on_boot {
                    apply_auto_start(self.config.auto_start_on_boot);
                }
                self.shared
                    .auto_signin
                    .store(self.config.auto_signin, Ordering::Relaxed);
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

    pub(super) fn save_model_policy_live(&mut self) {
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

    fn reprobe_desktop(&mut self) {
        let baseline = self.config.effective_baseline_version().to_string();
        if let Ok(mut b) = self.shared.baseline_version.lock() {
            *b = baseline.clone();
        }
        let report = desktop::probe_desktop(&baseline);
        log_probe_report("手动检测", &report);
        let msg = match report.level {
            DriftLevel::Safe => format!(
                "桌面端检测正常（v{}）",
                report.installed_version.as_deref().unwrap_or("未检测到")
            ),
            DriftLevel::VersionChanged => format!(
                "检测到桌面端已升级：v{}",
                report.installed_version.as_deref().unwrap_or("unknown")
            ),
            DriftLevel::RiskDrift => {
                format!("检测到 {} 项协议/风控漂移", report.drift_items.len())
            }
        };
        self.shared.risk_guard.update_probe(report);
        self.guard_snap = self.shared.risk_guard.snapshot();
        self.toast = Some((msg, Instant::now()));
    }

    fn ack_desktop_version(&mut self) {
        let Some(ver) = self.guard_snap.probe.installed_version.clone() else {
            return;
        };
        self.config.acknowledged_desktop_version = ver.clone();
        if let Ok(mut b) = self.shared.baseline_version.lock() {
            *b = ver.clone();
        }
        if let Err(e) = self.config.save() {
            tracing::warn!("保存确认版本失败: {e:#}");
        }
        let report = desktop::probe_desktop(&ver);
        self.shared.risk_guard.update_probe(report);
        self.guard_snap = self.shared.risk_guard.snapshot();
        tracing::info!("已确认 MiniMax 桌面端基线版本为 v{ver}");
        self.toast = Some((format!("已确认桌面端版本 v{ver}"), Instant::now()));
    }

    fn bypass_drift(&mut self) {
        self.shared.risk_guard.set_drift_bypass(true);
        self.guard_snap = self.shared.risk_guard.snapshot();
        tracing::warn!("用户手动临时放行了桌面端协议漂移阻断（请尽快升级适配）");
        self.toast = Some(("已临时放行转发（请留意风控风险）".into(), Instant::now()));
    }

    fn clear_circuit(&mut self) {
        self.shared.risk_guard.clear_circuit();
        self.guard_snap = self.shared.risk_guard.snapshot();
        tracing::info!("用户手动解除了运行时风控熔断");
        self.toast = Some(("已解除风控熔断并恢复转发".into(), Instant::now()));
    }

    fn reload_auth(&mut self) {
        let (models, _) = config::load_desktop_models();
        self.desktop_models = models;
        let baseline = self.config.effective_baseline_version().to_string();
        let report = desktop::probe_desktop(&baseline);
        self.shared.risk_guard.update_probe(report);

        let existing = self.shared.account.lock().ok().and_then(|g| g.clone());
        if let Some(acc) = existing {
            match self.rt.block_on(acc.auth.reload_from_file()) {
                Ok(()) => {
                    self.auth_error = None;
                    tracing::info!("已重新读取桌面端凭据");
                    if self.server.is_none() && !self.starting {
                        self.toast = Some(("已重新读取凭据，正在启动网关".into(), Instant::now()));
                        self.start_gateway();
                    } else {
                        self.refresh_credits_with_toast("已同步凭据，正在刷新额度...", true);
                    }
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    self.auth_error = Some(msg.clone());
                    tracing::warn!("读取凭据失败: {msg}");
                    self.toast = Some((format!("读取凭据失败: {msg}"), Instant::now()));
                }
            }
            return;
        }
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
                    self.refresh_credits_with_toast("已同步凭据，正在刷新额度...", true);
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
        self.refresh_credits_with_toast("正在刷新额度...", true);
    }

    fn refresh_credits_with_toast(&mut self, toast_msg: &str, force_signin: bool) {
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
            let res = fetch_credits_and_signin(&shared, &acc, force_signin).await;
            if let Ok(mut st) = shared.status.lock() {
                match res {
                    Ok((c, si)) => {
                        st.credits = Some(c);
                        if let Some(si) = si {
                            st.signin = Some(si);
                        }
                        st.credits_error = None;
                        st.credits_at = Some(Instant::now());
                    }
                    Err(e) => st.credits_error = Some(format!("{e:#}")),
                }
            }
        });
    }

    pub(super) fn apply(&mut self, action: Action) {
        match action {
            Action::RetryGateway => {
                if self.server.is_none() && !self.starting {
                    self.start_gateway();
                }
            }
            Action::SaveConfig => {
                self.save_config();
            }
            Action::ReloadAuth => self.reload_auth(),
            Action::ReprobeDesktop => self.reprobe_desktop(),
            Action::AckDesktopVersion => self.ack_desktop_version(),
            Action::BypassDrift => self.bypass_drift(),
            Action::ClearCircuit => self.clear_circuit(),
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
        let was_hidden = self.hidden_to_tray;
        self.hidden_to_tray = false;
        self.initial_tray_hide_checks = 0;
        self.shared.hidden_to_tray.store(false, Ordering::Relaxed);
        if was_hidden {
            win_set_tray_hidden(false);
        } else {
            win_bring_to_front();
        }
        #[cfg(not(windows))]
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
            // 真正退出时立即释放托盘图标并优雅停服，避免残留幽灵托盘图标
            self.stop_gateway();
            self.tray.take();
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.hidden_to_tray = true;
        self.initial_tray_hide_checks = 0;
        self.shared.hidden_to_tray.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        win_set_tray_hidden(true);
        #[cfg(not(windows))]
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        tracing::info!("窗口已最小化到系统托盘");
    }

    /// 持久化今日已签到日期（仅在变化时写一次 config.json）
    fn sync_persisted_signin_date(&mut self) {
        let Some(date) = self.shared.signed_date.lock().ok().and_then(|g| *g) else {
            return;
        };
        let formatted = date.format("%Y-%m-%d").to_string();
        if self.config.last_signin_date != formatted {
            self.config.last_signin_date = formatted;
            if let Err(e) = self.config.save() {
                tracing::warn!("持久化签到日期失败: {e:#}");
            }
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
        self.guard_snap = self.shared.risk_guard.snapshot();
        self.sync_persisted_signin_date();

        self.pump_tray(ctx);
        if self.hidden_to_tray && self.initial_tray_hide_checks > 0 {
            if !win_is_tray_hidden() {
                win_set_tray_hidden(true);
            }
            self.initial_tray_hide_checks -= 1;
        }
        self.poll_gateway_start();
        self.handle_close(ctx);
        self.maybe_auto_start();
        self.maybe_restart();

        if self.quit_pending {
            self.quit_pending = false;
            self.allow_close = true;
            self.stop_gateway();
            self.tray.take();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            std::thread::sleep(Duration::from_millis(150));
            std::process::exit(0);
        }

        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        if self.hidden_to_tray || minimized {
            if self.starting || self.restart_at.is_some() || self.initial_tray_hide_checks > 0 {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
            return;
        }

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
            self.toast = Some((
                format!("已复制：{}", theme::first_line(&text)),
                Instant::now(),
            ));
        }
        if let Some((_, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(4) {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

// ---------- 后台任务：凭据同步 + 额度/签到 + 桌面端升级监控 ----------

fn log_probe_report(tag: &str, report: &crate::domain::risk::DesktopProbeReport) {
    let ver = report.installed_version.as_deref().unwrap_or("未检测到");
    match report.level {
        DriftLevel::Safe => {
            tracing::info!(
                "[{tag}] MiniMax 桌面端检测正常: v{} (基线 {}, {} 个 X-Mavis 头)",
                ver,
                report.baseline_version,
                report.detected_headers.len()
            );
        }
        DriftLevel::VersionChanged => {
            tracing::warn!(
                "[{tag}] 检测到 MiniMax 桌面端升级: {} -> {}（暂未发现协议/风控漂移）",
                report.baseline_version,
                ver
            );
        }
        DriftLevel::RiskDrift => {
            tracing::error!(
                "[{tag}] 检测到 MiniMax 桌面端协议/风控漂移 (v{}): {}",
                ver,
                report.drift_items.join(" | ")
            );
        }
    }
}

async fn fetch_credits_and_signin(
    shared: &Shared,
    acc: &Account,
    force_signin: bool,
) -> anyhow::Result<(CreditSnapshot, Option<SigninStatus>)> {
    let token = acc.auth.access_token().await?;
    let mut c = billing::membership_info(&shared.http, &token).await?;
    let today = chrono::Local::now().date_naive();
    let already_signed_today = shared.signed_date.lock().ok().and_then(|g| *g) == Some(today);
    if !force_signin && already_signed_today {
        return Ok((c, None));
    }
    let mut si = billing::signin_status(&shared.http, &token).await;
    let auto = shared.auto_signin.load(Ordering::Relaxed);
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
    let in_backoff = shared
        .signin_retry_after
        .lock()
        .ok()
        .and_then(|g| *g)
        .map(|until| Instant::now() < until)
        .unwrap_or(false);
    if auto && time_reached && !in_backoff && si.cycle_len.is_some() && !si.signed_today {
        match billing::claim_signin(&shared.http, &token).await {
            Ok(updated) => {
                si = updated;
                if let Ok(mut b) = shared.signin_retry_after.lock() {
                    *b = None;
                }
                tracing::info!("自动签到成功");
                if let Ok(refreshed) = billing::membership_info(&shared.http, &token).await {
                    c = refreshed;
                }
            }
            Err(e) => {
                tracing::warn!("自动签到失败（15 分钟后重试）: {e:#}");
                if let Ok(mut b) = shared.signin_retry_after.lock() {
                    *b = Some(Instant::now() + SIGNIN_RETRY_BACKOFF);
                }
            }
        }
    }
    if si.signed_today {
        if let Ok(mut g) = shared.signed_date.lock() {
            *g = Some(today);
        }
    }
    Ok((c, Some(si)))
}

fn spawn_status_loop(rt: tokio::runtime::Handle, shared: Arc<Shared>) {
    rt.spawn(async move {
        let mut tick: u64 = 0;
        let mut last_credits_poll: Option<Instant> = None;
        let mut last_probe_stamp = ProbeStamp::current();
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
                let hidden = shared.hidden_to_tray.load(Ordering::Relaxed);
                let poll_interval = if hidden {
                    Duration::from_secs(300)
                } else {
                    Duration::from_secs(180)
                };
                let due = last_credits_poll
                    .map(|t| t.elapsed() >= poll_interval)
                    .unwrap_or(true);
                if due {
                    last_credits_poll = Some(Instant::now());
                    let res = fetch_credits_and_signin(&shared, &acc, false).await;
                    if let Ok(mut st) = shared.status.lock() {
                        match res {
                            Ok((c, si)) => {
                                st.credits = Some(c);
                                if let Some(si) = si {
                                    st.signin = Some(si);
                                }
                                st.credits_error = None;
                                st.credits_at = Some(Instant::now());
                            }
                            Err(e) => st.credits_error = Some(format!("{e:#}")),
                        }
                    }
                }
            }
            if tick % 30 == 0 {
                let summary = telemetry::today_summary();
                if let Ok(mut st) = shared.status.lock() {
                    st.usage_today = summary;
                }
            }
            // 每 60s 检查桌面端 app.asar / config.yaml / auth.json 是否发生升级变更
            if tick > 0 && tick % 60 == 0 {
                let cur_stamp = ProbeStamp::current();
                if cur_stamp != last_probe_stamp {
                    last_probe_stamp = cur_stamp;
                    let baseline = shared
                        .baseline_version
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_else(|_| config::BASELINE_DESKTOP_VERSION.to_string());
                    if let Ok(report) =
                        tokio::task::spawn_blocking(move || desktop::probe_desktop(&baseline)).await
                    {
                        log_probe_report("后台巡检", &report);
                        shared.risk_guard.update_probe(report);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            tick = tick.wrapping_add(1);
        }
    });
}
