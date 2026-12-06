//! 系统托盘图标、程序化 ARGB 图标绘制与动态浮窗 / 程序 / 窗口菜单。

use windows::{
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject, HGDIOBJ,
        },
        UI::{
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu,
                GetCursorPos, HICON, ICONINFO, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
                MF_STRING, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP,
            },
        },
    },
    core::{PCWSTR, Result, w},
};

use crate::{
    terminal::{TerminalKind, TerminalSessionInfo},
    window::window_list::{AppGroup, WindowInfo},
    workspace::{SavedSource, WorkspaceStore},
};

pub const WM_APP_TRAY: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;

pub const TRAY_CMD_OPEN_DASHBOARD: u32 = 2000;
pub const TRAY_CMD_NEW_FLOAT: u32 = 2001;
pub const TRAY_CMD_TOGGLE_ALL_VIS: u32 = 2002;
pub const TRAY_CMD_ESCAPE_THROUGH: u32 = 2003;
pub const TRAY_CMD_CLOSE_ALL: u32 = 2004;
pub const TRAY_CMD_SAVE_WORKSPACE: u32 = 2005;
pub const TRAY_CMD_OPEN_CONFIG_DIR: u32 = 2006;
pub const TRAY_CMD_OPEN_CHROME_EXT_DIR: u32 = 2007;
pub const TRAY_CMD_EXIT: u32 = 2099;

/// 按程序新建浮窗命令起始槽位（映射到 `app_groups[cmd - base]`）。
pub const TRAY_APP_CMD_BASE: u32 = 20000;
/// 按具体窗口新建浮窗命令起始槽位（映射到 `flat_windows[cmd - base]`）。
pub const TRAY_WIN_CMD_BASE: u32 = 30000;
/// 跟踪指定终端会话命令起始槽位（映射到 `term_sessions[cmd - base]`）。
pub const TRAY_TERM_CMD_BASE: u32 = 40000;
/// 打开 Workspace 命令槽位（45000..45999）。
pub const TRAY_WS_OPEN_BASE: u32 = 45000;
/// 打开单个收藏命令槽位（46000..46999）。
pub const TRAY_BM_OPEN_BASE: u32 = 46000;
/// 删除 Workspace 命令槽位（47000..47999）。
pub const TRAY_WS_DEL_BASE: u32 = 47000;
/// 删除单个收藏命令槽位（48000..48999）。
pub const TRAY_BM_DEL_BASE: u32 = 48000;

/// 每个活跃浮窗在托盘子菜单中占据 8 个连续命令槽位。
pub const TRAY_FLOAT_CMD_BASE: u32 = 10000;
pub const TRAY_FLOAT_STRIDE: u32 = 8;
pub const TRAY_FLOAT_OFF_PAUSE: u32 = 0;
pub const TRAY_FLOAT_OFF_THROUGH: u32 = 1;
pub const TRAY_FLOAT_OFF_SHADOW: u32 = 2;
pub const TRAY_FLOAT_OFF_RESET_CROP: u32 = 3;
pub const TRAY_FLOAT_OFF_BOOKMARK: u32 = 4;
pub const TRAY_FLOAT_OFF_CLOSE: u32 = 5;
pub const TRAY_FLOAT_OFF_INTERACT: u32 = 6;

pub struct FloatMenuEntry {
    pub id: usize,
    pub title: String,
    pub interact_enabled: bool,
    pub paused: bool,
    pub click_through: bool,
    pub shadow_enabled: bool,
    pub is_cropped: bool,
    pub follow_app: bool,
    pub is_terminal: bool,
    pub is_chrome_tab: bool,
}

pub enum TrayMenuAction {
    None,
    OpenDashboard,
    OpenPicker,
    CreateForTerminal(TerminalSessionInfo),
    CreateForApp(AppGroup),
    CreateForWindow(WindowInfo),
    SaveCurrentWorkspace,
    OpenWorkspace(usize),
    OpenBookmark(usize),
    DeleteWorkspace(usize),
    DeleteBookmark(usize),
    OpenConfigDir,
    OpenChromeExtensionDir,
    ToggleAllVisibility,
    EscapeClickThrough,
    CloseAll,
    Exit,
    FloatToggleInteract(usize),
    FloatTogglePause(usize),
    FloatToggleThrough(usize),
    FloatToggleShadow(usize),
    FloatResetCrop(usize),
    FloatBookmark(usize),
    FloatClose(usize),
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let icon = create_pip_icon()?;
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        write_wide_buf(&mut nid.szTip, "WinFloat - 左键管理面板 / 右键快捷菜单 (Ctrl+Alt+N)");

        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        Ok(Self { hwnd, icon, added })
    }

    pub fn update_tip(&self, new_float_hotkey: &str) {
        if !self.added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        let tip = format!("WinFloat - 左键管理面板 / 右键快捷菜单 ({new_float_hotkey})");
        write_wide_buf(&mut nid.szTip, &tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_balloon(&self, title: &str, body: &str) {
        if !self.added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        write_wide_buf(&mut nid.szInfoTitle, title);
        write_wide_buf(&mut nid.szInfo, body);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_menu_for_hwnd(
        hwnd: HWND,
        floats: &[FloatMenuEntry],
        app_groups: &[AppGroup],
        term_sessions: &[TerminalSessionInfo],
        store: &WorkspaceStore,
        all_hidden: bool,
        has_click_through: bool,
        chrome_ext_connected: bool,
        chrome_ws_port: u16,
    ) -> TrayMenuAction {
        let mut flat_windows: Vec<WindowInfo> = Vec::new();

        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return TrayMenuAction::None;
            };

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TRAY_CMD_OPEN_DASHBOARD as usize,
                w!("打开 WinFloat 管理面板"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            // 0. 跟踪 Windows Terminal 标签页 / 独立控制台终端（支持后台无遮挡实时跟踪与框选裁剪）
            if let Ok(term_menu) = CreatePopupMenu() {
                if term_sessions.is_empty() {
                    let _ = AppendMenuW(
                        term_menu,
                        MF_STRING | MF_GRAYED,
                        0,
                        w!("（未检测到运行中的终端会话）"),
                    );
                } else {
                    let mut saw_wt = false;
                    let mut sep_added = false;
                    for (idx, sess) in term_sessions.iter().take(48).enumerate() {
                        if sess.kind == TerminalKind::WindowsTerminal {
                            saw_wt = true;
                        } else if saw_wt && !sep_added {
                            let _ = AppendMenuW(term_menu, MF_SEPARATOR, 0, PCWSTR::null());
                            sep_added = true;
                        }
                        let prefix = match sess.kind {
                            TerminalKind::WindowsTerminal => "[WT]",
                            TerminalKind::StandaloneConsole => "[终端]",
                        };
                        let label = format!(
                            "{} {}  ({} · PID {})",
                            prefix,
                            truncate_chars(&sess.title, 34),
                            sess.shell_name,
                            sess.shell_pid
                        );
                        let wide = to_wide(&label);
                        let _ = AppendMenuW(
                            term_menu,
                            MF_STRING,
                            (TRAY_TERM_CMD_BASE + idx as u32) as usize,
                            PCWSTR(wide.as_ptr()),
                        );
                    }
                }
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    term_menu.0 as usize,
                    w!("跟踪 Windows Terminal / 控制台终端"),
                );
            }

            // 0.5 Chrome 扩展桥接状态与目录入口
            if let Ok(chrome_menu) = CreatePopupMenu() {
                let status_str = if chrome_ext_connected {
                    format!("🟢 已连接 Chrome 扩展 (127.0.0.1:{chrome_ws_port})")
                } else if chrome_ws_port > 0 {
                    format!("⚪ 等待扩展连接 (127.0.0.1:{chrome_ws_port})")
                } else {
                    "⚠ 本地桥接端口未启动".to_string()
                };
                let status_wide = to_wide(&status_str);
                let _ = AppendMenuW(
                    chrome_menu,
                    MF_STRING | MF_GRAYED,
                    0,
                    PCWSTR(status_wide.as_ptr()),
                );
                let _ = AppendMenuW(
                    chrome_menu,
                    MF_STRING | MF_GRAYED,
                    0,
                    w!("用法：在 Chrome 点击 WinFloat 扩展图标框选或投送任意标签页"),
                );
                let _ = AppendMenuW(chrome_menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(
                    chrome_menu,
                    MF_STRING,
                    TRAY_CMD_OPEN_CHROME_EXT_DIR as usize,
                    w!("📂 打开 Chrome 扩展目录 (chrome-extension)"),
                );
                let label = if chrome_ext_connected {
                    "🌐 Chrome 网页扩展（已连接）"
                } else {
                    "🌐 Chrome 网页扩展（待连接）"
                };
                let wide = to_wide(label);
                let _ = AppendMenuW(menu, MF_POPUP, chrome_menu.0 as usize, PCWSTR(wide.as_ptr()));
            }

            // 1. 按程序新建浮窗（以程序为标准，自动跟随该程序活跃窗口）
            if let Ok(app_menu) = CreatePopupMenu() {
                if app_groups.is_empty() {
                    let _ = AppendMenuW(app_menu, MF_STRING | MF_GRAYED, 0, w!("（暂无可采集程序）"));
                } else {
                    for (idx, grp) in app_groups.iter().take(40).enumerate() {
                        let first_title = grp
                            .windows
                            .first()
                            .map(|w| truncate_chars(&w.title, 26))
                            .unwrap_or_default();
                        let label = if grp.windows.len() > 1 {
                            format!("{} ({} 个窗口) — {}", grp.app_name, grp.windows.len(), first_title)
                        } else {
                            let min_tag = if grp.windows.first().is_some_and(|w| w.minimized) {
                                " [最小化]"
                            } else {
                                ""
                            };
                            format!("{} — {}{}", grp.app_name, first_title, min_tag)
                        };
                        let wide = to_wide(&label);
                        let _ = AppendMenuW(
                            app_menu,
                            MF_STRING,
                            (TRAY_APP_CMD_BASE + idx as u32) as usize,
                            PCWSTR(wide.as_ptr()),
                        );
                    }
                }
                let _ = AppendMenuW(menu, MF_POPUP, app_menu.0 as usize, w!("按程序新建浮窗（自动跟随）"));
            }

            // 2. 按具体窗口新建浮窗（按程序分组展示所有可见/最小化窗口）
            if let Ok(win_menu) = CreatePopupMenu() {
                if app_groups.is_empty() {
                    let _ = AppendMenuW(win_menu, MF_STRING | MF_GRAYED, 0, w!("（暂无可采集窗口）"));
                } else {
                    for grp in app_groups.iter().take(40) {
                        if grp.windows.len() == 1 {
                            let winfo = &grp.windows[0];
                            let flat_idx = flat_windows.len();
                            flat_windows.push(winfo.clone());
                            let min_tag = if winfo.minimized { " [最小化]" } else { "" };
                            let label = format!(
                                "[{}] {}{}",
                                grp.app_name,
                                truncate_chars(&winfo.title, 34),
                                min_tag
                            );
                            let wide = to_wide(&label);
                            let _ = AppendMenuW(
                                win_menu,
                                MF_STRING,
                                (TRAY_WIN_CMD_BASE + flat_idx as u32) as usize,
                                PCWSTR(wide.as_ptr()),
                            );
                        } else if let Ok(sub) = CreatePopupMenu() {
                            for winfo in &grp.windows {
                                let flat_idx = flat_windows.len();
                                flat_windows.push(winfo.clone());
                                let min_tag = if winfo.minimized { " [最小化]" } else { "" };
                                let label = format!(
                                    "{}{}",
                                    truncate_chars(&winfo.title, 42),
                                    min_tag
                                );
                                let wide = to_wide(&label);
                                let _ = AppendMenuW(
                                    sub,
                                    MF_STRING,
                                    (TRAY_WIN_CMD_BASE + flat_idx as u32) as usize,
                                    PCWSTR(wide.as_ptr()),
                                );
                            }
                            let grp_label = format!("{} ({} 个窗口)", grp.app_name, grp.windows.len());
                            let wide = to_wide(&grp_label);
                            let _ = AppendMenuW(
                                win_menu,
                                MF_POPUP,
                                sub.0 as usize,
                                PCWSTR(wide.as_ptr()),
                            );
                        }
                    }
                }
                let _ = AppendMenuW(menu, MF_POPUP, win_menu.0 as usize, w!("按窗口新建浮窗"));
            }

            // 3. 全屏交互拾取器（点选程序 / 拖拽框选区域）
            let pick_label = format!(
                "屏幕拾取器（点选 / 框选区域）\t{}",
                store.hotkeys.new_float.format_display()
            );
            let pick_wide = to_wide(&pick_label);
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                TRAY_CMD_NEW_FLOAT as usize,
                PCWSTR(pick_wide.as_ptr()),
            );

            // 4. 工作区与收藏子菜单（保存整套 Workspace / 按原名一键定位还原）
            if let Ok(ws_menu) = CreatePopupMenu() {
                let _ = AppendMenuW(
                    ws_menu,
                    MF_STRING | if floats.is_empty() { MF_GRAYED } else { Default::default() },
                    TRAY_CMD_SAVE_WORKSPACE as usize,
                    w!("💾 保存当前全部浮窗为 Workspace..."),
                );

                if !store.workspaces.is_empty() {
                    let _ = AppendMenuW(ws_menu, MF_SEPARATOR, 0, PCWSTR::null());
                    for (idx, ws) in store.workspaces.iter().take(64).enumerate() {
                        let label = format!(
                            "📁 {}  ({} 个浮窗)",
                            truncate_chars(&ws.name, 28),
                            ws.items.len()
                        );
                        let wide = to_wide(&label);
                        let _ = AppendMenuW(
                            ws_menu,
                            MF_STRING,
                            (TRAY_WS_OPEN_BASE + idx as u32) as usize,
                            PCWSTR(wide.as_ptr()),
                        );
                    }
                }

                if !store.bookmarks.is_empty() {
                    let _ = AppendMenuW(ws_menu, MF_SEPARATOR, 0, PCWSTR::null());
                    for (idx, bm) in store.bookmarks.iter().take(64).enumerate() {
                        let kind_tag = match bm.source {
                            SavedSource::Terminal { .. } => "[终端]",
                            SavedSource::Window { .. } => "[窗口]",
                            SavedSource::Monitor { .. } => "[屏幕]",
                        };
                        let label = format!("⭐ {}  {}", truncate_chars(&bm.name, 30), kind_tag);
                        let wide = to_wide(&label);
                        let _ = AppendMenuW(
                            ws_menu,
                            MF_STRING,
                            (TRAY_BM_OPEN_BASE + idx as u32) as usize,
                            PCWSTR(wide.as_ptr()),
                        );
                    }
                }

                if !store.workspaces.is_empty() || !store.bookmarks.is_empty() {
                    let _ = AppendMenuW(ws_menu, MF_SEPARATOR, 0, PCWSTR::null());
                    if let Ok(del_menu) = CreatePopupMenu() {
                        for (idx, ws) in store.workspaces.iter().take(64).enumerate() {
                            let label = format!("删除工作区: {}", truncate_chars(&ws.name, 28));
                            let wide = to_wide(&label);
                            let _ = AppendMenuW(
                                del_menu,
                                MF_STRING,
                                (TRAY_WS_DEL_BASE + idx as u32) as usize,
                                PCWSTR(wide.as_ptr()),
                            );
                        }
                        if !store.workspaces.is_empty() && !store.bookmarks.is_empty() {
                            let _ = AppendMenuW(del_menu, MF_SEPARATOR, 0, PCWSTR::null());
                        }
                        for (idx, bm) in store.bookmarks.iter().take(64).enumerate() {
                            let label = format!("删除收藏: {}", truncate_chars(&bm.name, 28));
                            let wide = to_wide(&label);
                            let _ = AppendMenuW(
                                del_menu,
                                MF_STRING,
                                (TRAY_BM_DEL_BASE + idx as u32) as usize,
                                PCWSTR(wide.as_ptr()),
                            );
                        }
                        let _ = AppendMenuW(
                            ws_menu,
                            MF_POPUP,
                            del_menu.0 as usize,
                            w!("管理 / 删除条目"),
                        );
                    }
                } else {
                    let _ = AppendMenuW(ws_menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(
                        ws_menu,
                        MF_STRING | MF_GRAYED,
                        0,
                        w!("（暂无收藏；可在浮窗右键收藏或保存当前布局）"),
                    );
                }

                let _ = AppendMenuW(ws_menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(
                    ws_menu,
                    MF_STRING,
                    TRAY_CMD_OPEN_CONFIG_DIR as usize,
                    w!("📂 打开配置文件目录"),
                );

                let total = store.workspaces.len() + store.bookmarks.len();
                let ws_title = if total > 0 {
                    format!("⭐ 工作区与收藏 ({total})")
                } else {
                    "⭐ 工作区与收藏".to_string()
                };
                let wide = to_wide(&ws_title);
                let _ = AppendMenuW(menu, MF_POPUP, ws_menu.0 as usize, PCWSTR(wide.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let vis_label = format!(
                "{}\t{}",
                if all_hidden { "显示全部浮窗" } else { "隐藏全部浮窗" },
                store.hotkeys.toggle_all.format_display()
            );
            let vis_wide = to_wide(&vis_label);
            let _ = AppendMenuW(
                menu,
                MF_STRING | if floats.is_empty() { MF_GRAYED } else { Default::default() },
                TRAY_CMD_TOGGLE_ALL_VIS as usize,
                PCWSTR(vis_wide.as_ptr()),
            );
            let esc_label = format!(
                "解除全部点击穿透\t{}",
                store.hotkeys.escape_through.format_display()
            );
            let esc_wide = to_wide(&esc_label);
            let _ = AppendMenuW(
                menu,
                MF_STRING
                    | if !has_click_through {
                        MF_GRAYED
                    } else {
                        Default::default()
                    },
                TRAY_CMD_ESCAPE_THROUGH as usize,
                PCWSTR(esc_wide.as_ptr()),
            );

            if !floats.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                for (idx, item) in floats.iter().enumerate() {
                    let Ok(sub) = CreatePopupMenu() else {
                        continue;
                    };
                    let base = TRAY_FLOAT_CMD_BASE + (idx as u32) * TRAY_FLOAT_STRIDE;
                    if !item.is_terminal {
                        let _ = AppendMenuW(
                            sub,
                            MF_STRING
                                | if item.interact_enabled {
                                    MF_CHECKED
                                } else {
                                    Default::default()
                                },
                            (base + TRAY_FLOAT_OFF_INTERACT) as usize,
                            w!("反向键鼠交互"),
                        );
                    }
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING | if item.paused { MF_CHECKED } else { Default::default() },
                        (base + TRAY_FLOAT_OFF_PAUSE) as usize,
                        if item.paused { w!("恢复画面") } else { w!("暂停画面") },
                    );
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING
                            | if item.click_through {
                                MF_CHECKED
                            } else {
                                Default::default()
                            },
                        (base + TRAY_FLOAT_OFF_THROUGH) as usize,
                        w!("点击穿透"),
                    );
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING
                            | if item.shadow_enabled {
                                MF_CHECKED
                            } else {
                                Default::default()
                            },
                        (base + TRAY_FLOAT_OFF_SHADOW) as usize,
                        w!("显示背景阴影"),
                    );
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING
                            | if !item.is_cropped {
                                MF_GRAYED
                            } else {
                                Default::default()
                            },
                        (base + TRAY_FLOAT_OFF_RESET_CROP) as usize,
                        w!("重置裁剪"),
                    );
                    if !item.is_chrome_tab {
                        let _ = AppendMenuW(
                            sub,
                            MF_STRING,
                            (base + TRAY_FLOAT_OFF_BOOKMARK) as usize,
                            w!("⭐ 收藏此浮窗"),
                        );
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(
                        sub,
                        MF_STRING,
                        (base + TRAY_FLOAT_OFF_CLOSE) as usize,
                        w!("关闭此浮窗"),
                    );

                    let mut tags = String::new();
                    if item.is_terminal {
                        tags.push_str(" [终端]");
                    } else if item.is_chrome_tab {
                        tags.push_str(" [网页]");
                    } else if item.follow_app {
                        tags.push_str(" [跟随程序]");
                    }
                    if !item.is_terminal && item.interact_enabled {
                        tags.push_str(" [交互]");
                    }
                    if item.paused {
                        tags.push_str(" [暂停]");
                    }
                    if item.click_through {
                        tags.push_str(" [穿透]");
                    }
                    let short_title = truncate_chars(&item.title, 28);
                    let label = format!("#{} {short_title}{tags}", item.id);
                    let wide = to_wide(&label);
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(wide.as_ptr()));
                }
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING | if floats.is_empty() { MF_GRAYED } else { Default::default() },
                TRAY_CMD_CLOSE_ALL as usize,
                w!("关闭全部浮窗"),
            );
            let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_EXIT as usize, w!("退出 WinFloat"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                menu,
                (TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
                pt.x,
                pt.y,
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            cmd.0 as u32
        };

        if cmd == 0 {
            return TrayMenuAction::None;
        }
        match cmd {
            TRAY_CMD_OPEN_DASHBOARD => TrayMenuAction::OpenDashboard,
            TRAY_CMD_NEW_FLOAT => TrayMenuAction::OpenPicker,
            TRAY_CMD_SAVE_WORKSPACE => TrayMenuAction::SaveCurrentWorkspace,
            TRAY_CMD_OPEN_CONFIG_DIR => TrayMenuAction::OpenConfigDir,
            TRAY_CMD_OPEN_CHROME_EXT_DIR => TrayMenuAction::OpenChromeExtensionDir,
            TRAY_CMD_TOGGLE_ALL_VIS => TrayMenuAction::ToggleAllVisibility,
            TRAY_CMD_ESCAPE_THROUGH => TrayMenuAction::EscapeClickThrough,
            TRAY_CMD_CLOSE_ALL => TrayMenuAction::CloseAll,
            TRAY_CMD_EXIT => TrayMenuAction::Exit,
            c if c >= TRAY_BM_DEL_BASE => TrayMenuAction::DeleteBookmark((c - TRAY_BM_DEL_BASE) as usize),
            c if c >= TRAY_WS_DEL_BASE => TrayMenuAction::DeleteWorkspace((c - TRAY_WS_DEL_BASE) as usize),
            c if c >= TRAY_BM_OPEN_BASE => TrayMenuAction::OpenBookmark((c - TRAY_BM_OPEN_BASE) as usize),
            c if c >= TRAY_WS_OPEN_BASE => TrayMenuAction::OpenWorkspace((c - TRAY_WS_OPEN_BASE) as usize),
            c if c >= TRAY_TERM_CMD_BASE => {
                let idx = (c - TRAY_TERM_CMD_BASE) as usize;
                term_sessions
                    .get(idx)
                    .cloned()
                    .map(TrayMenuAction::CreateForTerminal)
                    .unwrap_or(TrayMenuAction::None)
            }
            c if c >= TRAY_WIN_CMD_BASE => {
                let idx = (c - TRAY_WIN_CMD_BASE) as usize;
                flat_windows
                    .get(idx)
                    .cloned()
                    .map(TrayMenuAction::CreateForWindow)
                    .unwrap_or(TrayMenuAction::None)
            }
            c if c >= TRAY_APP_CMD_BASE => {
                let idx = (c - TRAY_APP_CMD_BASE) as usize;
                app_groups
                    .get(idx)
                    .cloned()
                    .map(TrayMenuAction::CreateForApp)
                    .unwrap_or(TrayMenuAction::None)
            }
            c if c >= TRAY_FLOAT_CMD_BASE => {
                let offset = c - TRAY_FLOAT_CMD_BASE;
                let idx = (offset / TRAY_FLOAT_STRIDE) as usize;
                let op = offset % TRAY_FLOAT_STRIDE;
                let Some(id) = floats.get(idx).map(|e| e.id) else {
                    return TrayMenuAction::None;
                };
                match op {
                    TRAY_FLOAT_OFF_INTERACT => TrayMenuAction::FloatToggleInteract(id),
                    TRAY_FLOAT_OFF_PAUSE => TrayMenuAction::FloatTogglePause(id),
                    TRAY_FLOAT_OFF_THROUGH => TrayMenuAction::FloatToggleThrough(id),
                    TRAY_FLOAT_OFF_SHADOW => TrayMenuAction::FloatToggleShadow(id),
                    TRAY_FLOAT_OFF_RESET_CROP => TrayMenuAction::FloatResetCrop(id),
                    TRAY_FLOAT_OFF_BOOKMARK => TrayMenuAction::FloatBookmark(id),
                    TRAY_FLOAT_OFF_CLOSE => TrayMenuAction::FloatClose(id),
                    _ => TrayMenuAction::None,
                }
            }
            _ => TrayMenuAction::None,
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        unsafe {
            let _ = DestroyIcon(self.icon);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_wide_buf(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let limit = dst.len().saturating_sub(1);
    for (slot, ch) in dst.iter_mut().take(limit).zip(text.encode_utf16()) {
        *slot = ch;
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 程序化生成 32x32 透明圆角“画中画”图标，零外部资源依赖。
fn create_pip_icon() -> Result<HICON> {
    const SIZE: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let color_bmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)? };

    if !bits_ptr.is_null() {
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bits_ptr as *mut u32, (SIZE * SIZE) as usize)
        };
        for y in 0..SIZE {
            for x in 0..SIZE {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;

                let outer = rounded_rect_sdf(px - 16.0, py - 16.0, 14.0, 11.5, 4.0);
                let pip = rounded_rect_sdf(px - 22.0, py - 20.5, 6.8, 5.2, 2.2);

                let pixel = if pip <= 0.5 {
                    let a = (0.5 - pip).clamp(0.0, 1.0);
                    pack_bgra(255, 196, 72, (a * 255.0) as u8)
                } else if outer <= 0.5 {
                    let a = (0.5 - outer).clamp(0.0, 1.0);
                    if outer > -1.7 {
                        pack_bgra(240, 232, 224, (a * 235.0) as u8)
                    } else {
                        pack_bgra(50, 35, 27, (a * 245.0) as u8)
                    }
                } else {
                    0
                };
                pixels[(y * SIZE + x) as usize] = pixel;
            }
        }
    }

    let mask_bmp = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, None) };
    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    let icon = unsafe { CreateIconIndirect(&icon_info) };
    unsafe {
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
    }
    icon
}

fn rounded_rect_sdf(x: f32, y: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = x.abs() - (hw - r);
    let qy = y.abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[inline]
fn pack_bgra(b: u8, g: u8, r: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}
