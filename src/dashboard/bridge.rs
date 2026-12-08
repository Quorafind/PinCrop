//! 桌面管理面板（cpui 主线程）与 PinCrop 核心 STA 线程之间的无阻塞双向状态桥接。

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

use cpui::{Bitmap, Waker};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, IsWindowVisible, PostMessageW, SW_HIDE, SW_RESTORE, SW_SHOW,
        ShowWindowAsync, WM_APP,
    },
};

use crate::{
    terminal::TerminalKind,
    updater::UpdateCheckState,
    window::{
        hotkey::{HotkeyAction, HotkeyBinding, HotkeyConfig},
        window_thumb::WindowPreviewState,
    },
};

/// 桌面面板向核心线程派发命令的 Win32 通知消息（发往 `host_hwnd`）。
pub const WM_APP_DASHBOARD_CMD: u32 = WM_APP + 251;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveFloatKind {
    Window,
    Monitor,
    Terminal,
    ChromeTab,
}

impl ActiveFloatKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Window => "窗口",
            Self::Monitor => "屏幕",
            Self::Terminal => "终端",
            Self::ChromeTab => "网页",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFloatItem {
    pub id: usize,
    pub kind: ActiveFloatKind,
    pub title: String,
    pub source_desc: String,
    pub width: i32,
    pub height: i32,
    pub mode_label: &'static str,
    pub opacity_pct: u8,
    pub always_on_top: bool,
    pub visible: bool,
    pub interact_enabled: bool,
    pub paused: bool,
    pub click_through: bool,
    pub shadow_enabled: bool,
    pub show_cursor: bool,
    pub is_cropped: bool,
    pub follow_app: bool,
    pub source_hwnd: Option<isize>,
    pub source_shell_pid: Option<u32>,
    pub source_chrome_tab_id: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct TargetWindowItem {
    pub hwnd_raw: isize,
    pub app_name: String,
    pub app_key: String,
    pub title: String,
    pub minimized: bool,
    pub peer_count: usize,
}

#[derive(Debug, Clone)]
pub struct TargetTerminalItem {
    pub shell_pid: u32,
    pub shell_name: String,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub kind: TerminalKind,
    pub preview_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetChromeTabItem {
    pub tab_id: u32,
    pub title: String,
    pub url: String,
    pub domain: String,
    pub active: bool,
    pub capturing: bool,
}

/// 从完整 URL 提取简洁域名（用于网页标签副标题展示，零外部依赖）。
pub fn extract_url_domain(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return trimmed.to_string();
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches("www.");
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        host.to_string()
    } else if host.is_empty() {
        format!("{scheme}://")
    } else {
        format!("{scheme}://{host}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspacePreviewBox {
    /// 相对工作区所在显示器边界的归一化位置与尺寸（0.0 ~ 1.0）。
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub kind: ActiveFloatKind,
}

#[derive(Debug, Clone)]
pub struct SavedWorkspaceItem {
    pub index: usize,
    pub name: String,
    pub meta: String,
    pub preview_boxes: Vec<WorkspacePreviewBox>,
}

#[derive(Debug, Clone)]
pub struct SavedBookmarkItem {
    pub index: usize,
    pub name: String,
    pub kind: ActiveFloatKind,
    pub kind_label: &'static str,
    pub size_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalPreviewSpan {
    pub text: String,
    pub rgb: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalPreviewLine {
    pub spans: Vec<TerminalPreviewSpan>,
}

/// 活跃浮窗在管理面板中的实际渲染视图快照。
#[derive(Debug, Clone, PartialEq)]
pub enum FloatLivePreview {
    /// WGC 窗口/屏幕或 Chrome 网页裁剪后的实时 16:9 位图。
    Image(Bitmap),
    /// Terminal 浮窗按当前实际裁剪/滚动位置提取的 16 色矢量文本视图。
    Terminal { lines: Vec<TerminalPreviewLine> },
}

#[derive(Debug, Clone)]
pub struct DashboardSnapshot {
    pub floats: Vec<ActiveFloatItem>,
    pub float_previews: HashMap<usize, FloatLivePreview>,
    pub all_hidden: bool,
    pub has_click_through: bool,
    pub chrome_connected: bool,
    pub chrome_port: u16,
    pub chrome_tabs: Vec<TargetChromeTabItem>,
    pub terminals: Vec<TargetTerminalItem>,
    pub windows: Vec<TargetWindowItem>,
    pub window_previews: HashMap<isize, WindowPreviewState>,
    pub sampling_in_progress: bool,
    pub last_sampled_at: Option<Instant>,
    pub workspaces: Vec<SavedWorkspaceItem>,
    pub bookmarks: Vec<SavedBookmarkItem>,
    pub hotkeys: HotkeyConfig,
    pub hotkey_ok: [bool; HotkeyAction::COUNT],
    pub hide_from_capture: bool,
    pub keep_alive_minimized: bool,
    pub update_state: UpdateCheckState,
    pub status_notice: Option<String>,
    pub hotkey_notice: Option<String>,
}

impl Default for DashboardSnapshot {
    fn default() -> Self {
        Self {
            floats: Vec::new(),
            float_previews: HashMap::new(),
            all_hidden: false,
            has_click_through: false,
            chrome_connected: false,
            chrome_port: 0,
            chrome_tabs: Vec::new(),
            terminals: Vec::new(),
            windows: Vec::new(),
            window_previews: HashMap::new(),
            sampling_in_progress: false,
            last_sampled_at: None,
            workspaces: Vec::new(),
            bookmarks: Vec::new(),
            hotkeys: HotkeyConfig::default(),
            hotkey_ok: [true; HotkeyAction::COUNT],
            hide_from_capture: false,
            keep_alive_minimized: true,
            update_state: UpdateCheckState::Idle,
            status_notice: None,
            hotkey_notice: None,
        }
    }
}

/// 面板发往核心 STA 线程的控制指令。
#[derive(Debug, Clone)]
pub enum UiCommand {
    OpenPicker,
    RefreshTargets,
    RefreshActivePreviews,
    CreateForTerminal {
        shell_pid: u32,
        shell_name: String,
        title: String,
        cols: usize,
        rows: usize,
        kind: TerminalKind,
    },
    CreateForApp {
        app_key: String,
    },
    CreateForWindow {
        hwnd_raw: isize,
    },
    ChromeFocusTabForCapture {
        tab_id: u32,
    },
    ChromeReselectTab {
        tab_id: u32,
    },
    ChromeFocusTab {
        tab_id: u32,
    },
    ChromeStopTab {
        tab_id: u32,
    },
    ToggleAllVisibility,
    EscapeClickThrough,
    #[allow(dead_code)]
    CloseAllFloats,
    FloatToggleInteract(usize),
    FloatTogglePause(usize),
    FloatToggleThrough(usize),
    FloatToggleShadow(usize),
    FloatToggleCursor(usize),
    FloatResetCrop(usize),
    FloatLocate(usize),
    FloatToggleVisible(usize),
    FloatBookmark(usize),
    FloatClose(usize),
    SaveWorkspace(String),
    OpenWorkspace(usize),
    DeleteWorkspace(usize),
    OpenBookmark(usize),
    DeleteBookmark(usize),
    SetHotkeysSuspended(bool),
    UpdateHotkey {
        action: HotkeyAction,
        binding: HotkeyBinding,
    },
    ResetHotkeys,
    SetHideFromCapture(bool),
    SetKeepAliveMinimized(bool),
    CheckForUpdates,
    OpenExternalUrl(String),
    CopyText(String),
    OpenConfigDir,
    OpenChromeExtensionDir,
    ExitApp,
}

struct DashboardShared {
    host_hwnd_raw: AtomicUsize,
    gui_hwnd_raw: AtomicUsize,
    should_quit: AtomicBool,
    pending_focus: AtomicBool,
    active_page_visible: AtomicBool,
    waker: Mutex<Option<Waker>>,
    commands: Mutex<VecDeque<UiCommand>>,
    snapshot: Mutex<DashboardSnapshot>,
}

/// 跨线程轻量句柄：主线程 `cpui` 与核心 STA 线程共享同一份状态与命令通道。
#[derive(Clone)]
pub struct DashboardBridge {
    shared: Arc<DashboardShared>,
}

impl DashboardBridge {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(DashboardShared {
                host_hwnd_raw: AtomicUsize::new(0),
                gui_hwnd_raw: AtomicUsize::new(0),
                should_quit: AtomicBool::new(false),
                pending_focus: AtomicBool::new(false),
                active_page_visible: AtomicBool::new(true),
                waker: Mutex::new(None),
                commands: Mutex::new(VecDeque::new()),
                snapshot: Mutex::new(DashboardSnapshot::default()),
            }),
        }
    }

    pub fn set_host_hwnd(&self, hwnd: HWND) {
        self.shared
            .host_hwnd_raw
            .store(hwnd.0 as usize, Ordering::Release);
    }

    pub fn set_gui_hwnd(&self, hwnd: HWND) {
        self.shared
            .gui_hwnd_raw
            .store(hwnd.0 as usize, Ordering::Release);
    }

    pub fn gui_hwnd(&self) -> Option<HWND> {
        let raw = self.shared.gui_hwnd_raw.load(Ordering::Acquire);
        (raw != 0).then_some(HWND(raw as *mut _))
    }

    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut slot) = self.shared.waker.lock() {
            *slot = Some(waker);
        }
    }

    pub fn wake_gui(&self) {
        if let Ok(slot) = self.shared.waker.lock() {
            if let Some(w) = slot.as_ref() {
                w.wake();
            }
        }
    }

    pub fn is_gui_visible(&self) -> bool {
        let Some(hwnd) = self.gui_hwnd() else {
            return false;
        };
        unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
    }

    pub fn set_active_page_visible(&self, visible: bool) {
        self.shared
            .active_page_visible
            .store(visible, Ordering::Release);
    }

    pub fn is_active_page_visible(&self) -> bool {
        self.shared.active_page_visible.load(Ordering::Acquire)
    }

    /// 非阻塞唤起并置前桌面管理面板（杜绝跨线程同步 `ShowWindow` 死锁；保留原有最大化状态）。
    pub fn show_and_focus_gui(&self) {
        if let Some(hwnd) = self.gui_hwnd() {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindowAsync(hwnd, SW_SHOW);
                }
            }
            self.shared.pending_focus.store(true, Ordering::Release);
            self.wake_gui();
        }
    }

    /// 托盘左键单击切换：若面板正在前台显示则收起到托盘，否则立即唤出并聚焦。
    pub fn toggle_gui_visibility(&self) {
        let Some(hwnd) = self.gui_hwnd() else {
            return;
        };
        let is_front = unsafe {
            IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && GetForegroundWindow() == hwnd
        };
        if is_front {
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
            }
        } else {
            self.show_and_focus_gui();
        }
    }

    pub fn take_pending_focus(&self) -> bool {
        self.shared.pending_focus.swap(false, Ordering::AcqRel)
    }

    pub fn request_quit(&self) {
        self.shared.should_quit.store(true, Ordering::Release);
        self.wake_gui();
    }

    pub fn should_quit(&self) -> bool {
        self.shared.should_quit.load(Ordering::Acquire)
    }

    pub fn send_command(&self, cmd: UiCommand) {
        if let Ok(mut q) = self.shared.commands.lock() {
            q.push_back(cmd);
        }
        let host = self.shared.host_hwnd_raw.load(Ordering::Acquire);
        if host != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(host as *mut _)),
                    WM_APP_DASHBOARD_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn drain_commands(&self) -> Vec<UiCommand> {
        let Ok(mut q) = self.shared.commands.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }

    pub fn merge_window_previews(
        &self,
        updates: Vec<(isize, WindowPreviewState)>,
        finished: bool,
    ) {
        if let Ok(mut guard) = self.shared.snapshot.lock() {
            for (hwnd, state) in updates {
                guard.window_previews.insert(hwnd, state);
            }
            if finished {
                guard.sampling_in_progress = false;
                guard.last_sampled_at = Some(Instant::now());
            }
        }
        self.wake_gui();
    }

    pub fn merge_terminal_previews(&self, updates: Vec<(u32, Vec<String>)>) {
        if updates.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.shared.snapshot.lock() {
            for (pid, lines) in updates {
                if let Some(term) = guard.terminals.iter_mut().find(|t| t.shell_pid == pid) {
                    term.preview_lines = lines;
                }
            }
        }
        self.wake_gui();
    }

    pub fn merge_float_previews(
        &self,
        live_ids: &HashSet<usize>,
        updates: Vec<(usize, FloatLivePreview)>,
    ) {
        let mut changed = false;
        if let Ok(mut guard) = self.shared.snapshot.lock() {
            let before = guard.float_previews.len();
            guard.float_previews.retain(|id, _| live_ids.contains(id));
            if guard.float_previews.len() != before {
                changed = true;
            }
            for (id, preview) in updates {
                guard.float_previews.insert(id, preview);
                changed = true;
            }
        }
        if changed {
            self.wake_gui();
        }
    }

    pub fn set_update_state(&self, state: UpdateCheckState) {
        if let Ok(mut guard) = self.shared.snapshot.lock() {
            guard.update_state = state;
        }
        self.wake_gui();
    }

    pub fn update_snapshot(&self, update: impl FnOnce(&mut DashboardSnapshot)) {
        if let Ok(mut guard) = self.shared.snapshot.lock() {
            update(&mut guard);
        }
        self.wake_gui();
    }

    pub fn read_snapshot(&self) -> DashboardSnapshot {
        self.shared
            .snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_queues_commands_and_updates_snapshot_safely() {
        let bridge = DashboardBridge::new();
        bridge.send_command(UiCommand::OpenPicker);
        bridge.send_command(UiCommand::FloatToggleInteract(7));
        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 2);
        assert!(matches!(cmds[0], UiCommand::OpenPicker));
        assert!(matches!(cmds[1], UiCommand::FloatToggleInteract(7)));

        bridge.update_snapshot(|s| {
            s.chrome_connected = true;
            s.chrome_port = 43827;
            s.floats.push(ActiveFloatItem {
                id: 1,
                kind: ActiveFloatKind::Terminal,
                title: "pwsh".to_string(),
                source_desc: "Windows Terminal · pwsh".to_string(),
                width: 880,
                height: 420,
                mode_label: "终端矢量渲染",
                opacity_pct: 92,
                always_on_top: true,
                visible: true,
                interact_enabled: true,
                paused: false,
                click_through: false,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: false,
                follow_app: false,
                source_hwnd: None,
                source_shell_pid: Some(4321),
                source_chrome_tab_id: None,
            });
        });
        let snap = bridge.read_snapshot();
        assert!(snap.chrome_connected);
        assert_eq!(snap.floats.len(), 1);
        assert_eq!(snap.floats[0].kind.label(), "终端");
    }
}
