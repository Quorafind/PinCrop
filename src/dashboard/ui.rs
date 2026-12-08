//! 基于 `cpui` 的 PinCrop 桌面管理面板（暖纸浅色 + 深森绿极简工作台，零 GPU 占用）。

use std::{
    collections::HashSet,
    sync::atomic::{AtomicIsize, Ordering},
    time::Instant,
};

use cpui::{
    Align, App as CpuiApp, Appearance, Bitmap, Color, CursorIcon, FontSpec, IconName, Key, KeyCode,
    Locale, Mods, Options, Place, Rect as CpuiRect, Response, Shortcut, Side, Sizing, Style, Theme,
    Ui, Widget, Window,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{
        Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    },
    System::Threading::GetCurrentThreadId,
    UI::{
        Controls::MARGINS,
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            CallWindowProcW, DefWindowProcW, EnumThreadWindows, GWL_STYLE, GWLP_WNDPROC,
            GetWindowLongPtrW, GetWindowRect, GetWindowTextW, HTBOTTOM, HTBOTTOMLEFT,
            HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed,
            NCCALCSIZE_PARAMS, PostMessageW, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE, WM_NCCALCSIZE, WM_NCDESTROY,
            WM_NCHITTEST, WNDPROC, WS_CAPTION,
        },
    },
};
use windows::core::BOOL;

use crate::{
    dashboard::bridge::{
        ActiveFloatItem, ActiveFloatKind, DashboardBridge, DashboardSnapshot, FloatLivePreview,
        SavedBookmarkItem, SavedWorkspaceItem, TargetChromeTabItem, TargetTerminalItem,
        TargetWindowItem, TerminalPreviewLine, UiCommand, WorkspacePreviewBox,
    },
    terminal::TerminalKind,
    updater::{APP_VERSION, RELEASES_PAGE_URL, REPO_URL, UpdateCheckState},
    window::{
        hotkey::{HotkeyAction, HotkeyBinding, HotkeyConfig},
        window_thumb::WindowPreviewState,
    },
};

const WINDOW_TITLE: &str = "PinCrop";
const TITLE_BAR_HEIGHT: f32 = 44.0;
const SIDEBAR_WIDTH: f32 = 212.0;
const DEFAULT_VISIBLE_CHROME_TABS: usize = 10;

// 保存被 Win32 一体化标题栏子类化替换前的原始 winit WndProc 地址
static PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);

// Win11 DWM 浅色暖纸标题栏与外框纯色（0x00BBGGRR：背景 #F6F2EA、描边 #E4DDD0、文字 #2A2520）
const DWM_CAPTION_BG: u32 = 0x00EAF2F6;
const DWM_BORDER_COLOR: u32 = 0x00D0DDE4;
const DWM_TEXT_COLOR: u32 = 0x0020252A;

// ============================================================================
// 暖纸浅色设计色板（严格对齐设计稿色值）
// ============================================================================

const BG_MAIN: Color = Color::hex(0xF6F2EA);
const BG_SIDEBAR: Color = Color::hex(0xEFEAE0);
const BG_SURFACE: Color = Color::hex(0xFFFDF8);
const BG_DIALOG: Color = Color::hex(0xFBF8F2);
const BG_NAV_ACTIVE: Color = Color::hex(0xE4DCCD);
const BG_NAV_HOVER: Color = Color::hex(0xE9E3D8);
const BG_BTN_HOVER: Color = Color::hex(0xEDE7DC);
const BG_BTN_ACTIVE: Color = Color::hex(0xE4DCCD);
const BG_ROW_HOVER: Color = Color::hex(0xF3EEE5);
const BG_PREVIEW_TRACK: Color = Color::hex(0xF3EEE6);
const BG_SEGMENT_TRAY: Color = Color::hex(0xEAE4D8);
const BG_PILL: Color = Color::hex(0xECE5D9);

const BORDER_BASE: Color = Color::hex(0xE4DDD0);
const BORDER_SUBTLE: Color = Color::hex(0xE9E3D8);
const BORDER_ROW: Color = Color::hex(0xEDE7DC);
const BORDER_BTN: Color = Color::hex(0xD6CDBE);
const BORDER_HOVER: Color = Color::hex(0xCFC6B6);
const BORDER_KBD: Color = Color::hex(0xD9D1C3);
const BORDER_KBD_STRONG: Color = Color::hex(0xD3CAB9);
const BORDER_DIALOG: Color = Color::hex(0xDDD5C7);
const BORDER_THUMB: Color = Color::hex(0xE8E1D5);

const TEXT_PRIMARY: Color = Color::hex(0x2A2520);
const TEXT_SECONDARY: Color = Color::hex(0x4A433B);
const TEXT_NAV: Color = Color::hex(0x574F45);
const TEXT_MUTED: Color = Color::hex(0x6B6358);
const TEXT_SUBTLE: Color = Color::hex(0x6E665B);

const ACCENT: Color = Color::hex(0x1E6B57);
const ACCENT_HOVER: Color = Color::hex(0x154E40);
const ACCENT_ACTIVE: Color = Color::hex(0x113E33);
const ACCENT_LIGHT_TEXT: Color = Color::hex(0xD5ECE2);
const ACCENT_SOFT_BG: Color = Color::hex(0xE1EEE8);
const ACCENT_SOFT_BORDER: Color = Color::hex(0xB9D6C9);

const CHROME_OK_BG: Color = Color::hex(0xE6F0E7);
const CHROME_OK_FG: Color = Color::hex(0x2D6A3E);
const LIVE_GREEN: Color = Color::hex(0x3FB950);
const MUTED_DOT: Color = Color::hex(0x9E9589);

const TERM_BG: Color = Color::hex(0x151922);
const TERM_LINE_MAIN: Color = Color::hex(0xD0D8E6);
const TERM_LINE_DIM: Color = Color::hex(0x525D73);
const WEB_BG: Color = Color::hex(0xECEEF2);
const WEB_BAR: Color = Color::hex(0xD9DDE4);
const APP_BG: Color = Color::hex(0x1E222A);
const APP_TILE: Color = Color::hex(0x2C313B);

const WS_BOX_TERM: Color = Color::hex(0xCFE3D9);
const WS_BOX_WIN: Color = Color::hex(0xE8DCC6);
const WS_BOX_MON: Color = Color::hex(0xEDD5C6);

const WIN_CLOSE_HOVER: Color = Color::hex(0xC42B1C);
const WIN_CLOSE_ACTIVE: Color = Color::hex(0xA62216);

const AVATAR_TINTS: &[Color] = &[
    Color::hex(0x5FC3A4),
    Color::hex(0xE2C14B),
    Color::hex(0x8FB4E8),
    Color::hex(0xE8A33D),
    Color::hex(0xA9CFC0),
    Color::hex(0xE2A28D),
    Color::hex(0xB8A6DC),
];

/// PinCrop 暖纸浅色主题。
pub fn pincrop_light_theme() -> Theme {
    Theme {
        background: BG_MAIN,
        foreground: TEXT_PRIMARY,
        surface: BG_SURFACE,
        muted: BG_PILL,
        muted_foreground: TEXT_MUTED,
        border: BORDER_BASE,
        border_strong: BORDER_HOVER,
        accent: ACCENT,
        accent_hover: ACCENT_HOVER,
        accent_active: ACCENT_ACTIVE,
        accent_foreground: Color::hex(0xFFFFFF),
        secondary: BG_PILL,
        secondary_foreground: TEXT_SECONDARY,
        danger: Color::hex(0xC9443A),
        danger_hover: Color::hex(0xB3372E),
        danger_active: Color::hex(0x962B23),
        danger_foreground: Color::hex(0xFFFFFF),
        success: Color::hex(0x2D6A3E),
        success_foreground: Color::hex(0xFFFFFF),
        warning: Color::hex(0xB97A18),
        warning_foreground: Color::hex(0xFFFFFF),
        ring: ACCENT.alpha(0.26),
        shadow: Color::hex(0x3C2D1E).alpha(0.10),
        scrim: Color::hex(0x2A2520).alpha(0.36),
        tooltip: TEXT_PRIMARY,
        tooltip_foreground: BG_SURFACE,
        selection: ACCENT.alpha(0.18),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 16.0,
        font_size_title: 22.0,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 12.0,
        control_height_sm: 28.0,
        control_height: 30.0,
        control_height_lg: 38.0,
        row_height: 34.0,
        spacing: 8.0,
        motion: 0.08,
        disabled_opacity: 0.45,
    }
}

// ============================================================================
// 自定义轻量原子组件
// ============================================================================

/// 单原子矢量图标按钮（支持悬停/按下态、可选边框与状态提醒圆点）。
struct IconBtn {
    icon: IconName,
    icon_size: f32,
    w: f32,
    h: f32,
    radius: f32,
    bg: Color,
    hover_bg: Color,
    active_bg: Color,
    fg: Color,
    hover_fg: Color,
    border: Option<Color>,
    status_dot: Option<Color>,
    pointer_cursor: bool,
    disabled: bool,
}

impl IconBtn {
    fn ghost(icon: IconName, size: f32) -> Self {
        Self {
            icon,
            icon_size: 15.0,
            w: size,
            h: size,
            radius: 7.0,
            bg: Color::hex(0x000000).alpha(0.0),
            hover_bg: BG_BTN_HOVER,
            active_bg: BG_BTN_ACTIVE,
            fg: TEXT_MUTED,
            hover_fg: TEXT_PRIMARY,
            border: None,
            status_dot: None,
            pointer_cursor: true,
            disabled: false,
        }
    }
}

impl Widget for IconBtn {
    fn show(self, ui: &mut Ui<'_>) -> Response {
        let resp = ui.canvas(self.w, self.h).paint(|p| {
            let (cw, ch) = p.size();
            let r = p.response();
            let fill = if self.disabled {
                self.bg
            } else if r.pressed() {
                self.active_bg
            } else if r.hovered() {
                self.hover_bg
            } else {
                self.bg
            };
            if let Some(bc) = self.border {
                let outer = CpuiRect::new(0.0, 0.0, cw, ch);
                p.rounded(outer, self.radius, bc);
                let inner_fill = if fill.a > 0.0 { fill } else { BG_SURFACE };
                p.rounded(
                    CpuiRect::new(1.0, 1.0, (cw - 2.0).max(0.0), (ch - 2.0).max(0.0)),
                    (self.radius - 1.0).max(0.0),
                    inner_fill,
                );
            } else if fill.a > 0.0 {
                if self.radius > 0.0 {
                    p.rounded(CpuiRect::new(0.0, 0.0, cw, ch), self.radius, fill);
                } else {
                    p.rect(CpuiRect::new(0.0, 0.0, cw, ch), fill);
                }
            }
            let icon_color = if self.disabled {
                self.fg.alpha(0.38)
            } else if r.hovered() || r.pressed() {
                self.hover_fg
            } else {
                self.fg
            };
            let ix = (cw - self.icon_size) * 0.5;
            let iy = (ch - self.icon_size) * 0.5;
            p.icon(
                self.icon,
                CpuiRect::new(ix, iy, self.icon_size, self.icon_size),
                icon_color,
            );
            if let Some(dot) = self.status_dot {
                let ring_bg = if fill.a > 0.0 { fill } else { BG_MAIN };
                let dx = ix + self.icon_size - 3.5;
                let dy = iy - 1.5;
                p.rounded(CpuiRect::new(dx - 1.0, dy - 1.0, 7.0, 7.0), 3.5, ring_bg);
                p.rounded(CpuiRect::new(dx, dy, 5.0, 5.0), 2.5, dot);
            }
        });
        if self.pointer_cursor && !self.disabled && resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        resp
    }
}

/// 渲染拟物键帽（`<kbd>`），支持单键或拆分后的快捷键组合。
fn render_kbd_chip(ui: &mut Ui<'_>, key_text: &str, raised: bool) {
    let border = if raised { BORDER_KBD_STRONG } else { BORDER_KBD };
    let fg = if raised { Color::hex(0x3F3932) } else { TEXT_NAV };
    let py = if raised { 2 } else { 1 };
    let px = if raised { 6 } else { 5 };
    let radius = if raised { 5 } else { 4 };

    ui.row()
        .px(px)
        .py(py)
        .bg(BG_BTN_HOVER)
        .border(1, border)
        .rounded(radius)
        .when(raised, |c| c.shadow(0, 1, BORDER_KBD_STRONG))
        .items_center()
        .justify_center()
        .children(|ui| {
            ui.text(key_text).text_size(11.0).text_color(fg);
        });
}

fn hotkey_tokens(binding: HotkeyBinding) -> Vec<String> {
    binding
        .format_display()
        .split('+')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn hotkey_space_display(binding: HotkeyBinding) -> String {
    hotkey_tokens(binding).join(" ")
}

fn hash_tint(key: &str) -> Color {
    let mut h: u32 = 2166136261;
    for b in key.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    AVATAR_TINTS[(h as usize) % AVATAR_TINTS.len()]
}

fn app_initial(name: &str) -> String {
    name.trim()
        .chars()
        .find(|c| c.is_alphanumeric() || (*c as u32) >= 0x4E00)
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "W".to_string())
}

fn is_browser_app_key(app_key: &str) -> bool {
    let key = app_key.trim().to_ascii_lowercase();
    let stem = key.strip_suffix(".exe").unwrap_or(&key);
    matches!(
        stem,
        "chrome"
            | "msedge"
            | "firefox"
            | "brave"
            | "arc"
            | "opera"
            | "vivaldi"
            | "chromium"
            | "zen"
            | "floorp"
            | "waterfox"
            | "360chrome"
            | "360chromex"
            | "qqbrowser"
            | "sogouexplorer"
            | "quark"
            | "centbrowser"
            | "thorium"
            | "librewolf"
    )
}

fn format_sample_age(snap: &DashboardSnapshot) -> String {
    if snap.sampling_in_progress {
        return "正在采样...".to_string();
    }
    match snap.last_sampled_at {
        None => "等待采样".to_string(),
        Some(ts) => {
            let secs = Instant::now().saturating_duration_since(ts).as_secs();
            if secs < 5 {
                "刚刚采样".to_string()
            } else if secs < 60 {
                format!("{secs} 秒前采样")
            } else {
                format!("{} 分钟前采样", secs / 60)
            }
        }
    }
}

// ============================================================================
// 状态定义与页面路由
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Capture,
    Active,
    Workspaces,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Shortcuts,
    Gestures,
    Updates,
    About,
}

impl SettingsTab {
    fn title(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Shortcuts => "快捷键",
            Self::Gestures => "浮窗手势",
            Self::Updates => "检测更新",
            Self::About => "关于",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureFilter {
    All,
    Windows,
    Terminal,
    Web,
}

enum UnifiedCard<'a> {
    Window(&'a TargetWindowItem),
    Terminal(&'a TargetTerminalItem),
    ChromeTab(&'a TargetChromeTabItem),
}

pub struct DashboardApp {
    bridge: DashboardBridge,
    page: NavPage,
    prev_page: NavPage,
    settings_open: bool,
    settings_was_open: bool,
    settings_tab: SettingsTab,
    prev_settings_tab: SettingsTab,
    save_ws_open: bool,
    capture_filter: CaptureFilter,
    show_all_chrome_tabs: bool,
    search_query: String,
    workspace_name: String,
    follow_app_keys: HashSet<String>,
    recording_hotkey: Option<HotkeyAction>,
    brand_icon: Option<Bitmap>,
    waker_registered: bool,
    native_hwnd: Option<HWND>,
    open_picker_on_start: bool,
    initial_targets_requested: bool,
    #[cfg(test)]
    test_scroll_to_end: bool,
    #[cfg(test)]
    test_rects: Option<(CpuiRect, CpuiRect)>,
    #[cfg(test)]
    test_open_settings: bool,
}

impl DashboardApp {
    pub fn new(bridge: DashboardBridge, open_picker_on_start: bool) -> Self {
        Self {
            bridge,
            page: NavPage::Capture,
            prev_page: NavPage::Capture,
            settings_open: false,
            settings_was_open: false,
            settings_tab: SettingsTab::General,
            prev_settings_tab: SettingsTab::General,
            save_ws_open: false,
            capture_filter: CaptureFilter::All,
            show_all_chrome_tabs: false,
            search_query: String::new(),
            workspace_name: String::new(),
            follow_app_keys: HashSet::new(),
            recording_hotkey: None,
            brand_icon: create_pincrop_window_icon(),
            waker_registered: false,
            native_hwnd: None,
            open_picker_on_start,
            initial_targets_requested: false,
            #[cfg(test)]
            test_scroll_to_end: false,
            #[cfg(test)]
            test_rects: None,
            #[cfg(test)]
            test_open_settings: false,
        }
    }

    fn start_recording_hotkey(&mut self, action: HotkeyAction) {
        if self.recording_hotkey.is_none() {
            self.bridge.send_command(UiCommand::SetHotkeysSuspended(true));
        }
        self.recording_hotkey = Some(action);
    }

    fn stop_recording_hotkey(&mut self) {
        if self.recording_hotkey.take().is_some() {
            self.bridge.send_command(UiCommand::SetHotkeysSuspended(false));
        }
    }

    fn open_settings(&mut self, tab: SettingsTab) {
        self.settings_tab = tab;
        self.settings_open = true;
    }

    fn close_settings(&mut self) {
        self.stop_recording_hotkey();
        self.settings_open = false;
    }

    fn ensure_native_hwnd(&mut self) {
        if self.native_hwnd.is_some() {
            return;
        }
        if let Some(hwnd) = find_current_thread_window() {
            apply_win11_light_titlebar(hwnd);
            install_integrated_titlebar(hwnd);
            self.native_hwnd = Some(hwnd);
            self.bridge.set_gui_hwnd(hwnd);
            if self.open_picker_on_start {
                self.open_picker_on_start = false;
                self.bridge.send_command(UiCommand::OpenPicker);
            }
        }
    }

    // ========================================================================
    // 1. 顶部一体化标题栏（44px）
    // ========================================================================

    fn render_title_bar(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) -> Response {
        let is_maximized = self
            .native_hwnd
            .is_some_and(|h| unsafe { IsZoomed(h).as_bool() });
        let has_update = matches!(snap.update_state, UpdateCheckState::UpdateAvailable(_));
        let mut search_resp_out = None;

        ui.row()
            .w_fill()
            .h(TITLE_BAR_HEIGHT)
            .bg(BG_MAIN)
            .items_center()
            .drag_window()
            .children(|ui| {
                // 左侧品牌标识（宽度与左侧栏 212px 对齐）
                ui.row()
                    .w(SIDEBAR_WIDTH)
                    .h_fill()
                    .pl(16)
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        if let Some(icon) = &self.brand_icon {
                            ui.image(icon).size(20, 20);
                        }
                        ui.text("PinCrop").font_bold().text_color(TEXT_PRIMARY);
                    });

                // 中左：全局搜索栏（支持 Ctrl+K 聚焦）
                let search_container = ui
                    .row()
                    .w_fill()
                    .max_w(520)
                    .min_w(200)
                    .pl(12)
                    .items_center();
                search_container.children(|ui| {
                    ui.stack().w_fill().h(30).children(|ui| {
                        let resp = ui
                            .text_input(&mut self.search_query)
                            .placeholder("搜索窗口、程序、网页标签或终端输出")
                            .icon(IconName::Search)
                            .clearable()
                            .w_fill()
                            .response();
                        search_resp_out = Some(resp);

                        if self.search_query.is_empty() {
                            ui.row()
                                .justify_self_end()
                                .self_center()
                                .pr(8)
                                .children(|ui| {
                                    render_kbd_chip(ui, "Ctrl K", false);
                                });
                        }
                    });
                });

                ui.spacer();

                // 右侧：Chrome 扩展状态胶囊 + 设置按钮 + Win11 三键
                ui.row().h_fill().items_center().gap(8).children(|ui| {
                    // Chrome 扩展状态胶囊
                    let (pill_bg, pill_hover, pill_fg, dot_col, pill_label, pill_tip) =
                        if snap.chrome_connected {
                            (
                                CHROME_OK_BG,
                                Color::hex(0xD8E8DA),
                                CHROME_OK_FG,
                                LIVE_GREEN,
                                "Chrome 扩展已连接",
                                format!(
                                    "Chrome 扩展已连接 (本机端口 :{}) · 点击打开扩展目录",
                                    snap.chrome_port
                                ),
                            )
                        } else {
                            (
                                BG_PILL,
                                BG_NAV_ACTIVE,
                                TEXT_MUTED,
                                MUTED_DOT,
                                "Chrome 扩展未连接",
                                format!(
                                    "等待 Chrome 扩展连接 (监听端口 :{}) · 点击打开扩展目录",
                                    snap.chrome_port
                                ),
                            )
                        };

                    let (_, pill_resp) = ui
                        .row()
                        .h(26)
                        .px(10)
                        .gap(6)
                        .bg(pill_bg)
                        .hover(|s| s.bg(pill_hover))
                        .rounded_full()
                        .items_center()
                        .children_with_response(|ui| {
                            ui.column().size(6, 6).bg(dot_col).rounded_full();
                            ui.text(pill_label).text_size(12.0).text_color(pill_fg);
                        });
                    ui.tooltip(&pill_resp, pill_tip);
                    if pill_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if pill_resp.clicked() {
                        self.bridge
                            .send_command(UiCommand::OpenChromeExtensionDir);
                    }

                    // 设置齿轮按钮
                    let settings_tip = if has_update {
                        "设置 · 发现新版本可用"
                    } else {
                        "设置（快捷键 / 浮窗手势 / 检测更新 / 关于）"
                    };
                    let mut gear = IconBtn::ghost(IconName::Gear, 32.0);
                    gear.icon_size = 16.0;
                    if self.settings_open {
                        gear.bg = BG_BTN_HOVER;
                        gear.fg = TEXT_PRIMARY;
                    }
                    gear.status_dot = has_update.then_some(ACCENT);
                    if ui.add(gear).tooltip(settings_tip).clicked() {
                        if self.settings_open {
                            self.close_settings();
                        } else {
                            self.open_settings(self.settings_tab);
                        }
                    }

                    // Win11 原生风格三键（46×44）
                    ui.row().h_fill().items_center().children(|ui| {
                        let clear = Color::hex(0x000000).alpha(0.0);
                        if ui
                            .add(IconBtn {
                                icon: IconName::Minus,
                                icon_size: 11.0,
                                w: 46.0,
                                h: TITLE_BAR_HEIGHT,
                                radius: 0.0,
                                bg: clear,
                                hover_bg: BG_BTN_HOVER,
                                active_bg: BG_BTN_ACTIVE,
                                fg: TEXT_MUTED,
                                hover_fg: TEXT_PRIMARY,
                                border: None,
                                status_dot: None,
                                pointer_cursor: false,
                                disabled: false,
                            })
                            .tooltip("最小化")
                            .clicked()
                        {
                            if let Some(hwnd) = self.native_hwnd {
                                unsafe {
                                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                                }
                            }
                        }

                        let max_icon = if is_maximized {
                            IconName::WindowRestore
                        } else {
                            IconName::WindowMaximize
                        };
                        let max_tip = if is_maximized { "向下还原" } else { "最大化" };
                        if ui
                            .add(IconBtn {
                                icon: max_icon,
                                icon_size: 11.0,
                                w: 46.0,
                                h: TITLE_BAR_HEIGHT,
                                radius: 0.0,
                                bg: clear,
                                hover_bg: BG_BTN_HOVER,
                                active_bg: BG_BTN_ACTIVE,
                                fg: TEXT_MUTED,
                                hover_fg: TEXT_PRIMARY,
                                border: None,
                                status_dot: None,
                                pointer_cursor: false,
                                disabled: false,
                            })
                            .tooltip(max_tip)
                            .clicked()
                        {
                            if let Some(hwnd) = self.native_hwnd {
                                unsafe {
                                    let _ = ShowWindow(
                                        hwnd,
                                        if is_maximized {
                                            SW_RESTORE
                                        } else {
                                            SW_MAXIMIZE
                                        },
                                    );
                                }
                            }
                        }

                        if ui
                            .add(IconBtn {
                                icon: IconName::Close,
                                icon_size: 11.5,
                                w: 46.0,
                                h: TITLE_BAR_HEIGHT,
                                radius: 0.0,
                                bg: clear,
                                hover_bg: WIN_CLOSE_HOVER,
                                active_bg: WIN_CLOSE_ACTIVE,
                                fg: TEXT_MUTED,
                                hover_fg: Color::hex(0xFFFFFF),
                                border: None,
                                status_dot: None,
                                pointer_cursor: false,
                                disabled: false,
                            })
                            .tooltip("隐藏到系统托盘")
                            .clicked()
                        {
                            if let Some(hwnd) = self.native_hwnd {
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(hwnd),
                                        WM_CLOSE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    });
                });
            });

        search_resp_out.expect("search input rendered")
    }

    // ========================================================================
    // 2. 左侧导航栏（212px，暖米灰 #EFEAE0）
    // ========================================================================

    fn render_sidebar(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        ui.column()
            .w(SIDEBAR_WIDTH)
            .h_fill()
            .bg(BG_SIDEBAR)
            .px(12)
            .py(16)
            .gap(4)
            .children(|ui| {
                // 顶部主色 CTA：「屏幕拾取」+ 右侧动态快捷键
                let pick_hk = hotkey_space_display(snap.hotkeys.new_float);
                let (_, pick_resp) = ui
                    .row()
                    .w_fill()
                    .h(40)
                    .px(12)
                    .gap(8)
                    .bg(ACCENT)
                    .hover(|s| s.bg(ACCENT_HOVER))
                    .active(|s| s.bg(ACCENT_ACTIVE))
                    .rounded(8)
                    .items_center()
                    .children_with_response(|ui| {
                        ui.icon(IconName::Crop)
                            .size(16)
                            .text_color(Color::hex(0xFFFFFF));
                        ui.text("屏幕拾取")
                            .font_bold()
                            .text_color(Color::hex(0xFFFFFF))
                            .w_fill();
                        ui.text(&pick_hk)
                            .text_size(11.0)
                            .text_color(ACCENT_LIGHT_TEXT);
                    });
                ui.tooltip(
                    &pick_resp,
                    format!(
                        "打开多屏拾取器 ({}) · 聚焦程序智能裁剪 ({})",
                        snap.hotkeys.new_float.format_display(),
                        snap.hotkeys.smart_crop.format_display()
                    ),
                );
                if pick_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if pick_resp.clicked() {
                    self.bridge.send_command(UiCommand::OpenPicker);
                }

                ui.column().h(12);

                // 3 项导航：新建捕获 / 活跃浮窗 / 工作区与收藏
                self.render_nav_item(
                    ui,
                    NavPage::Capture,
                    IconName::PlusCircle,
                    "新建捕获",
                    None,
                    false,
                );

                let active_count = snap.floats.len();
                self.render_nav_item(
                    ui,
                    NavPage::Active,
                    IconName::FloatingWindow,
                    "活跃浮窗",
                    (active_count > 0).then_some(active_count),
                    true,
                );

                let ws_count = snap.workspaces.len();
                let saved_badge = if ws_count > 0 {
                    Some(ws_count)
                } else if !snap.bookmarks.is_empty() {
                    Some(snap.bookmarks.len())
                } else {
                    None
                };
                self.render_nav_item(
                    ui,
                    NavPage::Workspaces,
                    IconName::Modules,
                    "工作区与收藏",
                    saved_badge,
                    false,
                );

                ui.spacer();

                // 底部版本与快捷键入口
                ui.row().px(10).gap(6).items_center().children(|ui| {
                    ui.text(format_args!("v{APP_VERSION}"))
                        .text_size(12.0)
                        .text_color(TEXT_MUTED);
                    ui.text("·").text_size(12.0).text_color(TEXT_MUTED);
                    let (_, hk_link) = ui
                        .row()
                        .px(2)
                        .py(2)
                        .rounded(4)
                        .hover(|s| s.bg(BG_NAV_HOVER))
                        .children_with_response(|ui| {
                            ui.text("快捷键").text_size(12.0).text_color(TEXT_MUTED);
                        });
                    if hk_link.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if hk_link.clicked() {
                        self.open_settings(SettingsTab::Shortcuts);
                    }
                });
            });
    }

    fn render_nav_item(
        &mut self,
        ui: &mut Ui<'_>,
        target: NavPage,
        icon: IconName,
        label: &str,
        badge: Option<usize>,
        accent_badge_when_active: bool,
    ) {
        let selected = self.page == target;
        let bg = if selected {
            BG_NAV_ACTIVE
        } else {
            Color::hex(0x000000).alpha(0.0)
        };
        let hover_bg = if selected { BG_NAV_ACTIVE } else { BG_NAV_HOVER };
        let fg = if selected { TEXT_PRIMARY } else { TEXT_NAV };
        let icon_color = if selected { ACCENT } else { TEXT_NAV };

        let (_, resp) = ui
            .row()
            .w_fill()
            .h(36)
            .px(10)
            .gap(10)
            .bg(bg)
            .hover(|s| s.bg(hover_bg))
            .rounded(7)
            .items_center()
            .children_with_response(|ui| {
                ui.icon(icon).size(16).text_color(icon_color);
                if selected {
                    ui.text(label).font_bold().text_color(fg).w_fill();
                } else {
                    ui.text(label).text_color(fg).w_fill();
                }
                if let Some(count) = badge {
                    let (b_bg, b_fg) = if selected && accent_badge_when_active {
                        (ACCENT, ACCENT_LIGHT_TEXT)
                    } else {
                        (BG_PILL, TEXT_MUTED)
                    };
                    ui.row()
                        .px(7)
                        .py(1)
                        .bg(b_bg)
                        .rounded_full()
                        .items_center()
                        .children(|ui| {
                            ui.text(format_args!("{count}"))
                                .text_size(11.0)
                                .text_color(b_fg);
                        });
                }
            });
        if resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if resp.clicked() {
            self.page = target;
        }
    }

    // ========================================================================
    // 3. 页面一：新建捕获（Main.dc.html）
    // ========================================================================

    fn render_capture_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        // 页头
        ui.row()
            .w_fill()
            .items_end()
            .justify_between()
            .gap(16)
            .children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text("新建捕获")
                        .text_size(22.0)
                        .font_bold()
                        .text_color(TEXT_PRIMARY);
                    ui.text("点击任意缩略图，立即把该窗口变成画中画浮窗。")
                        .text_color(TEXT_MUTED);
                });
                ui.row().items_center().gap(10).children(|ui| {
                    ui.text(format_sample_age(snap))
                        .text_size(12.0)
                        .text_color(TEXT_SUBTLE);
                    if render_outline_btn(ui, Some(IconName::Refresh), "刷新", false).clicked() {
                        self.bridge.send_command(UiCommand::RefreshTargets);
                    }
                });
            });

        // 实时过滤
        let query = self.search_query.trim().to_lowercase();
        let filtered_windows: Vec<&TargetWindowItem> = snap
            .windows
            .iter()
            .filter(|w| {
                query.is_empty()
                    || w.app_name.to_lowercase().contains(&query)
                    || w.title.to_lowercase().contains(&query)
            })
            .collect();
        let filtered_browser_windows: Vec<&TargetWindowItem> = filtered_windows
            .iter()
            .copied()
            .filter(|w| is_browser_app_key(&w.app_key))
            .collect();
        let filtered_terms: Vec<&TargetTerminalItem> = snap
            .terminals
            .iter()
            .filter(|s| {
                query.is_empty()
                    || s.title.to_lowercase().contains(&query)
                    || s.shell_name.to_lowercase().contains(&query)
                    || s.preview_lines
                        .iter()
                        .any(|line| line.to_lowercase().contains(&query))
            })
            .collect();
        let filtered_chrome_tabs: Vec<&TargetChromeTabItem> = snap
            .chrome_tabs
            .iter()
            .filter(|tab| {
                query.is_empty()
                    || tab.title.to_lowercase().contains(&query)
                    || tab.domain.to_lowercase().contains(&query)
                    || tab.url.to_lowercase().contains(&query)
            })
            .collect();

        let web_count = if snap.chrome_connected && !snap.chrome_tabs.is_empty() {
            filtered_chrome_tabs.len()
        } else {
            filtered_browser_windows.len()
        };
        let all_count = filtered_windows.len()
            + filtered_terms.len()
            + if snap.chrome_connected {
                filtered_chrome_tabs.len()
            } else {
                0
            };

        // 分类分段控制条（全部 / 窗口 / 终端 / 网页）
        ui.row()
            .p(3)
            .gap(4)
            .bg(BG_SEGMENT_TRAY)
            .border(1, BG_PILL)
            .rounded(9)
            .items_center()
            .children(|ui| {
                for (tab, label, count) in [
                    (CaptureFilter::All, "全部", all_count),
                    (CaptureFilter::Windows, "窗口", filtered_windows.len()),
                    (CaptureFilter::Terminal, "终端", filtered_terms.len()),
                    (CaptureFilter::Web, "网页", web_count),
                ] {
                    let active = self.capture_filter == tab;
                    let (_, resp) = ui
                        .row()
                        .h(30)
                        .px(12)
                        .gap(6)
                        .rounded(6)
                        .when(active, |c| {
                            c.bg(BG_SURFACE)
                                .shadow(3, 1, Color::hex(0x3C2D1E).alpha(0.12))
                        })
                        .when(!active, |c| c.hover(|s| s.bg(BG_NAV_HOVER)))
                        .items_center()
                        .children_with_response(|ui| {
                            if active {
                                ui.text(label).font_bold().text_color(TEXT_PRIMARY);
                            } else {
                                ui.text(label).text_color(TEXT_NAV);
                            }
                            ui.text(format_args!("{count}"))
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE);
                        });
                    if resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if resp.clicked() {
                        self.capture_filter = tab;
                    }
                }
            });

        // 活跃浮窗来源索引（用于在卡片左下角标注「已创建浮窗」）
        let active_hwnds: HashSet<isize> = snap
            .floats
            .iter()
            .filter_map(|f| f.source_hwnd)
            .collect();
        let active_pids: HashSet<u32> = snap
            .floats
            .iter()
            .filter_map(|f| f.source_shell_pid)
            .collect();
        let active_tabs: HashSet<u32> = snap
            .floats
            .iter()
            .filter_map(|f| f.source_chrome_tab_id)
            .collect();

        // 组装当前筛选下的统一卡片流
        let total_chrome = filtered_chrome_tabs.len();
        let can_toggle_chrome = query.is_empty() && total_chrome > DEFAULT_VISIBLE_CHROME_TABS;
        let visible_chrome_len = if self.show_all_chrome_tabs || !query.is_empty() {
            total_chrome
        } else {
            total_chrome.min(DEFAULT_VISIBLE_CHROME_TABS)
        };
        let visible_chrome = &filtered_chrome_tabs[..visible_chrome_len];

        let mut cards: Vec<UnifiedCard<'_>> = Vec::new();
        match self.capture_filter {
            CaptureFilter::All => {
                // 全部视图按设计稿统一平铺：先活跃窗口，再终端，再 Chrome 网页标签
                for &w in &filtered_windows {
                    cards.push(UnifiedCard::Window(w));
                }
                for &t in &filtered_terms {
                    cards.push(UnifiedCard::Terminal(t));
                }
                if snap.chrome_connected {
                    for &tab in visible_chrome {
                        cards.push(UnifiedCard::ChromeTab(tab));
                    }
                }
            }
            CaptureFilter::Windows => {
                for &w in &filtered_windows {
                    cards.push(UnifiedCard::Window(w));
                }
            }
            CaptureFilter::Terminal => {
                for &t in &filtered_terms {
                    cards.push(UnifiedCard::Terminal(t));
                }
            }
            CaptureFilter::Web => {
                if snap.chrome_connected {
                    for &tab in visible_chrome {
                        cards.push(UnifiedCard::ChromeTab(tab));
                    }
                } else {
                    for &w in &filtered_browser_windows {
                        cards.push(UnifiedCard::Window(w));
                    }
                }
            }
        }

        let (_, _scroll_resp) = ui.scroll().fill().children_with_response(|ui| {
            ui.column().w_fill().gap(16).pr(6).pb(12).children(|ui| {
                // 在「网页」视图且扩展未连接时，展示轻巧的扩展引导条
                if self.capture_filter == CaptureFilter::Web && !snap.chrome_connected {
                    ui.row()
                        .w_fill()
                        .px(14)
                        .py(12)
                        .gap(12)
                        .bg(BG_SURFACE)
                        .border(1, BORDER_BASE)
                        .rounded(12)
                        .items_center()
                        .children(|ui| {
                            ui.icon(IconName::Globe).size(18).text_color(TEXT_MUTED);
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text("连接 Chrome 扩展以启用后台网页局部投送")
                                    .font_bold()
                                    .text_color(TEXT_PRIMARY);
                                ui.text(format_args!(
                                    "加载扩展目录后即可列出最近活跃标签页，切走标签页也能持续刷新（本机端口 :{}）。",
                                    snap.chrome_port
                                ))
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE);
                            });
                            if render_outline_btn(ui, Some(IconName::FolderOpen), "扩展目录", false)
                                .clicked()
                            {
                                self.bridge
                                    .send_command(UiCommand::OpenChromeExtensionDir);
                            }
                        });
                }

                if cards.is_empty() {
                    let hint = match self.capture_filter {
                        CaptureFilter::All => "未匹配到可捕获的窗口、终端或网页标签",
                        CaptureFilter::Windows => "未匹配到运行中的桌面窗口",
                        CaptureFilter::Terminal => "未匹配到运行中的 Windows Terminal 或独立控制台",
                        CaptureFilter::Web => {
                            if snap.chrome_connected {
                                "暂未同步到匹配的 Chrome 标签页，点击右上角刷新重试"
                            } else {
                                "未检测到运行中的浏览器窗口"
                            }
                        }
                    };
                    ui.row()
                        .w_fill()
                        .p(20)
                        .bg(BG_SURFACE)
                        .border(1, BORDER_BASE)
                        .rounded(12)
                        .justify_center()
                        .children(|ui| {
                            ui.text(hint).text_color(TEXT_MUTED);
                        });
                } else {
                    ui.grid(250).w_fill().gap(16).children(|ui| {
                        for card in cards {
                            match card {
                                UnifiedCard::Window(win) => {
                                    let picked = active_hwnds.contains(&win.hwnd_raw);
                                    ui.key(("cap-win", win.hwnd_raw), |ui| {
                                        self.render_window_capture_card(ui, snap, win, picked);
                                    });
                                }
                                UnifiedCard::Terminal(sess) => {
                                    let picked = active_pids.contains(&sess.shell_pid);
                                    ui.key(("cap-term", sess.shell_pid), |ui| {
                                        self.render_terminal_capture_card(ui, snap, sess, picked);
                                    });
                                }
                                UnifiedCard::ChromeTab(tab) => {
                                    let picked =
                                        tab.capturing || active_tabs.contains(&tab.tab_id);
                                    ui.key(("cap-web", tab.tab_id), |ui| {
                                        self.render_web_capture_card(ui, tab, picked);
                                    });
                                }
                            }
                        }
                    });
                }

                // 若 Chrome 标签页超过 10 个，提供展开/收起按钮
                if snap.chrome_connected
                    && matches!(self.capture_filter, CaptureFilter::All | CaptureFilter::Web)
                    && can_toggle_chrome
                {
                    ui.row().w_fill().justify_center().pt(2).children(|ui| {
                        let label = if self.show_all_chrome_tabs {
                            format!("收起为最近活跃 {DEFAULT_VISIBLE_CHROME_TABS} 个网页标签")
                        } else {
                            format!(
                                "展开全部 {total_chrome} 个网页标签（还有 {} 个）",
                                total_chrome - DEFAULT_VISIBLE_CHROME_TABS
                            )
                        };
                        if render_outline_btn(ui, None, &label, false).clicked() {
                            self.show_all_chrome_tabs = !self.show_all_chrome_tabs;
                        }
                    });
                }
            });
        });

        #[cfg(test)]
        {
            if self.test_scroll_to_end {
                ui.scroll_to_end(&_scroll_resp);
                self.test_scroll_to_end = false;
            }
            if let Some((sr, _)) = self.test_rects {
                self.test_rects = Some((sr, _scroll_resp.rect()));
            }
        }
    }

    fn render_window_capture_card(
        &mut self,
        ui: &mut Ui<'_>,
        snap: &DashboardSnapshot,
        win: &TargetWindowItem,
        picked: bool,
    ) {
        let preview = snap
            .window_previews
            .get(&win.hwnd_raw)
            .unwrap_or(&WindowPreviewState::Pending);
        let follow_on = self.follow_app_keys.contains(&win.app_key);
        let tint = hash_tint(&win.app_key);
        let card_border = if picked { ACCENT } else { BORDER_BASE };

        ui.column()
            .w_fill()
            .p(8)
            .bg(BG_SURFACE)
            .border(1, card_border)
            .rounded(12)
            .hover(|s| {
                s.border(1, if picked { ACCENT } else { BORDER_HOVER })
                    .shadow(14, 4, Color::hex(0x3C2D1E).alpha(0.08))
            })
            .children(|ui| {
                // 上部 16:10 预览区（按卡片真实可用宽度精确计算逻辑尺寸防溢出）
                let inner_w = (ui.available_width() - 2.0).clamp(140.0, 480.0);
                let inner_h = (inner_w * 10.0 / 16.0).round();

                let (overlay_clicked, thumb_resp) = ui
                    .stack()
                    .w(inner_w + 2.0)
                    .h(inner_h + 2.0)
                    .bg(APP_BG)
                    .border(1, BORDER_THUMB)
                    .rounded(8)
                    .overflow_hidden()
                    .children_with_response(|ui| {
                        match preview {
                            WindowPreviewState::Ready(bmp) => {
                                ui.image(bmp).size(inner_w, inner_h).alt(&win.title);
                            }
                            other => {
                                let hint = match other {
                                    WindowPreviewState::Pending => "正在采样...",
                                    WindowPreviewState::Minimized => "窗口已最小化",
                                    WindowPreviewState::Unavailable => "暂无法静态预览",
                                    WindowPreviewState::Ready(_) => "",
                                };
                                render_app_placeholder(ui, inner_w, inner_h, tint, hint);
                            }
                        }

                        // 右上角多窗口/最小化角标
                        if win.peer_count > 1 || win.minimized {
                            let badge_text = if win.minimized {
                                "最小化".to_string()
                            } else {
                                format!("{} 个窗口", win.peer_count)
                            };
                            ui.row()
                                .justify_self_end()
                                .self_start()
                                .p(8)
                                .children(|ui| {
                                    ui.row()
                                        .px(7)
                                        .py(2)
                                        .bg(BG_SURFACE.alpha(0.94))
                                        .rounded(6)
                                        .children(|ui| {
                                            ui.text(badge_text)
                                                .text_size(11.0)
                                                .font_bold()
                                                .text_color(TEXT_PRIMARY);
                                        });
                                });
                        }

                        // 悬停遮罩与「创建浮窗」主色药丸
                        let overlay_clicked = render_thumb_hover_overlay(
                            ui,
                            if follow_on {
                                "创建跟随浮窗"
                            } else {
                                "创建浮窗"
                            },
                        );

                        // 左下角「已创建浮窗」主色角标
                        if picked {
                            render_thumb_picked_badge(ui, "已创建浮窗");
                        }
                        overlay_clicked
                    });

                if thumb_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if overlay_clicked || thumb_resp.clicked() {
                    if follow_on {
                        self.bridge.send_command(UiCommand::CreateForApp {
                            app_key: win.app_key.clone(),
                        });
                    } else {
                        self.bridge.send_command(UiCommand::CreateForWindow {
                            hwnd_raw: win.hwnd_raw,
                        });
                    }
                }

                // 下部信息栏：头像 + 标题/程序名 + 跟随程序图钉按钮
                ui.row()
                    .w_fill()
                    .pt(10)
                    .px(4)
                    .pb(2)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        render_card_avatar(ui, tint, &app_initial(&win.app_name));

                        ui.column().w_fill().gap(1).children(|ui| {
                            let title = if win.title.trim().is_empty() {
                                win.app_name.as_str()
                            } else {
                                win.title.as_str()
                            };
                            ui.text(title)
                                .font_bold()
                                .text_color(TEXT_PRIMARY)
                                .truncate();
                            ui.text(&win.app_name)
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE)
                                .truncate();
                        });

                        let pin_btn = if follow_on {
                            IconBtn {
                                icon: IconName::Pin,
                                icon_size: 15.0,
                                w: 32.0,
                                h: 32.0,
                                radius: 7.0,
                                bg: ACCENT_SOFT_BG,
                                hover_bg: Color::hex(0xD4E7DE),
                                active_bg: ACCENT_SOFT_BORDER,
                                fg: ACCENT,
                                hover_fg: ACCENT_HOVER,
                                border: Some(ACCENT_SOFT_BORDER),
                                status_dot: None,
                                pointer_cursor: true,
                                disabled: false,
                            }
                        } else {
                            let mut b = IconBtn::ghost(IconName::Pin, 32.0);
                            b.fg = TEXT_SUBTLE;
                            b
                        };
                        let pin_tip = if follow_on {
                            "已开启跟随程序：点击缩略图将自动追踪该程序活跃窗口"
                        } else {
                            "跟随程序：开启后该程序切窗时浮窗自动切换"
                        };
                        if ui.add(pin_btn).tooltip(pin_tip).clicked() {
                            if follow_on {
                                self.follow_app_keys.remove(&win.app_key);
                            } else {
                                self.follow_app_keys.insert(win.app_key.clone());
                            }
                        }
                    });
            });
    }

    fn render_terminal_capture_card(
        &self,
        ui: &mut Ui<'_>,
        snap: &DashboardSnapshot,
        sess: &TargetTerminalItem,
        picked: bool,
    ) {
        let card_border = if picked { ACCENT } else { BORDER_BASE };
        let term_tint = Color::hex(0xA9CFC0);

        ui.column()
            .w_fill()
            .p(8)
            .bg(BG_SURFACE)
            .border(1, card_border)
            .rounded(12)
            .hover(|s| {
                s.border(1, if picked { ACCENT } else { BORDER_HOVER })
                    .shadow(14, 4, Color::hex(0x3C2D1E).alpha(0.08))
            })
            .children(|ui| {
                let inner_w = (ui.available_width() - 2.0).clamp(140.0, 480.0);
                let inner_h = (inner_w * 10.0 / 16.0).round();

                let (overlay_clicked, thumb_resp) = ui
                    .stack()
                    .w(inner_w + 2.0)
                    .h(inner_h + 2.0)
                    .bg(TERM_BG)
                    .border(1, BORDER_THUMB)
                    .rounded(8)
                    .overflow_hidden()
                    .children_with_response(|ui| {
                        // 深色终端实时输出预览
                        ui.column()
                            .w(inner_w)
                            .h(inner_h)
                            .p(12)
                            .gap(5)
                            .bg(TERM_BG)
                            .overflow_hidden()
                            .children(|ui| {
                                // 顶部极简终端提示条
                                ui.row().gap(6).items_center().children(|ui| {
                                    ui.text(format_args!("$ {}", sess.shell_name))
                                        .mono()
                                        .text_size(10.5)
                                        .text_color(LIVE_GREEN)
                                        .truncate();
                                });
                                if sess.preview_lines.is_empty() {
                                    let placeholder = if snap.sampling_in_progress {
                                        "正在读取终端输出..."
                                    } else {
                                        "（暂无可见输出内容）"
                                    };
                                    ui.text(placeholder)
                                        .mono()
                                        .text_size(10.5)
                                        .text_color(TERM_LINE_DIM)
                                        .truncate();
                                } else {
                                    for line in sess.preview_lines.iter().take(4) {
                                        ui.text(line)
                                            .mono()
                                            .text_size(10.5)
                                            .text_color(TERM_LINE_MAIN)
                                            .truncate();
                                    }
                                }
                            });

                        // 右上角终端规格标签
                        let kind_tag = match sess.kind {
                            TerminalKind::WindowsTerminal => "WT 终端",
                            TerminalKind::StandaloneConsole => "控制台",
                        };
                        ui.row()
                            .justify_self_end()
                            .self_start()
                            .p(8)
                            .children(|ui| {
                                ui.row()
                                    .px(7)
                                    .py(2)
                                    .bg(BG_SURFACE.alpha(0.94))
                                    .rounded(6)
                                    .children(|ui| {
                                        ui.text(kind_tag)
                                            .text_size(11.0)
                                            .font_bold()
                                            .text_color(TEXT_PRIMARY);
                                    });
                            });

                        let overlay_clicked = render_thumb_hover_overlay(ui, "创建浮窗");
                        if picked {
                            render_thumb_picked_badge(ui, "已创建浮窗");
                        }
                        overlay_clicked
                    });

                if thumb_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if overlay_clicked || thumb_resp.clicked() {
                    self.bridge.send_command(UiCommand::CreateForTerminal {
                        shell_pid: sess.shell_pid,
                        shell_name: sess.shell_name.clone(),
                        title: sess.title.clone(),
                        cols: sess.cols,
                        rows: sess.rows,
                        kind: sess.kind,
                    });
                }

                // 下部信息栏
                ui.row()
                    .w_fill()
                    .pt(10)
                    .px(4)
                    .pb(2)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        render_card_avatar(ui, term_tint, ">_");
                        ui.column().w_fill().gap(1).children(|ui| {
                            ui.text(&sess.title)
                                .font_bold()
                                .text_color(TEXT_PRIMARY)
                                .truncate();
                            let sub = match sess.kind {
                                TerminalKind::WindowsTerminal => {
                                    format!(
                                        "Windows Terminal · {} ({}×{})",
                                        sess.shell_name, sess.cols, sess.rows
                                    )
                                }
                                TerminalKind::StandaloneConsole => {
                                    format!(
                                        "控制台 · {} ({}×{})",
                                        sess.shell_name, sess.cols, sess.rows
                                    )
                                }
                            };
                            ui.text(sub).text_size(12.0).text_color(TEXT_SUBTLE).truncate();
                        });
                    });
            });
    }

    fn render_web_capture_card(
        &self,
        ui: &mut Ui<'_>,
        tab: &TargetChromeTabItem,
        picked: bool,
    ) {
        let card_border = if picked { ACCENT } else { BORDER_BASE };
        let web_tint = Color::hex(0xE8A33D);
        let domain = if tab.domain.is_empty() {
            tab.url.as_str()
        } else {
            tab.domain.as_str()
        };

        ui.column()
            .w_fill()
            .p(8)
            .bg(BG_SURFACE)
            .border(1, card_border)
            .rounded(12)
            .hover(|s| {
                s.border(1, if picked { ACCENT } else { BORDER_HOVER })
                    .shadow(14, 4, Color::hex(0x3C2D1E).alpha(0.08))
            })
            .children(|ui| {
                let inner_w = (ui.available_width() - 2.0).clamp(140.0, 480.0);
                let inner_h = (inner_w * 10.0 / 16.0).round();

                let (overlay_clicked, thumb_resp) = ui
                    .stack()
                    .w(inner_w + 2.0)
                    .h(inner_h + 2.0)
                    .bg(WEB_BG)
                    .border(1, BORDER_THUMB)
                    .rounded(8)
                    .overflow_hidden()
                    .children_with_response(|ui| {
                        // 浏览器骨架预览（与设计稿 isWeb 视觉一致，叠加真实域名和标题）
                        ui.column()
                            .w(inner_w)
                            .h(inner_h)
                            .bg(WEB_BG)
                            .children(|ui| {
                                ui.row()
                                    .w_fill()
                                    .h(20)
                                    .px(8)
                                    .gap(5)
                                    .bg(WEB_BAR)
                                    .items_center()
                                    .children(|ui| {
                                        ui.column()
                                            .size(5, 5)
                                            .bg(Color::hex(0xB8C0CC))
                                            .rounded_full();
                                        ui.column()
                                            .size(5, 5)
                                            .bg(Color::hex(0xB8C0CC))
                                            .rounded_full();
                                        ui.text(domain)
                                            .text_size(10.0)
                                            .text_color(TEXT_NAV)
                                            .truncate();
                                    });
                                ui.row().fill().p(10).gap(8).items_start().children(|ui| {
                                    ui.column().w(Sizing::Percent(0.22)).gap(5).children(|ui| {
                                        ui.row().w_fill().h(5).bg(Color::hex(0xC7CDD6)).rounded(3);
                                        ui.row()
                                            .w(Sizing::Percent(0.72))
                                            .h(5)
                                            .bg(Color::hex(0xC7CDD6))
                                            .rounded(3);
                                        ui.row()
                                            .w(Sizing::Percent(0.82))
                                            .h(5)
                                            .bg(Color::hex(0xE06A5A))
                                            .rounded(3);
                                        ui.row().w_fill().h(5).bg(Color::hex(0xC7CDD6)).rounded(3);
                                    });
                                    ui.column().w_fill().gap(6).children(|ui| {
                                        ui.text(&tab.title)
                                            .text_size(11.0)
                                            .font_bold()
                                            .text_color(TEXT_SECONDARY)
                                            .truncate();
                                        ui.row().w_fill().h(5).bg(Color::hex(0xC7CDD6)).rounded(3);
                                        ui.row()
                                            .w(Sizing::Percent(0.88))
                                            .h(5)
                                            .bg(Color::hex(0xC7CDD6))
                                            .rounded(3);
                                        ui.row()
                                            .w(Sizing::Percent(0.50))
                                            .h(5)
                                            .bg(Color::hex(0x6C9CEB))
                                            .rounded(3);
                                        ui.row()
                                            .w(Sizing::Percent(0.80))
                                            .h(5)
                                            .bg(Color::hex(0xC7CDD6))
                                            .rounded(3);
                                    });
                                });
                            });

                        // 右上角标签状态
                        if tab.capturing || tab.active {
                            let (b_bg, b_fg, b_text) = if tab.capturing {
                                (CHROME_OK_BG, CHROME_OK_FG, "投送中")
                            } else {
                                (BG_SURFACE.alpha(0.94), TEXT_PRIMARY, "当前页")
                            };
                            ui.row()
                                .justify_self_end()
                                .self_start()
                                .p(8)
                                .children(|ui| {
                                    ui.row().px(7).py(2).bg(b_bg).rounded(6).children(|ui| {
                                        ui.text(b_text)
                                            .text_size(11.0)
                                            .font_bold()
                                            .text_color(b_fg);
                                    });
                                });
                        }

                        let overlay_clicked = render_thumb_hover_overlay(
                            ui,
                            if tab.capturing {
                                "重新框选"
                            } else {
                                "前往框选"
                            },
                        );
                        if picked {
                            render_thumb_picked_badge(ui, "已创建浮窗");
                        }
                        overlay_clicked
                    });

                if thumb_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if overlay_clicked || thumb_resp.clicked() {
                    if tab.capturing {
                        self.bridge.send_command(UiCommand::ChromeReselectTab {
                            tab_id: tab.tab_id,
                        });
                    } else {
                        self.bridge
                            .send_command(UiCommand::ChromeFocusTabForCapture {
                                tab_id: tab.tab_id,
                            });
                    }
                }

                // 下部信息栏
                ui.row()
                    .w_fill()
                    .pt(10)
                    .px(4)
                    .pb(2)
                    .gap(10)
                    .items_center()
                    .children(|ui| {
                        render_card_avatar(ui, web_tint, "C");
                        ui.column().w_fill().gap(1).children(|ui| {
                            ui.text(&tab.title)
                                .font_bold()
                                .text_color(TEXT_PRIMARY)
                                .truncate();
                            ui.text(format_args!("Chrome · {domain}"))
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE)
                                .truncate();
                        });

                        if tab.capturing {
                            let more = ui
                                .add(IconBtn::ghost(IconName::More, 32.0))
                                .tooltip("更多网页操作")
                                .response();
                            ui.dropdown_menu(&more)
                                .side(Side::Bottom)
                                .align(Align::End)
                                .children(|ui| {
                                    if ui
                                        .menu_item("重新框选区域")
                                        .icon(IconName::Crop)
                                        .clicked()
                                    {
                                        self.bridge.send_command(UiCommand::ChromeReselectTab {
                                            tab_id: tab.tab_id,
                                        });
                                    }
                                    if ui
                                        .menu_item("切换到该标签页")
                                        .icon(IconName::Locate)
                                        .clicked()
                                    {
                                        self.bridge.send_command(UiCommand::ChromeFocusTab {
                                            tab_id: tab.tab_id,
                                        });
                                    }
                                    ui.menu_separator();
                                    if ui
                                        .menu_item("停止投送")
                                        .icon(IconName::Close)
                                        .danger()
                                        .clicked()
                                    {
                                        self.bridge.send_command(UiCommand::ChromeStopTab {
                                            tab_id: tab.tab_id,
                                        });
                                    }
                                });
                        }
                    });
            });
    }

    // ========================================================================
    // 4. 页面二：活跃浮窗（Active.dc.html）
    // ========================================================================

    fn render_active_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let has_floats = !snap.floats.is_empty();
        let can_save_ws = snap
            .floats
            .iter()
            .any(|f| f.kind != ActiveFloatKind::ChromeTab);

        // 页头
        ui.row()
            .w_fill()
            .items_end()
            .justify_between()
            .gap(16)
            .children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text("活跃浮窗")
                        .text_size(22.0)
                        .font_bold()
                        .text_color(TEXT_PRIMARY);
                    ui.text(format_args!(
                        "{} 个浮窗正在运行 · 关闭面板会缩回系统托盘，不会结束源程序",
                        snap.floats.len()
                    ))
                    .text_color(TEXT_MUTED);
                });

                ui.row().gap(8).items_center().children(|ui| {
                    if snap.has_click_through
                        && render_primary_btn(ui, Some(IconName::Layers), "解除穿透", false)
                            .clicked()
                    {
                        self.bridge.send_command(UiCommand::EscapeClickThrough);
                    }
                    let (vis_icon, vis_label) = if snap.all_hidden {
                        (IconName::Eye, "显示全部")
                    } else {
                        (IconName::EyeOff, "隐藏全部")
                    };
                    if render_outline_btn(ui, Some(vis_icon), vis_label, !has_floats).clicked() {
                        self.bridge.send_command(UiCommand::ToggleAllVisibility);
                    }
                    if render_outline_btn(ui, None, "保存为工作区", !can_save_ws).clicked() {
                        self.workspace_name.clear();
                        self.save_ws_open = true;
                    }
                });
            });

        if let Some(notice) = &snap.status_notice {
            ui.row()
                .w_fill()
                .px(14)
                .py(8)
                .bg(BG_SURFACE)
                .border(1, BORDER_BASE)
                .rounded(8)
                .items_center()
                .children(|ui| {
                    ui.text(notice).text_size(12.0).text_color(TEXT_SECONDARY);
                });
        }

        let query = self.search_query.trim().to_lowercase();
        let filtered_floats: Vec<&ActiveFloatItem> = snap
            .floats
            .iter()
            .filter(|f| {
                query.is_empty()
                    || f.title.to_lowercase().contains(&query)
                    || f.source_desc.to_lowercase().contains(&query)
                    || f.mode_label.to_lowercase().contains(&query)
            })
            .collect();

        if !has_floats {
            ui.column().fill().center().gap(12).children(|ui| {
                ui.icon(IconName::FloatingWindow)
                    .size(32)
                    .text_color(TEXT_MUTED);
                ui.text("暂无运行中的浮窗")
                    .text_size(16.0)
                    .font_bold()
                    .text_color(TEXT_PRIMARY);
                ui.text("按快捷键框选任意屏幕区域，或前往「新建捕获」直接挑选窗口与终端。")
                    .text_color(TEXT_MUTED);
                ui.row().gap(10).pt(4).children(|ui| {
                    let pick_label =
                        format!("屏幕拾取 ({})", snap.hotkeys.new_float.format_display());
                    if render_primary_btn(ui, Some(IconName::Crop), &pick_label, false).clicked() {
                        self.bridge.send_command(UiCommand::OpenPicker);
                    }
                    if render_outline_btn(ui, Some(IconName::PlusCircle), "前往新建捕获", false)
                        .clicked()
                    {
                        self.page = NavPage::Capture;
                    }
                });
            });
            return;
        }

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().gap(16).pr(6).pb(12).children(|ui| {
                // 白纸圆角表格容器
                ui.column()
                    .w_fill()
                    .py(2)
                    .bg(BG_SURFACE)
                    .border(1, BORDER_BASE)
                    .rounded(12)
                    .children(|ui| {
                        // 表头行
                        ui.row()
                            .w_fill()
                            .px(16)
                            .py(10)
                            .gap(16)
                            .items_center()
                            .children(|ui| {
                                ui.row().w(112).children(|ui| {
                                    ui.text("预览").text_size(12.0).text_color(TEXT_SUBTLE);
                                });
                                ui.row().w_fill().children(|ui| {
                                    ui.text("浮窗").text_size(12.0).text_color(TEXT_SUBTLE);
                                });
                                ui.row().w(210).children(|ui| {
                                    ui.text("状态").text_size(12.0).text_color(TEXT_SUBTLE);
                                });
                                ui.row().w(176).justify_end().children(|ui| {
                                    ui.text("操作").text_size(12.0).text_color(TEXT_SUBTLE);
                                });
                            });
                        ui.row().w_fill().h(1).bg(BORDER_BASE);

                        if filtered_floats.is_empty() {
                            ui.row()
                                .w_fill()
                                .p(20)
                                .justify_center()
                                .children(|ui| {
                                    ui.text("未匹配到符合搜索条件的活跃浮窗").text_color(TEXT_MUTED);
                                });
                        } else {
                            let row_count = filtered_floats.len();
                            for (idx, item) in filtered_floats.into_iter().enumerate() {
                                let preview = snap.float_previews.get(&item.id);
                                ui.key(("active-row", item.id), |ui| {
                                    self.render_active_float_row(ui, item, preview);
                                });
                                if idx + 1 < row_count {
                                    ui.row().w_fill().h(1).bg(BORDER_SUBTLE);
                                }
                            }
                        }
                    });

                // 底部虚线引导条
                let hk_text = hotkey_space_display(snap.hotkeys.new_float);
                render_dashed_banner(ui, |ui| {
                    ui.row()
                        .w_fill()
                        .px(16)
                        .py(14)
                        .gap(8)
                        .items_center()
                        .children(|ui| {
                            ui.row().w_fill().gap(6).items_center().children(|ui| {
                                ui.text("再加一个？按").text_color(TEXT_MUTED);
                                render_kbd_chip(ui, &hk_text, false);
                                ui.text("框选屏幕区域，或去新建捕获里直接挑窗口。")
                                    .text_color(TEXT_MUTED)
                                    .truncate();
                            });
                            let (_, go_resp) = ui
                                .row()
                                .px(6)
                                .py(4)
                                .rounded(6)
                                .hover(|s| s.bg(BG_BTN_HOVER))
                                .children_with_response(|ui| {
                                    ui.text("前往新建捕获 →")
                                        .font_bold()
                                        .text_color(ACCENT);
                                });
                            if go_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if go_resp.clicked() {
                                self.page = NavPage::Capture;
                            }
                        });
                });
            });
        });
    }

    fn render_active_float_row(
        &self,
        ui: &mut Ui<'_>,
        item: &ActiveFloatItem,
        preview: Option<&FloatLivePreview>,
    ) {
        const PW: f32 = 112.0;
        const PH: f32 = 70.0;
        let id = item.id;
        let is_live = item.visible && !item.paused;

        let (_, row_resp) = ui
            .row()
            .w_fill()
            .px(16)
            .py(14)
            .gap(16)
            .hover(|s| s.bg(BG_ROW_HOVER))
            .items_center()
            .children_with_response(|ui| {
                // 列 1：112×70 实时画面预览（叠加右下角实时绿点）
                let border_col = if item.interact_enabled {
                    LIVE_GREEN
                } else {
                    BORDER_THUMB
                };
                let preview_bg = match item.kind {
                    ActiveFloatKind::Terminal => TERM_BG,
                    ActiveFloatKind::ChromeTab => WEB_BG,
                    ActiveFloatKind::Window | ActiveFloatKind::Monitor => APP_BG,
                };
                let (_, prev_resp) = ui
                    .stack()
                    .w(PW)
                    .h(PH)
                    .bg(preview_bg)
                    .border(1, border_col)
                    .rounded(7)
                    .overflow_hidden()
                    .children_with_response(|ui| {
                        match preview {
                            Some(FloatLivePreview::Image(bmp)) => {
                                ui.image(bmp).size(PW - 2.0, PH - 2.0).alt(&item.title);
                            }
                            Some(FloatLivePreview::Terminal { lines }) => {
                                render_terminal_mini_preview(ui, lines, PW - 2.0, PH - 2.0);
                            }
                            None => {
                                let ic = match item.kind {
                                    ActiveFloatKind::Terminal => IconName::Terminal,
                                    ActiveFloatKind::ChromeTab => IconName::Globe,
                                    ActiveFloatKind::Window | ActiveFloatKind::Monitor => {
                                        IconName::Monitor
                                    }
                                };
                                ui.column().fill().center().children(|ui| {
                                    ui.icon(ic)
                                        .size(16)
                                        .text_color(Color::hex(0x8B94A7));
                                });
                            }
                        }

                        if is_live {
                            ui.row()
                                .justify_self_end()
                                .self_end()
                                .p(6)
                                .children(|ui| {
                                    ui.column()
                                        .size(7, 7)
                                        .bg(LIVE_GREEN)
                                        .rounded_full();
                                });
                        }
                    });
                ui.tooltip(
                    &prev_resp,
                    if item.interact_enabled {
                        "点击退出交互模式"
                    } else {
                        "点击快速进入交互模式"
                    },
                );
                if prev_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if prev_resp.clicked() {
                    self.bridge.send_command(UiCommand::FloatToggleInteract(id));
                }

                // 列 2：浮窗名称 + 来源 + 尺寸与渲染模式
                ui.column().w_fill().gap(3).children(|ui| {
                    ui.text(&item.title)
                        .text_size(14.0)
                        .font_bold()
                        .text_color(TEXT_PRIMARY)
                        .truncate();
                    ui.text(&item.source_desc)
                        .text_size(12.0)
                        .text_color(TEXT_SUBTLE)
                        .truncate();
                    let size_prefix = if item.is_cropped { "裁剪" } else { "尺寸" };
                    ui.text(format_args!(
                        "{size_prefix} {} × {} · {}",
                        item.width, item.height, item.mode_label
                    ))
                    .mono()
                    .text_size(11.5)
                    .text_color(TEXT_SUBTLE)
                    .truncate();
                });

                // 列 3：状态胶囊标签区（210px，自动换行）
                ui.flow().w(210).gap(6).children(|ui| {
                    if !item.visible {
                        render_status_tag(ui, "已隐藏", BG_PILL, TEXT_SECONDARY);
                    } else {
                        if item.always_on_top {
                            render_status_tag(ui, "置顶", BG_PILL, TEXT_SECONDARY);
                        }
                        if item.opacity_pct < 100 {
                            let label = format!("透明度 {}%", item.opacity_pct);
                            render_status_tag(ui, &label, BG_PILL, TEXT_SECONDARY);
                        }
                        if item.interact_enabled {
                            render_status_tag(ui, "交互中", CHROME_OK_BG, CHROME_OK_FG);
                        }
                        if item.click_through {
                            render_status_tag(ui, "点击穿透", ACCENT_SOFT_BG, ACCENT_HOVER);
                        }
                        if item.follow_app {
                            render_status_tag(ui, "跟随程序", BG_PILL, TEXT_SECONDARY);
                        }
                        if item.paused {
                            render_status_tag(
                                ui,
                                "已暂停",
                                Color::hex(0xF5E7CE),
                                Color::hex(0x8A5A10),
                            );
                        }
                    }
                });

                // 列 4：极简图标操作组（定位 / 收藏 / 隐藏·显示 / 更多 / 关闭）
                ui.row().w(176).justify_end().gap(4).items_center().children(|ui| {
                    if ui
                        .add(IconBtn::ghost(IconName::Locate, 32.0))
                        .tooltip("定位到浮窗（取消隐藏并置前）")
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::FloatLocate(id));
                    }

                    let can_bookmark = item.kind != ActiveFloatKind::ChromeTab;
                    let mut bm_btn = IconBtn::ghost(IconName::Bookmark, 32.0);
                    bm_btn.disabled = !can_bookmark;
                    let bm_tip = if can_bookmark {
                        "收藏此浮窗"
                    } else {
                        "网页标签浮窗暂不支持单窗收藏"
                    };
                    if ui.add(bm_btn).tooltip(bm_tip).clicked() && can_bookmark {
                        self.bridge.send_command(UiCommand::FloatBookmark(id));
                    }

                    let (eye_icon, eye_tip) = if item.visible {
                        (IconName::EyeOff, "隐藏浮窗")
                    } else {
                        (IconName::Eye, "显示浮窗")
                    };
                    if ui
                        .add(IconBtn::ghost(eye_icon, 32.0))
                        .tooltip(eye_tip)
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::FloatToggleVisible(id));
                    }

                    let more_resp = ui
                        .add(IconBtn::ghost(IconName::More, 32.0))
                        .tooltip("更多浮窗控制")
                        .response();
                    ui.dropdown_menu(&more_resp)
                        .side(Side::Bottom)
                        .align(Align::End)
                        .children(|ui| {
                            self.render_float_more_menu_items(ui, item);
                        });

                    let mut close_btn = IconBtn::ghost(IconName::Close, 32.0);
                    close_btn.icon_size = 14.0;
                    if ui.add(close_btn).tooltip("关闭浮窗").clicked() {
                        self.bridge.send_command(UiCommand::FloatClose(id));
                    }
                });
            });

        // 整行右键也提供完整快捷菜单
        ui.context_menu(&row_resp).children(|ui| {
            self.render_float_more_menu_items(ui, item);
        });
    }

    fn render_float_more_menu_items(&self, ui: &mut Ui<'_>, item: &ActiveFloatItem) {
        let id = item.id;
        let interact_label = if item.interact_enabled {
            "退出交互模式"
        } else {
            "进入交互模式"
        };
        let interact_icon = if item.kind == ActiveFloatKind::Terminal {
            IconName::Keyboard
        } else {
            IconName::Mouse
        };
        if ui.menu_item(interact_label).icon(interact_icon).clicked() {
            self.bridge.send_command(UiCommand::FloatToggleInteract(id));
        }
        let pause_label = if item.paused { "恢复刷新" } else { "暂停画面" };
        let pause_icon = if item.paused {
            IconName::Play
        } else {
            IconName::Pause
        };
        if ui.menu_item(pause_label).icon(pause_icon).clicked() {
            self.bridge.send_command(UiCommand::FloatTogglePause(id));
        }
        let through_label = if item.click_through {
            "关闭点击穿透"
        } else {
            "开启点击穿透"
        };
        if ui
            .menu_item(through_label)
            .icon(IconName::Layers)
            .clicked()
        {
            self.bridge.send_command(UiCommand::FloatToggleThrough(id));
        }
        let shadow_label = if item.shadow_enabled {
            "关闭背景阴影"
        } else {
            "开启背景阴影"
        };
        if ui.menu_item(shadow_label).clicked() {
            self.bridge.send_command(UiCommand::FloatToggleShadow(id));
        }
        if item.kind != ActiveFloatKind::Terminal {
            let cur_label = if item.show_cursor {
                "隐藏画面光标"
            } else {
                "显示画面光标"
            };
            if ui.menu_item(cur_label).clicked() {
                self.bridge.send_command(UiCommand::FloatToggleCursor(id));
            }
        }
        if item.is_cropped
            && ui
                .menu_item("重置局部裁剪")
                .icon(IconName::RotateCcw)
                .clicked()
        {
            self.bridge.send_command(UiCommand::FloatResetCrop(id));
        }
        ui.menu_separator();
        if ui
            .menu_item("关闭浮窗")
            .icon(IconName::Close)
            .danger()
            .clicked()
        {
            self.bridge.send_command(UiCommand::FloatClose(id));
        }
    }

    // ========================================================================
    // 5. 页面三：工作区与收藏（Workspaces.dc.html）
    // ========================================================================

    fn render_workspaces_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let saveable_count = snap
            .floats
            .iter()
            .filter(|f| f.kind != ActiveFloatKind::ChromeTab)
            .count();
        let can_save = saveable_count > 0;

        // 页头
        ui.row()
            .w_fill()
            .items_end()
            .justify_between()
            .gap(16)
            .children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text("工作区与收藏")
                        .text_size(22.0)
                        .font_bold()
                        .text_color(TEXT_PRIMARY);
                    ui.text("把一整套浮窗布局存下来，重启后一键还原到原位置。")
                        .text_color(TEXT_MUTED);
                });
                ui.row().gap(8).items_center().children(|ui| {
                    if render_outline_btn(ui, Some(IconName::Folder), "配置目录", false).clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenConfigDir);
                    }
                    let save_label = if can_save {
                        format!("保存当前布局（{saveable_count} 个浮窗）")
                    } else {
                        "保存当前布局".to_string()
                    };
                    if render_primary_btn(ui, Some(IconName::Plus), &save_label, !can_save)
                        .clicked()
                    {
                        self.workspace_name.clear();
                        self.save_ws_open = true;
                    }
                });
            });

        let query = self.search_query.trim().to_lowercase();
        let filtered_ws: Vec<&SavedWorkspaceItem> = snap
            .workspaces
            .iter()
            .filter(|w| {
                query.is_empty()
                    || w.name.to_lowercase().contains(&query)
                    || w.meta.to_lowercase().contains(&query)
            })
            .collect();
        let filtered_bm: Vec<&SavedBookmarkItem> = snap
            .bookmarks
            .iter()
            .filter(|b| {
                query.is_empty()
                    || b.name.to_lowercase().contains(&query)
                    || b.kind_label.to_lowercase().contains(&query)
            })
            .collect();

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().gap(18).pr(6).pb(12).children(|ui| {
                // 区块一：工作区
                ui.column().w_fill().gap(12).children(|ui| {
                    ui.row().gap(8).items_baseline().children(|ui| {
                        ui.text("工作区")
                            .text_size(14.0)
                            .font_bold()
                            .text_color(TEXT_PRIMARY);
                        ui.text(format_args!("{}", filtered_ws.len()))
                            .text_size(12.0)
                            .text_color(TEXT_SUBTLE);
                    });

                    if filtered_ws.is_empty() {
                        ui.row()
                            .w_fill()
                            .p(18)
                            .bg(BG_SURFACE)
                            .border(1, BORDER_BASE)
                            .rounded(12)
                            .children(|ui| {
                                ui.text("暂无已保存工作区；打开需要的浮窗后，点击右上角「保存当前布局」即可记录。")
                                    .text_color(TEXT_MUTED);
                            });
                    } else {
                        ui.grid(300).w_fill().gap(16).children(|ui| {
                            for ws in filtered_ws {
                                ui.key(("ws-card", ws.index, &ws.name), |ui| {
                                    self.render_workspace_card(ui, ws);
                                });
                            }
                        });
                    }
                });

                // 区块二：单浮窗收藏
                ui.column().w_fill().gap(12).pt(4).children(|ui| {
                    ui.row().gap(8).items_baseline().children(|ui| {
                        ui.text("单浮窗收藏")
                            .text_size(14.0)
                            .font_bold()
                            .text_color(TEXT_PRIMARY);
                        ui.text("在浮窗上右键 → 收藏，或在活跃浮窗页点书签")
                            .text_size(12.0)
                            .text_color(TEXT_SUBTLE);
                    });

                    if filtered_bm.is_empty() {
                        ui.row()
                            .w_fill()
                            .p(16)
                            .bg(BG_SURFACE)
                            .border(1, BORDER_BASE)
                            .rounded(12)
                            .children(|ui| {
                                ui.text("暂无单浮窗收藏。").text_color(TEXT_MUTED);
                            });
                    } else {
                        ui.flow().w_fill().gap(10).children(|ui| {
                            for bm in filtered_bm {
                                ui.key(("bm-chip", bm.index, &bm.name), |ui| {
                                    self.render_bookmark_card(ui, bm);
                                });
                            }
                        });
                    }
                });
            });
        });
    }

    fn render_workspace_card(&self, ui: &mut Ui<'_>, ws: &SavedWorkspaceItem) {
        ui.column()
            .w_fill()
            .p(12)
            .gap(12)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(12)
            .hover(|s| {
                s.border(1, BORDER_HOVER)
                    .shadow(10, 3, Color::hex(0x3C2D1E).alpha(0.06))
            })
            .children(|ui| {
                // 上部 16:8 屏幕布局缩略示意图
                let preview_w = (ui.available_width() - 2.0).clamp(180.0, 560.0);
                let preview_h = (preview_w * 0.5).round();
                let boxes = ws.preview_boxes.clone();
                ui.row()
                    .w(preview_w + 2.0)
                    .h(preview_h + 2.0)
                    .bg(BG_PREVIEW_TRACK)
                    .border(1, BORDER_BASE)
                    .rounded(8)
                    .overflow_hidden()
                    .children(|ui| {
                        ui.canvas(preview_w, preview_h).paint(move |p| {
                            let (cw, ch) = p.size();
                            draw_workspace_layout_boxes(p, cw, ch, &boxes);
                        });
                    });

                // 下部：名称 + 元信息 + 更多菜单 + 还原按钮
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.text(&ws.name)
                            .text_size(14.0)
                            .font_bold()
                            .text_color(TEXT_PRIMARY)
                            .truncate();
                        ui.text(&ws.meta)
                            .text_size(12.0)
                            .text_color(TEXT_SUBTLE)
                            .truncate();
                    });

                    let more_resp = ui
                        .add(IconBtn::ghost(IconName::More, 32.0))
                        .tooltip("更多操作")
                        .response();
                    ui.dropdown_menu(&more_resp)
                        .side(Side::Bottom)
                        .align(Align::End)
                        .children(|ui| {
                            if ui
                                .menu_item("还原此工作区")
                                .icon(IconName::FloatingWindow)
                                .clicked()
                            {
                                self.bridge.send_command(UiCommand::OpenWorkspace(ws.index));
                            }
                            ui.menu_separator();
                            if ui
                                .menu_item("删除工作区")
                                .icon(IconName::Trash)
                                .danger()
                                .clicked()
                            {
                                self.bridge
                                    .send_command(UiCommand::DeleteWorkspace(ws.index));
                            }
                        });

                    if render_soft_accent_btn(ui, "还原").clicked() {
                        self.bridge.send_command(UiCommand::OpenWorkspace(ws.index));
                    }
                });
            });
    }

    fn render_bookmark_card(&self, ui: &mut Ui<'_>, bm: &SavedBookmarkItem) {
        let (icon_bg, icon_fg, icon_name) = match bm.kind {
            ActiveFloatKind::Terminal => (TERM_BG, LIVE_GREEN, IconName::Terminal),
            ActiveFloatKind::ChromeTab => (WEB_BG, ACCENT, IconName::Globe),
            ActiveFloatKind::Window => (WEB_BG, TEXT_NAV, IconName::Monitor),
            ActiveFloatKind::Monitor => (WS_BOX_WIN, TEXT_NAV, IconName::Crop),
        };

        let (_, card_resp) = ui
            .row()
            .h(52)
            .pl(8)
            .pr(8)
            .gap(10)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .hover(|s| s.border(1, BORDER_HOVER))
            .items_center()
            .children_with_response(|ui| {
                ui.row()
                    .size(36, 36)
                    .bg(icon_bg)
                    .rounded(7)
                    .center()
                    .children(|ui| {
                        ui.icon(icon_name).size(16).text_color(icon_fg);
                    });
                ui.column().max_w(200).gap(1).children(|ui| {
                    ui.text(&bm.name)
                        .font_bold()
                        .text_color(TEXT_PRIMARY)
                        .truncate();
                    ui.text(format_args!("{} · {}", bm.kind_label, bm.size_label))
                        .text_size(12.0)
                        .text_color(TEXT_SUBTLE)
                        .truncate();
                });

                let mut del_btn = IconBtn::ghost(IconName::Close, 26.0);
                del_btn.icon_size = 12.0;
                del_btn.fg = TEXT_SUBTLE;
                if ui.add(del_btn).tooltip("移除此收藏").clicked() {
                    self.bridge.send_command(UiCommand::DeleteBookmark(bm.index));
                }
            });

        if card_resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if card_resp.clicked() {
            self.bridge.send_command(UiCommand::OpenBookmark(bm.index));
        }
        ui.context_menu(&card_resp).children(|ui| {
            if ui.menu_item("打开浮窗").icon(IconName::FloatingWindow).clicked() {
                self.bridge.send_command(UiCommand::OpenBookmark(bm.index));
            }
            ui.menu_separator();
            if ui.menu_item("删除收藏").icon(IconName::Trash).danger().clicked() {
                self.bridge.send_command(UiCommand::DeleteBookmark(bm.index));
            }
        });
    }

    // ========================================================================
    // 6. 居中双栏设置模态窗（760×640，Settings.dc.html）
    // ========================================================================

    fn render_settings_modal(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        if !self.settings_open {
            if self.settings_was_open {
                self.stop_recording_hotkey();
                self.settings_was_open = false;
            }
            return;
        }

        // Esc 键逻辑：正在录制快捷键时仅取消录制；否则关闭设置窗
        if ui.key_pressed(Key::Escape) {
            if self.recording_hotkey.is_some() {
                self.stop_recording_hotkey();
            } else {
                self.close_settings();
                self.settings_was_open = false;
                return;
            }
        }

        // 切入检测更新标签页时自动触发一次更新检查
        if self.settings_tab != self.prev_settings_tab {
            if self.prev_settings_tab == SettingsTab::Shortcuts {
                self.stop_recording_hotkey();
            }
            self.prev_settings_tab = self.settings_tab;
            if self.settings_tab == SettingsTab::Updates
                && matches!(snap.update_state, UpdateCheckState::Idle)
            {
                self.bridge.send_command(UiCommand::CheckForUpdates);
            }
        } else if !self.settings_was_open
            && self.settings_tab == SettingsTab::Updates
            && matches!(snap.update_state, UpdateCheckState::Idle)
        {
            self.bridge.send_command(UiCommand::CheckForUpdates);
        }
        self.settings_was_open = true;

        let (win_w, win_h) = ui.window_size();
        let modal_w = 760.0_f32.min((win_w - 32.0).max(520.0));
        let modal_h = 640.0_f32.min((win_h - 32.0).max(380.0));
        let mut should_close = false;

        let (_, scrim_resp) = ui
            .overlay(Place::Fill)
            .style(
                Style::column()
                    .fill()
                    .center()
                    .bg(Color::hex(0x2A2520).alpha(0.36)),
            )
            .children_with_response(|ui| {
                // 内层弹窗容器接管点击，防止点击弹窗内部误关遮罩
                let (_, _modal_resp) = ui
                    .row()
                    .size(modal_w, modal_h)
                    .bg(BG_DIALOG)
                    .border(1, BORDER_DIALOG)
                    .rounded(12)
                    .shadow(24, 8, Color::hex(0x2A2520).alpha(0.18))
                    .overflow_hidden()
                    .children_with_response(|ui| {
                        // 左侧导航栏（176px）
                        ui.column()
                            .w(176)
                            .h_fill()
                            .bg(BG_SIDEBAR)
                            .px(10)
                            .py(18)
                            .gap(2)
                            .children(|ui| {
                                ui.row().px(10).pb(14).children(|ui| {
                                    ui.text("设置")
                                        .text_size(15.0)
                                        .font_bold()
                                        .text_color(TEXT_PRIMARY);
                                });

                                for (tab, label) in [
                                    (SettingsTab::General, "常规"),
                                    (SettingsTab::Shortcuts, "快捷键"),
                                    (SettingsTab::Gestures, "浮窗手势"),
                                    (SettingsTab::Updates, "检测更新"),
                                    (SettingsTab::About, "关于"),
                                ] {
                                    let active = self.settings_tab == tab;
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(34)
                                        .px(10)
                                        .rounded(7)
                                        .bg(if active {
                                            BG_NAV_ACTIVE
                                        } else {
                                            Color::hex(0x000000).alpha(0.0)
                                        })
                                        .hover(|s| {
                                            s.bg(if active {
                                                BG_NAV_ACTIVE
                                            } else {
                                                BG_BTN_HOVER
                                            })
                                        })
                                        .items_center()
                                        .children_with_response(|ui| {
                                            if active {
                                                ui.text(label).font_bold().text_color(TEXT_PRIMARY);
                                            } else {
                                                ui.text(label).text_color(TEXT_NAV);
                                            }
                                        });
                                    if resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if resp.clicked() {
                                        self.settings_tab = tab;
                                    }
                                }

                                ui.spacer();

                                ui.column().px(10).gap(2).children(|ui| {
                                    ui.text(format_args!("PinCrop v{APP_VERSION}"))
                                        .text_size(11.0)
                                        .text_color(TEXT_MUTED);
                                    ui.text("Windows 10 1903+ / 11 x64")
                                        .text_size(11.0)
                                        .text_color(TEXT_MUTED);
                                });
                            });

                        // 竖向分隔线
                        ui.column().w(1).h_fill().bg(BORDER_BASE);

                        // 右侧正文区
                        ui.column().fill().bg(BG_DIALOG).children(|ui| {
                            // 顶部标题栏（56px）
                            ui.row()
                                .w_fill()
                                .h(56)
                                .pl(24)
                                .pr(12)
                                .gap(10)
                                .items_center()
                                .children(|ui| {
                                    ui.text(self.settings_tab.title())
                                        .text_size(16.0)
                                        .font_bold()
                                        .text_color(TEXT_PRIMARY)
                                        .w_fill();

                                    if self.settings_tab == SettingsTab::Shortcuts {
                                        let is_default = snap.hotkeys == HotkeyConfig::default();
                                        if (!is_default || self.recording_hotkey.is_some())
                                            && render_outline_btn(
                                                ui,
                                                Some(IconName::RotateCcw),
                                                "恢复默认",
                                                false,
                                            )
                                            .clicked()
                                        {
                                            self.recording_hotkey = None;
                                            self.bridge.send_command(UiCommand::ResetHotkeys);
                                        }
                                    }

                                    let mut close = IconBtn::ghost(IconName::Close, 32.0);
                                    close.icon_size = 14.0;
                                    if ui.add(close).tooltip("关闭设置").clicked() {
                                        should_close = true;
                                    }
                                });
                            ui.row().w_fill().h(1).bg(BORDER_BASE);

                            // 可滚动内容体
                            ui.scroll().fill().children(|ui| {
                                ui.column()
                                    .w_fill()
                                    .px(20)
                                    .pt(16)
                                    .pb(20)
                                    .gap(14)
                                    .children(|ui| match self.settings_tab {
                                        SettingsTab::General => {
                                            self.render_settings_general_tab(ui, snap);
                                        }
                                        SettingsTab::Shortcuts => {
                                            self.render_settings_shortcuts_tab(ui, snap);
                                        }
                                        SettingsTab::Gestures => {
                                            self.render_settings_gestures_tab(ui);
                                        }
                                        SettingsTab::Updates => {
                                            self.render_settings_updates_tab(ui, snap);
                                        }
                                        SettingsTab::About => {
                                            self.render_settings_about_tab(ui);
                                        }
                                    });
                            });
                        });
                    });
            });

        if should_close || scrim_resp.clicked() {
            self.close_settings();
            self.settings_was_open = false;
        }
    }

    fn render_settings_general_tab(&self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        ui.row().px(4).children(|ui| {
            ui.text("隐私与屏幕采集")
                .text_size(12.0)
                .text_color(TEXT_SUBTLE);
        });

        ui.column()
            .w_fill()
            .p(16)
            .gap(12)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .gap(16)
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text("截屏 / 远控时隐藏浮窗")
                                .font_bold()
                                .text_color(TEXT_PRIMARY);
                            ui.text("开启后对所有浮窗启用系统防截屏保护（WDA_EXCLUDEFROMCAPTURE），远程桌面、录屏或共享屏幕时将隐藏浮窗，也可防止整屏采集套娃；关闭后远控完全可见。")
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE);
                        });
                        let mut hide = snap.hide_from_capture;
                        if ui.switch(&mut hide, "").changed() {
                            self.bridge
                                .send_command(UiCommand::SetHideFromCapture(hide));
                        }
                    });

                ui.row().w_fill().h(1).bg(BORDER_ROW);

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let (dot_col, status_text) = if snap.hide_from_capture {
                        (
                            Color::hex(0xB97A18),
                            "当前已开启：所有浮窗对远控、录屏与屏幕共享不可见（修改即时生效）",
                        )
                    } else {
                        (
                            LIVE_GREEN,
                            "当前已关闭：远程连接、录屏与共享屏幕均可正常看到所有浮窗与拾取器",
                        )
                    };
                    ui.column().size(7, 7).bg(dot_col).rounded_full();
                    ui.text(status_text)
                        .text_size(12.0)
                        .text_color(TEXT_SECONDARY);
                });
            });

        ui.row().px(4).pt(8).children(|ui| {
            ui.text("浮窗画面").text_size(12.0).text_color(TEXT_SUBTLE);
        });

        ui.column()
            .w_fill()
            .p(16)
            .gap(12)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .gap(16)
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text("源窗口最小化后继续播放")
                                .font_bold()
                                .text_color(TEXT_PRIMARY);
                            ui.text("系统不再绘制最小化的窗口，浮窗画面会冻结。开启后，源窗口最小化时会被改为完全透明且可点穿的还原状态，浮窗照常实时刷新；从任务栏或 Alt+Tab 切回它即恢复原样，关闭浮窗后自动重新最小化。")
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE);
                        });
                        let mut keep = snap.keep_alive_minimized;
                        if ui.switch(&mut keep, "").changed() {
                            self.bridge
                                .send_command(UiCommand::SetKeepAliveMinimized(keep));
                        }
                    });
            });
    }

    fn render_settings_shortcuts_tab(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        if let Some(recording_action) = self.recording_hotkey {
            if let Some(binding) = poll_recorded_hotkey(ui) {
                self.recording_hotkey = None;
                self.bridge.send_command(UiCommand::UpdateHotkey {
                    action: recording_action,
                    binding,
                });
            }
        }

        if let Some(action) = self.recording_hotkey {
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .gap(8)
                .bg(ACCENT_SOFT_BG)
                .border(1, ACCENT_SOFT_BORDER)
                .rounded(8)
                .items_center()
                .children(|ui| {
                    ui.text(format_args!(
                        "正在为「{}」录制：请直接按下新组合键（按 Esc 取消）",
                        action.title()
                    ))
                    .text_size(12.0)
                    .text_color(ACCENT_HOVER)
                    .w_fill();
                    if render_outline_btn(ui, None, "取消", false).clicked() {
                        self.stop_recording_hotkey();
                    }
                });
        } else if let Some(notice) = &snap.hotkey_notice {
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .bg(BG_SURFACE)
                .border(1, BORDER_BASE)
                .rounded(8)
                .items_center()
                .children(|ui| {
                    ui.text(notice).text_size(12.0).text_color(TEXT_SECONDARY);
                });
        }

        ui.row().px(4).children(|ui| {
            ui.text("全局快捷键 · 点击「修改」即可录制新组合键")
                .text_size(12.0)
                .text_color(TEXT_SUBTLE);
        });

        // 全局快捷键列表卡片
        ui.column()
            .w_fill()
            .py(2)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .children(|ui| {
                for action in HotkeyAction::ALL {
                    let binding = snap.hotkeys.get(action);
                    let registered_ok = snap.hotkey_ok[action.index()];
                    let is_recording = self.recording_hotkey == Some(action);

                    ui.key(("set-hk", action.id()), |ui| {
                        ui.row()
                            .w_fill()
                            .px(14)
                            .py(10)
                            .gap(14)
                            .hover(|s| s.bg(BG_ROW_HOVER))
                            .items_center()
                            .children(|ui| {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.row().items_center().gap(6).children(|ui| {
                                        ui.text(action.title())
                                            .font_bold()
                                            .text_color(TEXT_PRIMARY);
                                        if !registered_ok && !is_recording {
                                            render_status_tag(
                                                ui,
                                                "被占用",
                                                Color::hex(0xF5E7CE),
                                                Color::hex(0x8A5A10),
                                            );
                                        }
                                    });
                                    ui.text(action.description())
                                        .text_size(12.0)
                                        .text_color(TEXT_SUBTLE)
                                        .truncate();
                                });

                                if is_recording {
                                    render_status_tag(ui, "请按键...", ACCENT_SOFT_BG, ACCENT);
                                    if render_small_action_btn(ui, "取消").clicked() {
                                        self.stop_recording_hotkey();
                                    }
                                } else {
                                    ui.row().gap(4).items_center().children(|ui| {
                                        for tok in hotkey_tokens(binding) {
                                            render_kbd_chip(ui, &tok, true);
                                        }
                                    });
                                    if render_small_action_btn(ui, "修改").clicked() {
                                        self.start_recording_hotkey(action);
                                    }
                                }
                            });
                    });
                    ui.row().w_fill().h(1).bg(BORDER_ROW);
                }

                // Chrome 扩展快捷键行
                ui.row()
                    .w_fill()
                    .px(14)
                    .py(10)
                    .gap(14)
                    .hover(|s| s.bg(BG_ROW_HOVER))
                    .items_center()
                    .children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.text("Chrome 网页局部框选")
                                .font_bold()
                                .text_color(TEXT_PRIMARY);
                            ui.text("由浏览器管理，在 chrome://extensions/shortcuts 修改")
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE)
                                .truncate();
                        });
                        ui.row().gap(4).items_center().children(|ui| {
                            for tok in ["Alt", "Shift", "P"] {
                                render_kbd_chip(ui, tok, true);
                            }
                        });
                        let (_, copy_resp) = ui
                            .row()
                            .px(6)
                            .py(4)
                            .rounded(5)
                            .hover(|s| s.bg(BG_BTN_HOVER))
                            .children_with_response(|ui| {
                                ui.text("复制地址").text_size(12.0).text_color(ACCENT);
                            });
                        if copy_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if copy_resp.clicked() {
                            self.bridge.send_command(UiCommand::CopyText(
                                "chrome://extensions/shortcuts".to_string(),
                            ));
                        }
                    });
            });

        // 下方精简浮窗内手势速查（与设计稿一致）
        ui.row()
            .w_fill()
            .px(4)
            .pt(4)
            .justify_between()
            .items_center()
            .children(|ui| {
                ui.text("浮窗内手势").text_size(12.0).text_color(TEXT_SUBTLE);
                let (_, all_g) = ui
                    .row()
                    .px(4)
                    .py(2)
                    .rounded(4)
                    .hover(|s| s.bg(BG_BTN_HOVER))
                    .children_with_response(|ui| {
                        ui.text("查看全部手势 →").text_size(12.0).text_color(ACCENT);
                    });
                if all_g.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if all_g.clicked() {
                    self.settings_tab = SettingsTab::Gestures;
                }
            });

        render_gesture_card(
            ui,
            &[
                ("双击正文", "进入 / 退出交互态：可滚动、划选复制、点击、中文输入"),
                ("拖动四角", "等比缩放；终端浮窗会同步缩放字号"),
                ("拖动四边", "调整裁剪区域与可视行列"),
            ],
        );
    }

    fn render_settings_gestures_tab(&self, ui: &mut Ui<'_>) {
        ui.row().px(4).children(|ui| {
            ui.text("所有画中画与终端浮窗均支持以下直接手势操作")
                .text_size(12.0)
                .text_color(TEXT_SUBTLE);
        });
        render_gesture_card(
            ui,
            &[
                (
                    "双击浮窗正文",
                    "进入 / 退出翠绿边框交互态（滚动、划选复制、点击交互、中文 IME 输入）",
                ),
                (
                    "左键拖拽",
                    "观察态直接拖动移动浮窗；交互态按住 Alt + 拖拽或拖动顶部胶囊条移窗",
                ),
                (
                    "拖动四角",
                    "等比缩放浮窗（按住 Shift 自由比例）；终端浮窗同步缩放文字与窗口",
                ),
                ("拖动四边", "调整裁剪区域；终端浮窗自由增减可视行列数"),
                (
                    "普通滚轮",
                    "观察态等比缩放浮窗；交互态转发滚轮或翻看终端 2000 行回滚历史",
                ),
                (
                    "Alt / Shift 滚轮",
                    "终端 Alt+滚轮单独调字号、Shift+滚轮整体缩放；普通浮窗交互态 Alt+滚轮缩放",
                ),
                ("Ctrl + 滚轮", "平滑调节浮窗不透明度（20% ~ 100%）"),
                (
                    "右键单击",
                    "打开浮窗完整快捷菜单（终端交互态有选区时右键直接复制）",
                ),
            ],
        );
    }

    fn render_settings_updates_tab(&self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let checking = matches!(snap.update_state, UpdateCheckState::Checking);

        ui.column()
            .w_fill()
            .p(16)
            .gap(12)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(12)
                    .children(|ui| {
                        ui.column().gap(3).children(|ui| {
                            ui.row().items_center().gap(8).children(|ui| {
                                ui.text("当前版本").font_bold().text_color(TEXT_PRIMARY);
                                render_status_tag(
                                    ui,
                                    &format!("v{APP_VERSION}"),
                                    BG_PILL,
                                    TEXT_SECONDARY,
                                );
                            });
                            ui.text("通过 GitHub Releases 检测官方最新版本（零后台常驻请求）")
                                .text_size(12.0)
                                .text_color(TEXT_SUBTLE);
                        });
                        if render_primary_btn(
                            ui,
                            Some(IconName::Refresh),
                            if checking { "检查中..." } else { "检查更新" },
                            checking,
                        )
                        .clicked()
                        {
                            self.bridge.send_command(UiCommand::CheckForUpdates);
                        }
                    });

                ui.row().w_fill().h(1).bg(BORDER_ROW);

                match &snap.update_state {
                    UpdateCheckState::Idle => {
                        ui.text("点击上方「检查更新」获取最新 Release 版本信息。")
                            .text_size(12.5)
                            .text_color(TEXT_MUTED);
                    }
                    UpdateCheckState::Checking => {
                        ui.row().items_center().gap(8).children(|ui| {
                            ui.icon(IconName::Refresh).size(15).text_color(ACCENT);
                            ui.text("正在连接 GitHub Releases 检查最新版本...")
                                .text_color(TEXT_SECONDARY);
                        });
                    }
                    UpdateCheckState::UpToDate { latest } => {
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(10)
                            .children(|ui| {
                                ui.row().items_center().gap(6).children(|ui| {
                                    ui.icon(IconName::Check).size(15).text_color(CHROME_OK_FG);
                                    ui.text(format_args!("当前已是最新版本（v{latest}）"))
                                        .font_bold()
                                        .text_color(TEXT_PRIMARY);
                                });
                                if render_outline_btn(
                                    ui,
                                    Some(IconName::ExternalLink),
                                    "查看发布页",
                                    false,
                                )
                                .clicked()
                                {
                                    self.bridge.send_command(UiCommand::OpenExternalUrl(
                                        RELEASES_PAGE_URL.to_string(),
                                    ));
                                }
                            });
                    }
                    UpdateCheckState::UpdateAvailable(info) => {
                        ui.column().w_fill().gap(10).children(|ui| {
                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .gap(10)
                                .children(|ui| {
                                    ui.row().items_center().gap(8).children(|ui| {
                                        render_status_tag(
                                            ui,
                                            &format!("发现新版 {}", info.tag),
                                            ACCENT_SOFT_BG,
                                            ACCENT_HOVER,
                                        );
                                        if !info.published_date.is_empty() {
                                            ui.text(format_args!("发布于 {}", info.published_date))
                                                .text_size(12.0)
                                                .text_color(TEXT_SUBTLE);
                                        }
                                    });
                                    if render_primary_btn(
                                        ui,
                                        Some(IconName::Download),
                                        "前往下载",
                                        false,
                                    )
                                    .clicked()
                                    {
                                        self.bridge.send_command(UiCommand::OpenExternalUrl(
                                            info.html_url.clone(),
                                        ));
                                    }
                                });

                            if !info.notes_preview.is_empty() {
                                ui.column()
                                    .w_fill()
                                    .p(12)
                                    .gap(4)
                                    .bg(BG_MAIN)
                                    .border(1, BORDER_BASE)
                                    .rounded(8)
                                    .children(|ui| {
                                        for line in info.notes_preview.lines() {
                                            ui.text(line)
                                                .text_size(12.0)
                                                .text_color(TEXT_SECONDARY);
                                        }
                                    });
                            }
                        });
                    }
                    UpdateCheckState::Failed(err) => {
                        ui.column().w_fill().gap(10).children(|ui| {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.icon(IconName::Alert)
                                    .size(15)
                                    .text_color(Color::hex(0xB97A18));
                                ui.text(err).text_color(TEXT_PRIMARY);
                            });
                            ui.row().gap(8).children(|ui| {
                                if render_outline_btn(
                                    ui,
                                    Some(IconName::Refresh),
                                    "重试检查",
                                    false,
                                )
                                .clicked()
                                {
                                    self.bridge.send_command(UiCommand::CheckForUpdates);
                                }
                                if render_outline_btn(
                                    ui,
                                    Some(IconName::ExternalLink),
                                    "手动打开 Releases",
                                    false,
                                )
                                .clicked()
                                {
                                    self.bridge.send_command(UiCommand::OpenExternalUrl(
                                        RELEASES_PAGE_URL.to_string(),
                                    ));
                                }
                            });
                        });
                    }
                }
            });
    }

    fn render_settings_about_tab(&self, ui: &mut Ui<'_>) {
        ui.column()
            .w_fill()
            .p(18)
            .gap(12)
            .bg(BG_SURFACE)
            .border(1, BORDER_BASE)
            .rounded(10)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(12).children(|ui| {
                    if let Some(icon) = &self.brand_icon {
                        ui.image(icon).size(36, 36);
                    }
                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.row().items_center().gap(8).children(|ui| {
                            ui.text("PinCrop")
                                .text_size(16.0)
                                .font_bold()
                                .text_color(TEXT_PRIMARY);
                            render_status_tag(
                                ui,
                                &format!("v{APP_VERSION}"),
                                ACCENT_SOFT_BG,
                                ACCENT_HOVER,
                            );
                        });
                        ui.text("极简 Windows 原生全局画中画（PiP）浮窗工作台")
                            .text_size(12.5)
                            .text_color(TEXT_MUTED);
                    });
                });

                ui.text("专为观测 AI Coding Agent 终端输出、Web 流式对话局部区域与多任务并行盯盘而设计；支持同窗多次自由裁剪、后台终端矢量渲染与网页后台局部刷新。")
                    .text_color(TEXT_SECONDARY);

                ui.row().w_fill().h(1).bg(BORDER_ROW);

                for (label, value) in [
                    ("核心技术栈", "Rust · CPUI（纯 CPU 工作台）· WGC · D3D11 · DirectComposition"),
                    ("系统支持", "Windows 10 (1903+) / Windows 11 x64"),
                    ("开源协议", "MIT License"),
                ] {
                    ui.row().w_fill().items_center().gap(12).children(|ui| {
                        ui.row().w(84).children(|ui| {
                            ui.text(label).text_size(12.5).text_color(TEXT_SUBTLE);
                        });
                        ui.text(value).text_size(12.5).text_color(TEXT_PRIMARY).w_fill();
                    });
                }

                ui.row().w_fill().h(1).bg(BORDER_ROW);

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if render_primary_btn(ui, Some(IconName::ExternalLink), "GitHub 仓库", false)
                        .clicked()
                    {
                        self.bridge
                            .send_command(UiCommand::OpenExternalUrl(REPO_URL.to_string()));
                    }
                    if render_outline_btn(ui, Some(IconName::Download), "Releases 页面", false)
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenExternalUrl(
                            RELEASES_PAGE_URL.to_string(),
                        ));
                    }
                    if render_outline_btn(ui, Some(IconName::FolderOpen), "配置目录", false)
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenConfigDir);
                    }
                });
            });
    }

    // ========================================================================
    // 7. 保存工作区命名轻量模态窗
    // ========================================================================

    fn render_save_workspace_modal(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        if !self.save_ws_open {
            return;
        }
        if ui.key_pressed(Key::Escape) {
            self.save_ws_open = false;
            return;
        }

        let saveable_count = snap
            .floats
            .iter()
            .filter(|f| f.kind != ActiveFloatKind::ChromeTab)
            .count();
        let mut close_now = false;
        let mut commit_now = false;

        let (_, scrim_resp) = ui
            .overlay(Place::Fill)
            .style(
                Style::column()
                    .fill()
                    .center()
                    .bg(Color::hex(0x2A2520).alpha(0.36)),
            )
            .children_with_response(|ui| {
                let (_, _) = ui
                    .column()
                    .w(420)
                    .p(20)
                    .gap(14)
                    .bg(BG_DIALOG)
                    .border(1, BORDER_DIALOG)
                    .rounded(12)
                    .shadow(20, 6, Color::hex(0x2A2520).alpha(0.18))
                    .children_with_response(|ui| {
                        ui.row().w_fill().items_center().justify_between().children(|ui| {
                            ui.text("保存当前布局为工作区")
                                .text_size(15.5)
                                .font_bold()
                                .text_color(TEXT_PRIMARY);
                            let mut x = IconBtn::ghost(IconName::Close, 28.0);
                            x.icon_size = 13.0;
                            if ui.add(x).clicked() {
                                close_now = true;
                            }
                        });

                        ui.text(format_args!(
                            "将保存当前 {saveable_count} 个浮窗的屏幕位置、尺寸与裁剪区，重启后可一键还原。"
                        ))
                        .text_size(12.5)
                        .text_color(TEXT_MUTED);

                        let submitted = ui
                            .text_input(&mut self.workspace_name)
                            .placeholder("输入工作区名称（留空自动生成默认名）")
                            .autofocus()
                            .clearable()
                            .w_fill()
                            .submitted();
                        if submitted {
                            commit_now = true;
                        }

                        ui.row().w_fill().justify_end().gap(8).pt(2).children(|ui| {
                            if render_outline_btn(ui, None, "取消", false).clicked() {
                                close_now = true;
                            }
                            if render_primary_btn(
                                ui,
                                Some(IconName::Save),
                                "保存工作区",
                                saveable_count == 0,
                            )
                            .clicked()
                            {
                                commit_now = true;
                            }
                        });
                    });
            });

        if commit_now && saveable_count > 0 {
            let name = self.workspace_name.trim().to_string();
            self.workspace_name.clear();
            self.save_ws_open = false;
            self.bridge.send_command(UiCommand::SaveWorkspace(name));
        } else if close_now || scrim_resp.clicked() {
            self.save_ws_open = false;
        }
    }
}

// ============================================================================
// 共享暖纸风格微组件与绘图助手
// ============================================================================

fn render_outline_btn(
    ui: &mut Ui<'_>,
    icon: Option<IconName>,
    label: &str,
    disabled: bool,
) -> Response {
    let fg = if disabled {
        TEXT_SECONDARY.alpha(0.45)
    } else {
        TEXT_SECONDARY
    };
    let (_, resp) = ui
        .row()
        .h(32)
        .px(12)
        .gap(6)
        .bg(Color::hex(0x000000).alpha(0.0))
        .border(1, BORDER_BTN)
        .rounded(7)
        .when(!disabled, |c| {
            c.hover(|s| s.bg(BG_BTN_HOVER)).active(|s| s.bg(BG_BTN_ACTIVE))
        })
        .items_center()
        .children_with_response(|ui| {
            if let Some(ic) = icon {
                ui.icon(ic).size(14).text_color(fg);
            }
            ui.text(label).text_color(fg);
        });
    if !disabled && resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp
}

fn render_primary_btn(
    ui: &mut Ui<'_>,
    icon: Option<IconName>,
    label: &str,
    disabled: bool,
) -> Response {
    let bg = if disabled { ACCENT.alpha(0.45) } else { ACCENT };
    let fg = Color::hex(0xFFFFFF);
    let (_, resp) = ui
        .row()
        .h(32)
        .px(14)
        .gap(6)
        .bg(bg)
        .rounded(7)
        .when(!disabled, |c| {
            c.hover(|s| s.bg(ACCENT_HOVER)).active(|s| s.bg(ACCENT_ACTIVE))
        })
        .items_center()
        .children_with_response(|ui| {
            if let Some(ic) = icon {
                ui.icon(ic).size(14).text_color(fg);
            }
            ui.text(label).font_bold().text_color(fg);
        });
    if !disabled && resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp
}

fn render_soft_accent_btn(ui: &mut Ui<'_>, label: &str) -> Response {
    let (_, resp) = ui
        .row()
        .h(32)
        .px(14)
        .bg(ACCENT_SOFT_BG)
        .border(1, ACCENT_SOFT_BORDER)
        .rounded(7)
        .hover(|s| s.bg(Color::hex(0xD3E6DD)))
        .active(|s| s.bg(ACCENT_SOFT_BORDER))
        .items_center()
        .children_with_response(|ui| {
            ui.text(label).font_bold().text_color(ACCENT_HOVER);
        });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp
}

fn render_small_action_btn(ui: &mut Ui<'_>, label: &str) -> Response {
    let (_, resp) = ui
        .row()
        .h(28)
        .px(10)
        .bg(Color::hex(0x000000).alpha(0.0))
        .border(1, BORDER_BTN)
        .rounded(6)
        .hover(|s| s.bg(BG_BTN_HOVER))
        .active(|s| s.bg(BG_BTN_ACTIVE))
        .items_center()
        .justify_center()
        .children_with_response(|ui| {
            ui.text(label).text_size(12.0).text_color(TEXT_SECONDARY);
        });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    resp
}

fn render_status_tag(ui: &mut Ui<'_>, label: &str, bg: Color, fg: Color) {
    ui.row()
        .px(8)
        .py(3)
        .bg(bg)
        .rounded(6)
        .items_center()
        .children(|ui| {
            ui.text(label).text_size(11.0).text_color(fg);
        });
}

fn render_card_avatar(ui: &mut Ui<'_>, bg: Color, text: &str) {
    ui.row()
        .size(28, 28)
        .bg(bg)
        .rounded(7)
        .center()
        .children(|ui| {
            ui.text(text)
                .text_size(11.5)
                .font_bold()
                .text_color(TEXT_PRIMARY);
        });
}

fn render_app_placeholder(ui: &mut Ui<'_>, w: f32, h: f32, tint: Color, hint: &str) {
    ui.stack().w(w).h(h).bg(APP_BG).children(|ui| {
        ui.canvas(w, h).paint(move |p| {
            let (cw, ch) = p.size();
            let pad_x = 12.0;
            let pad_top = 18.0;
            let pad_bot = 12.0;
            let gap = 6.0;
            let tile_w = ((cw - pad_x * 2.0 - gap * 2.0) / 3.0).max(8.0);
            let tile_h = ((ch - pad_top - pad_bot - gap) / 2.0).max(8.0);
            for row in 0..2 {
                for col in 0..3 {
                    let x = pad_x + col as f32 * (tile_w + gap);
                    let y = pad_top + row as f32 * (tile_h + gap);
                    let color = match (row, col) {
                        (0, 0) => tint,
                        (1, 1) => tint.alpha(0.55),
                        _ => APP_TILE,
                    };
                    p.rounded(CpuiRect::new(x, y, tile_w, tile_h), 4.0, color);
                }
            }
        });
        ui.column().fill().center().children(|ui| {
            ui.row()
                .px(8)
                .py(3)
                .bg(Color::hex(0x151922).alpha(0.76))
                .rounded(6)
                .children(|ui| {
                    ui.text(hint).text_size(11.0).text_color(TERM_LINE_MAIN);
                });
        });
    });
}

/// 缩略图悬停遮罩与主色药丸，返回本帧是否点击了遮罩。
///
/// 遮罩带 `hover` 样式，在 cpui 中会成为铺满缩略图的最上层可交互控件：按下/松开都命中遮罩自身，
/// 外层缩略图容器的 `clicked()` 永远收不到点击（`hovered()` 会包含子控件，`clicked()` 不会）。
/// 调用方必须把这里的返回值与外层 `clicked()` 合并，否则卡片点击毫无反应。
#[must_use]
fn render_thumb_hover_overlay(ui: &mut Ui<'_>, label: &str) -> bool {
    let (_, resp) = ui
        .row()
        .fill()
        .center()
        .bg(Color::hex(0x2A241E).alpha(0.38))
        .opacity(0.0)
        .hover(|s| s.opacity(1.0))
        .children_with_response(|ui| {
            ui.row()
                .h(32)
                .px(14)
                .gap(6)
                .bg(ACCENT)
                .rounded_full()
                .items_center()
                .children(|ui| {
                    ui.icon(IconName::Crop)
                        .size(13)
                        .text_color(Color::hex(0xFFFFFF));
                    ui.text(label)
                        .text_size(12.0)
                        .font_bold()
                        .text_color(Color::hex(0xFFFFFF));
                });
        });
    resp.clicked()
}

fn render_thumb_picked_badge(ui: &mut Ui<'_>, label: &str) {
    ui.row()
        .justify_self_start()
        .self_end()
        .p(8)
        .children(|ui| {
            ui.row()
                .px(8)
                .py(3)
                .bg(ACCENT)
                .rounded(6)
                .children(|ui| {
                    ui.text(label)
                        .text_size(11.0)
                        .font_bold()
                        .text_color(Color::hex(0xFFFFFF));
                });
        });
}

fn render_terminal_mini_preview(
    ui: &mut Ui<'_>,
    lines: &[TerminalPreviewLine],
    w: f32,
    h: f32,
) {
    ui.column()
        .w(w)
        .h(h)
        .px(7)
        .py(6)
        .gap(1)
        .bg(TERM_BG)
        .overflow_hidden()
        .children(|ui| {
            if lines.is_empty() {
                ui.column().fill().center().children(|ui| {
                    ui.icon(IconName::Terminal)
                        .size(16)
                        .text_color(TERM_LINE_DIM);
                });
            } else {
                for line in lines.iter().take(5) {
                    ui.row()
                        .w_fill()
                        .h(11)
                        .items_center()
                        .overflow_hidden()
                        .children(|ui| {
                            if line.spans.is_empty() {
                                ui.text(" ").mono().text_size(8.5);
                            } else {
                                for sp in &line.spans {
                                    let hex = ((sp.rgb[0] as u32) << 16)
                                        | ((sp.rgb[1] as u32) << 8)
                                        | (sp.rgb[2] as u32);
                                    ui.text(&sp.text)
                                        .mono()
                                        .text_size(8.5)
                                        .text_color(Color::hex(hex));
                                }
                            }
                        });
                }
            }
        });
}

fn draw_workspace_layout_boxes(
    p: &mut cpui::Painter<'_>,
    cw: f32,
    ch: f32,
    boxes: &[WorkspacePreviewBox],
) {
    if cw <= 4.0 || ch <= 4.0 {
        return;
    }
    let stroke = Color::hex(0x3C2D1E).alpha(0.12);
    for b in boxes {
        let bx = (b.x * cw).clamp(4.0, (cw - 14.0).max(4.0));
        let by = (b.y * ch).clamp(4.0, (ch - 12.0).max(4.0));
        let bw = (b.w * cw).clamp(16.0, (cw - bx - 4.0).max(12.0));
        let bh = (b.h * ch).clamp(14.0, (ch - by - 4.0).max(10.0));
        let fill = match b.kind {
            ActiveFloatKind::Terminal => WS_BOX_TERM,
            ActiveFloatKind::Monitor => WS_BOX_MON,
            ActiveFloatKind::Window | ActiveFloatKind::ChromeTab => WS_BOX_WIN,
        };
        p.rounded(CpuiRect::new(bx, by, bw, bh), 4.0, stroke);
        p.rounded(
            CpuiRect::new(bx + 1.0, by + 1.0, (bw - 2.0).max(1.0), (bh - 2.0).max(1.0)),
            3.0,
            fill,
        );
    }
}

fn render_dashed_banner(ui: &mut Ui<'_>, content: impl FnOnce(&mut Ui<'_>)) {
    ui.stack().w_fill().rounded(12).children(|ui| {
        ui.canvas(Sizing::FILL, Sizing::FILL).paint(|p| {
            let (cw, ch) = p.size();
            if cw <= 8.0 || ch <= 8.0 {
                return;
            }
            let c = BORDER_BTN;
            let dash = 6.0;
            let gap = 4.0;
            let step = dash + gap;
            let inset = 1.0;

            let mut x = 8.0;
            while x < cw - 8.0 {
                let x2 = (x + dash).min(cw - 8.0);
                p.line((x, inset), (x2, inset), 1.0, c);
                p.line((x, ch - inset), (x2, ch - inset), 1.0, c);
                x += step;
            }
            let mut y = 8.0;
            while y < ch - 8.0 {
                let y2 = (y + dash).min(ch - 8.0);
                p.line((inset, y), (inset, y2), 1.0, c);
                p.line((cw - inset, y), (cw - inset, y2), 1.0, c);
                y += step;
            }
        });
        content(ui);
    });
}

fn render_gesture_card(ui: &mut Ui<'_>, items: &[(&str, &str)]) {
    ui.column()
        .w_fill()
        .py(2)
        .bg(BG_SURFACE)
        .border(1, BORDER_BASE)
        .rounded(10)
        .children(|ui| {
            let total = items.len();
            for (idx, &(gesture, desc)) in items.iter().enumerate() {
                ui.row()
                    .w_fill()
                    .px(14)
                    .py(10)
                    .gap(14)
                    .items_start()
                    .children(|ui| {
                        ui.row().w(116).children(|ui| {
                            ui.text(gesture).font_bold().text_color(TEXT_PRIMARY);
                        });
                        ui.row().w_fill().children(|ui| {
                            ui.text(desc).text_color(TEXT_NAV);
                        });
                    });
                if idx + 1 < total {
                    ui.row().w_fill().h(1).bg(BORDER_ROW);
                }
            }
        });
}

// ============================================================================
// CpuiApp 主循环
// ============================================================================

impl CpuiApp for DashboardApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.waker_registered {
            self.bridge.set_waker(ui.waker());
            self.waker_registered = true;
        }
        self.ensure_native_hwnd();

        if !self.initial_targets_requested {
            self.initial_targets_requested = true;
            self.bridge.send_command(UiCommand::RefreshTargets);
        }

        if self.bridge.should_quit() {
            ui.quit();
            return;
        }
        if self.bridge.take_pending_focus() {
            ui.focus_window();
            if self.page == NavPage::Capture {
                self.bridge.send_command(UiCommand::RefreshTargets);
            } else if self.page == NavPage::Active {
                self.bridge.send_command(UiCommand::RefreshActivePreviews);
            }
        }

        let snap = self.bridge.read_snapshot();
        self.bridge
            .set_active_page_visible(self.page == NavPage::Active);

        let mut search_resp = None;

        ui.column().fill().bg(BG_MAIN).children(|ui| {
            let sr = self.render_title_bar(ui, &snap);
            search_resp = Some(sr);

            // 标题栏与下方主体之间的 1px 暖边框横线
            ui.row().w_fill().h(1).bg(BORDER_BASE);

            ui.row().fill().children(|ui| {
                self.render_sidebar(ui, &snap);

                // 左侧栏与主内容区之间的 1px 暖边框竖线
                ui.column().w(1).h_fill().bg(BORDER_BASE);

                // 主内容区
                ui.column()
                    .fill()
                    .bg(BG_MAIN)
                    .px(28)
                    .pt(24)
                    .pb(20)
                    .gap(18)
                    .children(|ui| match self.page {
                        NavPage::Capture => self.render_capture_page(ui, &snap),
                        NavPage::Active => self.render_active_page(ui, &snap),
                        NavPage::Workspaces => self.render_workspaces_page(ui, &snap),
                    });
            });
        });

        #[cfg(test)]
        if let Some(sr) = search_resp {
            let prev_scroll = self.test_rects.map(|(_, sc)| sc).unwrap_or(sr.rect());
            self.test_rects = Some((sr.rect(), prev_scroll));
        }

        // Ctrl+K 全局快捷聚焦搜索栏（录制快捷键或模态窗打开时不拦截）
        if !self.settings_open
            && !self.save_ws_open
            && self.recording_hotkey.is_none()
            && ui.shortcut_pressed(Shortcut {
                mods: Mods {
                    cmd: false,
                    ctrl: true,
                    alt: false,
                    shift: false,
                },
                key: KeyCode::Char('k'),
            })
        {
            if let Some(sr) = search_resp {
                ui.focus(&sr);
            }
        }

        #[cfg(test)]
        if self.test_open_settings {
            self.settings_open = true;
            self.test_open_settings = false;
        }

        // 渲染模态弹窗
        self.render_settings_modal(ui, &snap);
        self.render_save_workspace_modal(ui, &snap);

        // 切换页面时按需刷新
        if self.page != self.prev_page {
            self.prev_page = self.page;
            if self.page == NavPage::Capture {
                self.bridge.send_command(UiCommand::RefreshTargets);
            } else if self.page == NavPage::Active {
                self.bridge.send_command(UiCommand::RefreshActivePreviews);
            }
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        self.stop_recording_hotkey();
        if self.bridge.should_quit() {
            return true;
        }
        self.ensure_native_hwnd();
        if let Some(hwnd) = self.native_hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        false
    }
}

/// 在快捷键录制态下扫描本帧捕获到的任意合法快捷键组合。
fn poll_recorded_hotkey(ui: &Ui<'_>) -> Option<HotkeyBinding> {
    const MOD_COMBOS: [(bool, bool, bool); 7] = [
        (true, true, true),
        (true, true, false),
        (true, false, true),
        (false, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ];

    const CHAR_KEYS: &[(char, u32)] = &[
        ('a', b'A' as u32), ('b', b'B' as u32), ('c', b'C' as u32), ('d', b'D' as u32),
        ('e', b'E' as u32), ('f', b'F' as u32), ('g', b'G' as u32), ('h', b'H' as u32),
        ('i', b'I' as u32), ('j', b'J' as u32), ('k', b'K' as u32), ('l', b'L' as u32),
        ('m', b'M' as u32), ('n', b'N' as u32), ('o', b'O' as u32), ('p', b'P' as u32),
        ('q', b'Q' as u32), ('r', b'R' as u32), ('s', b'S' as u32), ('t', b'T' as u32),
        ('u', b'U' as u32), ('v', b'V' as u32), ('w', b'W' as u32), ('x', b'X' as u32),
        ('y', b'Y' as u32), ('z', b'Z' as u32),
        ('0', b'0' as u32), ('1', b'1' as u32), ('2', b'2' as u32), ('3', b'3' as u32),
        ('4', b'4' as u32), ('5', b'5' as u32), ('6', b'6' as u32), ('7', b'7' as u32),
        ('8', b'8' as u32), ('9', b'9' as u32),
        ('-', 0xBD), ('=', 0xBB), ('[', 0xDB), (']', 0xDD),
        (';', 0xBA), ('\'', 0xDE), (',', 0xBC), ('.', 0xBE), ('/', 0xBF), ('`', 0xC0),
    ];

    const NAMED_KEYS: &[(Key, u32)] = &[
        (Key::F1, 0x70), (Key::F2, 0x71), (Key::F3, 0x72), (Key::F4, 0x73),
        (Key::F5, 0x74), (Key::F6, 0x75), (Key::F7, 0x76), (Key::F8, 0x77),
        (Key::F9, 0x78), (Key::F10, 0x79), (Key::F11, 0x7A), (Key::F12, 0x7B),
        (Key::Space, 0x20), (Key::Tab, 0x09), (Key::Enter, 0x0D),
        (Key::Backspace, 0x08), (Key::Delete, 0x2E),
        (Key::PageUp, 0x21), (Key::PageDown, 0x22),
        (Key::Home, 0x24), (Key::End, 0x23),
        (Key::Left, 0x25), (Key::Up, 0x26), (Key::Right, 0x27), (Key::Down, 0x28),
    ];

    for (ctrl, alt, shift) in MOD_COMBOS {
        let mods = Mods {
            cmd: false,
            ctrl,
            alt,
            shift,
        };
        for &(ch, vk) in CHAR_KEYS {
            if ui.shortcut_pressed(Shortcut {
                mods,
                key: KeyCode::Char(ch),
            }) {
                return Some(HotkeyBinding::new(ctrl, alt, shift, vk));
            }
        }
        for &(key, vk) in NAMED_KEYS {
            if ui.shortcut_pressed(Shortcut {
                mods,
                key: KeyCode::Named(key),
            }) {
                return Some(HotkeyBinding::new(ctrl, alt, shift, vk));
            }
        }
    }

    for &(key, vk) in &NAMED_KEYS[..12] {
        if ui.shortcut_pressed(Shortcut {
            mods: Mods::default(),
            key: KeyCode::Named(key),
        }) {
            return Some(HotkeyBinding::new(false, false, false, vk));
        }
    }
    None
}

/// 在主线程启动 `cpui` 桌面管理面板（阻塞直至收到真正退出指令）。
pub fn run_dashboard(
    bridge: DashboardBridge,
    open_picker_on_start: bool,
) -> std::result::Result<(), cpui::Error> {
    let theme = pincrop_light_theme();
    let mut options = Options::new(WINDOW_TITLE)
        .size(1120, 720)
        .min_size(780, 520)
        .appearance(Appearance::Light)
        .theme(theme)
        .locale(Locale::zh_cn())
        .font(FontSpec::Name("Inter".into()))
        .font(FontSpec::Name("Segoe UI".into()))
        .font(FontSpec::Name("Microsoft YaHei UI".into()))
        .mono_font(FontSpec::Name("Cascadia Mono".into()))
        .mono_font(FontSpec::Name("Consolas".into()));

    if let Some(icon) = create_pincrop_window_icon() {
        options = options.icon(icon);
    }

    cpui::run(options, DashboardApp::new(bridge, open_picker_on_start))
}

/// 程序化生成 32×32 深森绿圆角品牌图标（匹配设计稿 `#1E6B57` 底 + 右下白色画中画方块）。
fn create_pincrop_window_icon() -> Option<Bitmap> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let outer = rounded_rect_sdf(px - 16.0, py - 16.0, 15.0, 15.0, 7.5);
            let pip = rounded_rect_sdf(px - 20.5, py - 21.0, 6.8, 5.4, 2.8);

            let (r, g, b, a) = if outer <= 0.5 {
                let outer_alpha = (0.5 - outer).clamp(0.0, 1.0);
                if pip <= 0.5 {
                    let t = (0.5 - pip).clamp(0.0, 1.0);
                    let r = (0x1E as f32 * (1.0 - t) + 255.0 * t).round() as u8;
                    let g = (0x6B as f32 * (1.0 - t) + 255.0 * t).round() as u8;
                    let b = (0x57 as f32 * (1.0 - t) + 255.0 * t).round() as u8;
                    (r, g, b, (outer_alpha * 255.0) as u8)
                } else {
                    (0x1E, 0x6B, 0x57, (outer_alpha * 255.0) as u8)
                }
            } else {
                (0, 0, 0, 0)
            };

            let idx = ((y * SIZE + x) * 4) as usize;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    }
    Bitmap::from_rgba(SIZE, SIZE, rgba)
}

fn rounded_rect_sdf(x: f32, y: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = x.abs() - (hw - r);
    let qy = y.abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

fn find_current_thread_window() -> Option<HWND> {
    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            if (style & (WS_CAPTION.0 as isize)) == 0 {
                return BOOL(1);
            }
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(hwnd, &mut buf) as usize;
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len]);
                if title == WINDOW_TITLE {
                    ctx.found = Some(hwnd);
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }

    let mut ctx = Ctx { found: None };
    let tid = unsafe { GetCurrentThreadId() };
    unsafe {
        let _ = EnumThreadWindows(tid, Some(enum_cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

fn call_prev_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let prev_raw = PREV_WNDPROC.load(Ordering::Acquire);
    if prev_raw != 0 {
        let prev: WNDPROC = unsafe { std::mem::transmute(prev_raw) };
        unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

/// Win32 一体化标题栏窗口过程：取消系统标题栏并保留四边/四角流畅原生缩放与最大化钳制。
unsafe extern "system" fn custom_titlebar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let prev_raw = PREV_WNDPROC.swap(0, Ordering::AcqRel);
            if prev_raw != 0 {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev_raw);
                }
                let prev: WNDPROC = unsafe { std::mem::transmute(prev_raw) };
                return unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) };
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCCALCSIZE if wparam.0 != 0 => {
            if unsafe { IsZoomed(hwnd) }.as_bool() {
                let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                if !params.is_null() {
                    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                    let mut info = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
                        unsafe {
                            (*params).rgrc[0] = info.rcWork;
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            if !unsafe { IsZoomed(hwnd) }.as_bool() {
                let mut rc = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
                    let x = (lparam.0 as usize & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 as usize >> 16) & 0xFFFF) as i16 as i32;
                    let dpi = unsafe { GetDpiForWindow(hwnd) };
                    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
                    let edge = (6.0 * scale).round() as i32;
                    let top_edge = (4.0 * scale).round() as i32;
                    let corner = (8.0 * scale).round() as i32;

                    let near_left = x >= rc.left && x < rc.left + corner;
                    let near_right = x < rc.right && x >= rc.right - corner;
                    let near_top = y >= rc.top && y < rc.top + corner;
                    let near_bottom = y < rc.bottom && y >= rc.bottom - corner;

                    let on_left = x >= rc.left && x < rc.left + edge;
                    let on_right = x < rc.right && x >= rc.right - edge;
                    let on_top = y >= rc.top && y < rc.top + top_edge;
                    let on_bottom = y < rc.bottom && y >= rc.bottom - edge;

                    if (on_left && near_top) || (near_left && on_top) {
                        return LRESULT(HTTOPLEFT as isize);
                    }
                    if (on_right && near_top) || (near_right && on_top) {
                        return LRESULT(HTTOPRIGHT as isize);
                    }
                    if (on_left && near_bottom) || (near_left && on_bottom) {
                        return LRESULT(HTBOTTOMLEFT as isize);
                    }
                    if (on_right && near_bottom) || (near_right && on_bottom) {
                        return LRESULT(HTBOTTOMRIGHT as isize);
                    }
                    if on_left {
                        return LRESULT(HTLEFT as isize);
                    }
                    if on_right {
                        return LRESULT(HTRIGHT as isize);
                    }
                    if on_top {
                        return LRESULT(HTTOP as isize);
                    }
                    if on_bottom {
                        return LRESULT(HTBOTTOM as isize);
                    }
                }
            }
            call_prev_wndproc(hwnd, msg, wparam, lparam)
        }
        _ => call_prev_wndproc(hwnd, msg, wparam, lparam),
    }
}

fn install_integrated_titlebar(hwnd: HWND) {
    if PREV_WNDPROC.load(Ordering::Acquire) != 0 {
        return;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            custom_titlebar_wnd_proc as *const () as usize as isize,
        );
        if prev != 0 {
            PREV_WNDPROC.store(prev, Ordering::Release);
        }
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn apply_win11_light_titlebar(hwnd: HWND) {
    unsafe {
        let dark: u32 = 0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &DWM_CAPTION_BG as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &DWM_BORDER_COLOR as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &DWM_TEXT_COLOR as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dashboard::bridge::{
            SavedBookmarkItem, SavedWorkspaceItem, TargetChromeTabItem, TargetTerminalItem,
            TargetWindowItem, TerminalPreviewLine, TerminalPreviewSpan, WorkspacePreviewBox,
            extract_url_domain,
        },
        updater::ReleaseInfo,
    };

    fn make_rich_test_bridge() -> DashboardBridge {
        let bridge = DashboardBridge::new();
        let sample_thumb =
            Bitmap::from_rgba(32, 20, [0x42u8, 0x8C, 0x7A, 0xFF].repeat(32 * 20))
                .expect("sample thumb");
        bridge.update_snapshot(|s| {
            s.chrome_connected = true;
            s.chrome_port = 43827;
            s.last_sampled_at = Some(Instant::now());
            s.update_state = UpdateCheckState::UpdateAvailable(ReleaseInfo {
                version: "0.3.1".to_string(),
                tag: "v0.3.1".to_string(),
                html_url: RELEASES_PAGE_URL.to_string(),
                published_date: "2026-12-08".to_string(),
                notes_preview: "暖纸浅色工作台全面重设计\n新增工作区布局示意图与单窗定位".to_string(),
            });
            for i in 0..12u32 {
                s.chrome_tabs.push(TargetChromeTabItem {
                    tab_id: 100 + i,
                    title: if i == 0 {
                        "LINUX DO - 新的理想型社区".to_string()
                    } else {
                        format!("网页标签 {i}")
                    },
                    url: format!("https://linux.do/t/topic/{i}"),
                    domain: "linux.do".to_string(),
                    active: i == 0,
                    capturing: i == 1,
                });
            }
            s.floats.push(ActiveFloatItem {
                id: 1,
                kind: ActiveFloatKind::Terminal,
                title: "Claude Code 输出".to_string(),
                source_desc: "Windows Terminal · Windows PowerShell".to_string(),
                width: 880,
                height: 420,
                mode_label: "终端矢量渲染",
                opacity_pct: 92,
                always_on_top: true,
                visible: true,
                interact_enabled: true,
                paused: false,
                click_through: true,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: true,
                follow_app: false,
                source_hwnd: None,
                source_shell_pid: Some(4321),
                source_chrome_tab_id: None,
            });
            s.floats.push(ActiveFloatItem {
                id: 2,
                kind: ActiveFloatKind::ChromeTab,
                title: "LINUX DO 帖子列表".to_string(),
                source_desc: "Chrome · linux.do".to_string(),
                width: 640,
                height: 360,
                mode_label: "网页局部刷新",
                opacity_pct: 100,
                always_on_top: true,
                visible: true,
                interact_enabled: false,
                paused: false,
                click_through: false,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: true,
                follow_app: true,
                source_hwnd: None,
                source_shell_pid: None,
                source_chrome_tab_id: Some(101),
            });
            s.floats.push(ActiveFloatItem {
                id: 3,
                kind: ActiveFloatKind::Window,
                title: "mini1".to_string(),
                source_desc: "GameViewer".to_string(),
                width: 1280,
                height: 720,
                mode_label: "整窗",
                opacity_pct: 100,
                always_on_top: false,
                visible: false,
                interact_enabled: false,
                paused: false,
                click_through: false,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: false,
                follow_app: false,
                source_hwnd: Some(1002),
                source_shell_pid: None,
                source_chrome_tab_id: None,
            });
            s.float_previews.insert(
                1,
                FloatLivePreview::Terminal {
                    lines: vec![
                        TerminalPreviewLine {
                            spans: vec![TerminalPreviewSpan {
                                text: "cargo test --locked".to_string(),
                                rgb: [63, 185, 80],
                            }],
                        },
                        TerminalPreviewLine {
                            spans: vec![TerminalPreviewSpan {
                                text: "test result: ok. 52 passed".to_string(),
                                rgb: [212, 220, 234],
                            }],
                        },
                    ],
                },
            );
            s.float_previews
                .insert(2, FloatLivePreview::Image(sample_thumb.clone()));
            s.terminals.push(TargetTerminalItem {
                shell_pid: 4321,
                shell_name: "pwsh".to_string(),
                title: "Windows PowerShell".to_string(),
                cols: 120,
                rows: 30,
                kind: TerminalKind::WindowsTerminal,
                preview_lines: vec![
                    "cargo test --offline".to_string(),
                    "test result: ok. 52 passed".to_string(),
                    "Finished `dev` profile in 0.84s".to_string(),
                ],
            });
            s.windows.push(TargetWindowItem {
                hwnd_raw: 1001,
                app_name: "Chrome".to_string(),
                app_key: "chrome".to_string(),
                title: "LINUX DO - Google Chrome".to_string(),
                minimized: false,
                peer_count: 1,
            });
            s.windows.push(TargetWindowItem {
                hwnd_raw: 1002,
                app_name: "GameViewer".to_string(),
                app_key: "gameviewer".to_string(),
                title: "mini1".to_string(),
                minimized: false,
                peer_count: 3,
            });
            s.window_previews
                .insert(1001, WindowPreviewState::Ready(sample_thumb.clone()));
            s.window_previews
                .insert(1002, WindowPreviewState::Unavailable);
            s.workspaces.push(SavedWorkspaceItem {
                index: 0,
                name: "Agent 盯盘".to_string(),
                meta: "3 个浮窗 · 主屏 · 昨天 23:10".to_string(),
                preview_boxes: vec![
                    WorkspacePreviewBox {
                        x: 0.62,
                        y: 0.08,
                        w: 0.34,
                        h: 0.40,
                        kind: ActiveFloatKind::Terminal,
                    },
                    WorkspacePreviewBox {
                        x: 0.62,
                        y: 0.54,
                        w: 0.34,
                        h: 0.38,
                        kind: ActiveFloatKind::Terminal,
                    },
                    WorkspacePreviewBox {
                        x: 0.04,
                        y: 0.64,
                        w: 0.26,
                        h: 0.28,
                        kind: ActiveFloatKind::Window,
                    },
                ],
            });
            s.workspaces.push(SavedWorkspaceItem {
                index: 1,
                name: "双屏调试".to_string(),
                meta: "2 个浮窗 · 副屏 · 12月3日".to_string(),
                preview_boxes: vec![
                    WorkspacePreviewBox {
                        x: 0.06,
                        y: 0.10,
                        w: 0.44,
                        h: 0.80,
                        kind: ActiveFloatKind::Terminal,
                    },
                    WorkspacePreviewBox {
                        x: 0.56,
                        y: 0.10,
                        w: 0.38,
                        h: 0.40,
                        kind: ActiveFloatKind::Monitor,
                    },
                ],
            });
            s.bookmarks.push(SavedBookmarkItem {
                index: 0,
                name: "Claude Code 输出".to_string(),
                kind: ActiveFloatKind::Terminal,
                kind_label: "终端",
                size_label: "880 × 420".to_string(),
            });
            s.bookmarks.push(SavedBookmarkItem {
                index: 1,
                name: "LINUX DO 帖子列表".to_string(),
                kind: ActiveFloatKind::Window,
                kind_label: "窗口",
                size_label: "640 × 360".to_string(),
            });
        });
        bridge
    }

    #[test]
    fn dashboard_renders_all_pages_offscreen_without_panic() {
        let bridge = make_rich_test_bridge();
        let mut target = cpui::Offscreen::new(1280.0, 800.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_light_theme());
        let mut app = DashboardApp::new(bridge, false);

        for page in [NavPage::Capture, NavPage::Active, NavPage::Workspaces] {
            app.page = page;
            app.prev_page = page;
            let out = ctx.frame(&mut target, &mut app);
            assert!(out.drawn);
            let _ = ctx.frame(&mut target, &mut app);

            if page == NavPage::Capture {
                // 校验暖纸主背景与深森绿屏幕拾取主按钮像素存在
                let img = target.snapshot();
                let mut teal_px = 0usize;
                for y in 44..120 {
                    for x in 10..200 {
                        let px = img.pixels[y * img.width as usize + x] & 0x00FF_FFFF;
                        if px == 0x1E6B57 {
                            teal_px += 1;
                        }
                    }
                }
                assert!(teal_px > 500, "expected #1E6B57 primary button in sidebar, got {teal_px}");

                // 校验标题栏右侧渲染了 Chrome 扩展已连接绿色胶囊
                let mut chrome_green_px = 0usize;
                for y in 4..40 {
                    for x in 850..1120 {
                        let px = img.pixels[y * img.width as usize + x] & 0x00FF_FFFF;
                        if px == 0xE6F0E7 || px == 0x3FB950 {
                            chrome_green_px += 1;
                        }
                    }
                }
                assert!(
                    chrome_green_px > 100,
                    "expected Chrome connected pill in title bar, got {chrome_green_px}"
                );

                // 遍历 4 种筛选与展开全部
                for filter in [
                    CaptureFilter::Windows,
                    CaptureFilter::Terminal,
                    CaptureFilter::Web,
                    CaptureFilter::All,
                ] {
                    app.capture_filter = filter;
                    let out_f = ctx.frame(&mut target, &mut app);
                    assert!(out_f.drawn, "filter {filter:?} should render cleanly");
                    if filter == CaptureFilter::Web {
                        app.show_all_chrome_tabs = true;
                        let out_all = ctx.frame(&mut target, &mut app);
                        assert!(out_all.drawn);
                        app.show_all_chrome_tabs = false;
                    }
                }
            } else if page == NavPage::Active {
                // 校验活跃浮窗表格真实渲染出了深色终端实时预览与状态绿点
                let img = target.snapshot();
                let mut term_px = 0usize;
                let mut live_dot_px = 0usize;
                for y in 140..500 {
                    for x in 230..420 {
                        let px = img.pixels[y * img.width as usize + x] & 0x00FF_FFFF;
                        if px == 0x151922 {
                            term_px += 1;
                        } else if px == 0x3FB950 {
                            live_dot_px += 1;
                        }
                    }
                }
                assert!(term_px > 1500, "expected active terminal preview box, got {term_px}");
                assert!(live_dot_px > 20, "expected live green dots on active previews, got {live_dot_px}");
            }
        }

        // 验证双栏设置弹窗 5 个 Tab 均可正常离屏渲染
        app.test_open_settings = true;
        for tab in [
            SettingsTab::General,
            SettingsTab::Shortcuts,
            SettingsTab::Gestures,
            SettingsTab::Updates,
            SettingsTab::About,
        ] {
            app.settings_tab = tab;
            app.prev_settings_tab = tab;
            let out = ctx.frame(&mut target, &mut app);
            assert!(out.drawn, "settings tab {tab:?} should render cleanly");
            let _ = ctx.frame(&mut target, &mut app);
            if tab == SettingsTab::Shortcuts {
                // 校验快捷键卡片与键帽确实可见（非折叠）
                let img = target.snapshot();
                let mut kbd_px = 0usize;
                for y in 180..520 {
                    for x in 700..960 {
                        let px = img.pixels[y * img.width as usize + x] & 0x00FF_FFFF;
                        if px == 0xEDE7DC {
                            kbd_px += 1;
                        }
                    }
                }
                assert!(kbd_px > 400, "expected visible kbd chips in settings modal, got {kbd_px}");
            }
        }

        assert!(create_pincrop_window_icon().is_some());
        assert!(is_browser_app_key("chrome"));
        assert!(is_browser_app_key("MSEdge.exe"));
        assert!(!is_browser_app_key("WindowsTerminal"));
        assert_eq!(
            extract_url_domain("https://www.github.com/org/repo?x=1"),
            "github.com"
        );
    }

    #[test]
    fn capture_page_scrolled_to_bottom_preserves_titlebar_search_box_pixels() {
        let bridge = DashboardBridge::new();
        let sample_thumb =
            Bitmap::from_rgba(16, 10, [0x38u8, 0xA8, 0xF0, 0xFF].repeat(16 * 10)).unwrap();
        bridge.update_snapshot(|s| {
            for i in 0..12 {
                let hwnd = 2000 + i as isize;
                s.windows.push(TargetWindowItem {
                    hwnd_raw: hwnd,
                    app_name: format!("App{i}"),
                    app_key: format!("app{i}"),
                    title: format!("Window Title {i}"),
                    minimized: false,
                    peer_count: 1,
                });
                s.window_previews
                    .insert(hwnd, WindowPreviewState::Ready(sample_thumb.clone()));
            }
        });

        let mut target = cpui::Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_light_theme());
        let mut app = DashboardApp::new(bridge, false);
        app.page = NavPage::Capture;
        app.prev_page = NavPage::Capture;
        let _ = ctx.frame(&mut target, &mut app);
        let _ = ctx.frame(&mut target, &mut app);
        app.test_scroll_to_end = true;
        let _ = ctx.frame(&mut target, &mut app);
        let _ = ctx.frame(&mut target, &mut app);

        let (search_r, _) = app.test_rects.expect("rects recorded");
        let img = target.snapshot();
        let y_mid = (search_r.y + search_r.h - 4.0).clamp(0.0, 719.0) as usize;
        let x_check = (search_r.x + 28.0).clamp(0.0, 1119.0) as usize;
        let px = img.pixels[y_mid * img.width as usize + x_check] & 0x00FF_FFFF;
        assert_eq!(
            px, 0xFFFDF8,
            "titlebar search box bottom interior should stay intact warm paper #FFFDF8"
        );
    }

    /// 回归：v0.4.0 起缩略图上铺满的悬停遮罩（带 hover 样式）会抢走点击，
    /// 「新建捕获」里的窗口/终端/网页卡片点击毫无反应，只有屏幕拾取能用。
    #[test]
    fn clicking_capture_card_thumbnails_sends_create_commands() {
        let bridge = DashboardBridge::new();
        bridge.update_snapshot(|s| {
            s.chrome_connected = true;
            s.windows.push(TargetWindowItem {
                hwnd_raw: 7001,
                app_name: "mpv".to_string(),
                app_key: "mpv".to_string(),
                title: "video.mp4 - mpv".to_string(),
                minimized: false,
                peer_count: 1,
            });
            s.window_previews
                .insert(7001, WindowPreviewState::Unavailable);
            s.chrome_tabs.push(TargetChromeTabItem {
                tab_id: 42,
                title: "LINUX DO".to_string(),
                url: "https://linux.do/".to_string(),
                domain: "linux.do".to_string(),
                active: true,
                capturing: false,
            });
        });

        let mut target = cpui::Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_light_theme());
        let mut app = DashboardApp::new(bridge.clone(), false);
        app.page = NavPage::Capture;
        app.prev_page = NavPage::Capture;

        let mut click_card = |filter: CaptureFilter| -> Vec<UiCommand> {
            app.capture_filter = filter;
            ctx.input.pointer = None;
            let _ = ctx.frame(&mut target, &mut app);
            let _ = ctx.frame(&mut target, &mut app);
            // 1120×720 下网格首张卡片缩略图约占 (249..503, 201..360)，取其中心
            let at = (376.0, 280.0);
            ctx.input.pointer = Some(at);
            let _ = ctx.frame(&mut target, &mut app);
            (ctx.input.pressed, ctx.input.down) = (true, true);
            let _ = ctx.frame(&mut target, &mut app);
            (ctx.input.released, ctx.input.down) = (true, false);
            let _ = ctx.frame(&mut target, &mut app);
            bridge.drain_commands()
        };

        let cmds = click_card(CaptureFilter::Windows);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, UiCommand::CreateForWindow { hwnd_raw: 7001 })),
            "clicking a window card must create a float, got {cmds:?}"
        );

        let cmds = click_card(CaptureFilter::Web);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, UiCommand::ChromeFocusTabForCapture { tab_id: 42 })),
            "clicking a web card must go to region select, got {cmds:?}"
        );
    }

    #[test]
    fn single_window_card_320x180_thumbnail_does_not_overflow_card_right_edge() {
        let bridge = DashboardBridge::new();
        let bright_thumb =
            Bitmap::from_rgba(320, 180, [0x20u8, 0xE0, 0xF0, 0xFF].repeat(320 * 180)).unwrap();
        bridge.update_snapshot(|s| {
            s.chrome_connected = false;
            s.windows.push(TargetWindowItem {
                hwnd_raw: 7001,
                app_name: "chrome".to_string(),
                app_key: "chrome".to_string(),
                title: "扩展程序 - Google Chrome".to_string(),
                minimized: false,
                peer_count: 1,
            });
            s.window_previews
                .insert(7001, WindowPreviewState::Ready(bright_thumb));
        });

        let mut target = cpui::Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_light_theme());
        let mut app = DashboardApp::new(bridge, false);
        app.page = NavPage::Capture;
        app.prev_page = NavPage::Capture;
        app.capture_filter = CaptureFilter::Web;
        let _ = ctx.frame(&mut target, &mut app);
        let _ = ctx.frame(&mut target, &mut app);

        let img = target.snapshot();
        // 1120px 宽窗口，侧栏 212px + padding 28px，单卡在 3 列网格中宽度约 270px，右缘约 x=520；x>=560 不得泄漏亮青色
        let mut leaked_px = 0usize;
        for y in 200..650 {
            for x in 560..1100 {
                let px = img.pixels[y * img.width as usize + x];
                let r = (px >> 16) & 0xFF;
                let g = (px >> 8) & 0xFF;
                let b = px & 0xFF;
                if g > 0xC0 && b > 0xC0 && r < 0x50 {
                    leaked_px += 1;
                }
            }
        }
        assert_eq!(
            leaked_px, 0,
            "320x180 thumbnail should stay strictly inside the card, leaked {leaked_px} px past x=560"
        );
    }
}
