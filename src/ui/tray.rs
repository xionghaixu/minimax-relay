// ui/tray.rs - 系统托盘、日志环形缓冲、开机自启动与 Windows 窗口隐藏/恢复封装
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::{self, AppConfig};
use crate::ui::theme::make_icon_rgba;

// ---------- 日志环形缓冲（按天复用文件句柄） ----------

#[derive(Clone, Default)]
pub struct LogBuffer {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl LogBuffer {
    pub fn tail(&self, n: usize) -> Vec<String> {
        let q = match self.lines.lock() {
            Ok(q) => q,
            Err(_) => return Vec::new(),
        };
        let start = q.len().saturating_sub(n);
        q.iter().skip(start).cloned().collect()
    }

    pub fn clear(&self) {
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
    use std::io::Write;
    static LOG_FILE: std::sync::OnceLock<Mutex<Option<(String, std::fs::File)>>> =
        std::sync::OnceLock::new();
    let store = LOG_FILE.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = store.lock() else {
        return;
    };
    let now = chrono::Local::now();
    let day = now.format("%Y%m%d").to_string();
    let need_open = guard.as_ref().map(|(d, _)| d != &day).unwrap_or(true);
    if need_open {
        let dir = config::logs_dir();
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(format!("minimax-relay-{day}.log"));
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            Ok(f) => *guard = Some((day, f)),
            Err(_) => return,
        }
    }
    if let Some((_, f)) = guard.as_mut() {
        let ts = now.format("%Y-%m-%d %H:%M:%S%.3f");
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

pub fn init_logging(logs: &LogBuffer) {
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

// ---------- 托盘 ----------

pub enum TrayMsg {
    Show,
    Menu(MenuId),
}

pub struct TrayHandles {
    pub show: MenuId,
    pub auto_start: MenuId,
    pub minimize: MenuId,
    pub quit: MenuId,
    pub auto_start_item: CheckMenuItem,
    pub minimize_item: CheckMenuItem,
}

pub fn create_tray(config: &AppConfig) -> Option<(TrayIcon, TrayHandles)> {
    let icon = tray_icon::Icon::from_rgba(make_icon_rgba(32), 32, 32).ok()?;
    let menu = Menu::new();
    let show = MenuItem::new("显示主窗口", true, None);
    let auto_start = CheckMenuItem::new("开机自启动", true, config.auto_start_on_boot, None);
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

pub fn spawn_tray_poller(queue: Arc<Mutex<Vec<TrayMsg>>>, ctx: egui::Context) {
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

// ---------- Windows：开机自启动 / 托盘隐藏 / 控制台隐藏 / MessageBox ----------

#[cfg(windows)]
pub fn apply_auto_start(enabled: bool) {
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
pub fn apply_auto_start(_enabled: bool) {}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetConsoleWindow() -> isize;
        pub fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        pub fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        pub fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        pub fn SetForegroundWindow(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn FindWindowExW(
            parent: isize,
            child_after: isize,
            class_name: *const u16,
            window_name: *const u16,
        ) -> isize;
        pub fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        #[cfg(target_pointer_width = "64")]
        pub fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        #[cfg(target_pointer_width = "64")]
        pub fn SetWindowLongPtrW(hwnd: isize, index: i32, new_long: isize) -> isize;
        pub fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, alpha: u8, flags: u32) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        pub fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
}

#[cfg(windows)]
fn find_main_hwnd() -> isize {
    let title: Vec<u16> = "MiniMax Relay"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let my_pid = win::GetCurrentProcessId();
        let mut hwnd = 0isize;
        loop {
            hwnd = win::FindWindowExW(0, hwnd, std::ptr::null(), title.as_ptr());
            if hwnd == 0 {
                return 0;
            }
            let mut pid = 0u32;
            win::GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == my_pid {
                return hwnd;
            }
        }
    }
}

/// Windows 托盘隐藏/恢复（必须在 UI 主线程调用）：
/// 通过短暂 SW_HIDE → 修改 WS_EX_APPWINDOW / WS_EX_TOOLWINDOW → SW_SHOWNOACTIVATE，
/// 让 Windows Shell（explorer.exe）真正移除任务栏与 Alt+Tab 按钮，
/// 同时保持窗口最终仍为 WS_VISIBLE + alpha=0 + 鼠标穿透，避免 eframe 0.32 长期 SW_HIDE 吃 CPU。
#[cfg(windows)]
pub fn win_set_tray_hidden(hidden: bool) -> bool {
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TRANSPARENT: isize = 0x0000_0020;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    const WS_EX_LAYERED: isize = 0x0008_0000;
    const WS_EX_NOACTIVATE: isize = 0x0800_0000;
    const LWA_ALPHA: u32 = 0x2;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    let hwnd = find_main_hwnd();
    if hwnd == 0 {
        return false;
    }
    unsafe {
        #[cfg(target_pointer_width = "64")]
        {
            let cur = win::GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let hide_mask = WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
            let swp_flags =
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
            if hidden {
                // 先置全透明，避免 SW_HIDE / 样式切换时闪屏
                win::SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cur | WS_EX_LAYERED);
                win::SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
                // 短暂 SW_HIDE → 清除 WS_EX_APPWINDOW 并设为 WS_EX_TOOLWINDOW → SW_SHOWNOACTIVATE
                // 通知任务栏彻底移除按钮且从 Alt+Tab 隐藏，同时不让 eframe 停留在 SW_HIDE 状态
                win::ShowWindow(hwnd, SW_HIDE);
                win::SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (cur & !WS_EX_APPWINDOW) | hide_mask);
                win::SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
                win::SetWindowPos(hwnd, 0, 0, 0, 0, 0, swp_flags);
                win::ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                win::ShowWindow(hwnd, SW_HIDE);
                win::SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                win::SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (cur & !hide_mask) | WS_EX_APPWINDOW);
                win::SetWindowPos(hwnd, 0, 0, 0, 0, 0, swp_flags);
                if win::IsIconic(hwnd) != 0 {
                    win::ShowWindow(hwnd, SW_RESTORE);
                } else {
                    win::ShowWindow(hwnd, SW_SHOW);
                }
                win::SetForegroundWindow(hwnd);
            }
        }
    }
    true
}

/// 检查主窗口是否已处于托盘隐藏样式（含 WS_EX_TOOLWINDOW 且不含 WS_EX_APPWINDOW）
#[cfg(windows)]
pub fn win_is_tray_hidden() -> bool {
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    const WS_EX_LAYERED: isize = 0x0008_0000;
    let hwnd = find_main_hwnd();
    if hwnd == 0 {
        return false;
    }
    #[cfg(target_pointer_width = "64")]
    unsafe {
        let cur = win::GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        (cur & WS_EX_TOOLWINDOW) != 0 && (cur & WS_EX_LAYERED) != 0 && (cur & WS_EX_APPWINDOW) == 0
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        true
    }
}

/// 窗口未隐藏到托盘（仅普通最小化或在后台）时平滑前置，避免不必要的任务栏闪烁
#[cfg(windows)]
pub fn win_bring_to_front() {
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    let hwnd = find_main_hwnd();
    if hwnd == 0 {
        return;
    }
    unsafe {
        if win::IsIconic(hwnd) != 0 {
            win::ShowWindow(hwnd, SW_RESTORE);
        } else {
            win::ShowWindow(hwnd, SW_SHOW);
        }
        win::SetForegroundWindow(hwnd);
    }
}

#[cfg(not(windows))]
pub fn win_set_tray_hidden(_hidden: bool) -> bool {
    true
}

#[cfg(not(windows))]
pub fn win_is_tray_hidden() -> bool {
    true
}

#[cfg(not(windows))]
pub fn win_bring_to_front() {}

#[cfg(windows)]
pub fn hide_console_if_own() {
    const SW_HIDE: i32 = 0;
    unsafe {
        let hwnd = win::GetConsoleWindow();
        if hwnd == 0 {
            return;
        }
        let mut pids = [0u32; 2];
        let n = win::GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        if n <= 1 {
            win::ShowWindow(hwnd, SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
pub fn hide_console_if_own() {}

#[cfg(windows)]
pub fn message_box(title: &str, text: &str) {
    const MB_ICONINFORMATION: u32 = 0x40;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let t = wide(text);
    let c = wide(title);
    unsafe {
        win::MessageBoxW(0, t.as_ptr(), c.as_ptr(), MB_ICONINFORMATION);
    }
}

#[cfg(not(windows))]
pub fn message_box(_title: &str, _text: &str) {}
