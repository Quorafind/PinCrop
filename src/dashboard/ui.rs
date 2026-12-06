//! 基于 `cpui` 的 PinCrop 桌面管理面板（纯色暗色扁平风格，零渐变、零 GPU 占用）。

use std::sync::atomic::{AtomicIsize, Ordering};

use cpui::{
    App as CpuiApp, Appearance, Bitmap, Color, CursorIcon, FontSpec, IconName, Key, KeyCode,
    Locale, Mods, Options, Rect as CpuiRect, Response, Shortcut, Style, Theme, Tone, Ui, Widget,
    Window,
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
        TargetWindowItem, TerminalPreviewLine, UiCommand,
    },
    terminal::TerminalKind,
    updater::{APP_VERSION, RELEASES_PAGE_URL, REPO_URL, UpdateCheckState},
    window::{
        hotkey::{HotkeyAction, HotkeyBinding, HotkeyConfig},
        window_thumb::WindowPreviewState,
    },
};

const WINDOW_TITLE: &str = "PinCrop";
const TITLE_BAR_HEIGHT: f32 = 36.0;
const DEFAULT_VISIBLE_CHROME_TABS: usize = 10;
const SETTINGS_DIALOG_KEY: &str = "pincrop-settings";

// 保存被 Win32 一体化标题栏子类化替换前的原始 winit WndProc 地址
static PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);

// Win11 DWM 标题栏与外框纯色（0x00BBGGRR，与主题表层 #12151B、描边 #313847、文字 #F4F6FA 一致）
const DWM_CAPTION_BG: u32 = 0x001B1512;
const DWM_BORDER_COLOR: u32 = 0x00473831;
const DWM_TEXT_COLOR: u32 = 0x00FAF6F4;

/// 标题栏单原子矢量图标按钮（统一热区、支持自定义纯色悬停/按下态、可选在线状态点与原生 Tooltip）。
struct TitleBarIconButton {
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
    status_dot: Option<Color>,
    pointer_cursor: bool,
}

impl Widget for TitleBarIconButton {
    fn show(self, ui: &mut Ui<'_>) -> Response {
        let resp = ui.canvas(self.w, self.h).paint(|p| {
            let (cw, ch) = p.size();
            let r = p.response();
            let fill = if r.pressed() {
                self.active_bg
            } else if r.hovered() {
                self.hover_bg
            } else {
                self.bg
            };
            if fill.a > 0.0 {
                if self.radius > 0.0 {
                    p.rounded(CpuiRect::new(0.0, 0.0, cw, ch), self.radius, fill);
                } else {
                    p.rect(CpuiRect::new(0.0, 0.0, cw, ch), fill);
                }
            }
            let icon_color = if r.hovered() || r.pressed() {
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
                let ring_bg = if fill.a > 0.0 { fill } else { p.theme().surface };
                let dx = ix + self.icon_size - 4.0;
                let dy = iy + self.icon_size - 4.0;
                p.rounded(CpuiRect::new(dx - 1.0, dy - 1.0, 7.0, 7.0), 3.5, ring_bg);
                p.rounded(CpuiRect::new(dx, dy, 5.0, 5.0), 2.5, dot);
            }
        });
        if self.pointer_cursor && resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        resp
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Active,
    Capture,
    Workspaces,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Shortcuts,
    Updates,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureFilter {
    All,
    Windows,
    Terminal,
    Web,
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

/// PinCrop 纯色暗色主题（100% 沿用原生极简色板，禁用渐变）。
pub fn pincrop_dark_theme() -> Theme {
    Theme {
        background: Color::hex(0x1B1E26),
        foreground: Color::hex(0xF4F6FA),
        surface: Color::hex(0x12151B),
        muted: Color::hex(0x222733),
        muted_foreground: Color::hex(0x8F98AA),
        border: Color::hex(0x313847),
        border_strong: Color::hex(0x454F66),
        accent: Color::hex(0x2B8AF7),
        accent_hover: Color::hex(0x479EFF),
        accent_active: Color::hex(0x1F77DE),
        accent_foreground: Color::hex(0xFFFFFF),
        secondary: Color::hex(0x293040),
        secondary_foreground: Color::hex(0xDCE3F2),
        danger: Color::hex(0xE04850),
        danger_hover: Color::hex(0xF05B63),
        danger_active: Color::hex(0xC6373F),
        danger_foreground: Color::hex(0xFFFFFF),
        success: Color::hex(0x38D989),
        success_foreground: Color::hex(0x091F15),
        warning: Color::hex(0xE6A23C),
        warning_foreground: Color::hex(0x1F1606),
        ring: Color::hex(0x2B8AF7).alpha(0.35),
        shadow: Color::hex(0x000000).alpha(0.28),
        scrim: Color::hex(0x000000).alpha(0.55),
        tooltip: Color::hex(0x12151B),
        tooltip_foreground: Color::hex(0xF4F6FA),
        selection: Color::hex(0x2B8AF7).alpha(0.32),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 15.5,
        font_size_title: 18.0,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 8.0,
        control_height_sm: 26.0,
        control_height: 31.0,
        control_height_lg: 36.0,
        row_height: 32.0,
        spacing: 8.0,
        motion: 0.08,
        disabled_opacity: 0.45,
    }
}

pub struct DashboardApp {
    bridge: DashboardBridge,
    page: NavPage,
    prev_page: NavPage,
    settings_tab: SettingsTab,
    prev_settings_tab: SettingsTab,
    settings_was_open: bool,
    capture_filter: CaptureFilter,
    show_all_chrome_tabs: bool,
    search_query: String,
    workspace_name: String,
    recording_hotkey: Option<HotkeyAction>,
    brand_icon: Option<Bitmap>,
    waker_registered: bool,
    native_hwnd: Option<HWND>,
    open_picker_on_start: bool,
    #[cfg(test)]
    test_scroll_to_end: bool,
    #[cfg(test)]
    test_rects: Option<(cpui::Rect, cpui::Rect)>,
    #[cfg(test)]
    test_open_settings: bool,
}

impl DashboardApp {
    pub fn new(bridge: DashboardBridge, open_picker_on_start: bool) -> Self {
        Self {
            bridge,
            page: NavPage::Active,
            prev_page: NavPage::Active,
            settings_tab: SettingsTab::Shortcuts,
            prev_settings_tab: SettingsTab::Shortcuts,
            settings_was_open: false,
            capture_filter: CaptureFilter::All,
            show_all_chrome_tabs: false,
            search_query: String::new(),
            workspace_name: String::new(),
            recording_hotkey: None,
            brand_icon: create_pincrop_window_icon(),
            waker_registered: false,
            native_hwnd: None,
            open_picker_on_start,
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

    fn ensure_native_hwnd(&mut self) {
        if self.native_hwnd.is_some() {
            return;
        }
        if let Some(hwnd) = find_current_thread_window() {
            apply_win11_dark_titlebar(hwnd);
            install_integrated_titlebar(hwnd);
            self.native_hwnd = Some(hwnd);
            self.bridge.set_gui_hwnd(hwnd);
            if self.open_picker_on_start {
                self.open_picker_on_start = false;
                self.bridge.send_command(UiCommand::OpenPicker);
            }
        }
    }

    fn render_title_bar(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        let clear = Color::hex(0x000000).alpha(0.0);
        let win_hover = Color::hex(0x252B38);
        let win_active = Color::hex(0x2E3545);
        let close_hover = Color::hex(0xC42B1C);
        let close_active = Color::hex(0xA62216);
        let is_maximized = self
            .native_hwnd
            .is_some_and(|h| unsafe { IsZoomed(h).as_bool() });
        let settings_open = ui.is_dialog_open(SETTINGS_DIALOG_KEY);
        let has_update = matches!(snap.update_state, UpdateCheckState::UpdateAvailable(_));

        ui.row()
            .w_fill()
            .h(TITLE_BAR_HEIGHT)
            .bg(t.surface)
            .items_center()
            .drag_window()
            .children(|ui| {
                // 左侧品牌标识 + 应用名（极简去副标题，留白与文字区均可直接拖动窗口 / 双击最大化）
                ui.row().items_center().pl(12).gap(8).children(|ui| {
                    if let Some(icon) = &self.brand_icon {
                        ui.image(icon).size(16, 16);
                    }
                    ui.text("PinCrop").font_bold();
                });

                ui.spacer();

                // 右侧：设置按钮 + 浏览器连接状态图标 + 分隔线 + Win11 三键
                ui.row().items_center().h_fill().children(|ui| {
                    let settings_tip = if has_update {
                        "设置 · 发现新版本可用"
                    } else {
                        "设置（快捷键与手势 / 检测更新 / 关于）"
                    };
                    if ui
                        .add(TitleBarIconButton {
                            icon: IconName::Gear,
                            icon_size: 15.0,
                            w: 28.0,
                            h: 26.0,
                            radius: 5.0,
                            bg: if settings_open { win_hover } else { clear },
                            hover_bg: win_hover,
                            active_bg: win_active,
                            fg: if settings_open {
                                t.foreground
                            } else {
                                t.muted_foreground
                            },
                            hover_fg: t.foreground,
                            status_dot: has_update.then_some(t.accent),
                            pointer_cursor: true,
                        })
                        .tooltip(settings_tip)
                        .clicked()
                    {
                        if settings_open {
                            ui.close_dialog(SETTINGS_DIALOG_KEY);
                        } else {
                            ui.open_dialog(SETTINGS_DIALOG_KEY);
                        }
                    }

                    ui.row().w(4);

                    let (browser_bg, browser_hover_bg, browser_active_bg, browser_fg, browser_dot, browser_tip) =
                        if snap.chrome_connected {
                            (
                                Color::hex(0x142720),
                                Color::hex(0x1B362C),
                                Color::hex(0x224438),
                                t.success,
                                Some(t.success),
                                format!(
                                    "浏览器已连接 (本地端口 :{}) · 点击打开扩展目录",
                                    snap.chrome_port
                                ),
                            )
                        } else {
                            (
                                clear,
                                win_hover,
                                win_active,
                                t.muted_foreground,
                                None,
                                format!(
                                    "浏览器未连接 (监听端口 :{}) · 点击打开扩展目录",
                                    snap.chrome_port
                                ),
                            )
                        };

                    if ui
                        .add(TitleBarIconButton {
                            icon: IconName::Globe,
                            icon_size: 15.0,
                            w: 28.0,
                            h: 26.0,
                            radius: 5.0,
                            bg: browser_bg,
                            hover_bg: browser_hover_bg,
                            active_bg: browser_active_bg,
                            fg: browser_fg,
                            hover_fg: if snap.chrome_connected {
                                t.success
                            } else {
                                t.foreground
                            },
                            status_dot: browser_dot,
                            pointer_cursor: true,
                        })
                        .tooltip(browser_tip)
                        .clicked()
                    {
                        self.bridge
                            .send_command(UiCommand::OpenChromeExtensionDir);
                    }

                    // 浏览器状态图标与系统窗口控制键之间的微竖线分隔
                    ui.row().px(8).h_fill().items_center().children(|ui| {
                        ui.column().w(1).h(14).bg(t.border);
                    });

                    // 最小化
                    if ui
                        .add(TitleBarIconButton {
                            icon: IconName::Minus,
                            icon_size: 12.0,
                            w: 42.0,
                            h: TITLE_BAR_HEIGHT,
                            radius: 0.0,
                            bg: clear,
                            hover_bg: win_hover,
                            active_bg: win_active,
                            fg: t.muted_foreground,
                            hover_fg: t.foreground,
                            status_dot: None,
                            pointer_cursor: false,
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

                    // 最大化 / 还原
                    let max_icon = if is_maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    };
                    let max_tip = if is_maximized { "向下还原" } else { "最大化" };
                    if ui
                        .add(TitleBarIconButton {
                            icon: max_icon,
                            icon_size: 11.5,
                            w: 42.0,
                            h: TITLE_BAR_HEIGHT,
                            radius: 0.0,
                            bg: clear,
                            hover_bg: win_hover,
                            active_bg: win_active,
                            fg: t.muted_foreground,
                            hover_fg: t.foreground,
                            status_dot: None,
                            pointer_cursor: false,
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

                    // 关闭（隐藏到系统托盘）
                    if ui
                        .add(TitleBarIconButton {
                            icon: IconName::Close,
                            icon_size: 12.0,
                            w: 44.0,
                            h: TITLE_BAR_HEIGHT,
                            radius: 0.0,
                            bg: clear,
                            hover_bg: close_hover,
                            active_bg: close_active,
                            fg: t.muted_foreground,
                            hover_fg: Color::hex(0xFFFFFF),
                            status_dot: None,
                            pointer_cursor: false,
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
    }

    fn render_sidebar(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        ui.column()
            .w(196)
            .h_fill()
            .bg(t.surface)
            .p(12)
            .gap(6)
            .children(|ui| {
                // 顶部高频主入口：屏幕拾取
                if ui
                    .button("屏幕拾取")
                    .icon(IconName::Crop)
                    .primary()
                    .w_fill()
                    .tooltip(format!(
                        "打开多屏拾取器 ({}) · 聚焦程序智能裁剪 ({})",
                        snap.hotkeys.new_float.format_display(),
                        snap.hotkeys.smart_crop.format_display()
                    ))
                    .clicked()
                {
                    self.bridge.send_command(UiCommand::OpenPicker);
                }

                ui.separator();

                // 3 项核心导航
                let active_count = snap.floats.len();
                if active_count > 0 {
                    ui.sidebar_item(&mut self.page, NavPage::Active, "活跃浮窗")
                        .icon(IconName::FloatingWindow)
                        .badge(active_count);
                } else {
                    ui.sidebar_item(&mut self.page, NavPage::Active, "活跃浮窗")
                        .icon(IconName::FloatingWindow);
                }

                ui.sidebar_item(&mut self.page, NavPage::Capture, "新建捕获")
                    .icon(IconName::PlusCircle);

                let saved_total = snap.workspaces.len() + snap.bookmarks.len();
                if saved_total > 0 {
                    ui.sidebar_item(&mut self.page, NavPage::Workspaces, "工作区与收藏")
                        .icon(IconName::Folders)
                        .badge(saved_total);
                } else {
                    ui.sidebar_item(&mut self.page, NavPage::Workspaces, "工作区与收藏")
                        .icon(IconName::Folders);
                }
            });
    }

    fn render_active_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        let has_floats = !snap.floats.is_empty();

        // 顶部标题与全局操作栏
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(8)
            .children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.heading("活跃浮窗");
                    ui.text(format_args!(
                        "当前共 {} 个活跃浮窗 · 点窗口右上角关闭可缩回系统托盘",
                        snap.floats.len()
                    ))
                    .muted()
                    .text_sm();
                });
                ui.row().gap(6).items_center().children(|ui| {
                    let vis_label = if snap.all_hidden { "显示全部" } else { "隐藏全部" };
                    let vis_icon = if snap.all_hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    };
                    if ui
                        .button(vis_label)
                        .icon(vis_icon)
                        .outline()
                        .small()
                        .disabled(!has_floats)
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::ToggleAllVisibility);
                    }
                    if snap.has_click_through
                        && ui
                            .button("解除穿透")
                            .icon(IconName::Layers)
                            .primary()
                            .small()
                            .clicked()
                    {
                        self.bridge.send_command(UiCommand::EscapeClickThrough);
                    }
                    if ui
                        .button("关闭全部")
                        .icon(IconName::Close)
                        .outline()
                        .small()
                        .disabled(!has_floats)
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::CloseAllFloats);
                    }
                });
            });

        if let Some(notice) = &snap.status_notice {
            ui.row()
                .w_fill()
                .px(10)
                .py(6)
                .bg(t.surface)
                .bordered()
                .rounded_md()
                .items_center()
                .children(|ui| {
                    ui.text(notice).text_sm().muted();
                });
        }

        if !has_floats {
            ui.column().fill().center().gap(10).children(|ui| {
                ui.icon(IconName::FloatingWindow)
                    .size(30)
                    .text_color(t.muted_foreground);
                ui.heading("暂无运行中的浮窗");
                ui.text("使用屏幕拾取框选任意窗口区域，或前往「新建捕获」直接挑选终端与程序。")
                    .muted()
                    .text_sm();
                ui.row().gap(8).pt(4).children(|ui| {
                    if ui
                        .button(format_args!(
                            "屏幕拾取 ({})",
                            snap.hotkeys.new_float.format_display()
                        ))
                        .icon(IconName::Crop)
                        .primary()
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenPicker);
                    }
                    if ui
                        .button("前往新建捕获")
                        .icon(IconName::PlusCircle)
                        .outline()
                        .clicked()
                    {
                        self.page = NavPage::Capture;
                    }
                });
            });
            return;
        }

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().gap(10).pr(6).children(|ui| {
                for item in &snap.floats {
                    let preview = snap.float_previews.get(&item.id);
                    ui.key(("active-float", item.id), |ui| {
                        self.render_float_row(ui, item, preview);
                    });
                }
            });
        });
    }

    fn render_terminal_live_box(
        &self,
        ui: &mut Ui<'_>,
        lines: &[TerminalPreviewLine],
        w: f32,
        h: f32,
    ) -> Response {
        let t = ui.theme();
        let term_bg = Color::hex(0x0B0E14);
        let box_style = Style::column()
            .w(w)
            .h(h)
            .px(6)
            .py(5)
            .gap(1)
            .bg(term_bg)
            .overflow_hidden();

        let resp = ui
            .container(box_style)
            .children_with_response(|ui| {
                if lines.is_empty() {
                    ui.column().fill().center().gap(4).children(|ui| {
                        ui.icon(IconName::Terminal)
                            .size(16)
                            .text_color(t.muted_foreground);
                        ui.text("等待终端输出...").muted().text_size(10.5);
                    });
                } else {
                    for line in lines.iter().take(7) {
                        ui.row().w_fill().h(13).items_center().overflow_hidden().children(|ui| {
                            if line.spans.is_empty() {
                                ui.text(" ").mono().text_size(9.5);
                            } else {
                                for sp in &line.spans {
                                    let hex = ((sp.rgb[0] as u32) << 16)
                                        | ((sp.rgb[1] as u32) << 8)
                                        | (sp.rgb[2] as u32);
                                    ui.text(&sp.text)
                                        .mono()
                                        .text_size(9.5)
                                        .text_color(Color::hex(hex));
                                }
                            }
                        });
                    }
                }
            })
            .1;
        resp
    }

    fn render_float_row(
        &self,
        ui: &mut Ui<'_>,
        item: &ActiveFloatItem,
        preview: Option<&FloatLivePreview>,
    ) {
        let t = ui.theme();
        let id = item.id;
        let preview_bg = Color::hex(0x0D1016);
        let kind_tone = match item.kind {
            ActiveFloatKind::Terminal => Tone::Success,
            ActiveFloatKind::ChromeTab => Tone::Accent,
            ActiveFloatKind::Window | ActiveFloatKind::Monitor => Tone::Neutral,
        };

        const PREVIEW_W: f32 = 192.0;
        const PREVIEW_H: f32 = 108.0;

        ui.row()
            .w_fill()
            .p(10)
            .gap(12)
            .bg(t.surface)
            .bordered()
            .rounded_lg()
            .items_stretch()
            .children(|ui| {
                // 左侧：16:9 实际渲染视图预览（按浮窗真实裁剪区实时刷新）
                let border_color = if item.interact_enabled {
                    t.success
                } else if item.paused {
                    t.warning
                } else {
                    t.border
                };
                let frame_style = Style::row()
                    .w(PREVIEW_W + 4.0)
                    .h(PREVIEW_H + 4.0)
                    .p(1)
                    .bg(preview_bg)
                    .rounded(6)
                    .border(1, border_color)
                    .overflow_hidden();

                let mut preview_clicked = false;
                let mut preview_hovered = false;
                ui.container(frame_style).children(|ui| match preview {
                    Some(FloatLivePreview::Image(bmp)) => {
                        let resp = ui
                            .image(bmp)
                            .size(PREVIEW_W, PREVIEW_H)
                            .alt(&item.title)
                            .tooltip(if item.interact_enabled {
                                "点击退出交互模式"
                            } else {
                                "点击快速进入交互模式"
                            })
                            .response();
                        preview_hovered = resp.hovered();
                        preview_clicked = resp.clicked();
                    }
                    Some(FloatLivePreview::Terminal { lines }) => {
                        let resp = self.render_terminal_live_box(ui, lines, PREVIEW_W, PREVIEW_H);
                        ui.tooltip(
                            &resp,
                            if item.interact_enabled {
                                "点击退出终端输入交互"
                            } else {
                                "点击快速进入终端输入交互"
                            },
                        );
                        preview_hovered = resp.hovered();
                        preview_clicked = resp.clicked();
                    }
                    None => {
                        let icon = match item.kind {
                            ActiveFloatKind::Terminal => IconName::Terminal,
                            ActiveFloatKind::ChromeTab => IconName::Globe,
                            ActiveFloatKind::Window | ActiveFloatKind::Monitor => IconName::Monitor,
                        };
                        ui.column().fill().center().gap(4).children(|ui| {
                            ui.icon(icon).size(18).text_color(t.muted_foreground);
                            ui.text("正在同步画面...").muted().text_size(11.0);
                        });
                    }
                });
                if preview_hovered {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if preview_clicked {
                    self.bridge.send_command(UiCommand::FloatToggleInteract(id));
                }

                // 右侧：标题、状态徽章与完整快捷控制栏
                ui.column()
                    .w_fill()
                    .gap(6)
                    .justify_between()
                    .children(|ui| {
                        ui.column().w_fill().gap(6).children(|ui| {
                            // 顶行：类型 + 标题 + 收藏 / 关闭
                            ui.row().w_fill().items_center().gap(6).children(|ui| {
                                ui.badge(item.kind.label()).tone(kind_tone);
                                ui.text(format_args!("#{id}  {}", item.title))
                                    .font_bold()
                                    .truncate()
                                    .w_fill();

                                if item.kind != ActiveFloatKind::ChromeTab
                                    && ui
                                        .button("收藏")
                                        .icon(IconName::Bookmark)
                                        .ghost()
                                        .small()
                                        .clicked()
                                {
                                    self.bridge.send_command(UiCommand::FloatBookmark(id));
                                }

                                if ui
                                    .button("关闭")
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    self.bridge.send_command(UiCommand::FloatClose(id));
                                }
                            });

                            // 中行：状态徽章区
                            let has_badges = item.follow_app
                                || item.interact_enabled
                                || item.paused
                                || item.click_through
                                || item.is_cropped;
                            ui.row().w_fill().items_center().gap(6).children(|ui| {
                                if has_badges {
                                    if item.follow_app {
                                        ui.badge("跟随程序");
                                    }
                                    if item.interact_enabled {
                                        ui.badge("交互中").success();
                                    }
                                    if item.paused {
                                        ui.badge("已暂停").warning();
                                    }
                                    if item.click_through {
                                        ui.badge("穿透").primary();
                                    }
                                    if item.is_cropped {
                                        ui.badge("已裁剪");
                                    }
                                } else {
                                    ui.text("实时同步中 · 点击左侧预览可快速切换交互态")
                                        .muted()
                                        .text_sm()
                                        .truncate();
                                }
                            });
                        });

                        // 底行：紧凑快捷开关
                        ui.row().w_fill().items_center().gap(5).children(|ui| {
                            let interact_btn = ui
                                .button(if item.interact_enabled { "退出交互" } else { "交互" })
                                .icon(if item.kind == ActiveFloatKind::Terminal {
                                    IconName::Keyboard
                                } else {
                                    IconName::Mouse
                                })
                                .small();
                            let interact_resp = if item.interact_enabled {
                                interact_btn.primary()
                            } else {
                                interact_btn.outline()
                            };
                            if interact_resp.clicked() {
                                self.bridge.send_command(UiCommand::FloatToggleInteract(id));
                            }

                            if ui
                                .button(if item.paused { "恢复" } else { "暂停" })
                                .icon(if item.paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                self.bridge.send_command(UiCommand::FloatTogglePause(id));
                            }

                            let through_btn = ui.button("穿透").small();
                            let through_resp = if item.click_through {
                                through_btn.primary()
                            } else {
                                through_btn.outline()
                            };
                            if through_resp.clicked() {
                                self.bridge.send_command(UiCommand::FloatToggleThrough(id));
                            }

                            let shadow_btn = ui.button("阴影").small();
                            let shadow_resp = if item.shadow_enabled {
                                shadow_btn
                            } else {
                                shadow_btn.outline()
                            };
                            if shadow_resp.clicked() {
                                self.bridge.send_command(UiCommand::FloatToggleShadow(id));
                            }

                            if item.kind != ActiveFloatKind::Terminal {
                                let cursor_btn = ui.button("光标").small();
                                let cursor_resp = if item.show_cursor {
                                    cursor_btn
                                } else {
                                    cursor_btn.outline()
                                };
                                if cursor_resp.clicked() {
                                    self.bridge.send_command(UiCommand::FloatToggleCursor(id));
                                }
                            }

                            if item.is_cropped
                                && ui
                                    .button("重置裁剪")
                                    .icon(IconName::RotateCcw)
                                    .outline()
                                    .small()
                                    .clicked()
                            {
                                self.bridge.send_command(UiCommand::FloatResetCrop(id));
                            }
                        });
                    });
            });
    }

    fn render_window_cards(
        &self,
        ui: &mut Ui<'_>,
        snap: &DashboardSnapshot,
        windows: &[&TargetWindowItem],
        empty_hint: &str,
    ) {
        let t = ui.theme();
        let preview_bg = Color::hex(0x0D1016);

        if windows.is_empty() {
            ui.row()
                .w_fill()
                .p(10)
                .bg(t.surface)
                .bordered()
                .rounded_md()
                .children(|ui| {
                    ui.text(empty_hint).muted().text_sm();
                });
            return;
        }

        ui.grid(190).w_fill().gap(10).children(|ui| {
            for &win in windows {
                let preview = snap
                    .window_previews
                    .get(&win.hwnd_raw)
                    .unwrap_or(&WindowPreviewState::Pending);
                ui.key(("win-card", win.hwnd_raw), |ui| {
                    ui.column()
                        .w_fill()
                        .p(8)
                        .gap(6)
                        .bg(t.surface)
                        .bordered()
                        .rounded_lg()
                        .children(|ui| {
                            // 16:9 窗口采样预览区：按卡片真实可用宽度精确计算逻辑尺寸，避免 320×180 位图撑破卡片右边框
                            let inner_w = (ui.available_width() - 4.0).clamp(120.0, 420.0);
                            let inner_h = (inner_w * 9.0 / 16.0).round();
                            let thumb_style = Style::row()
                                .w(inner_w + 4.0)
                                .h(inner_h + 4.0)
                                .p(1)
                                .bg(preview_bg)
                                .rounded(5)
                                .border(1, t.border);
                            let mut thumb_clicked = false;
                            let mut thumb_hovered = false;
                            ui.container(thumb_style).children(|ui| match preview {
                                WindowPreviewState::Ready(bmp) => {
                                    let resp = ui
                                        .image(bmp)
                                        .size(inner_w, inner_h)
                                        .alt(&win.title)
                                        .response();
                                    thumb_hovered = resp.hovered();
                                    thumb_clicked = resp.clicked();
                                }
                                other => {
                                    let hint = match other {
                                        WindowPreviewState::Pending => "正在采样...",
                                        WindowPreviewState::Minimized => "窗口已最小化",
                                        WindowPreviewState::Unavailable => "暂无法静态预览",
                                        WindowPreviewState::Ready(_) => "",
                                    };
                                    ui.column().fill().center().gap(4).children(|ui| {
                                        ui.icon(IconName::Monitor)
                                            .size(18)
                                            .text_color(t.muted_foreground);
                                        ui.text(hint).muted().text_sm();
                                    });
                                }
                            });
                            if thumb_hovered {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if thumb_clicked {
                                self.bridge.send_command(UiCommand::CreateForWindow {
                                    hwnd_raw: win.hwnd_raw,
                                });
                            }

                            // 程序名 + 窗口标题
                            ui.column().w_fill().gap(1).children(|ui| {
                                ui.row().w_fill().items_center().gap(6).children(|ui| {
                                    ui.text(&win.app_name)
                                        .font_bold()
                                        .text_sm()
                                        .truncate()
                                        .w_fill();
                                    if win.minimized {
                                        ui.badge("最小化");
                                    } else if win.peer_count > 1 {
                                        ui.badge(format_args!("{} 窗", win.peer_count));
                                    }
                                });
                                ui.text(&win.title).muted().text_sm().truncate();
                            });

                            // 底部快捷操作
                            ui.row().w_fill().gap(6).children(|ui| {
                                if ui.button("捕获").primary().small().w_fill().clicked() {
                                    self.bridge.send_command(UiCommand::CreateForWindow {
                                        hwnd_raw: win.hwnd_raw,
                                    });
                                }
                                if ui.button("跟随程序").outline().small().clicked() {
                                    self.bridge.send_command(UiCommand::CreateForApp {
                                        app_key: win.app_key.clone(),
                                    });
                                }
                            });
                        });
                });
            }
        });
    }

    fn render_capture_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        let preview_bg = Color::hex(0x0D1016);
        let code_fg = Color::hex(0xC8D3E6);

        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(8)
            .children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.row().items_center().gap(8).children(|ui| {
                        ui.heading("新建捕获");
                        if snap.sampling_in_progress {
                            ui.badge("采样中...");
                        }
                    });
                    ui.text("自动采样全部窗口缩略图与终端最近输出，单击缩略图即可直接创建浮窗")
                        .muted()
                        .text_sm();
                });
                ui.row().gap(6).children(|ui| {
                    if ui
                        .button("重新采样")
                        .icon(IconName::Refresh)
                        .outline()
                        .small()
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::RefreshTargets);
                    }
                    if ui
                        .button("屏幕拾取")
                        .icon(IconName::Crop)
                        .primary()
                        .small()
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenPicker);
                    }
                });
            });

        // 实时搜索栏（同时匹配程序名、窗口标题、网页标签标题/域名与终端输出）
        let _search_resp = ui
            .text_input(&mut self.search_query)
            .placeholder("搜索窗口标题、程序名、网页标签或终端输出...")
            .icon(IconName::Search)
            .clearable()
            .response();

        let query = self.search_query.trim().to_lowercase();

        let filtered_windows: Vec<_> = snap
            .windows
            .iter()
            .filter(|w| {
                query.is_empty()
                    || w.app_name.to_lowercase().contains(&query)
                    || w.title.to_lowercase().contains(&query)
            })
            .collect();

        let filtered_browser_windows: Vec<_> = filtered_windows
            .iter()
            .copied()
            .filter(|w| is_browser_app_key(&w.app_key))
            .collect();

        let filtered_chrome_tabs: Vec<_> = snap
            .chrome_tabs
            .iter()
            .filter(|tab| {
                query.is_empty()
                    || tab.title.to_lowercase().contains(&query)
                    || tab.domain.to_lowercase().contains(&query)
                    || tab.url.to_lowercase().contains(&query)
            })
            .collect();

        let filtered_terms: Vec<_> = snap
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

        // 固定分类筛选栏：随时一键切换「全部 / 运行中窗口 / Terminal / 网页」
        ui.row().w_fill().items_center().gap(6).children(|ui| {
            let filter_btn = |ui: &mut Ui<'_>,
                              active: bool,
                              label: String,
                              icon: Option<IconName>|
             -> bool {
                let mut btn = ui.button(label).small();
                if let Some(ic) = icon {
                    btn = btn.icon(ic);
                }
                if active {
                    btn.primary().clicked()
                } else {
                    btn.outline().clicked()
                }
            };

            if filter_btn(
                ui,
                self.capture_filter == CaptureFilter::All,
                "全部".to_string(),
                None,
            ) {
                self.capture_filter = CaptureFilter::All;
            }
            if filter_btn(
                ui,
                self.capture_filter == CaptureFilter::Windows,
                format!("运行中窗口 ({})", filtered_windows.len()),
                Some(IconName::Monitor),
            ) {
                self.capture_filter = CaptureFilter::Windows;
            }
            if filter_btn(
                ui,
                self.capture_filter == CaptureFilter::Terminal,
                format!("Terminal ({})", filtered_terms.len()),
                Some(IconName::Terminal),
            ) {
                self.capture_filter = CaptureFilter::Terminal;
            }
            let web_label = if snap.chrome_connected && !snap.chrome_tabs.is_empty() {
                format!("网页 ({})", filtered_chrome_tabs.len())
            } else if !filtered_browser_windows.is_empty() {
                format!("网页 ({})", filtered_browser_windows.len())
            } else {
                "网页".to_string()
            };
            if filter_btn(
                ui,
                self.capture_filter == CaptureFilter::Web,
                web_label,
                Some(IconName::Globe),
            ) {
                self.capture_filter = CaptureFilter::Web;
            }
        });

        let show_windows = matches!(
            self.capture_filter,
            CaptureFilter::All | CaptureFilter::Windows
        );
        let show_terminal = matches!(
            self.capture_filter,
            CaptureFilter::All | CaptureFilter::Terminal
        );
        let show_web = matches!(self.capture_filter, CaptureFilter::All | CaptureFilter::Web);
        let show_section_headers = self.capture_filter == CaptureFilter::All;

        let (_, _scroll_resp) = ui.scroll().fill().children_with_response(|ui| {
            ui.column().w_fill().gap(14).pr(6).children(|ui| {
                // 1. 运行中窗口（16:9 实时采样缩略图自适应网格）
                if show_windows {
                    ui.column().w_fill().gap(8).children(|ui| {
                        if show_section_headers {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.icon(IconName::Monitor)
                                    .size(14)
                                    .text_color(t.muted_foreground);
                                ui.text(format_args!("运行中窗口 ({})", filtered_windows.len()))
                                    .muted()
                                    .text_sm()
                                    .font_bold();
                            });
                        }
                        self.render_window_cards(ui, snap, &filtered_windows, "未匹配到可采集窗口");
                    });
                }

                // 2. Windows Terminal / 独立控制台终端（带最后 3 行实时输出小预览）
                if show_terminal {
                    ui.column().w_fill().gap(8).children(|ui| {
                        if show_section_headers {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.icon(IconName::Terminal)
                                    .size(14)
                                    .text_color(t.muted_foreground);
                                ui.text(format_args!("Terminal ({})", filtered_terms.len()))
                                    .muted()
                                    .text_sm()
                                    .font_bold();
                            });
                        }

                        if filtered_terms.is_empty() {
                            ui.row()
                                .w_fill()
                                .p(10)
                                .bg(t.surface)
                                .bordered()
                                .rounded_md()
                                .children(|ui| {
                                    ui.text("未匹配到运行中的 Windows Terminal 或独立控制台会话")
                                        .muted()
                                        .text_sm();
                                });
                        } else {
                            ui.grid(280).w_fill().gap(8).children(|ui| {
                                for sess in filtered_terms {
                                    ui.key(("term", sess.shell_pid), |ui| {
                                        ui.column()
                                            .w_fill()
                                            .p(10)
                                            .gap(7)
                                            .bg(t.surface)
                                            .bordered()
                                            .rounded_lg()
                                            .children(|ui| {
                                                ui.row()
                                                    .w_fill()
                                                    .items_center()
                                                    .gap(6)
                                                    .children(|ui| {
                                                        let kind_tag = match sess.kind {
                                                            TerminalKind::WindowsTerminal => "WT",
                                                            TerminalKind::StandaloneConsole => "终端",
                                                        };
                                                        ui.badge(kind_tag).success();
                                                        ui.column().w_fill().gap(1).children(|ui| {
                                                            ui.text(&sess.title)
                                                                .font_bold()
                                                                .text_sm()
                                                                .truncate();
                                                            ui.text(format_args!(
                                                                "{} · PID {} · {}×{}",
                                                                sess.shell_name,
                                                                sess.shell_pid,
                                                                sess.cols,
                                                                sess.rows
                                                            ))
                                                            .muted()
                                                            .text_sm()
                                                            .truncate();
                                                        });
                                                        if ui
                                                            .button("跟踪")
                                                            .primary()
                                                            .small()
                                                            .clicked()
                                                        {
                                                            self.bridge.send_command(
                                                                UiCommand::CreateForTerminal {
                                                                    shell_pid: sess.shell_pid,
                                                                    shell_name: sess
                                                                        .shell_name
                                                                        .clone(),
                                                                    title: sess.title.clone(),
                                                                    cols: sess.cols,
                                                                    rows: sess.rows,
                                                                    kind: sess.kind,
                                                                },
                                                            );
                                                        }
                                                    });

                                                // 终端最近 3 行真实输出预览
                                                let term_box = Style::column()
                                                    .w_fill()
                                                    .px(8)
                                                    .py(6)
                                                    .gap(2)
                                                    .bg(preview_bg)
                                                    .rounded(5)
                                                    .border(1, t.border);
                                                ui.container(term_box).children(|ui| {
                                                    if sess.preview_lines.is_empty() {
                                                        let placeholder = if snap
                                                            .sampling_in_progress
                                                        {
                                                            "正在读取终端输出..."
                                                        } else {
                                                            "（暂无可见输出内容）"
                                                        };
                                                        ui.text(placeholder)
                                                            .mono()
                                                            .muted()
                                                            .text_sm();
                                                    } else {
                                                        for line in
                                                            sess.preview_lines.iter().take(3)
                                                        {
                                                            ui.text(line)
                                                                .mono()
                                                                .text_sm()
                                                                .text_color(code_fg)
                                                                .truncate();
                                                        }
                                                    }
                                                });
                                            });
                                    });
                                }
                            });
                        }
                    });
                }

                // 3. 网页捕获（Chrome 扩展状态 + 最近活跃标签页列表 + 浏览器整窗兜底）
                if show_web {
                    ui.column().w_fill().gap(10).children(|ui| {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .gap(10)
                            .bg(t.surface)
                            .bordered()
                            .rounded_lg()
                            .items_center()
                            .children(|ui| {
                                ui.icon(IconName::Globe).size(18).text_color(
                                    if snap.chrome_connected {
                                        t.success
                                    } else {
                                        t.muted_foreground
                                    },
                                );
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.row().gap(8).items_center().children(|ui| {
                                        ui.text("Chrome 网页扩展").font_bold();
                                        if snap.chrome_connected {
                                            ui.badge(format_args!("已连接 :{}", snap.chrome_port))
                                                .success();
                                        } else {
                                            ui.badge(format_args!(
                                                "等待连接 :{}",
                                                snap.chrome_port
                                            ));
                                        }
                                    });
                                    ui.text("点击下方标签页立即切换过去，按 Alt+Shift+P 框选任意网页局部并在后台持续刷新")
                                        .muted()
                                        .text_sm();
                                });
                                if ui
                                    .button("扩展目录")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    self.bridge
                                        .send_command(UiCommand::OpenChromeExtensionDir);
                                }
                            });

                        // Chrome 最近活跃标签页（默认展示前 10 个，支持展开全部或搜索全量）
                        if snap.chrome_connected {
                            let total_matched = filtered_chrome_tabs.len();
                            let can_toggle_limit =
                                query.is_empty() && total_matched > DEFAULT_VISIBLE_CHROME_TABS;
                            let show_all = self.show_all_chrome_tabs || !query.is_empty();
                            let visible_count = if show_all {
                                total_matched
                            } else {
                                total_matched.min(DEFAULT_VISIBLE_CHROME_TABS)
                            };
                            let visible_tabs = &filtered_chrome_tabs[..visible_count];

                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .gap(8)
                                .children(|ui| {
                                    ui.row().items_center().gap(6).children(|ui| {
                                        ui.icon(IconName::Globe)
                                            .size(14)
                                            .text_color(t.muted_foreground);
                                        let header = if can_toggle_limit && !self.show_all_chrome_tabs {
                                            format!(
                                                "最近活跃标签页 ({visible_count} / 共 {total_matched} 个)"
                                            )
                                        } else {
                                            format!("Chrome 标签页 ({total_matched})")
                                        };
                                        ui.text(header).muted().text_sm().font_bold();
                                    });

                                    if can_toggle_limit {
                                        let toggle_label = if self.show_all_chrome_tabs {
                                            format!("仅显示最近 {DEFAULT_VISIBLE_CHROME_TABS} 个")
                                        } else {
                                            format!("展开全部 ({total_matched})")
                                        };
                                        if ui.button(toggle_label).ghost().small().clicked() {
                                            self.show_all_chrome_tabs = !self.show_all_chrome_tabs;
                                        }
                                    }
                                });

                            if snap.chrome_tabs.is_empty() {
                                ui.row()
                                    .w_fill()
                                    .p(10)
                                    .gap(8)
                                    .bg(t.surface)
                                    .bordered()
                                    .rounded_md()
                                    .items_center()
                                    .justify_between()
                                    .children(|ui| {
                                        ui.text("暂未同步到标签页列表——若刚更新 PinCrop，请在 chrome://extensions 刷新扩展一次即可。")
                                            .muted()
                                            .text_sm()
                                            .w_fill();
                                        if ui.button("重新同步").outline().small().clicked() {
                                            self.bridge.send_command(UiCommand::RefreshTargets);
                                        }
                                    });
                            } else if visible_tabs.is_empty() {
                                ui.row()
                                    .w_fill()
                                    .p(10)
                                    .bg(t.surface)
                                    .bordered()
                                    .rounded_md()
                                    .children(|ui| {
                                        ui.text("未匹配到对应的 Chrome 标签页").muted().text_sm();
                                    });
                            } else {
                                ui.grid(280).w_fill().gap(8).children(|ui| {
                                    for &tab in visible_tabs {
                                        ui.key(("chrome-tab", tab.tab_id), |ui| {
                                            ui.row()
                                                .w_fill()
                                                .p(9)
                                                .gap(8)
                                                .bg(t.surface)
                                                .bordered()
                                                .rounded_lg()
                                                .items_center()
                                                .children(|ui| {
                                                    let icon_color = if tab.capturing {
                                                        t.success
                                                    } else if tab.active {
                                                        t.accent
                                                    } else {
                                                        t.muted_foreground
                                                    };
                                                    ui.icon(IconName::Globe)
                                                        .size(16)
                                                        .text_color(icon_color);

                                                    ui.column().w_fill().gap(2).children(|ui| {
                                                        ui.row()
                                                            .w_fill()
                                                            .items_center()
                                                            .gap(6)
                                                            .children(|ui| {
                                                                ui.text(&tab.title)
                                                                    .font_bold()
                                                                    .text_sm()
                                                                    .truncate()
                                                                    .w_fill();
                                                                if tab.capturing {
                                                                    ui.badge("投送中").success();
                                                                } else if tab.active {
                                                                    ui.badge("当前页");
                                                                }
                                                            });
                                                        let sub = if tab.domain.is_empty() {
                                                            tab.url.as_str()
                                                        } else {
                                                            tab.domain.as_str()
                                                        };
                                                        ui.text(sub).muted().text_sm().truncate();
                                                    });

                                                    if tab.capturing {
                                                        ui.row().gap(4).items_center().children(|ui| {
                                                            if ui
                                                                .button("重选")
                                                                .outline()
                                                                .small()
                                                                .tooltip("切换到该页并重新框选局部区域")
                                                                .clicked()
                                                            {
                                                                self.bridge.send_command(
                                                                    UiCommand::ChromeReselectTab {
                                                                        tab_id: tab.tab_id,
                                                                    },
                                                                );
                                                            }
                                                            if ui
                                                                .button("定位")
                                                                .ghost()
                                                                .small()
                                                                .tooltip("切换到该 Chrome 标签页")
                                                                .clicked()
                                                            {
                                                                self.bridge.send_command(
                                                                    UiCommand::ChromeFocusTab {
                                                                        tab_id: tab.tab_id,
                                                                    },
                                                                );
                                                            }
                                                            if ui
                                                                .button("停止")
                                                                .ghost()
                                                                .small()
                                                                .tooltip("停止此网页浮窗投送")
                                                                .clicked()
                                                            {
                                                                self.bridge.send_command(
                                                                    UiCommand::ChromeStopTab {
                                                                        tab_id: tab.tab_id,
                                                                    },
                                                                );
                                                            }
                                                        });
                                                    } else if ui
                                                        .button("前往框选")
                                                        .primary()
                                                        .small()
                                                        .tooltip("切换到此标签页，按 Alt+Shift+P 立即框选局部")
                                                        .clicked()
                                                    {
                                                        self.bridge.send_command(
                                                            UiCommand::ChromeFocusTabForCapture {
                                                                tab_id: tab.tab_id,
                                                            },
                                                        );
                                                    }
                                                });
                                        });
                                    }
                                });

                                if can_toggle_limit {
                                    ui.row().w_fill().justify_center().pt(2).children(|ui| {
                                        let label = if self.show_all_chrome_tabs {
                                            format!("收起为最近活跃 {DEFAULT_VISIBLE_CHROME_TABS} 个")
                                        } else {
                                            format!(
                                                "展开全部 {total_matched} 个标签页（还有 {} 个）",
                                                total_matched - DEFAULT_VISIBLE_CHROME_TABS
                                            )
                                        };
                                        if ui.button(label).outline().small().clicked() {
                                            self.show_all_chrome_tabs = !self.show_all_chrome_tabs;
                                        }
                                    });
                                }
                            }
                        }

                        if self.capture_filter == CaptureFilter::Web {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.icon(IconName::Monitor)
                                    .size(14)
                                    .text_color(t.muted_foreground);
                                ui.text(format_args!(
                                    "浏览器整窗 ({})",
                                    filtered_browser_windows.len()
                                ))
                                .muted()
                                .text_sm()
                                .font_bold();
                            });
                            self.render_window_cards(
                                ui,
                                snap,
                                &filtered_browser_windows,
                                "未检测到运行中的浏览器窗口",
                            );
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
            self.test_rects = Some((_search_resp.rect(), _scroll_resp.rect()));
        }
    }

    fn render_workspaces_page(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        let can_save = snap
            .floats
            .iter()
            .any(|f| f.kind != ActiveFloatKind::ChromeTab);

        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(8)
            .children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.heading("工作区与收藏");
                    ui.text("保存整套多浮窗布局与裁剪区，重启后按原名一键定位还原")
                        .muted()
                        .text_sm();
                });
                if ui
                    .button("配置目录")
                    .icon(IconName::FolderOpen)
                    .outline()
                    .small()
                    .clicked()
                {
                    self.bridge.send_command(UiCommand::OpenConfigDir);
                }
            });

        // 快捷保存工作区输入条
        ui.row()
            .w_fill()
            .p(10)
            .gap(8)
            .bg(t.surface)
            .bordered()
            .rounded_lg()
            .items_center()
            .children(|ui| {
                let submitted = ui
                    .text_input(&mut self.workspace_name)
                    .placeholder("输入工作区名称（留空自动生成默认名）")
                    .clearable()
                    .submitted();
                let save_clicked = ui
                    .button("保存当前为工作区")
                    .icon(IconName::Save)
                    .primary()
                    .small()
                    .disabled(!can_save)
                    .clicked();
                if can_save && (save_clicked || submitted) {
                    let name = self.workspace_name.trim().to_string();
                    self.workspace_name.clear();
                    self.bridge.send_command(UiCommand::SaveWorkspace(name));
                }
            });

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().gap(12).pr(6).children(|ui| {
                // 工作区列表
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(format_args!("已保存工作区 ({})", snap.workspaces.len()))
                        .muted()
                        .text_sm()
                        .font_bold();

                    if snap.workspaces.is_empty() {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .bg(t.surface)
                            .bordered()
                            .rounded_md()
                            .children(|ui| {
                                ui.text("暂无工作区；先打开需要的浮窗并在上方输入名称保存")
                                    .muted()
                                    .text_sm();
                            });
                    } else {
                        for ws in &snap.workspaces {
                            ui.key(("ws", ws.index, &ws.name), |ui| {
                                ui.row()
                                    .w_fill()
                                    .px(10)
                                    .py(8)
                                    .gap(8)
                                    .bg(t.surface)
                                    .bordered()
                                    .rounded_md()
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::Folders)
                                            .size(15)
                                            .text_color(t.accent);
                                        ui.row()
                                            .w_fill()
                                            .gap(8)
                                            .items_center()
                                            .children(|ui| {
                                                ui.text(&ws.name).truncate();
                                                ui.badge(format_args!("{} 个浮窗", ws.item_count));
                                            });
                                        if ui.button("恢复").primary().small().clicked() {
                                            self.bridge
                                                .send_command(UiCommand::OpenWorkspace(ws.index));
                                        }
                                        if ui
                                            .button("删除")
                                            .icon(IconName::Trash)
                                            .ghost()
                                            .small()
                                            .clicked()
                                        {
                                            self.bridge
                                                .send_command(UiCommand::DeleteWorkspace(ws.index));
                                        }
                                    });
                            });
                        }
                    }
                });

                // 单浮窗收藏列表
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(format_args!("单浮窗收藏 ({})", snap.bookmarks.len()))
                        .muted()
                        .text_sm()
                        .font_bold();

                    if snap.bookmarks.is_empty() {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .bg(t.surface)
                            .bordered()
                            .rounded_md()
                            .children(|ui| {
                                ui.text("暂无单浮窗收藏；可在浮窗右键或「活跃浮窗」页点击收藏")
                                    .muted()
                                    .text_sm();
                            });
                    } else {
                        for bm in &snap.bookmarks {
                            ui.key(("bm", bm.index, &bm.name), |ui| {
                                ui.row()
                                    .w_fill()
                                    .px(10)
                                    .py(8)
                                    .gap(8)
                                    .bg(t.surface)
                                    .bordered()
                                    .rounded_md()
                                    .items_center()
                                    .children(|ui| {
                                        ui.badge(bm.kind_label);
                                        ui.text(&bm.name).truncate().w_fill();
                                        if ui.button("打开").outline().small().clicked() {
                                            self.bridge
                                                .send_command(UiCommand::OpenBookmark(bm.index));
                                        }
                                        if ui
                                            .button("删除")
                                            .icon(IconName::Trash)
                                            .ghost()
                                            .small()
                                            .clicked()
                                        {
                                            self.bridge
                                                .send_command(UiCommand::DeleteBookmark(bm.index));
                                        }
                                    });
                            });
                        }
                    }
                });
            });
        });
    }

    fn render_settings_dialog(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        // 若正在录制快捷键时按下 Esc，仅取消录制而不关闭设置弹窗
        let recording_cancelled_by_esc =
            self.recording_hotkey.is_some() && ui.key_pressed(Key::Escape);
        if recording_cancelled_by_esc {
            self.stop_recording_hotkey();
        }

        let mut close_clicked = false;
        let dialog_open = ui
            .dialog(SETTINGS_DIALOG_KEY)
            .title("设置")
            .children(|ui| {
                ui.column().w_fill().gap(10).children(|ui| {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(8)
                        .children(|ui| {
                            ui.tabs(
                                &mut self.settings_tab,
                                &[
                                    (SettingsTab::Shortcuts, "快捷键与手势"),
                                    (SettingsTab::Updates, "检测更新"),
                                    (SettingsTab::About, "关于"),
                                ],
                            )
                            .line();
                            if ui
                                .button("关闭")
                                .icon(IconName::Close)
                                .ghost()
                                .small()
                                .clicked()
                            {
                                close_clicked = true;
                            }
                        });

                    ui.separator();

                    ui.scroll().w_fill().h(332).children(|ui| {
                        ui.column().w_fill().gap(10).pr(6).children(|ui| {
                            match self.settings_tab {
                                SettingsTab::Shortcuts => self.render_shortcuts_tab(ui, snap),
                                SettingsTab::Updates => self.render_updates_tab(ui, snap),
                                SettingsTab::About => self.render_about_tab(ui),
                            }
                        });
                    });
                });
            })
            .is_some();

        if close_clicked {
            self.stop_recording_hotkey();
            ui.close_dialog(SETTINGS_DIALOG_KEY);
            self.settings_was_open = false;
            return;
        }

        if recording_cancelled_by_esc {
            ui.open_dialog(SETTINGS_DIALOG_KEY);
            self.settings_was_open = true;
            return;
        }

        if dialog_open {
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
        } else if self.settings_was_open {
            self.stop_recording_hotkey();
        }
        self.settings_was_open = dialog_open;
    }

    fn render_shortcuts_tab(&mut self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        // 录制态实时捕获任意合法组合键（Esc 已在弹窗入口统一拦截）
        if let Some(recording_action) = self.recording_hotkey {
            if let Some(binding) = poll_recorded_hotkey(ui) {
                self.recording_hotkey = None;
                self.bridge.send_command(UiCommand::UpdateHotkey {
                    action: recording_action,
                    binding,
                });
            }
        }

        let t = ui.theme();
        let is_default = snap.hotkeys == HotkeyConfig::default();

        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(8)
            .children(|ui| {
                ui.text("点击「修改」后直接按下新组合键即可实时更换全局快捷键")
                    .muted()
                    .text_sm()
                    .w_fill();
                if ui
                    .button("恢复默认")
                    .icon(IconName::RotateCcw)
                    .outline()
                    .small()
                    .disabled(is_default && self.recording_hotkey.is_none())
                    .clicked()
                {
                    self.recording_hotkey = None;
                    self.bridge.send_command(UiCommand::ResetHotkeys);
                }
            });

        if let Some(action) = self.recording_hotkey {
            ui.row()
                .w_fill()
                .px(10)
                .py(7)
                .gap(8)
                .bg(t.background)
                .bordered()
                .rounded_md()
                .items_center()
                .justify_between()
                .children(|ui| {
                    ui.text(format_args!(
                        "正在为「{}」录制：请直接按下新组合键（按 Esc 取消）",
                        action.title()
                    ))
                    .text_sm()
                    .text_color(t.accent)
                    .w_fill();
                    if ui.button("取消").ghost().small().clicked() {
                        self.stop_recording_hotkey();
                    }
                });
        } else if let Some(notice) = &snap.hotkey_notice {
            ui.row()
                .w_fill()
                .px(10)
                .py(6)
                .bg(t.background)
                .bordered()
                .rounded_md()
                .items_center()
                .children(|ui| {
                    ui.text(notice).text_sm().muted();
                });
        }

        // 全局快捷键卡片（支持直接更换）
        ui.column()
            .w_fill()
            .p(10)
            .gap(8)
            .bg(t.background)
            .bordered()
            .rounded_lg()
            .children(|ui| {
                ui.text("全局快捷键（可自定义）").font_bold().text_sm();

                for action in HotkeyAction::ALL {
                    let binding = snap.hotkeys.get(action);
                    let registered_ok = snap.hotkey_ok[action.index()];
                    let is_recording = self.recording_hotkey == Some(action);

                    ui.key(("hotkey", action.id()), |ui| {
                        ui.row()
                            .w_fill()
                            .py(2)
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                ui.column().w_fill().gap(1).children(|ui| {
                                    ui.row().items_center().gap(6).children(|ui| {
                                        ui.text(action.title()).font_bold().text_sm();
                                        if !registered_ok && !is_recording {
                                            ui.badge("被占用").warning();
                                        }
                                    });
                                    ui.text(action.description())
                                        .muted()
                                        .text_sm()
                                        .truncate();
                                });

                                if is_recording {
                                    ui.badge("请按键...").primary();
                                    if ui.button("取消").outline().small().clicked() {
                                        self.stop_recording_hotkey();
                                    }
                                } else {
                                    ui.kbd(binding.format_display());
                                    if ui.button("修改").outline().small().clicked() {
                                        self.start_recording_hotkey(action);
                                    }
                                }
                            });
                    });
                }

                ui.separator();

                // Chrome 扩展快捷键由浏览器独立管理
                ui.row().w_fill().py(2).items_center().gap(8).children(|ui| {
                    ui.column().w_fill().gap(1).children(|ui| {
                        ui.text("Chrome 网页局部框选").font_bold().text_sm();
                        ui.text("由浏览器管理，可在 chrome://extensions/shortcuts 修改")
                            .muted()
                            .text_sm()
                            .truncate();
                    });
                    ui.kbd("Alt+Shift+P");
                    if ui.button("复制地址").ghost().small().clicked() {
                        self.bridge.send_command(UiCommand::CopyText(
                            "chrome://extensions/shortcuts".to_string(),
                        ));
                    }
                });
            });

        // 浮窗交互手势卡片
        ui.column()
            .w_fill()
            .p(10)
            .gap(7)
            .bg(t.background)
            .bordered()
            .rounded_lg()
            .children(|ui| {
                ui.text("浮窗交互手势").font_bold().text_sm();
                for (gesture, desc) in [
                    ("双击浮窗正文", "进入/退出翠绿边框交互态（滚动、划选复制、点击交互、中文 IME 输入）"),
                    ("左键 / 边角拖拽", "左键移窗；拖四角等比缩放（终端同步缩放字号），拖四边或按住 Shift 自由调框"),
                    ("普通滚轮", "观察态等比缩放浮窗（终端同步缩放字号）；交互态翻看终端历史或转发滚动"),
                    ("Alt / Shift + 滚轮", "终端 Alt+滚轮单独调字号、Shift+滚轮整体缩放；普通/网页浮窗交互态 Alt+滚轮缩放"),
                    ("Ctrl + 滚轮", "所有浮窗统一平滑调节不透明度（20% ~ 100%）"),
                    ("右键单击", "呼出浮窗完整菜单（终端交互态有选区时右键直接复制）"),
                ] {
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.row().w(122).children(|ui| {
                            ui.text(gesture).text_sm().font_bold();
                        });
                        ui.row().w_fill().children(|ui| {
                            ui.text(desc).muted().text_sm();
                        });
                    });
                }
            });
    }

    fn render_updates_tab(&self, ui: &mut Ui<'_>, snap: &DashboardSnapshot) {
        let t = ui.theme();
        let checking = matches!(snap.update_state, UpdateCheckState::Checking);

        ui.column()
            .w_fill()
            .p(12)
            .gap(10)
            .bg(t.background)
            .bordered()
            .rounded_lg()
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(8)
                    .children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            ui.row().items_center().gap(8).children(|ui| {
                                ui.text("当前版本").font_bold();
                                ui.badge(format_args!("v{APP_VERSION}"));
                            });
                            ui.text("通过 GitHub Releases 检测官方最新版本（零后台常驻请求）")
                                .muted()
                                .text_sm();
                        });
                        if ui
                            .button(if checking { "检查中..." } else { "检查更新" })
                            .icon(IconName::Refresh)
                            .primary()
                            .small()
                            .disabled(checking)
                            .clicked()
                        {
                            self.bridge.send_command(UiCommand::CheckForUpdates);
                        }
                    });

                ui.separator();

                match &snap.update_state {
                    UpdateCheckState::Idle => {
                        ui.text("点击上方「检查更新」获取最新 Release 版本信息。")
                            .muted()
                            .text_sm();
                    }
                    UpdateCheckState::Checking => {
                        ui.row().items_center().gap(8).children(|ui| {
                            ui.icon(IconName::Refresh).size(15).text_color(t.accent);
                            ui.text("正在连接 GitHub Releases 检查最新版本...").text_sm();
                        });
                    }
                    UpdateCheckState::UpToDate { latest } => {
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8)
                            .children(|ui| {
                                ui.row().items_center().gap(6).children(|ui| {
                                    ui.icon(IconName::Check).size(15).text_color(t.success);
                                    ui.text(format_args!(
                                        "当前已是最新版本（v{latest}）"
                                    ))
                                    .font_bold()
                                    .text_sm();
                                });
                                if ui
                                    .button("查看发布页")
                                    .icon(IconName::ExternalLink)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    self.bridge.send_command(UiCommand::OpenExternalUrl(
                                        RELEASES_PAGE_URL.to_string(),
                                    ));
                                }
                            });
                    }
                    UpdateCheckState::UpdateAvailable(info) => {
                        ui.column().w_fill().gap(8).children(|ui| {
                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .gap(8)
                                .children(|ui| {
                                    ui.row().items_center().gap(6).children(|ui| {
                                        ui.badge(format_args!("发现新版 {}", info.tag)).primary();
                                        if !info.published_date.is_empty() {
                                            ui.text(format_args!("发布于 {}", info.published_date))
                                                .muted()
                                                .text_sm();
                                        }
                                    });
                                    if ui
                                        .button("前往下载")
                                        .icon(IconName::Download)
                                        .primary()
                                        .small()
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
                                    .p(9)
                                    .gap(3)
                                    .bg(t.surface)
                                    .bordered()
                                    .rounded_md()
                                    .children(|ui| {
                                        for line in info.notes_preview.lines() {
                                            ui.text(line).text_sm().muted();
                                        }
                                    });
                            }
                        });
                    }
                    UpdateCheckState::Failed(err) => {
                        ui.column().w_fill().gap(8).children(|ui| {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.icon(IconName::Alert).size(15).text_color(t.warning);
                                ui.text(err).text_sm();
                            });
                            ui.row().gap(6).children(|ui| {
                                if ui
                                    .button("重试检查")
                                    .icon(IconName::Refresh)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    self.bridge.send_command(UiCommand::CheckForUpdates);
                                }
                                if ui
                                    .button("手动打开 Releases")
                                    .icon(IconName::ExternalLink)
                                    .ghost()
                                    .small()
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

    fn render_about_tab(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();

        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .bg(t.background)
            .bordered()
            .rounded_lg()
            .children(|ui| {
                ui.row().w_fill().items_center().gap(12).children(|ui| {
                    if let Some(icon) = &self.brand_icon {
                        ui.image(icon).size(32, 32);
                    }
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.row().items_center().gap(8).children(|ui| {
                            ui.heading("PinCrop");
                            ui.badge(format_args!("v{APP_VERSION}")).primary();
                        });
                        ui.text("极简 Windows 原生全局画中画（PiP）浮窗工作台")
                            .muted()
                            .text_sm();
                    });
                });

                ui.text("专为观测 AI Coding Agent 终端输出、Web 流式对话局部区域与多任务并行盯盘而设计；支持同窗多次自由裁剪、后台终端矢量渲染与网页后台局部刷新。")
                    .text_sm();

                ui.separator();

                for (label, value) in [
                    ("核心技术栈", "Rust · CPUI（纯 CPU 工作台）· WGC · D3D11 · DirectComposition"),
                    ("系统支持", "Windows 10 (1903+) / Windows 11 x64"),
                    ("开源协议", "MIT License"),
                ] {
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.row().w(84).children(|ui| {
                            ui.text(label).muted().text_sm();
                        });
                        ui.text(value).text_sm().w_fill();
                    });
                }

                ui.separator();

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if ui
                        .button("GitHub 仓库")
                        .icon(IconName::ExternalLink)
                        .primary()
                        .small()
                        .clicked()
                    {
                        self.bridge
                            .send_command(UiCommand::OpenExternalUrl(REPO_URL.to_string()));
                    }
                    if ui
                        .button("Releases 页面")
                        .icon(IconName::Download)
                        .outline()
                        .small()
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenExternalUrl(
                            RELEASES_PAGE_URL.to_string(),
                        ));
                    }
                    if ui
                        .button("配置目录")
                        .icon(IconName::FolderOpen)
                        .ghost()
                        .small()
                        .clicked()
                    {
                        self.bridge.send_command(UiCommand::OpenConfigDir);
                    }
                });
            });
    }
}

impl CpuiApp for DashboardApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.waker_registered {
            self.bridge.set_waker(ui.waker());
            self.waker_registered = true;
        }
        self.ensure_native_hwnd();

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
        let t = ui.theme();
        self.bridge
            .set_active_page_visible(self.page == NavPage::Active);

        ui.column().fill().bg(t.background).children(|ui| {
            self.render_title_bar(ui, &snap);

            // 一体化标题栏与下方主体之间的 1px 纯色横线
            ui.row().w_fill().h(1).bg(t.border);

            ui.row().fill().children(|ui| {
                self.render_sidebar(ui, &snap);

                // 左侧栏与右侧内容区之间的 1px 纯色竖线
                ui.column().w(1).h_fill().bg(t.border);

                ui.column().fill().p(16).gap(12).children(|ui| match self.page {
                    NavPage::Active => self.render_active_page(ui, &snap),
                    NavPage::Capture => self.render_capture_page(ui, &snap),
                    NavPage::Workspaces => self.render_workspaces_page(ui, &snap),
                });
            });
        });

        #[cfg(test)]
        if self.test_open_settings {
            ui.open_dialog(SETTINGS_DIALOG_KEY);
            self.test_open_settings = false;
        }

        // 渲染设置模态弹窗（快捷键与手势 / 检测更新 / 关于）
        self.render_settings_dialog(ui, &snap);

        // 切入「新建捕获」页自动刷新目标列表；切回「活跃浮窗」页立刻刷新实景预览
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
    let theme = pincrop_dark_theme();
    let mut options = Options::new(WINDOW_TITLE)
        .size(840, 560)
        .min_size(680, 440)
        .appearance(Appearance::Dark)
        .theme(theme)
        .locale(Locale::zh_cn())
        .font(FontSpec::Name("Segoe UI".into()))
        .font(FontSpec::Name("Microsoft YaHei UI".into()))
        .mono_font(FontSpec::Name("Cascadia Mono".into()))
        .mono_font(FontSpec::Name("Consolas".into()));

    if let Some(icon) = create_pincrop_window_icon() {
        options = options.icon(icon);
    }

    cpui::run(options, DashboardApp::new(bridge, open_picker_on_start))
}

/// 程序化生成 32×32 纯色几何画中画窗口图标（与托盘及 Chrome 扩展图标一致，零渐变）。
fn create_pincrop_window_icon() -> Option<Bitmap> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let outer = rounded_rect_sdf(px - 16.0, py - 16.0, 14.0, 11.5, 4.0);
            let pip = rounded_rect_sdf(px - 22.0, py - 20.5, 6.8, 5.2, 2.2);

            let (r, g, b, a) = if pip <= 0.5 {
                let alpha = ((0.5 - pip).clamp(0.0, 1.0) * 255.0) as u8;
                (72u8, 196u8, 255u8, alpha)
            } else if outer <= 0.5 {
                let alpha = (0.5 - outer).clamp(0.0, 1.0);
                if outer > -1.7 {
                    (224u8, 232u8, 240u8, (alpha * 235.0) as u8)
                } else {
                    (27u8, 35u8, 50u8, (alpha * 248.0) as u8)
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

/// Win32 一体化标题栏窗口过程：
/// - `WM_NCCALCSIZE`：取消系统 32px 非客户区标题栏，最大化时精准钳制至工作区防 8px 溢出；
/// - `WM_NCHITTEST`：非最大化时保留四边与四角原生流畅缩放热区，其余交给 winit/cpui 处理拖拽与按钮。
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

/// 保持 `WS_CAPTION | WS_THICKFRAME` 原生样式（完整保留 Win11 圆角、DWM 阴影与 Aero Snap），
/// 仅接管非客户区计算与边缘命中，实现零违和的原生暗色一体化标题栏。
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

fn apply_win11_dark_titlebar(hwnd: HWND) {
    unsafe {
        let dark: u32 = 1;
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
            TargetWindowItem, TerminalPreviewLine, TerminalPreviewSpan, extract_url_domain,
        },
        updater::ReleaseInfo,
    };

    #[test]
    fn dashboard_renders_all_pages_offscreen_without_panic() {
        let bridge = DashboardBridge::new();
        let sample_thumb = Bitmap::from_rgba(
            16,
            9,
            [0x38u8, 0xA8, 0xF0, 0xFF].repeat(16 * 9),
        )
        .expect("sample thumb");
        bridge.update_snapshot(|s| {
            s.chrome_connected = true;
            s.chrome_port = 43827;
            s.update_state = UpdateCheckState::UpdateAvailable(ReleaseInfo {
                version: "0.3.0".to_string(),
                tag: "v0.3.0".to_string(),
                html_url: RELEASES_PAGE_URL.to_string(),
                published_date: "2026-12-08".to_string(),
                notes_preview: "新增活跃浮窗实景视图\n新增设置弹窗与检测更新".to_string(),
            });
            for i in 0..12u32 {
                s.chrome_tabs.push(TargetChromeTabItem {
                    tab_id: 100 + i,
                    title: format!("网页标签 {i}"),
                    url: format!("https://docs.example.com/page/{i}"),
                    domain: "docs.example.com".to_string(),
                    active: i == 0,
                    capturing: i == 1,
                });
            }
            s.floats.push(ActiveFloatItem {
                id: 1,
                kind: ActiveFloatKind::Terminal,
                title: "pwsh".to_string(),
                interact_enabled: true,
                paused: false,
                click_through: false,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: true,
                follow_app: false,
            });
            s.floats.push(ActiveFloatItem {
                id: 2,
                kind: ActiveFloatKind::Window,
                title: "[Chrome] Docs".to_string(),
                interact_enabled: false,
                paused: false,
                click_through: false,
                shadow_enabled: true,
                show_cursor: false,
                is_cropped: true,
                follow_app: false,
            });
            s.float_previews.insert(
                1,
                FloatLivePreview::Terminal {
                    lines: vec![
                        TerminalPreviewLine {
                            spans: vec![TerminalPreviewSpan {
                                text: "cargo test --locked".to_string(),
                                rgb: [56, 217, 137],
                            }],
                        },
                        TerminalPreviewLine {
                            spans: vec![TerminalPreviewSpan {
                                text: "test result: ok. 47 passed".to_string(),
                                rgb: [220, 227, 242],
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
                title: "PinCrop".to_string(),
                cols: 120,
                rows: 30,
                kind: TerminalKind::WindowsTerminal,
                preview_lines: vec![
                    "cargo test --offline".to_string(),
                    "test result: ok. 34 passed".to_string(),
                ],
            });
            s.windows.push(TargetWindowItem {
                hwnd_raw: 1001,
                app_name: "Chrome".to_string(),
                app_key: "chrome".to_string(),
                title: "Docs".to_string(),
                minimized: false,
                peer_count: 1,
            });
            s.window_previews
                .insert(1001, WindowPreviewState::Ready(sample_thumb));
            s.workspaces.push(SavedWorkspaceItem {
                index: 0,
                name: "默认工作区".to_string(),
                item_count: 2,
            });
            s.bookmarks.push(SavedBookmarkItem {
                index: 0,
                name: "终端日志".to_string(),
                kind_label: "终端",
            });
        });

        let mut target = cpui::Offscreen::new(840.0, 560.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_dark_theme());
        let mut app = DashboardApp::new(bridge, false);

        for page in [NavPage::Active, NavPage::Capture, NavPage::Workspaces] {
            app.page = page;
            app.prev_page = page;
            let out = ctx.frame(&mut target, &mut app);
            assert!(out.drawn);
            // 多跑一帧使 last_rect 生效，触发搜索框与滚动区不重叠断言
            let _ = ctx.frame(&mut target, &mut app);
            if page == NavPage::Active {
                // 校验活跃浮窗左侧渲染出了终端与窗口的实时画面像素
                let snap_img = target.snapshot();
                let mut preview_px = 0usize;
                for y in 110..380.min(snap_img.height as usize) {
                    for x in 220..420.min(snap_img.width as usize) {
                        let px = snap_img.pixels[y * snap_img.width as usize + x];
                        let r = (px >> 16) & 0xFF;
                        let g = (px >> 8) & 0xFF;
                        let b = px & 0xFF;
                        if r > 0x70 || g > 0x70 || b > 0x70 {
                            preview_px += 1;
                        }
                    }
                }
                assert!(
                    preview_px > 500,
                    "expected live preview pixels on active floats page, got {preview_px}"
                );
            } else if page == NavPage::Capture {
                // 校验窗口缩略图与终端预览卡片区域确实渲染出了预览位图与文字像素
                let snap_img = target.snapshot();
                let mut bright_px = 0usize;
                for y in 180..450.min(snap_img.height as usize) {
                    for x in 220..560.min(snap_img.width as usize) {
                        let px = snap_img.pixels[y * snap_img.width as usize + x];
                        let r = (px >> 16) & 0xFF;
                        let g = (px >> 8) & 0xFF;
                        let b = px & 0xFF;
                        if r > 0x70 || g > 0x70 || b > 0x70 {
                            bright_px += 1;
                        }
                    }
                }
                assert!(
                    bright_px > 500,
                    "expected visible thumbnail and text pixels on capture page, got {bright_px}"
                );

                // 校验顶部一体化 Title 栏右侧渲染出了翠绿色浏览器已连接图标
                let mut green_browser_px = 0usize;
                for y in 0..36.min(snap_img.height as usize) {
                    for x in 640..720.min(snap_img.width as usize) {
                        let px = snap_img.pixels[y * snap_img.width as usize + x];
                        let r = (px >> 16) & 0xFF;
                        let g = (px >> 8) & 0xFF;
                        let b = px & 0xFF;
                        if g > 0x80 && g > r + 0x30 && g >= b {
                            green_browser_px += 1;
                        }
                    }
                }
                assert!(
                    green_browser_px > 15,
                    "expected green browser connected icon in title bar, got {green_browser_px}"
                );

                // 覆盖校验「全部 / 运行中窗口 / Terminal / 网页（前 10 与展开全部）」均可正常渲染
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
                        assert!(out_all.drawn, "expanded chrome tabs should render cleanly");
                        app.show_all_chrome_tabs = false;
                    }
                }
            }
        }

        // 验证设置弹窗在「快捷键与手势 / 检测更新 / 关于」3 个标签页下均可正常离屏渲染
        app.test_open_settings = true;
        for tab in [SettingsTab::Shortcuts, SettingsTab::Updates, SettingsTab::About] {
            app.settings_tab = tab;
            app.prev_settings_tab = tab;
            let out = ctx.frame(&mut target, &mut app);
            assert!(out.drawn, "settings dialog tab {tab:?} should render cleanly");
            let _ = ctx.frame(&mut target, &mut app);
        }

        assert!(create_pincrop_window_icon().is_some());
        assert!(is_browser_app_key("chrome"));
        assert!(is_browser_app_key("MSEdge.exe"));
        assert!(!is_browser_app_key("WindowsTerminal"));
        assert_eq!(extract_url_domain("https://www.github.com/org/repo?x=1"), "github.com");
        assert_eq!(extract_url_domain("chrome://extensions/shortcuts"), "chrome://extensions");
    }

    #[test]
    fn capture_page_scrolled_to_bottom_preserves_search_box_pixels() {
        let bridge = DashboardBridge::new();
        let sample_thumb =
            Bitmap::from_rgba(16, 9, [0x38u8, 0xA8, 0xF0, 0xFF].repeat(16 * 9)).unwrap();
        bridge.update_snapshot(|s| {
            for i in 0..9 {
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
            for i in 0..7 {
                s.terminals.push(TargetTerminalItem {
                    shell_pid: 5000 + i,
                    shell_name: "powershell".to_string(),
                    title: format!("Terminal {i}"),
                    cols: 188,
                    rows: 49,
                    kind: TerminalKind::WindowsTerminal,
                    preview_lines: vec![
                        format!("line A {i}"),
                        format!("line B {i}"),
                        format!("line C {i}"),
                    ],
                });
            }
        });

        let mut target = cpui::Offscreen::new(840.0, 560.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_dark_theme());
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
        let y_mid = (search_r.y + search_r.h - 4.0).clamp(0.0, 559.0) as usize;
        let x_check = (search_r.x + 8.0).clamp(0.0, 839.0) as usize;
        let px = img.pixels[y_mid * img.width as usize + x_check] & 0x00FF_FFFF;
        assert_eq!(px, 0x12151B, "search box bottom interior should stay intact surface #12151B");
    }

    #[test]
    fn single_window_card_320x180_thumbnail_does_not_overflow_card_right_edge() {
        let bridge = DashboardBridge::new();
        // 使用真实采样尺寸 320×180 且填充醒目亮青色，验证单张卡片下缩略图绝不向右溢出卡片边框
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

        let mut target = cpui::Offscreen::new(840.0, 560.0, 1.0).expect("offscreen");
        let mut ctx = cpui::Context::new(pincrop_dark_theme());
        let mut app = DashboardApp::new(bridge, false);
        app.page = NavPage::Capture;
        app.prev_page = NavPage::Capture;
        app.capture_filter = CaptureFilter::Web;
        let _ = ctx.frame(&mut target, &mut app);
        let _ = ctx.frame(&mut target, &mut app);

        let img = target.snapshot();
        // 在 840px 窗口宽的 3 列网格中，第 1 列卡片右缘约在 x = 407；x >= 430 区域绝不能出现亮青缩略图像素
        let mut leaked_px = 0usize;
        for y in 200..520 {
            for x in 430..820 {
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
            "320x180 thumbnail should stay strictly inside the card, leaked {leaked_px} px past x=430"
        );
    }
}
