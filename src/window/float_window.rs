//! 单个画中画浮窗：窗口生命周期、DirectComposition 渲染、默认背景阴影、边缘悬停高亮、
//! 等比缩放、点击穿透、反向键鼠交互、透明度、悬浮 HUD、右键菜单与按程序跟随热切换。

use std::{cell::RefCell, rc::Rc, sync::Once};

use cpui::Bitmap;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
            },
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
                MonitorFromWindow, ScreenToClient,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::GetDpiForWindow,
            Input::{
                Ime::{
                    CANDIDATEFORM, CFS_EXCLUDE, CFS_FORCE_POSITION, COMPOSITIONFORM, ImmGetContext,
                    ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
                },
                KeyboardAndMouse::{
                    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TME_NONCLIENT,
                    TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_MENU, VK_SHIFT,
                },
            },
            WindowsAndMessaging::{
                AppendMenuW, CS_DBLCLKS, CreateCaret, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyCaret, DestroyMenu, DestroyWindow, GA_ROOT, GWL_EXSTYLE,
                GWLP_USERDATA, GetAncestor, GetClientRect, GetCursorPos, GetForegroundWindow,
                GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HTBOTTOM, HTBOTTOMLEFT,
                HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
                HTTRANSPARENT, IDC_ARROW, IDC_CROSS, KillTimer, LoadCursorW, MF_CHECKED, MF_GRAYED,
                MF_POPUP, MF_SEPARATOR, MF_STRING, MINMAXINFO, PostMessageW, RegisterClassExW,
                SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCaretPos, SetCursor,
                SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
                TrackPopupMenuEx, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_CAPTURECHANGED,
                WM_CHAR, WM_DPICHANGED, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_IME_COMPOSITION,
                WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
                WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCMOUSELEAVE,
                WM_NCMOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE,
                WM_SIZING, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
                WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    capture::{
        FloatCapture,
        chrome_tab::ChromeTabCapture,
        wgc::{CaptureTarget, WM_APP_CAPTURE_CLOSED, WM_APP_FRAME_READY, WgcCapture},
    },
    chrome::{ChromeBridge, ChromeTabCommand},
    dashboard::FloatLivePreview,
    graphics::{
        device::GraphicsDevice,
        renderer::{
            FloatRenderer, HudButton, HudState, RenderParams, hit_test_hud, is_point_in_hud_bar,
        },
    },
    input::{
        ForwardMouseKind, ForwardRestoreHint, InputForwardMode, forward_char_event,
        forward_key_event, forward_mouse_event, is_injected_message,
        recommended_forward_mode_for_window, restore_float_bypass,
    },
    math::{
        CropUv, MIN_CONTENT_SHORT_EDGE, RectI, ResizeEdge, calibrate_window_crop_uv,
        compute_initial_float_rect, constrain_aspect_rect_with_pad, fit_content_size_with_aspect,
        map_float_client_to_source_screen, resolve_wgc_window_screen_rect,
    },
    terminal::read_clipboard_text,
    window::{
        source_park::{self, KeepAliveTarget},
        virtual_desktop::VirtualDesktopHelper,
        window_list::{find_best_window_for_app, query_window_app},
        window_thumb::{
            LIVE_PREVIEW_HEIGHT, LIVE_PREVIEW_WIDTH, downsample_bgra_strided_to_letterbox_rgba,
            downsample_rgba_to_letterbox_rgba,
        },
    },
    workspace::{SavedItem, SavedSource, strip_float_title_decorations},
};

const FLOAT_CLASS_NAME: PCWSTR = w!("PinCrop.PipWindow");
static REGISTER_ONCE: Once = Once::new();

/// 浮窗已销毁通知（发往 host_hwnd，WPARAM = float_id）。
pub const WM_APP_FLOAT_DESTROYED: u32 = WM_APP + 201;
/// 请求收藏浮窗通知（发往 host_hwnd，WPARAM = float_id，LPARAM = 0 画中画 / 1 终端）。
pub const WM_APP_BOOKMARK_REQUEST: u32 = WM_APP + 203;

/// 默认背景阴影外扩基础像素（按 DPI 缩放）。
const SHADOW_PAD_BASE: f32 = 14.0;
/// 按程序跟随模式定时检查定时器 ID 与间隔（毫秒）。
const TIMER_FOLLOW_APP: usize = 1;
const FOLLOW_APP_INTERVAL_MS: u32 = 350;
/// `SendInput` 异步派发完成后的收尾定时器（撤销浮窗临时穿透、恢复停放源窗口隐身穿透并归还焦点）。
const TIMER_INPUT_RESTORE: usize = 2;
const INPUT_RESTORE_DELAY_MS: u32 = 35;

// 右键菜单命令 ID
const CMD_TOGGLE_PAUSE: u32 = 1001;
const CMD_TOGGLE_CLICK_THROUGH: u32 = 1002;
const CMD_START_CROP: u32 = 1003;
const CMD_RESET_CROP: u32 = 1004;
const CMD_TOGGLE_SHADOW: u32 = 1005;
const CMD_TOGGLE_FOLLOW_APP: u32 = 1006;
const CMD_TOGGLE_TOPMOST: u32 = 1007;
const CMD_TOGGLE_PIN_DESKTOPS: u32 = 1008;
const CMD_TOGGLE_CURSOR: u32 = 1009;
const CMD_RESET_ASPECT_SIZE: u32 = 1010;
const CMD_BOOKMARK: u32 = 1012;
const CMD_TOGGLE_INTERACT: u32 = 1013;
const CMD_MODE_BACKGROUND: u32 = 1014;
const CMD_MODE_FOREGROUND: u32 = 1015;
const CMD_CHROME_FOCUS_TAB: u32 = 1016;
const CMD_CHROME_RESELECT: u32 = 1017;
const CMD_CHROME_COPY_SEL: u32 = 1018;
const CMD_CLOSE: u32 = 1011;
const CMD_OPACITY_100: u32 = 1100;
const CMD_OPACITY_85: u32 = 1085;
const CMD_OPACITY_70: u32 = 1070;
const CMD_OPACITY_50: u32 = 1050;
const CMD_OPACITY_30: u32 = 1030;

pub struct FloatCreateSpec {
    pub id: usize,
    pub title: String,
    pub target: CaptureTarget,
    pub app_info: Option<(String, String)>,
    pub follow_app: bool,
    pub crop_uv: CropUv,
    pub window_crop_screen_rect: Option<RectI>,
    pub initial_rect: Option<RectI>,
    pub show_cursor: bool,
}

pub struct FloatWindow {
    pub id: usize,
    pub title: String,
    pub hwnd: HWND,
    host_hwnd: HWND,
    gfx: Rc<GraphicsDevice>,
    capture: FloatCapture,
    renderer: FloatRenderer,
    pub crop_uv: CropUv,
    pub opacity: f32,
    edit_opacity_boost: bool,
    pub interact_enabled: bool,
    pub interact_mode: InputForwardMode,
    pub paused: bool,
    pub click_through: bool,
    pub shadow_enabled: bool,
    pub always_on_top: bool,
    pub pin_all_desktops: bool,
    pub show_cursor: bool,
    pub visible: bool,
    pub app_info: Option<(String, String)>,
    pub follow_app: bool,
    pub bound_hwnd: Option<HWND>,
    bound_monitor: Option<HMONITOR>,
    tex_size: (u32, u32),
    hovered: bool,
    hovered_edge: [f32; 4],
    tracking_mouse: bool,
    tracking_nc_mouse: bool,
    hud_hovered: Option<HudButton>,
    cropping_mode: bool,
    crop_anchor: Option<(i32, i32)>,
    crop_drag_rect: Option<RectI>,
    last_forward_child: Option<HWND>,
    forward_dragging: bool,
    fg_down_client: Option<(i32, i32)>,
    fg_down_screen: Option<(i32, i32)>,
    fg_suppress_next_lbtn_up: bool,
    last_interact_px: (i32, i32),
    in_forwarding: bool,
    pending_bypass_ex_style: Option<isize>,
    pending_ghost_target: Option<HWND>,
    pending_refocus_float: bool,
    chrome_drag_start: Option<(i32, i32)>,
    chrome_pending_surrogate: Option<u16>,
    chrome_suppress_ctrl_c_char: bool,
    preview_staging: Option<(ID3D11Texture2D, u32, u32)>,
    last_preview_sig: Option<(u64, u32, u32, u32, u32)>,
}

impl FloatWindow {
    pub fn create(
        gfx: Rc<GraphicsDevice>,
        host_hwnd: HWND,
        spec: FloatCreateSpec,
    ) -> Result<Rc<RefCell<Self>>> {
        register_float_class()?;

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let seed_rect = spec
            .initial_rect
            .unwrap_or_else(|| RectI::new(120, 120, 560, 420));

        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE;

        let title_wide: Vec<u16> = spec.title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                FLOAT_CLASS_NAME,
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                seed_rect.left,
                seed_rect.top,
                seed_rect.width().max(140),
                seed_rect.height().max(100),
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };

        let capture = match WgcCapture::start(&gfx, spec.target, hwnd, spec.show_cursor) {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };

        let tex_size = capture.initial_size();
        let effective_crop_uv = match (spec.target, spec.window_crop_screen_rect) {
            (CaptureTarget::Window(target_hwnd), Some(screen_sel)) => {
                let (wr, dwm) = query_window_rect_pair(target_hwnd);
                calibrate_window_crop_uv(wr, dwm, tex_size, screen_sel)
            }
            _ => spec.crop_uv,
        };

        let dpi_scale = dpi_scale_for_hwnd(hwnd);
        let shadow_enabled = true;
        let pad = shadow_pad_for(shadow_enabled, dpi_scale);

        // 计算内容区矩形，再四周外扩阴影边距，确保画面本体严格按真实宽高比呈现且完整落在工作区内
        let work = work_area_for_window(hwnd);
        let aspect = effective_crop_uv.aspect_ratio(tex_size.0, tex_size.1);
        let content_rect = if let Some(r) = spec.initial_rect {
            let max_w = (work.width() - pad * 2).max(120) as f32;
            let max_h = (work.height() - pad * 2).max(120) as f32;
            // 框选区域按 1:1 原尺寸呈现：只在选区本身比兜底下限还小时才保持选区原样，绝不放大
            let min_short =
                (r.width().min(r.height()) as f32).min(MIN_CONTENT_SHORT_EDGE * dpi_scale);
            let (cw, ch) =
                fit_content_size_with_aspect(r.width().max(16) as f32, aspect, min_short, max_w, max_h);
            let min_left = work.left + pad;
            let min_top = work.top + pad;
            let max_left = (work.right - pad - cw).max(min_left);
            let max_top = (work.bottom - pad - ch).max(min_top);
            let left = r.left.clamp(min_left, max_left);
            let top = r.top.clamp(min_top, max_top);
            RectI::new(left, top, left + cw, top + ch)
        } else {
            let content_w = ((tex_size.0 as f32) * (effective_crop_uv.u1 - effective_crop_uv.u0))
                .round() as i32;
            let content_h = ((tex_size.1 as f32) * (effective_crop_uv.v1 - effective_crop_uv.v0))
                .round() as i32;
            let offset = ((spec.id.saturating_sub(1) % 6) as i32) * 28;
            let base = compute_initial_float_rect(content_w, content_h, work, None, None);
            let min_left = work.left + pad;
            let min_top = work.top + pad;
            let max_left = (work.right - pad - base.width()).max(min_left);
            let max_top = (work.bottom - pad - base.height()).max(min_top);
            let left = (base.left - offset).clamp(min_left, max_left);
            let top = (base.top - offset).clamp(min_top, max_top);
            RectI::new(left, top, left + base.width(), top + base.height())
        };

        let win_rect = RectI::new(
            content_rect.left - pad,
            content_rect.top - pad,
            content_rect.right + pad,
            content_rect.bottom + pad,
        );

        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                win_rect.left,
                win_rect.top,
                win_rect.width().max(32),
                win_rect.height().max(32),
                SWP_NOACTIVATE,
            );
        }

        // 以操作系统实际应用的客户区尺寸初始化 SwapChain，防止极小选区时宽高与鼠标坐标不匹配
        let mut actual_client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut actual_client) };
        let init_swap_w = (actual_client.right - actual_client.left).max(1) as u32;
        let init_swap_h = (actual_client.bottom - actual_client.top).max(1) as u32;
        let renderer = FloatRenderer::new(&gfx, hwnd, init_swap_w, init_swap_h)?;

        let (bound_hwnd, bound_monitor) = match spec.target {
            CaptureTarget::Window(h) => (Some(h), None),
            CaptureTarget::Monitor(m) => (None, Some(m)),
        };
        let app_info = spec
            .app_info
            .or_else(|| bound_hwnd.map(query_window_app));
        let follow_app = spec.follow_app && app_info.is_some();

        let default_interact_mode = recommended_forward_mode_for_window(
            bound_hwnd,
            app_info.as_ref().map(|(_, k)| k.as_str()),
        );

        let float_rc = Rc::new(RefCell::new(Self {
            id: spec.id,
            title: spec.title,
            hwnd,
            host_hwnd,
            gfx,
            capture: FloatCapture::Wgc(capture),
            renderer,
            crop_uv: effective_crop_uv,
            opacity: 1.0,
            edit_opacity_boost: false,
            interact_enabled: false,
            interact_mode: default_interact_mode,
            paused: false,
            click_through: false,
            shadow_enabled,
            always_on_top: true,
            pin_all_desktops: true,
            show_cursor: spec.show_cursor,
            visible: true,
            app_info,
            follow_app,
            bound_hwnd,
            bound_monitor,
            tex_size,
            hovered: false,
            hovered_edge: [0.0; 4],
            tracking_mouse: false,
            tracking_nc_mouse: false,
            hud_hovered: None,
            cropping_mode: false,
            crop_anchor: None,
            crop_drag_rect: None,
            last_forward_child: None,
            forward_dragging: false,
            fg_down_client: None,
            fg_down_screen: None,
            fg_suppress_next_lbtn_up: false,
            last_interact_px: (pad + 24, pad + 48),
            in_forwarding: false,
            pending_bypass_ex_style: None,
            pending_ghost_target: None,
            pending_refocus_float: false,
            chrome_drag_start: None,
            chrome_pending_surrogate: None,
            chrome_suppress_ctrl_c_char: false,
            preview_staging: None,
            last_preview_sig: None,
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&float_rc));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
            if follow_app {
                let _ = SetTimer(Some(hwnd), TIMER_FOLLOW_APP, FOLLOW_APP_INTERVAL_MS, None);
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        float_rc.borrow().render_now();
        Ok(float_rc)
    }

    /// 创建绑定到 Chrome 扩展后台标签页的网页画中画浮窗（复用全部渲染/阴影/圆角/裁剪/HUD 管线）。
    #[allow(clippy::too_many_arguments)]
    pub fn create_chrome_tab(
        gfx: Rc<GraphicsDevice>,
        bridge: Rc<ChromeBridge>,
        host_hwnd: HWND,
        id: usize,
        tab_id: u32,
        title: String,
        url: String,
        initial_size: (u32, u32),
    ) -> Result<Rc<RefCell<Self>>> {
        register_float_class()?;

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE;
        let display_name = if title.trim().is_empty() && !url.trim().is_empty() {
            url
        } else {
            title
        };
        let display_title = format!("[Chrome] {display_name}");
        let title_wide: Vec<u16> = display_title
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                FLOAT_CLASS_NAME,
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                160,
                160,
                560,
                380,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };

        let tex_size = (initial_size.0.max(120), initial_size.1.max(90));
        let tab_cap = ChromeTabCapture::start(Rc::clone(&gfx), bridge, tab_id, hwnd);

        let dpi_scale = dpi_scale_for_hwnd(hwnd);
        let shadow_enabled = true;
        let pad = shadow_pad_for(shadow_enabled, dpi_scale);
        let work = work_area_for_window(hwnd);
        let offset = ((id.saturating_sub(1) % 6) as i32) * 28;
        let base = compute_initial_float_rect(tex_size.0 as i32, tex_size.1 as i32, work, None, None);
        let content_rect = RectI::new(
            (base.left - offset).max(work.left),
            (base.top - offset).max(work.top),
            (base.right - offset).max(work.left + base.width()),
            (base.bottom - offset).max(work.top + base.height()),
        );
        let win_rect = RectI::new(
            content_rect.left - pad,
            content_rect.top - pad,
            content_rect.right + pad,
            content_rect.bottom + pad,
        );
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                win_rect.left,
                win_rect.top,
                win_rect.width().max(32),
                win_rect.height().max(32),
                SWP_NOACTIVATE,
            );
        }

        let mut actual_client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut actual_client) };
        let init_swap_w = (actual_client.right - actual_client.left).max(1) as u32;
        let init_swap_h = (actual_client.bottom - actual_client.top).max(1) as u32;
        let renderer = FloatRenderer::new(&gfx, hwnd, init_swap_w, init_swap_h)?;

        let float_rc = Rc::new(RefCell::new(Self {
            id,
            title: display_title,
            hwnd,
            host_hwnd,
            gfx,
            capture: FloatCapture::ChromeTab(tab_cap),
            renderer,
            crop_uv: CropUv::FULL,
            opacity: 1.0,
            edit_opacity_boost: false,
            interact_enabled: false,
            interact_mode: InputForwardMode::BackgroundPostMessage,
            paused: false,
            click_through: false,
            shadow_enabled,
            always_on_top: true,
            pin_all_desktops: true,
            show_cursor: false,
            visible: true,
            app_info: None,
            follow_app: false,
            bound_hwnd: None,
            bound_monitor: None,
            tex_size,
            hovered: false,
            hovered_edge: [0.0; 4],
            tracking_mouse: false,
            tracking_nc_mouse: false,
            hud_hovered: None,
            cropping_mode: false,
            crop_anchor: None,
            crop_drag_rect: None,
            last_forward_child: None,
            forward_dragging: false,
            fg_down_client: None,
            fg_down_screen: None,
            fg_suppress_next_lbtn_up: false,
            last_interact_px: (pad + 24, pad + 48),
            in_forwarding: false,
            pending_bypass_ex_style: None,
            pending_ghost_target: None,
            pending_refocus_float: false,
            chrome_drag_start: None,
            chrome_pending_surrogate: None,
            chrome_suppress_ctrl_c_char: false,
            preview_staging: None,
            last_preview_sig: None,
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&float_rc));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        float_rc.borrow().capture.set_cursor_capture(false);
        float_rc.borrow().render_now();
        Ok(float_rc)
    }

    /// 采样本浮窗此刻实际渲染的裁剪画面（16:9 `Bitmap`）。若帧序号与裁剪区均未变化则返回 `None`，实现零冗余开销。
    pub fn sample_live_preview(&mut self, force: bool) -> Option<FloatLivePreview> {
        let compute_crop_box = |w: u32, h: u32, uv: CropUv| -> Option<(u32, u32, u32, u32)> {
            if w < 2 || h < 2 {
                return None;
            }
            let cx = ((uv.u0.clamp(0.0, 1.0) * w as f32).floor() as u32).min(w - 2);
            let cy = ((uv.v0.clamp(0.0, 1.0) * h as f32).floor() as u32).min(h - 2);
            let rx = ((uv.u1.clamp(0.0, 1.0) * w as f32).ceil() as u32).clamp(cx + 2, w);
            let ry = ((uv.v1.clamp(0.0, 1.0) * h as f32).ceil() as u32).clamp(cy + 2, h);
            Some((cx, cy, rx - cx, ry - cy))
        };

        // 1. Chrome 网页浮窗：直接基于 CPU 侧原始 RGBA 帧裁剪下采样（零 GPU 拷贝）
        if let Some((seq, fw, fh)) = self.capture.latest_chrome_meta() {
            let (cx, cy, cw, ch) = compute_crop_box(fw, fh, self.crop_uv)?;
            let sig = (seq, cx, cy, cw, ch);
            if !force && self.last_preview_sig == Some(sig) {
                return None;
            }
            let frame = self.capture.latest_chrome_frame()?;
            let rgba = downsample_rgba_to_letterbox_rgba(
                &frame.rgba,
                frame.width,
                frame.height,
                (cx, cy, cw, ch),
                LIVE_PREVIEW_WIDTH,
                LIVE_PREVIEW_HEIGHT,
            )?;
            let bmp = Bitmap::from_rgba(LIVE_PREVIEW_WIDTH, LIVE_PREVIEW_HEIGHT, rgba)?;
            self.last_preview_sig = Some(sig);
            return Some(FloatLivePreview::Image(bmp));
        }

        // 2. WGC 窗口 / 显示器浮窗：仅将裁剪子矩形拷回复用 Staging 纹理并下采样
        let (src_tex, tw, th, seq) = self.capture.latest_wgc_texture()?;
        let (cx, cy, cw, ch) = compute_crop_box(tw, th, self.crop_uv)?;
        let sig = (seq, cx, cy, cw, ch);
        if !force && self.last_preview_sig == Some(sig) {
            return None;
        }

        let need_alloc = self
            .preview_staging
            .as_ref()
            .is_none_or(|(_, sw, sh)| *sw != cw || *sh != ch);
        if need_alloc {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: cw,
                Height: ch,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            if unsafe {
                self.gfx
                    .d3d_device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
            }
            .is_err()
            {
                return None;
            }
            self.preview_staging = staging.map(|t| (t, cw, ch));
        }

        let (staging, _, _) = self.preview_staging.as_ref()?;
        let src_box = D3D11_BOX {
            left: cx,
            top: cy,
            front: 0,
            right: cx + cw,
            bottom: cy + ch,
            back: 1,
        };

        let rgba = unsafe {
            self.gfx.d3d_context.CopySubresourceRegion(
                staging,
                0,
                0,
                0,
                0,
                &src_tex,
                0,
                Some(&src_box),
            );
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .gfx
                .d3d_context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
            let pitch = mapped.RowPitch as usize;
            let total_bytes = pitch
                .saturating_mul((ch as usize).saturating_sub(1))
                .saturating_add((cw as usize).saturating_mul(4));
            let res = if !mapped.pData.is_null() && total_bytes > 0 {
                let slice = std::slice::from_raw_parts(mapped.pData as *const u8, total_bytes);
                downsample_bgra_strided_to_letterbox_rgba(
                    slice,
                    cw,
                    ch,
                    pitch,
                    (0, 0, cw, ch),
                    LIVE_PREVIEW_WIDTH,
                    LIVE_PREVIEW_HEIGHT,
                )
            } else {
                None
            };
            self.gfx.d3d_context.Unmap(staging, 0);
            res
        }?;

        let bmp = Bitmap::from_rgba(LIVE_PREVIEW_WIDTH, LIVE_PREVIEW_HEIGHT, rgba)?;
        self.last_preview_sig = Some(sig);
        Some(FloatLivePreview::Image(bmp))
    }

    pub fn chrome_tab_id(&self) -> Option<u32> {
        self.capture.chrome_tab_id()
    }

    pub fn is_chrome_tab(&self) -> bool {
        self.capture.chrome_tab_id().is_some()
    }

    /// 源窗口最小化后仍需保持出帧的采集源：仅限正在显示且未暂停的 WGC 窗口采集。
    pub fn keep_alive_target(&self) -> Option<KeepAliveTarget> {
        if !self.visible || self.paused || self.is_chrome_tab() {
            return None;
        }
        self.bound_hwnd.map(|hwnd| KeepAliveTarget {
            hwnd,
            send_to_bottom: !self.capture.border_hidden(),
        })
    }

    pub fn update_chrome_title(&mut self, title: &str) {
        if !title.is_empty() {
            self.title = format!("[Chrome] {title}");
        }
    }

    /// 将浮窗客户区坐标逆映射为 Chrome 网页当前流画面内的归一化坐标 `(nx, ny) ∈ [0, 1] × [0, 1]`。
    fn map_client_to_chrome_uv(&self, mx: i32, my: i32) -> Option<(f32, f32)> {
        let (rw, rh) = self.renderer.size();
        let pad = self.content_pad_px();
        let cw = (rw as i32 - pad * 2).max(1) as f32;
        let ch = (rh as i32 - pad * 2).max(1) as f32;
        let lx = ((mx - pad) as f32 / cw).clamp(0.0, 1.0);
        let ly = ((my - pad) as f32 / ch).clamp(0.0, 1.0);
        let nx = self.crop_uv.u0 + lx * (self.crop_uv.u1 - self.crop_uv.u0);
        let ny = self.crop_uv.v0 + ly * (self.crop_uv.v1 - self.crop_uv.v0);
        Some((nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)))
    }

    pub fn dpi_scale(&self) -> f32 {
        dpi_scale_for_hwnd(self.hwnd)
    }

    pub fn content_pad_px(&self) -> i32 {
        shadow_pad_for(self.shadow_enabled, self.dpi_scale())
    }

    pub fn content_screen_rect(&self) -> RectI {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_err() {
            return RectI::new(120, 120, 560, 420);
        }
        let pad = self.content_pad_px();
        RectI::new(rc.left + pad, rc.top + pad, rc.right - pad, rc.bottom - pad)
    }

    /// 导出当前浮窗为可持久化的收藏项 / Workspace 条目。
    pub fn to_saved_item(&self) -> SavedItem {
        let content_rect = self.content_screen_rect();
        let source = if let Some((app_name, app_key)) = &self.app_info {
            let clean_title = strip_float_title_decorations(&self.title, Some(app_name));
            let last_hwnd = self.bound_hwnd.map(|h| h.0 as isize).unwrap_or(0);
            let mut last_pid = 0u32;
            if let Some(bh) = self.bound_hwnd {
                unsafe {
                    GetWindowThreadProcessId(bh, Some(&mut last_pid));
                }
            }
            SavedSource::Window {
                app_name: app_name.clone(),
                app_key: app_key.clone(),
                title_hint: clean_title,
                last_hwnd,
                last_pid,
                follow_app: self.follow_app,
                crop_uv: self.crop_uv,
                show_cursor: self.show_cursor,
            }
        } else {
            let monitor_rect = self
                .bound_monitor
                .and_then(|m| unsafe {
                    let mut info = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    GetMonitorInfoW(m, &mut info).as_bool().then(|| {
                        let r = info.rcMonitor;
                        RectI::new(r.left, r.top, r.right, r.bottom)
                    })
                })
                .unwrap_or_else(|| RectI::new(0, 0, 1920, 1080));
            SavedSource::Monitor {
                monitor_rect,
                crop_uv: self.crop_uv,
                show_cursor: self.show_cursor,
            }
        };

        SavedItem {
            name: self.title.clone(),
            content_rect,
            opacity: self.opacity,
            shadow_enabled: self.shadow_enabled,
            always_on_top: self.always_on_top,
            pin_all_desktops: self.pin_all_desktops,
            source,
        }
    }

    /// 应用已保存的布局、裁剪区、透明度、阴影与置顶属性（内容本体精准落回原位置与尺寸）。
    pub fn apply_saved_item_rc(float_rc: &Rc<RefCell<Self>>, item: &SavedItem) {
        let (hwnd, target_rect) = {
            let mut f = float_rc.borrow_mut();
            match &item.source {
                SavedSource::Window {
                    crop_uv,
                    follow_app,
                    show_cursor,
                    ..
                } => {
                    f.crop_uv = *crop_uv;
                    f.set_follow_app(*follow_app);
                    f.set_cursor_capture(*show_cursor);
                }
                SavedSource::Monitor {
                    crop_uv,
                    show_cursor,
                    ..
                } => {
                    f.crop_uv = *crop_uv;
                    f.set_cursor_capture(*show_cursor);
                }
                SavedSource::Terminal { .. } => {}
            }
            f.opacity = item.opacity.clamp(0.20, 1.0);
            f.shadow_enabled = item.shadow_enabled;
            f.set_always_on_top(item.always_on_top);
            f.set_pin_all_desktops(item.pin_all_desktops);

            let pad = shadow_pad_for(f.shadow_enabled, f.dpi_scale());
            let r = item.content_rect;
            let wr = RectI::new(r.left - pad, r.top - pad, r.right + pad, r.bottom + pad);
            (f.hwnd, wr)
        };

        if !target_rect.is_empty() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    target_rect.left,
                    target_rect.top,
                    target_rect.width().max(32),
                    target_rect.height().max(32),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        Self::ensure_renderer_synced_rc(float_rc);
    }

    pub fn aspect_ratio(&self) -> f32 {
        self.crop_uv.aspect_ratio(self.tex_size.0, self.tex_size.1)
    }

    pub fn set_visible(&mut self, show: bool) {
        if !show {
            self.finish_pending_input_restore(false);
        }
        self.visible = show;
        unsafe {
            let _ = ShowWindow(self.hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        if show {
            self.render_now();
        }
    }

    /// 切换是否对系统截屏 / 录屏 / 远控隐藏本浮窗（`WDA_EXCLUDEFROMCAPTURE` vs `WDA_NONE`）。
    pub fn set_exclude_from_capture(&self, exclude: bool) {
        let affinity = if exclude {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        unsafe {
            let _ = SetWindowDisplayAffinity(self.hwnd, affinity);
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if paused {
            self.finish_pending_input_restore(false);
        }
        self.paused = paused;
        self.capture.set_paused(paused);
        self.render_now();
    }

    pub fn effective_opacity(&self) -> f32 {
        if self.edit_opacity_boost && (self.interact_enabled || self.cropping_mode) {
            1.0
        } else {
            self.opacity
        }
    }

    pub fn set_opacity(&mut self, opacity: f32) {
        self.edit_opacity_boost = false;
        self.opacity = opacity.clamp(0.20, 1.0);
        self.render_now();
    }

    /// 切换背景阴影：先释放 `RefMut` 再外扩/内缩窗口，确保同步 `WM_SIZE` 能正常调整交换链，且内容画面位置尺寸纹丝不动。
    pub fn set_shadow_enabled_rc(float_rc: &Rc<RefCell<Self>>, enabled: bool) {
        let change = {
            let mut f = float_rc.borrow_mut();
            if f.shadow_enabled == enabled {
                None
            } else {
                let dpi = f.dpi_scale();
                let old_pad = shadow_pad_for(f.shadow_enabled, dpi);
                f.shadow_enabled = enabled;
                let new_pad = shadow_pad_for(enabled, dpi);
                Some((old_pad, new_pad, f.hwnd))
            }
        };
        if let Some((old_pad, new_pad, hwnd)) = change {
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
                let delta = new_pad - old_pad;
                let nl = rc.left - delta;
                let nt = rc.top - delta;
                let nw = ((rc.right - rc.left) + delta * 2).max(48 + new_pad * 2);
                let nh = ((rc.bottom - rc.top) + delta * 2).max(48 + new_pad * 2);
                unsafe {
                    let _ = SetWindowPos(hwnd, None, nl, nt, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            Self::ensure_renderer_synced_rc(float_rc);
        }
    }

    pub fn set_follow_app(&mut self, enabled: bool) {
        if self.app_info.is_none() {
            return;
        }
        self.follow_app = enabled;
        unsafe {
            if enabled {
                let _ = SetTimer(Some(self.hwnd), TIMER_FOLLOW_APP, FOLLOW_APP_INTERVAL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_FOLLOW_APP);
            }
        }
    }

    /// 检查所属程序是否切换到了新的活跃窗口；若是，则无缝热重建 WGC 采集管线。
    fn poll_follow_app(&mut self) -> bool {
        if !self.follow_app || self.paused {
            return false;
        }
        let Some((app_name, app_key)) = self.app_info.clone() else {
            return false;
        };
        let cur = self.bound_hwnd.unwrap_or_default();
        let Some(best) = find_best_window_for_app(&app_key, cur) else {
            return false;
        };
        if best.hwnd == cur {
            return false;
        }
        self.switch_to_window(best.hwnd, format!("[{app_name}] {}", best.title))
    }

    fn switch_to_window(&mut self, new_hwnd: HWND, new_title: String) -> bool {
        self.finish_pending_input_restore(false);
        match WgcCapture::start(
            &self.gfx,
            CaptureTarget::Window(new_hwnd),
            self.hwnd,
            self.show_cursor,
        ) {
            Ok(new_cap) => {
                new_cap.set_paused(self.paused);
                self.tex_size = new_cap.initial_size();
                self.capture = FloatCapture::Wgc(new_cap);
                self.bound_hwnd = Some(new_hwnd);
                self.last_forward_child = None;
                self.title = new_title;
                self.crop_uv = CropUv::FULL;
                if self.interact_enabled {
                    self.sync_interact_focus_and_style();
                }
                self.render_now();
                true
            }
            Err(_) => false,
        }
    }

    pub fn effective_interact_mode(&self) -> InputForwardMode {
        if self.is_chrome_tab() {
            InputForwardMode::BackgroundPostMessage
        } else if self.bound_hwnd.is_none() {
            InputForwardMode::ForegroundSendInput
        } else {
            self.interact_mode
        }
    }

    /// 按当前交互态与交互模式同步浮窗 `WS_EX_NOACTIVATE` 与 Caret：
    /// 绝不主动把源窗口拉到前台或重排其他窗口 Z 序，杜绝挡屏与闪烁。
    fn sync_interact_focus_and_style(&mut self) {
        let mode = self.effective_interact_mode();
        let enable_float_focus = self.interact_enabled || self.cropping_mode;
        let show_ime_caret =
            self.interact_enabled && !self.cropping_mode && mode == InputForwardMode::BackgroundPostMessage;

        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let no_act = WS_EX_NOACTIVATE.0 as isize;
            let new_ex = if enable_float_focus {
                ex & !no_act
            } else {
                ex | no_act
            };
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            if show_ime_caret {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
                let caret_h = (18.0 * self.dpi_scale()).round().max(14.0) as i32;
                let _ = CreateCaret(self.hwnd, None, 1, caret_h);
            } else if self.cropping_mode {
                let _ = DestroyCaret();
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            } else {
                let _ = DestroyCaret();
            }
        }
        if show_ime_caret {
            self.sync_ime_position();
        }
    }

    /// 安排 `SendInput` 异步派发完成后的延迟收尾（撤销浮窗临时穿透、恢复停放源窗口隐身穿透并视情况归还焦点）。
    fn schedule_input_restore(&mut self, hint: ForwardRestoreHint, refocus_float: bool) {
        if let Some(orig_ex) = hint.float_bypass_orig_ex {
            if self.pending_bypass_ex_style.is_none() {
                self.pending_bypass_ex_style = Some(orig_ex);
            }
        }
        if let Some(ghost) = hint.ghost_target {
            if let Some(prev) = self.pending_ghost_target {
                if prev != ghost {
                    source_park::end_ghost_interact(prev);
                }
            }
            self.pending_ghost_target = Some(ghost);
            self.pending_refocus_float |= refocus_float;
        }
        if self.pending_bypass_ex_style.is_some() || self.pending_ghost_target.is_some() {
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    TIMER_INPUT_RESTORE,
                    INPUT_RESTORE_DELAY_MS,
                    None,
                );
            }
        }
    }

    /// 立即收尾待恢复的临时穿透与停放隐身交互状态；`allow_refocus` 为真且前台仍停留在隐身源窗口时把焦点还给浮窗。
    fn finish_pending_input_restore(&mut self, allow_refocus: bool) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_INPUT_RESTORE);
        }
        if let Some(orig_ex) = self.pending_bypass_ex_style.take() {
            if !self.click_through {
                restore_float_bypass(self.hwnd, orig_ex);
            }
        }
        let refocus = allow_refocus && std::mem::take(&mut self.pending_refocus_float);
        if let Some(ghost) = self.pending_ghost_target.take() {
            source_park::end_ghost_interact(ghost);
            if refocus && self.interact_enabled && self.visible && !self.click_through {
                let fg = unsafe { GetForegroundWindow() };
                let fg_is_ghost = fg == ghost
                    || (!fg.0.is_null() && unsafe { GetAncestor(fg, GA_ROOT) } == ghost);
                if fg_is_ghost {
                    unsafe {
                        let _ = SetForegroundWindow(self.hwnd);
                        let _ = SetFocus(Some(self.hwnd));
                    }
                    self.sync_ime_position();
                }
            }
        }
    }

    pub fn set_interact_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.finish_pending_input_restore(false);
        }
        if enabled && self.click_through {
            self.set_click_through(false);
        }
        self.interact_enabled = enabled;
        if enabled {
            self.edit_opacity_boost = true;
        } else if !self.cropping_mode {
            self.edit_opacity_boost = false;
        }
        self.forward_dragging = false;
        self.fg_down_client = None;
        self.fg_down_screen = None;
        self.fg_suppress_next_lbtn_up = false;
        self.chrome_drag_start = None;
        self.chrome_pending_surrogate = None;
        self.chrome_suppress_ctrl_c_char = false;

        self.sync_interact_focus_and_style();
        self.render_now();
    }

    pub fn set_interact_mode(&mut self, mode: InputForwardMode) {
        self.interact_mode = mode;
        self.forward_dragging = false;
        self.fg_down_client = None;
        self.fg_down_screen = None;
        self.fg_suppress_next_lbtn_up = false;
        if mode == InputForwardMode::ForegroundSendInput {
            self.last_forward_child = None;
        }
        if self.interact_enabled {
            self.sync_interact_focus_and_style();
        }
    }

    fn source_screen_rect(&self) -> Option<RectI> {
        if let Some(target_hwnd) = self.bound_hwnd {
            let (wr, dwm) = query_window_rect_pair(target_hwnd);
            let r = resolve_wgc_window_screen_rect(wr, dwm, self.tex_size);
            (!r.is_empty()).then_some(r)
        } else if let Some(mon) = self.bound_monitor {
            unsafe {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                GetMonitorInfoW(mon, &mut info).as_bool().then(|| {
                    let r = info.rcMonitor;
                    RectI::new(r.left, r.top, r.right, r.bottom)
                })
            }
        } else {
            None
        }
    }

    fn map_client_to_source_screen(&self, mx: i32, my: i32) -> Option<(i32, i32)> {
        let source_rect = self.source_screen_rect()?;
        let (rw, rh) = self.renderer.size();
        let pad = self.content_pad_px();
        map_float_client_to_source_screen(mx, my, rw, rh, pad, self.crop_uv, source_rect)
    }

    /// 同步中文 IME 组合窗 / 候选窗 / Win32 Caret 到用户最近点击的交互位置附近，防止输入法飞到角落。
    fn sync_ime_position(&self) {
        let (rw, rh) = self.renderer.size();
        let pad = self.content_pad_px();
        let dpi = self.dpi_scale();
        let lh = (18.0 * dpi).round().max(14.0) as i32;
        let min_x = pad + 8;
        let min_y = pad + 8;
        let max_x = ((rw as i32) - pad - 16).max(min_x);
        let max_y = ((rh as i32) - pad - lh - 4).max(min_y);
        let cx = self.last_interact_px.0.clamp(min_x, max_x);
        let cy = self.last_interact_px.1.clamp(min_y, max_y);

        unsafe {
            let _ = SetCaretPos(cx, cy);
            let himc = ImmGetContext(self.hwnd);
            if !himc.is_invalid() {
                let comp = COMPOSITIONFORM {
                    dwStyle: CFS_FORCE_POSITION,
                    ptCurrentPos: POINT { x: cx, y: cy },
                    rcArea: RECT::default(),
                };
                let _ = ImmSetCompositionWindow(himc, &comp);

                let cand = CANDIDATEFORM {
                    dwIndex: 0,
                    dwStyle: CFS_EXCLUDE,
                    ptCurrentPos: POINT { x: cx, y: cy + lh },
                    rcArea: RECT {
                        left: cx,
                        top: cy,
                        right: cx + 10,
                        bottom: cy + lh,
                    },
                };
                let _ = ImmSetCandidateWindow(himc, &cand);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
    }

    pub fn set_click_through(&mut self, enabled: bool) {
        if enabled {
            self.finish_pending_input_restore(false);
        }
        self.click_through = enabled;
        if enabled {
            if self.interact_enabled {
                self.set_interact_enabled(false);
            }
            self.hovered = false;
            self.hovered_edge = [0.0; 4];
            self.hud_hovered = None;
            self.cropping_mode = false;
            self.edit_opacity_boost = false;
            self.crop_anchor = None;
            self.crop_drag_rect = None;
        }
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let mask = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
            let mut new_ex = if enabled { ex | mask } else { ex & !mask };
            if enabled {
                new_ex |= WS_EX_NOACTIVATE.0 as isize;
            }
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        self.render_now();
    }

    pub fn set_always_on_top(&mut self, topmost: bool) {
        self.always_on_top = topmost;
        let insert_after = if topmost {
            windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST
        } else {
            windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_pin_all_desktops(&mut self, pin: bool) {
        self.pin_all_desktops = pin;
        VirtualDesktopHelper::apply_pin_all_desktops(self.hwnd, pin, self.visible);
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        self.show_cursor = enabled;
        self.capture.set_cursor_capture(enabled);
    }

    pub fn start_crop_mode(&mut self) {
        if self.click_through {
            self.set_click_through(false);
        }
        self.cropping_mode = true;
        self.edit_opacity_boost = true;
        self.hovered_edge = [0.0; 4];
        self.crop_anchor = None;
        self.crop_drag_rect = None;
        self.sync_interact_focus_and_style();
        self.render_now();
    }

    fn finish_crop_mode(&mut self) {
        self.cropping_mode = false;
        if !self.interact_enabled {
            self.edit_opacity_boost = false;
        }
        self.crop_anchor = None;
        self.crop_drag_rect = None;
        self.sync_interact_focus_and_style();
    }

    /// 重置裁剪区域并等比同步窗口尺寸（先释放 `RefCell` 再调 `SetWindowPos`，避免同步 `WM_SIZE` 重入跳过 SwapChain 缩放）。
    pub fn reset_crop_rc(float_rc: &Rc<RefCell<Self>>) {
        {
            let mut f = float_rc.borrow_mut();
            f.crop_uv = CropUv::FULL;
            f.finish_crop_mode();
            f.render_now();
        }
        Self::sync_window_to_aspect_rc(float_rc);
    }

    pub fn stop_chrome_now(&self) {
        self.capture.stop_chrome_now();
    }

    pub fn close(&self) {
        unsafe {
            let _ = PostMessageW(
                Some(self.hwnd),
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// 兜底核对 DirectComposition SwapChain 尺寸与实际 Win32 客户区一致，彻底杜绝下边栏/内容被旧缓冲裁切。
    fn ensure_renderer_synced_rc(float_rc: &Rc<RefCell<Self>>) {
        let Ok(mut f) = float_rc.try_borrow_mut() else {
            return;
        };
        let mut client = RECT::default();
        if unsafe { GetClientRect(f.hwnd, &mut client) }.is_ok() {
            let cw = (client.right - client.left).max(1) as u32;
            let ch = (client.bottom - client.top).max(1) as u32;
            if f.renderer.size() != (cw, ch) {
                let gfx = Rc::clone(&f.gfx);
                let _ = f.renderer.resize(&gfx, cw, ch);
            }
        }
        f.render_now();
    }

    /// 按当前真实内容宽高比等比同步窗口尺寸（先释放借用再 `SetWindowPos`，确保 `WM_SIZE` 顺利重设交换链）。
    pub fn sync_window_to_aspect_rc(float_rc: &Rc<RefCell<Self>>) {
        let (hwnd, pad, aspect) = {
            let f = float_rc.borrow();
            (f.hwnd, f.content_pad_px(), f.aspect_ratio())
        };
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
            return;
        }
        let work = work_area_for_window(hwnd);
        let min_short = MIN_CONTENT_SHORT_EDGE * dpi_scale_for_hwnd(hwnd);
        let cur_cw = ((rc.right - rc.left - pad * 2) as f32).max(min_short);
        let max_w = ((work.width() - pad * 2) as f32 * 0.90).max(240.0);
        let max_h = ((work.height() - pad * 2) as f32 * 0.90).max(180.0);
        let (content_w, content_h) =
            fit_content_size_with_aspect(cur_cw, aspect, min_short, max_w, max_h);

        let new_w = content_w + pad * 2;
        let new_h = content_h + pad * 2;
        let max_left = (work.right - new_w).max(work.left);
        let max_top = (work.bottom - new_h).max(work.top);
        let left = rc.left.clamp(work.left, max_left);
        let top = rc.top.clamp(work.top, max_top);

        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                left,
                top,
                new_w,
                new_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        Self::ensure_renderer_synced_rc(float_rc);
    }

    /// 按当前内容比例把浮窗内容区放到屏幕矩形 `content` 上（以其宽度为准、等比求高，限制在工作区内）。
    fn fit_window_to_content_rect_rc(float_rc: &Rc<RefCell<Self>>, content: RectI) {
        let (hwnd, pad, aspect) = {
            let f = float_rc.borrow();
            (f.hwnd, f.content_pad_px(), f.aspect_ratio())
        };
        let work = work_area_for_window(hwnd);
        let min_short = MIN_CONTENT_SHORT_EDGE * dpi_scale_for_hwnd(hwnd);
        let max_w = ((work.width() - pad * 2) as f32 * 0.90).max(240.0);
        let max_h = ((work.height() - pad * 2) as f32 * 0.90).max(180.0);
        let (cw, ch) = fit_content_size_with_aspect(
            content.width().max(1) as f32,
            aspect,
            min_short,
            max_w,
            max_h,
        );
        let new_w = cw + pad * 2;
        let new_h = ch + pad * 2;
        let max_left = (work.right - new_w).max(work.left);
        let max_top = (work.bottom - new_h).max(work.top);
        let left = (content.left - pad).clamp(work.left, max_left);
        let top = (content.top - pad).clamp(work.top, max_top);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                left,
                top,
                new_w,
                new_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        Self::ensure_renderer_synced_rc(float_rc);
    }

    fn scale_by_wheel_rc(float_rc: &Rc<RefCell<Self>>, delta: i16) {
        let (hwnd, pad, aspect) = {
            let f = float_rc.borrow();
            (f.hwnd, f.content_pad_px(), f.aspect_ratio())
        };
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
            return;
        }
        let work = work_area_for_window(hwnd);
        let pad_f = pad as f32;
        let min_short = MIN_CONTENT_SHORT_EDGE * dpi_scale_for_hwnd(hwnd);
        let cur_cw = ((rc.right - rc.left) as f32 - pad_f * 2.0).max(1.0);
        let cur_ch = ((rc.bottom - rc.top) as f32 - pad_f * 2.0).max(1.0);
        let cx = (rc.left + rc.right) as f32 * 0.5;
        let cy = (rc.top + rc.bottom) as f32 * 0.5;

        let factor = if delta > 0 { 1.08 } else { 1.0 / 1.08 };
        let max_w = ((work.width() - pad * 2) as f32 * 0.90).max(320.0);
        let max_h = ((work.height() - pad * 2) as f32 * 0.90).max(240.0);
        let (new_cw, new_ch) =
            fit_content_size_with_aspect(cur_cw * factor, aspect, min_short, max_w, max_h);

        if ((new_cw as f32) - cur_cw).abs() < 1.0 && ((new_ch as f32) - cur_ch).abs() < 1.0 {
            return;
        }
        let new_w = new_cw + pad * 2;
        let new_h = new_ch + pad * 2;
        let left = (cx - new_w as f32 * 0.5).round() as i32;
        let top = (cy - new_h as f32 * 0.5).round() as i32;
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                left,
                top,
                new_w,
                new_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        Self::ensure_renderer_synced_rc(float_rc);
    }

    pub fn render_now(&self) {
        if !self.visible {
            return;
        }
        let frame = self.capture.latest_srv();
        let srv_ref = frame.as_ref().map(|(srv, _, _)| srv);
        let dpi_scale = self.dpi_scale();
        let content_pad = self.content_pad_px() as f32;

        let params = RenderParams {
            crop_uv: self.crop_uv,
            opacity: self.effective_opacity(),
            interact_enabled: self.interact_enabled,
            paused: self.paused,
            click_through: self.click_through,
            hovered: self.hovered,
            shadow_enabled: self.shadow_enabled,
            content_pad,
            edge_highlight: if self.click_through || self.cropping_mode {
                [0.0; 4]
            } else {
                self.hovered_edge
            },
            dpi_scale,
        };
        let hud = HudState {
            visible: self.hovered && !self.click_through,
            hovered: self.hud_hovered,
            interact_enabled: self.interact_enabled,
            paused: self.paused,
            click_through: self.click_through,
            is_cropped: !self.crop_uv.is_full(),
            cropping_mode: self.cropping_mode,
            crop_drag_rect: self.crop_drag_rect,
            content_pad,
            dpi_scale,
        };
        let _ = self.renderer.render(&self.gfx, srv_ref, &params, &hud);
    }

    fn on_frame_ready(&mut self) -> bool {
        let mut aspect_changed = false;
        if let Some((_, w, h)) = self.capture.latest_srv() {
            if w > 0 && h > 0 && self.tex_size != (w, h) {
                if self.tex_size.0 > 0 && self.tex_size.1 > 0 {
                    let old_ar = self.crop_uv.aspect_ratio(self.tex_size.0, self.tex_size.1);
                    let new_ar = self.crop_uv.aspect_ratio(w, h);
                    if (old_ar - new_ar).abs() / old_ar.max(0.1) > 0.03 {
                        aspect_changed = true;
                    }
                }
                self.tex_size = (w, h);
            }
        }
        self.render_now();
        aspect_changed
    }

    fn clear_hover_if_cursor_outside(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_err() {
            return;
        }
        let pad = self.content_pad_px();
        let outer_slop = (4.0 * self.dpi_scale()).round() as i32;
        let left = rc.left + pad - outer_slop;
        let top = rc.top + pad - outer_slop;
        let right = rc.right - pad + outer_slop;
        let bottom = rc.bottom - pad + outer_slop;

        let inside = pt.x >= left && pt.x < right && pt.y >= top && pt.y < bottom;
        if !inside {
            let changed =
                self.hovered || self.hud_hovered.is_some() || self.hovered_edge != [0.0; 4];
            self.hovered = false;
            self.hud_hovered = None;
            self.hovered_edge = [0.0; 4];
            if changed {
                self.render_now();
            }
        }
    }

    fn show_context_menu(float_rc: &Rc<RefCell<Self>>) {
        let (
            hwnd,
            chrome_tab_id,
            interact_enabled,
            interact_mode,
            has_window_target,
            paused,
            click_through,
            is_cropped,
            opacity,
            shadow_enabled,
            has_app,
            follow_app,
            app_name,
            topmost,
            pin_desktops,
            show_cursor,
        ) = {
            let f = float_rc.borrow();
            (
                f.hwnd,
                f.chrome_tab_id(),
                f.interact_enabled,
                f.effective_interact_mode(),
                f.bound_hwnd.is_some(),
                f.paused,
                f.click_through,
                !f.crop_uv.is_full(),
                f.opacity,
                f.shadow_enabled,
                f.app_info.is_some(),
                f.follow_app,
                f.app_info
                    .as_ref()
                    .map(|(n, _)| n.clone())
                    .unwrap_or_default(),
                f.always_on_top,
                f.pin_all_desktops,
                f.show_cursor,
            )
        };

        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let Ok(opacity_menu) = CreatePopupMenu() else {
                let _ = DestroyMenu(menu);
                return;
            };

            let pct = (opacity * 100.0).round() as i32;
            let op_items = [
                (CMD_OPACITY_100, w!("100%（不透明）"), (pct - 100).abs() <= 4),
                (CMD_OPACITY_85, w!("85%"), (pct - 85).abs() <= 4),
                (CMD_OPACITY_70, w!("70%"), (pct - 70).abs() <= 4),
                (CMD_OPACITY_50, w!("50%"), (pct - 50).abs() <= 4),
                (CMD_OPACITY_30, w!("30%"), (pct - 30).abs() <= 4),
            ];
            for (id, label, checked) in op_items {
                let flags = MF_STRING | if checked { MF_CHECKED } else { Default::default() };
                let _ = AppendMenuW(opacity_menu, flags, id as usize, label);
            }

            let _ = AppendMenuW(
                menu,
                MF_STRING | if interact_enabled { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_INTERACT as usize,
                if chrome_tab_id.is_some() {
                    w!("网页后台交互（双击进入 / 滚动·点选·划选复制）")
                } else {
                    w!("反向键鼠交互（双击进入 / Alt+拖移窗）")
                },
            );
            if chrome_tab_id.is_some() {
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_CHROME_COPY_SEL as usize,
                    w!("复制网页选中文本（Ctrl+C）"),
                );
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_CHROME_RESELECT as usize,
                    w!("✂️ 在原网页中重新框选局部区域"),
                );
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_CHROME_FOCUS_TAB as usize,
                    w!("🌐 跳回此 Chrome 标签页"),
                );
            } else if let Ok(mode_menu) = CreatePopupMenu() {
                let win_mode_flags = |target_mode: InputForwardMode| {
                    MF_STRING
                        | if !has_window_target {
                            MF_GRAYED
                        } else if interact_mode == target_mode {
                            MF_CHECKED
                        } else {
                            Default::default()
                        }
                };
                let fg_flags = MF_STRING
                    | if interact_mode == InputForwardMode::ForegroundSendInput {
                        MF_CHECKED
                    } else {
                        Default::default()
                    };
                let _ = AppendMenuW(
                    mode_menu,
                    win_mode_flags(InputForwardMode::BackgroundPostMessage),
                    CMD_MODE_BACKGROUND as usize,
                    w!("后台静默（PostMessage，不抢焦点）"),
                );
                let _ = AppendMenuW(
                    mode_menu,
                    fg_flags,
                    CMD_MODE_FOREGROUND as usize,
                    w!("前台兼容（SendInput，支持 Chrome / Electron）"),
                );
                let _ = AppendMenuW(menu, MF_POPUP, mode_menu.0 as usize, w!("交互转发模式"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let _ = AppendMenuW(
                menu,
                MF_STRING | if paused { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_PAUSE as usize,
                if paused { w!("恢复实时画面") } else { w!("暂停画面") },
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if click_through { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_CLICK_THROUGH as usize,
                w!("点击穿透（Ctrl+Alt+T 可解除）"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_START_CROP as usize, w!("框选裁剪局部区域"));
            let _ = AppendMenuW(
                menu,
                MF_STRING | if !is_cropped { MF_GRAYED } else { Default::default() },
                CMD_RESET_CROP as usize,
                w!("重置裁剪为完整画面"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_POPUP, opacity_menu.0 as usize, w!("不透明度"));
            let _ = AppendMenuW(
                menu,
                MF_STRING | if shadow_enabled { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_SHADOW as usize,
                w!("显示背景阴影"),
            );
            if has_app {
                let label = format!("按程序跟随「{app_name}」活跃窗口");
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING | if follow_app { MF_CHECKED } else { Default::default() },
                    CMD_TOGGLE_FOLLOW_APP as usize,
                    PCWSTR(wide.as_ptr()),
                );
            }
            let _ = AppendMenuW(
                menu,
                MF_STRING | if topmost { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_TOPMOST as usize,
                w!("始终置顶"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if pin_desktops { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_PIN_DESKTOPS as usize,
                w!("跨虚拟桌面显示"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if show_cursor { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_CURSOR as usize,
                if chrome_tab_id.is_some() {
                    w!("采集鼠标光标（关闭时裁剪区内隐身）")
                } else {
                    w!("采集鼠标光标")
                },
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_RESET_ASPECT_SIZE as usize,
                w!("按原比例对齐窗口"),
            );
            if chrome_tab_id.is_none() {
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_BOOKMARK as usize,
                    w!("⭐ 收藏此浮窗（记住位置与裁剪）"),
                );
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_CLOSE as usize, w!("关闭浮窗"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let selected = TrackPopupMenuEx(
                menu,
                (TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
                pt.x,
                pt.y,
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            selected.0 as u32
        };

        if cmd == 0 {
            return;
        }
        match cmd {
            CMD_TOGGLE_INTERACT => {
                let mut f = float_rc.borrow_mut();
                let next = !f.interact_enabled;
                f.set_interact_enabled(next);
            }
            CMD_MODE_BACKGROUND => {
                float_rc
                    .borrow_mut()
                    .set_interact_mode(InputForwardMode::BackgroundPostMessage);
            }
            CMD_MODE_FOREGROUND => {
                float_rc
                    .borrow_mut()
                    .set_interact_mode(InputForwardMode::ForegroundSendInput);
            }
            CMD_CHROME_FOCUS_TAB => {
                if let Some(tab_id) = chrome_tab_id {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::FocusTab { tab_id });
                }
            }
            CMD_CHROME_RESELECT => {
                if let Some(tab_id) = chrome_tab_id {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::ReselectTab { tab_id });
                }
            }
            CMD_CHROME_COPY_SEL => {
                if let Some(tab_id) = chrome_tab_id {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Copy { tab_id });
                }
            }
            CMD_TOGGLE_PAUSE => {
                let mut f = float_rc.borrow_mut();
                let next = !f.paused;
                f.set_paused(next);
            }
            CMD_TOGGLE_CLICK_THROUGH => {
                let mut f = float_rc.borrow_mut();
                let next = !f.click_through;
                f.set_click_through(next);
            }
            CMD_START_CROP => {
                float_rc.borrow_mut().start_crop_mode();
            }
            CMD_RESET_CROP => {
                Self::reset_crop_rc(float_rc);
            }
            CMD_TOGGLE_SHADOW => {
                let next = !float_rc.borrow().shadow_enabled;
                Self::set_shadow_enabled_rc(float_rc, next);
            }
            CMD_TOGGLE_FOLLOW_APP => {
                let mut f = float_rc.borrow_mut();
                let next = !f.follow_app;
                f.set_follow_app(next);
            }
            CMD_TOGGLE_TOPMOST => {
                let mut f = float_rc.borrow_mut();
                let next = !f.always_on_top;
                f.set_always_on_top(next);
            }
            CMD_TOGGLE_PIN_DESKTOPS => {
                let mut f = float_rc.borrow_mut();
                let next = !f.pin_all_desktops;
                f.set_pin_all_desktops(next);
            }
            CMD_TOGGLE_CURSOR => {
                let mut f = float_rc.borrow_mut();
                let next = !f.show_cursor;
                f.set_cursor_capture(next);
            }
            CMD_RESET_ASPECT_SIZE => {
                Self::sync_window_to_aspect_rc(float_rc);
            }
            CMD_BOOKMARK => {
                let (host, id) = {
                    let f = float_rc.borrow();
                    (f.host_hwnd, f.id)
                };
                unsafe {
                    let _ = PostMessageW(Some(host), WM_APP_BOOKMARK_REQUEST, WPARAM(id), LPARAM(0));
                }
            }
            CMD_OPACITY_100 => float_rc.borrow_mut().set_opacity(1.0),
            CMD_OPACITY_85 => float_rc.borrow_mut().set_opacity(0.85),
            CMD_OPACITY_70 => float_rc.borrow_mut().set_opacity(0.70),
            CMD_OPACITY_50 => float_rc.borrow_mut().set_opacity(0.50),
            CMD_OPACITY_30 => float_rc.borrow_mut().set_opacity(0.30),
            CMD_CLOSE => unsafe {
                let _ = DestroyWindow(hwnd);
            },
            _ => {}
        }
    }
}

fn query_window_rect_pair(hwnd: HWND) -> (RectI, RectI) {
    let mut wr = RECT::default();
    let has_wr = unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok();
    let mut dr = RECT::default();
    let has_dr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut dr as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();

    let win_r = if has_wr {
        RectI::new(wr.left, wr.top, wr.right, wr.bottom)
    } else {
        RectI::default()
    };
    let dwm_r = if has_dr {
        RectI::new(dr.left, dr.top, dr.right, dr.bottom)
    } else {
        win_r
    };
    (win_r, dwm_r)
}

fn dpi_scale_for_hwnd(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn shadow_pad_for(shadow_enabled: bool, dpi_scale: f32) -> i32 {
    if shadow_enabled {
        (SHADOW_PAD_BASE * dpi_scale.clamp(0.75, 3.0)).round() as i32
    } else {
        0
    }
}

fn edge_highlight_from_ht(ht: usize) -> [f32; 4] {
    match ht as u32 {
        HTLEFT => [1.0, 0.0, 0.0, 0.0],
        HTRIGHT => [0.0, 1.0, 0.0, 0.0],
        HTTOP => [0.0, 0.0, 1.0, 0.0],
        HTBOTTOM => [0.0, 0.0, 0.0, 1.0],
        HTTOPLEFT => [1.0, 0.0, 1.0, 0.0],
        HTTOPRIGHT => [0.0, 1.0, 1.0, 0.0],
        HTBOTTOMLEFT => [1.0, 0.0, 0.0, 1.0],
        HTBOTTOMRIGHT => [0.0, 1.0, 0.0, 1.0],
        _ => [0.0; 4],
    }
}

fn register_float_class() -> Result<()> {
    let mut reg_res: Result<()> = Ok(());
    REGISTER_ONCE.call_once(|| {
        reg_res = (|| -> Result<()> {
            let hinstance = unsafe { GetModuleHandleW(None)? };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(float_wnd_proc),
                hInstance: hinstance.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
                lpszClassName: FLOAT_CLASS_NAME,
                ..Default::default()
            };
            if unsafe { RegisterClassExW(&wc) } == 0 {
                return Err(Error::from_thread());
            }
            Ok(())
        })();
    });
    reg_res
}

fn work_area_for_window(hwnd: HWND) -> RectI {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            let w = info.rcWork;
            return RectI::new(w.left, w.top, w.right, w.bottom);
        }
    }
    RectI::new(0, 0, 1920, 1040)
}

fn borrow_float_rc(hwnd: HWND) -> Option<Rc<RefCell<FloatWindow>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<FloatWindow>;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

fn loword_i32(v: usize) -> i32 {
    (v & 0xFFFF) as i16 as i32
}

fn hiword_i32(v: usize) -> i32 {
    ((v >> 16) & 0xFFFF) as i16 as i32
}

/// 安全执行一次反向鼠标转发：在持有 `in_forwarding` 标记的同时释放 `RefCell` 借用，杜绝重入冲突。
fn dispatch_mouse_forward(
    float_rc: &Rc<RefCell<FloatWindow>>,
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    event: ForwardMouseKind,
    dragging: bool,
) {
    let ctx = {
        let Ok(mut f) = float_rc.try_borrow_mut() else {
            return;
        };
        if f.in_forwarding {
            return;
        }
        f.in_forwarding = true;
        (
            f.effective_interact_mode(),
            f.bound_hwnd,
            f.pending_bypass_ex_style.is_some(),
        )
    };
    let (leaf, hint) =
        forward_mouse_event(ctx.0, hwnd, ctx.1, screen_x, screen_y, event, dragging, ctx.2);
    if let Ok(mut f) = float_rc.try_borrow_mut() {
        f.in_forwarding = false;
        if ctx.0 == InputForwardMode::BackgroundPostMessage && leaf.is_some() {
            f.last_forward_child = leaf;
        }
        if hint.needs_restore() {
            f.schedule_input_restore(hint, true);
        }
    }
}

unsafe extern "system" fn float_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 系统默认最小跟踪尺寸（约 136×39 px）会在拖拽缩放与 SetWindowPos 时把小裁剪浮窗强行撑大；
    // 尺寸下限统一由 WM_SIZING / fit_content_size_with_aspect 按内容比例把控。
    // 必须在取 GWLP_USERDATA 之前处理：创建期间的首次 SetWindowPos 也会触发本消息。
    if msg == WM_GETMINMAXINFO {
        let info = lparam.0 as *mut MINMAXINFO;
        if !info.is_null() {
            unsafe {
                (*info).ptMinTrackSize.x = 8;
                (*info).ptMinTrackSize.y = 8;
            }
        }
        return LRESULT(0);
    }
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_FOLLOW_APP);
            let _ = KillTimer(Some(hwnd), TIMER_INPUT_RESTORE);
        }
        let ptr =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<FloatWindow>;
        if !ptr.is_null() {
            let rc = unsafe { Rc::from_raw(ptr) };
            let (id, host_hwnd) = {
                let mut f = rc.borrow_mut();
                f.finish_pending_input_restore(false);
                f.capture.stop_chrome_now();
                (f.id, f.host_hwnd)
            };
            drop(rc);
            unsafe {
                let _ = PostMessageW(
                    Some(host_hwnd),
                    WM_APP_FLOAT_DESTROYED,
                    WPARAM(id),
                    LPARAM(0),
                );
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let Some(float_rc) = borrow_float_rc(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_APP_FRAME_READY => {
            let sync_aspect = if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.on_frame_ready()
            } else {
                false
            };
            if sync_aspect {
                FloatWindow::sync_window_to_aspect_rc(&float_rc);
            }
            LRESULT(0)
        }
        WM_APP_CAPTURE_CLOSED => {
            // 若开启按程序跟随，先尝试切换到该程序的其他存活窗口，实在无窗口再销毁浮窗
            let switched = if let Ok(mut f) = float_rc.try_borrow_mut() {
                if f.is_chrome_tab() {
                    f.capture.mark_chrome_closed_by_remote();
                    false
                } else if f.follow_app {
                    f.bound_hwnd = None;
                    f.poll_follow_app()
                } else {
                    false
                }
            } else {
                false
            };
            if switched {
                FloatWindow::sync_window_to_aspect_rc(&float_rc);
            } else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_FOLLOW_APP {
                let switched = if let Ok(mut f) = float_rc.try_borrow_mut() {
                    f.poll_follow_app()
                } else {
                    false
                };
                if switched {
                    FloatWindow::sync_window_to_aspect_rc(&float_rc);
                }
            } else if wparam.0 == TIMER_INPUT_RESTORE {
                if let Ok(mut f) = float_rc.try_borrow_mut() {
                    f.finish_pending_input_restore(true);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if let Ok(f) = float_rc.try_borrow() {
                if f.interact_enabled
                    && f.effective_interact_mode() == InputForwardMode::BackgroundPostMessage
                {
                    let caret_h = (18.0 * f.dpi_scale()).round().max(14.0) as i32;
                    unsafe {
                        let _ = CreateCaret(hwnd, None, 1, caret_h);
                    }
                    f.sync_ime_position();
                }
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            unsafe {
                let _ = DestroyCaret();
            }
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.forward_dragging = false;
                f.fg_down_client = None;
                f.fg_down_screen = None;
                f.fg_suppress_next_lbtn_up = false;
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.forward_dragging = false;
                f.fg_down_client = None;
                f.fg_down_screen = None;
                f.chrome_drag_start = None;
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION => {
            if let Ok(f) = float_rc.try_borrow() {
                if f.interact_enabled {
                    f.sync_ime_position();
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCHITTEST => {
            let screen_x = loword_i32(lparam.0 as usize);
            let screen_y = hiword_i32(lparam.0 as usize);
            let mut pt = POINT {
                x: screen_x,
                y: screen_y,
            };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;

            let (cropping_mode, hovered, pad, dpi_scale) = {
                let f = float_rc.borrow();
                (
                    f.cropping_mode,
                    f.hovered && !f.click_through,
                    f.content_pad_px(),
                    f.dpi_scale(),
                )
            };

            let cl = pad;
            let ct = pad;
            let cr = w - pad;
            let cb = h - pad;
            let outer_slop = (4.0 * dpi_scale).round() as i32;
            let inner_band = (7.0 * dpi_scale).round() as i32;

            // 位于内容外围纯透明阴影区域（超出抓边热区）时不拦截鼠标
            if pt.x < cl - outer_slop
                || pt.x >= cr + outer_slop
                || pt.y < ct - outer_slop
                || pt.y >= cb + outer_slop
            {
                return LRESULT(HTTRANSPARENT as isize);
            }

            if cropping_mode {
                return LRESULT(HTCLIENT as isize);
            }
            if hovered
                && is_point_in_hud_bar(
                    pt.x as f32,
                    pt.y as f32,
                    w as f32,
                    h as f32,
                    pad as f32,
                    dpi_scale,
                )
            {
                return LRESULT(HTCLIENT as isize);
            }

            let on_left = pt.x < cl + inner_band;
            let on_right = pt.x >= cr - inner_band;
            let on_top = pt.y < ct + inner_band;
            let on_bottom = pt.y >= cb - inner_band;

            let hit = match (on_left, on_right, on_top, on_bottom) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => HTCLIENT,
            };
            LRESULT(hit as isize)
        }
        WM_NCMOUSEMOVE => {
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                if !f.tracking_nc_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    f.tracking_nc_mouse = true;
                }
                if !f.click_through && !f.cropping_mode {
                    let next_edge = edge_highlight_from_ht(wparam.0);
                    if !f.hovered || f.hovered_edge != next_edge || f.hud_hovered.is_some() {
                        f.hovered = true;
                        f.hovered_edge = next_edge;
                        f.hud_hovered = None;
                        f.render_now();
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCMOUSELEAVE => {
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.tracking_nc_mouse = false;
                f.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = loword_i32(lparam.0 as usize) as u32;
            if hit == HTCLIENT {
                let cropping = float_rc.borrow().cropping_mode;
                if cropping {
                    if let Ok(cur) = unsafe { LoadCursorW(None, IDC_CROSS) } {
                        unsafe {
                            SetCursor(Some(cur));
                        }
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZING => {
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            if !shift_down {
                if let Some(edge) = ResizeEdge::from_wmsz(wparam.0) {
                    let (aspect, min_edge, pad) = {
                        let f = float_rc.borrow();
                        (
                            f.aspect_ratio(),
                            (MIN_CONTENT_SHORT_EDGE * f.dpi_scale()).round() as i32,
                            f.content_pad_px(),
                        )
                    };
                    let rect_ptr = lparam.0 as *mut RECT;
                    if !rect_ptr.is_null() {
                        unsafe {
                            let cur = *rect_ptr;
                            let adjusted = constrain_aspect_rect_with_pad(
                                RectI::new(cur.left, cur.top, cur.right, cur.bottom),
                                edge,
                                aspect,
                                min_edge,
                                pad,
                            );
                            (*rect_ptr).left = adjusted.left;
                            (*rect_ptr).top = adjusted.top;
                            (*rect_ptr).right = adjusted.right;
                            (*rect_ptr).bottom = adjusted.bottom;
                        }
                    }
                }
            }
            LRESULT(1)
        }
        WM_SIZE => {
            let new_w = loword_i32(lparam.0 as usize).max(1) as u32;
            let new_h = hiword_i32(lparam.0 as usize).max(1) as u32;
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                let gfx = Rc::clone(&f.gfx);
                let _ = f.renderer.resize(&gfx, new_w, new_h);
                f.render_now();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                unsafe {
                    let r = *suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            if let Ok(f) = float_rc.try_borrow() {
                f.render_now();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let mut need_render = false;
            let mut forward_move: Option<(i32, i32, bool)> = None;

            if let Ok(mut f) = float_rc.try_borrow_mut() {
                if !f.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    f.tracking_mouse = true;
                }

                if f.hovered_edge != [0.0; 4] {
                    f.hovered_edge = [0.0; 4];
                    need_render = true;
                }

                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();

                if f.cropping_mode {
                    if let Some((ax, ay)) = f.crop_anchor {
                        let cl = pad;
                        let ct = pad;
                        let cr = (rw as i32 - pad).max(cl + 1);
                        let cb = (rh as i32 - pad).max(ct + 1);
                        let nx = mx.clamp(cl, cr);
                        let ny = my.clamp(ct, cb);
                        f.crop_drag_rect = Some(RectI::from_points(ax, ay, nx, ny));
                        need_render = true;
                    }
                } else if !f.click_through {
                    let dpi = f.dpi_scale();
                    let new_hud = hit_test_hud(
                        mx as f32,
                        my as f32,
                        rw as f32,
                        rh as f32,
                        pad as f32,
                        dpi,
                    );
                    if !f.hovered || f.hud_hovered != new_hud {
                        f.hovered = true;
                        f.hud_hovered = new_hud;
                        need_render = true;
                    }

                    // 后台静默模式下转发悬停与拖拽移动（Chrome 网页浮窗在拖拽超过阈值时发实时划选）
                    if f.interact_enabled && !is_injected_message() {
                        if let Some(tab_id) = f.chrome_tab_id() {
                            if let Some((sx0, sy0)) = f.chrome_drag_start {
                                if (mx - sx0).abs().max((my - sy0).abs()) > 4 {
                                    if let (Some((x0, y0)), Some((x1, y1))) = (
                                        f.map_client_to_chrome_uv(sx0, sy0),
                                        f.map_client_to_chrome_uv(mx, my),
                                    ) {
                                        let _ = f.capture.send_chrome_command(
                                            ChromeTabCommand::DragSelect {
                                                tab_id,
                                                x0,
                                                y0,
                                                x1,
                                                y1,
                                            },
                                        );
                                    }
                                }
                            }
                        } else if f.effective_interact_mode()
                            == InputForwardMode::BackgroundPostMessage
                        {
                            let in_hud = is_point_in_hud_bar(
                                mx as f32,
                                my as f32,
                                rw as f32,
                                rh as f32,
                                pad as f32,
                                dpi,
                            );
                            if f.forward_dragging || !in_hud {
                                if let Some((sx, sy)) = f.map_client_to_source_screen(mx, my) {
                                    forward_move = Some((sx, sy, f.forward_dragging));
                                }
                            }
                        }
                    }
                }

                if need_render {
                    f.render_now();
                }
            }

            if let Some((sx, sy, dragging)) = forward_move {
                dispatch_mouse_forward(
                    &float_rc,
                    hwnd,
                    sx,
                    sy,
                    ForwardMouseKind::Move {
                        buttons_wparam: wparam.0,
                    },
                    dragging,
                );
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut f) = float_rc.try_borrow_mut() {
                f.tracking_mouse = false;
                f.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;

            enum ClickAction {
                StartDragMove,
                ToggleInteract,
                TogglePause,
                ToggleClickThrough,
                EnterOrResetCrop,
                Close,
                StartCropDrag,
                ForwardBgDown(i32, i32, bool),
                StartFgPress,
                StartChromePress,
            }

            let action = {
                let mut f = float_rc.borrow_mut();
                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();
                if f.cropping_mode {
                    let cl = pad;
                    let ct = pad;
                    let cr = (rw as i32 - pad).max(cl + 1);
                    let cb = (rh as i32 - pad).max(ct + 1);
                    let sx = mx.clamp(cl, cr);
                    let sy = my.clamp(ct, cb);
                    f.crop_anchor = Some((sx, sy));
                    f.crop_drag_rect = Some(RectI::new(sx, sy, sx, sy));
                    f.render_now();
                    ClickAction::StartCropDrag
                } else {
                    let dpi = f.dpi_scale();
                    match hit_test_hud(
                        mx as f32,
                        my as f32,
                        rw as f32,
                        rh as f32,
                        pad as f32,
                        dpi,
                    ) {
                        Some(HudButton::Interact) => ClickAction::ToggleInteract,
                        Some(HudButton::Pause) => ClickAction::TogglePause,
                        Some(HudButton::ClickThrough) => ClickAction::ToggleClickThrough,
                        Some(HudButton::Crop) => ClickAction::EnterOrResetCrop,
                        Some(HudButton::Close) => ClickAction::Close,
                        None => {
                            let in_hud = is_point_in_hud_bar(
                                mx as f32,
                                my as f32,
                                rw as f32,
                                rh as f32,
                                pad as f32,
                                dpi,
                            );
                            if f.interact_enabled && !f.click_through && !alt_down && !in_hud {
                                f.last_interact_px = (mx, my);
                                f.fg_suppress_next_lbtn_up = false;
                                if f.is_chrome_tab() {
                                    f.chrome_drag_start = Some((mx, my));
                                    ClickAction::StartChromePress
                                } else if let Some((sx, sy)) = f.map_client_to_source_screen(mx, my) {
                                    match f.effective_interact_mode() {
                                        InputForwardMode::BackgroundPostMessage => {
                                            f.forward_dragging = true;
                                            ClickAction::ForwardBgDown(sx, sy, true)
                                        }
                                        InputForwardMode::ForegroundSendInput => {
                                            f.fg_down_client = Some((mx, my));
                                            f.fg_down_screen = Some((sx, sy));
                                            ClickAction::StartFgPress
                                        }
                                    }
                                } else {
                                    ClickAction::StartDragMove
                                }
                            } else {
                                ClickAction::StartDragMove
                            }
                        }
                    }
                }
            };

            match action {
                ClickAction::StartCropDrag => unsafe {
                    SetCapture(hwnd);
                },
                ClickAction::ToggleInteract => {
                    let mut f = float_rc.borrow_mut();
                    let next = !f.interact_enabled;
                    f.set_interact_enabled(next);
                }
                ClickAction::TogglePause => {
                    let mut f = float_rc.borrow_mut();
                    let next = !f.paused;
                    f.set_paused(next);
                }
                ClickAction::ToggleClickThrough => {
                    let mut f = float_rc.borrow_mut();
                    let next = !f.click_through;
                    f.set_click_through(next);
                }
                ClickAction::EnterOrResetCrop => {
                    float_rc.borrow_mut().start_crop_mode();
                }
                ClickAction::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                ClickAction::ForwardBgDown(sx, sy, focus_float) => {
                    unsafe {
                        if focus_float {
                            let _ = SetForegroundWindow(hwnd);
                            let _ = SetFocus(Some(hwnd));
                        }
                        SetCapture(hwnd);
                    }
                    if focus_float {
                        if let Ok(f) = float_rc.try_borrow() {
                            f.sync_ime_position();
                        }
                    }
                    dispatch_mouse_forward(
                        &float_rc,
                        hwnd,
                        sx,
                        sy,
                        ForwardMouseKind::LeftDown { wparam: wparam.0 },
                        true,
                    );
                }
                ClickAction::StartFgPress => unsafe {
                    SetCapture(hwnd);
                },
                ClickAction::StartChromePress => {
                    unsafe {
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetFocus(Some(hwnd));
                        SetCapture(hwnd);
                    }
                    if let Ok(f) = float_rc.try_borrow() {
                        f.sync_ime_position();
                    }
                }
                ClickAction::StartDragMove => unsafe {
                    let _ = ReleaseCapture();
                    SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        Some(WPARAM(HTCAPTION as usize)),
                        Some(LPARAM(0)),
                    );
                },
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let mut crop_resize_to: Option<RectI> = None;
            let mut forward_up: Option<(i32, i32, ForwardMouseKind)> = None;

            if let Ok(mut f) = float_rc.try_borrow_mut() {
                if f.cropping_mode && f.crop_anchor.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if let Some(sel) = f.crop_drag_rect.take() {
                        let pad = f.content_pad_px();
                        let (rw, rh) = f.renderer.size();
                        let content_box = RectI::new(pad, pad, rw as i32 - pad, rh as i32 - pad);
                        if sel.width() >= 16 && sel.height() >= 16 && !content_box.is_empty() {
                            let sub_uv = CropUv::from_sub_rect(content_box, sel);
                            f.crop_uv = f.crop_uv.compose(sub_uv);
                            // 裁剪 = 剪掉选框外的部分：浮窗收缩到选框本身（保持当前显示比例），
                            // 而不是保持原宽度把小区域放大
                            let mut wr = RECT::default();
                            if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                                let sel_in_content = sel.intersect(content_box);
                                crop_resize_to = Some(RectI::new(
                                    wr.left + sel_in_content.left,
                                    wr.top + sel_in_content.top,
                                    wr.left + sel_in_content.right,
                                    wr.top + sel_in_content.bottom,
                                ));
                            }
                        }
                    }
                    f.finish_crop_mode();
                    f.render_now();
                } else if f.interact_enabled {
                    if let (Some(tab_id), Some((sx0, sy0))) =
                        (f.chrome_tab_id(), f.chrome_drag_start.take())
                    {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        if f.fg_suppress_next_lbtn_up {
                            f.fg_suppress_next_lbtn_up = false;
                        } else if (mx - sx0).abs().max((my - sy0).abs()) > 4 {
                            if let (Some((x0, y0)), Some((x1, y1))) = (
                                f.map_client_to_chrome_uv(sx0, sy0),
                                f.map_client_to_chrome_uv(mx, my),
                            ) {
                                let _ = f.capture.send_chrome_command(ChromeTabCommand::DragSelect {
                                    tab_id,
                                    x0,
                                    y0,
                                    x1,
                                    y1,
                                });
                            }
                        } else if let Some((nx, ny)) = f.map_client_to_chrome_uv(mx, my) {
                            let _ = f.capture.send_chrome_command(ChromeTabCommand::Click {
                                tab_id,
                                nx,
                                ny,
                                button: 0,
                                detail: 1,
                            });
                        }
                    } else if f.fg_suppress_next_lbtn_up {
                        f.fg_suppress_next_lbtn_up = false;
                        f.fg_down_client = None;
                        f.fg_down_screen = None;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    } else if let (Some((dx, dy)), Some((sx0, sy0))) =
                        (f.fg_down_client.take(), f.fg_down_screen.take())
                    {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        if let Some((sx1, sy1)) = f.map_client_to_source_screen(mx, my) {
                            let dist = (mx - dx).abs().max((my - dy).abs());
                            let kind = if dist > 5 {
                                ForwardMouseKind::LeftDrag {
                                    start_x: sx0,
                                    start_y: sy0,
                                }
                            } else {
                                ForwardMouseKind::LeftClick
                            };
                            forward_up = Some((sx1, sy1, kind));
                        }
                    } else if f.forward_dragging {
                        f.forward_dragging = false;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        if let Some((sx, sy)) = f.map_client_to_source_screen(mx, my) {
                            forward_up =
                                Some((sx, sy, ForwardMouseKind::LeftUp { wparam: wparam.0 }));
                        }
                    }
                }
            }

            if let Some((sx, sy, kind)) = forward_up {
                dispatch_mouse_forward(&float_rc, hwnd, sx, sy, kind, false);
            }
            if let Some(content) = crop_resize_to {
                FloatWindow::fit_window_to_content_rect_rc(&float_rc, content);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;

            enum DblAction {
                None,
                EnterInteract,
                ExitInteract,
                ForwardChrome(u32, f32, f32),
                Forward(i32, i32),
            }

            let action = {
                let mut f = float_rc.borrow_mut();
                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();
                let dpi = f.dpi_scale();
                let in_hud = is_point_in_hud_bar(
                    mx as f32,
                    my as f32,
                    rw as f32,
                    rh as f32,
                    pad as f32,
                    dpi,
                );
                let hit_btn = hit_test_hud(
                    mx as f32,
                    my as f32,
                    rw as f32,
                    rh as f32,
                    pad as f32,
                    dpi,
                )
                .is_some();

                if f.cropping_mode || f.click_through || hit_btn {
                    DblAction::None
                } else if !f.interact_enabled {
                    if !alt_down && !in_hud {
                        DblAction::EnterInteract
                    } else {
                        DblAction::None
                    }
                } else if in_hud {
                    DblAction::ExitInteract
                } else if !alt_down {
                    f.last_interact_px = (mx, my);
                    f.fg_down_client = None;
                    f.fg_down_screen = None;
                    f.chrome_drag_start = None;
                    if let Some(tab_id) = f.chrome_tab_id() {
                        f.fg_suppress_next_lbtn_up = true;
                        f.map_client_to_chrome_uv(mx, my)
                            .map(|(nx, ny)| DblAction::ForwardChrome(tab_id, nx, ny))
                            .unwrap_or(DblAction::None)
                    } else {
                        if f.effective_interact_mode() == InputForwardMode::ForegroundSendInput {
                            f.fg_suppress_next_lbtn_up = true;
                        }
                        f.map_client_to_source_screen(mx, my)
                            .map(|(sx, sy)| DblAction::Forward(sx, sy))
                            .unwrap_or(DblAction::None)
                    }
                } else {
                    DblAction::None
                }
            };

            match action {
                DblAction::None => {}
                DblAction::EnterInteract => {
                    float_rc.borrow_mut().set_interact_enabled(true);
                }
                DblAction::ExitInteract => {
                    float_rc.borrow_mut().set_interact_enabled(false);
                }
                DblAction::ForwardChrome(tab_id, nx, ny) => {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Click {
                            tab_id,
                            nx,
                            ny,
                            button: 0,
                            detail: 2,
                        });
                }
                DblAction::Forward(sx, sy) => {
                    dispatch_mouse_forward(
                        &float_rc,
                        hwnd,
                        sx,
                        sy,
                        ForwardMouseKind::LeftDoubleClick { wparam: wparam.0 },
                        false,
                    );
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            let rdown_bg = {
                let mut f = float_rc.borrow_mut();
                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();
                let dpi = f.dpi_scale();
                let in_hud = is_point_in_hud_bar(
                    mx as f32,
                    my as f32,
                    rw as f32,
                    rh as f32,
                    pad as f32,
                    dpi,
                );
                if f.interact_enabled
                    && !f.cropping_mode
                    && !f.click_through
                    && !shift_down
                    && !in_hud
                    && !f.is_chrome_tab()
                {
                    f.last_interact_px = (mx, my);
                    match f.effective_interact_mode() {
                        InputForwardMode::BackgroundPostMessage => f
                            .map_client_to_source_screen(mx, my)
                            .map(|(sx, sy)| (sx, sy, true)),
                        InputForwardMode::ForegroundSendInput => None,
                    }
                } else {
                    None
                }
            };

            if let Some((sx, sy, focus_float)) = rdown_bg {
                if focus_float {
                    unsafe {
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetFocus(Some(hwnd));
                    }
                    if let Ok(f) = float_rc.try_borrow() {
                        f.sync_ime_position();
                    }
                }
                dispatch_mouse_forward(
                    &float_rc,
                    hwnd,
                    sx,
                    sy,
                    ForwardMouseKind::RightDown { wparam: wparam.0 },
                    false,
                );
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            enum RUpAction {
                CancelledCrop,
                ShowMenu,
                ForwardRight(i32, i32, ForwardMouseKind),
            }

            let action = {
                let mut f = float_rc.borrow_mut();
                if f.cropping_mode {
                    f.finish_crop_mode();
                    f.render_now();
                    RUpAction::CancelledCrop
                } else {
                    let pad = f.content_pad_px();
                    let (rw, rh) = f.renderer.size();
                    let dpi = f.dpi_scale();
                    let in_hud = is_point_in_hud_bar(
                        mx as f32,
                        my as f32,
                        rw as f32,
                        rh as f32,
                        pad as f32,
                        dpi,
                    );
                    if f.interact_enabled && !f.click_through && !shift_down && !in_hud {
                        if let Some(tab_id) = f.chrome_tab_id() {
                            if let Some((nx, ny)) = f.map_client_to_chrome_uv(mx, my) {
                                let _ = f.capture.send_chrome_command(ChromeTabCommand::Click {
                                    tab_id,
                                    nx,
                                    ny,
                                    button: 2,
                                    detail: 1,
                                });
                            }
                            RUpAction::CancelledCrop
                        } else if let Some((sx, sy)) = f.map_client_to_source_screen(mx, my) {
                            let kind = if f.effective_interact_mode()
                                == InputForwardMode::BackgroundPostMessage
                            {
                                ForwardMouseKind::RightUp { wparam: wparam.0 }
                            } else {
                                ForwardMouseKind::RightClick
                            };
                            RUpAction::ForwardRight(sx, sy, kind)
                        } else {
                            RUpAction::ShowMenu
                        }
                    } else {
                        RUpAction::ShowMenu
                    }
                }
            };

            match action {
                RUpAction::CancelledCrop => {}
                RUpAction::ShowMenu => FloatWindow::show_context_menu(&float_rc),
                RUpAction::ForwardRight(sx, sy, kind) => {
                    dispatch_mouse_forward(&float_rc, hwnd, sx, sy, kind, false);
                }
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let target = {
                let f = float_rc.borrow();
                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();
                let in_hud = is_point_in_hud_bar(
                    mx as f32,
                    my as f32,
                    rw as f32,
                    rh as f32,
                    pad as f32,
                    f.dpi_scale(),
                );
                if f.interact_enabled
                    && !f.cropping_mode
                    && !f.click_through
                    && !in_hud
                    && !f.is_chrome_tab()
                    && f.effective_interact_mode() == InputForwardMode::BackgroundPostMessage
                {
                    f.map_client_to_source_screen(mx, my)
                } else {
                    None
                }
            };
            if let Some((sx, sy)) = target {
                dispatch_mouse_forward(
                    &float_rc,
                    hwnd,
                    sx,
                    sy,
                    ForwardMouseKind::MiddleDown { wparam: wparam.0 },
                    false,
                );
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let target = {
                let f = float_rc.borrow();
                let pad = f.content_pad_px();
                let (rw, rh) = f.renderer.size();
                let in_hud = is_point_in_hud_bar(
                    mx as f32,
                    my as f32,
                    rw as f32,
                    rh as f32,
                    pad as f32,
                    f.dpi_scale(),
                );
                if f.interact_enabled
                    && !f.cropping_mode
                    && !f.click_through
                    && !in_hud
                    && !f.is_chrome_tab()
                {
                    f.map_client_to_source_screen(mx, my).map(|(sx, sy)| {
                        let kind = if f.effective_interact_mode()
                            == InputForwardMode::BackgroundPostMessage
                        {
                            ForwardMouseKind::MiddleUp { wparam: wparam.0 }
                        } else {
                            ForwardMouseKind::MiddleClick
                        };
                        (sx, sy, kind)
                    })
                } else {
                    None
                }
            };
            if let Some((sx, sy, kind)) = target {
                dispatch_mouse_forward(&float_rc, hwnd, sx, sy, kind, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let sys_key = msg == WM_SYSKEYDOWN;
            let vk = wparam.0 as u16;
            if sys_key && vk == 0x73 {
                // 保留 Alt+F4 默认系统行为，避免误拦截
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            if !sys_key && vk == 0x1B {
                let cancelled = if let Ok(mut f) = float_rc.try_borrow_mut() {
                    if f.cropping_mode {
                        f.finish_crop_mode();
                        f.render_now();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if cancelled {
                    return LRESULT(0);
                }
            }

            let chrome_tab = {
                let f = float_rc.borrow();
                if f.interact_enabled && !f.cropping_mode && !f.click_through {
                    f.chrome_tab_id()
                } else {
                    None
                }
            };
            if let Some(tab_id) = chrome_tab {
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

                if ctrl && !alt && vk == b'C' as u16 {
                    let mut f = float_rc.borrow_mut();
                    f.chrome_suppress_ctrl_c_char = true;
                    let _ = f.capture.send_chrome_command(ChromeTabCommand::Copy { tab_id });
                    return LRESULT(0);
                }
                if ctrl && !alt && vk == b'V' as u16 {
                    if let Some(text) = read_clipboard_text(hwnd) {
                        if !text.is_empty() {
                            let _ = float_rc
                                .borrow()
                                .capture
                                .send_chrome_command(ChromeTabCommand::Text { tab_id, text });
                        }
                    }
                    return LRESULT(0);
                }
                let is_special = matches!(
                    vk,
                    0x08 | 0x09 | 0x0D | 0x1B | 0x21..=0x28 | 0x2D | 0x2E
                ) || (ctrl && !alt && vk == b'A' as u16);
                if is_special {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Key {
                            tab_id,
                            vk,
                            ctrl,
                            alt,
                            shift,
                        });
                }
                return LRESULT(0);
            }

            let key_ctx = {
                let f = float_rc.borrow();
                if f.interact_enabled && !f.cropping_mode && !f.click_through && !f.in_forwarding {
                    Some((
                        f.effective_interact_mode(),
                        f.bound_hwnd,
                        f.last_forward_child,
                    ))
                } else {
                    None
                }
            };
            if let Some((mode, target, child)) = key_ctx {
                // VK_PROCESSKEY (0xE5) 表示正在 IME 拼音组词，待上屏时走 WM_CHAR Unicode 转发
                let should_send = match mode {
                    InputForwardMode::BackgroundPostMessage => true,
                    InputForwardMode::ForegroundSendInput => vk != 0xE5,
                };
                if should_send {
                    if let Some(ghost) =
                        forward_key_event(mode, target, child, vk, lparam, false, sys_key)
                    {
                        if let Ok(mut f) = float_rc.try_borrow_mut() {
                            f.schedule_input_restore(
                                ForwardRestoreHint {
                                    float_bypass_orig_ex: None,
                                    ghost_target: Some(ghost),
                                },
                                true,
                            );
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let sys_key = msg == WM_SYSKEYUP;
            let vk = wparam.0 as u16;
            let chrome_tab = {
                let f = float_rc.borrow();
                if f.interact_enabled && !f.cropping_mode && !f.click_through {
                    f.chrome_tab_id()
                } else {
                    None
                }
            };
            if let Some(tab_id) = chrome_tab {
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

                if ctrl && !alt && vk == b'C' as u16 {
                    let mut f = float_rc.borrow_mut();
                    f.chrome_suppress_ctrl_c_char = true;
                    let _ = f.capture.send_chrome_command(ChromeTabCommand::Copy { tab_id });
                    return LRESULT(0);
                }
                if ctrl && !alt && vk == b'V' as u16 {
                    if let Some(text) = read_clipboard_text(hwnd) {
                        if !text.is_empty() {
                            let _ = float_rc
                                .borrow()
                                .capture
                                .send_chrome_command(ChromeTabCommand::Text { tab_id, text });
                        }
                    }
                    return LRESULT(0);
                }
                let is_special = matches!(
                    vk,
                    0x08 | 0x09 | 0x0D | 0x1B | 0x21..=0x28 | 0x2D | 0x2E
                ) || (ctrl && !alt && vk == b'A' as u16);
                if is_special {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Key {
                            tab_id,
                            vk,
                            ctrl,
                            alt,
                            shift,
                        });
                }
                return LRESULT(0);
            }

            let key_ctx = {
                let f = float_rc.borrow();
                if f.interact_enabled
                    && !f.cropping_mode
                    && !f.click_through
                    && !f.in_forwarding
                    && !f.is_chrome_tab()
                {
                    Some((
                        f.effective_interact_mode(),
                        f.bound_hwnd,
                        f.last_forward_child,
                    ))
                } else {
                    None
                }
            };
            if let Some((mode, target, child)) = key_ctx {
                let should_send = match mode {
                    InputForwardMode::BackgroundPostMessage => true,
                    InputForwardMode::ForegroundSendInput => vk != 0xE5,
                };
                if should_send {
                    if let Some(ghost) =
                        forward_key_event(mode, target, child, vk, lparam, true, sys_key)
                    {
                        if let Ok(mut f) = float_rc.try_borrow_mut() {
                            f.schedule_input_restore(
                                ForwardRestoreHint {
                                    float_bypass_orig_ex: None,
                                    ghost_target: Some(ghost),
                                },
                                true,
                            );
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if is_injected_message() {
                return LRESULT(0);
            }
            let code = wparam.0 as u16;
            let chrome_tab = {
                let f = float_rc.borrow();
                if f.interact_enabled && !f.cropping_mode && !f.click_through {
                    f.chrome_tab_id()
                } else {
                    None
                }
            };
            if let Some(tab_id) = chrome_tab {
                if code == 0x03 {
                    let mut f = float_rc.borrow_mut();
                    if f.chrome_suppress_ctrl_c_char {
                        f.chrome_suppress_ctrl_c_char = false;
                        return LRESULT(0);
                    }
                }
                if (0xD800..=0xDBFF).contains(&code) {
                    if let Ok(mut f) = float_rc.try_borrow_mut() {
                        f.chrome_pending_surrogate = Some(code);
                    }
                    return LRESULT(0);
                }
                if (0xDC00..=0xDFFF).contains(&code) {
                    let hi = float_rc.borrow_mut().chrome_pending_surrogate.take();
                    if let Some(hi) = hi {
                        let text = String::from_utf16_lossy(&[hi, code]);
                        let _ = float_rc
                            .borrow()
                            .capture
                            .send_chrome_command(ChromeTabCommand::Text { tab_id, text });
                    }
                    return LRESULT(0);
                }
                let ctrl_or_alt = unsafe {
                    GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_MENU.0 as i32) < 0
                };
                if !ctrl_or_alt && code >= 0x20 && code != 0x7F {
                    let text = String::from_utf16_lossy(&[code]);
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Text { tab_id, text });
                }
                return LRESULT(0);
            }

            let char_ctx = {
                let f = float_rc.borrow();
                if f.interact_enabled && !f.cropping_mode && !f.click_through && !f.in_forwarding {
                    Some((
                        f.effective_interact_mode(),
                        f.bound_hwnd,
                        f.last_forward_child,
                    ))
                } else {
                    None
                }
            };
            if let Some((mode, target, child)) = char_ctx {
                let ctrl_or_alt = unsafe {
                    GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_MENU.0 as i32) < 0
                };
                let should_send = match mode {
                    InputForwardMode::BackgroundPostMessage => {
                        (code >= 0x20 && code != 0x7F)
                            || matches!(code, 0x08 | 0x09 | 0x0D)
                    }
                    // 前台模式下 ASCII 按键已由 WM_KEYDOWN/WM_KEYUP 以真实硬件扫描码发送，此处仅补发中文/非 ASCII Unicode
                    InputForwardMode::ForegroundSendInput => !ctrl_or_alt && code >= 0x80,
                };
                if should_send {
                    if let Some(ghost) = forward_char_event(mode, target, child, code, lparam) {
                        if let Ok(mut f) = float_rc.try_borrow_mut() {
                            f.schedule_input_restore(
                                ForwardRestoreHint {
                                    float_bypass_orig_ex: None,
                                    ghost_target: Some(ghost),
                                },
                                true,
                            );
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if is_injected_message() {
                return LRESULT(0);
            }
            const MK_CONTROL_FLAG: u32 = 0x0008;
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let keys = (wparam.0 & 0xFFFF) as u32;
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;

            if (keys & MK_CONTROL_FLAG) != 0 {
                if let Ok(mut f) = float_rc.try_borrow_mut() {
                    let step = if delta > 0 { 0.05 } else { -0.05 };
                    let next = f.effective_opacity() + step;
                    f.set_opacity(next);
                }
            } else {
                let chrome_wheel = {
                    let f = float_rc.borrow();
                    if f.interact_enabled && !f.cropping_mode && !f.click_through && !alt_down {
                        f.chrome_tab_id().and_then(|tab_id| {
                            let mut pt = POINT {
                                x: loword_i32(lparam.0 as usize),
                                y: hiword_i32(lparam.0 as usize),
                            };
                            unsafe {
                                let _ = ScreenToClient(hwnd, &mut pt);
                            }
                            f.map_client_to_chrome_uv(pt.x, pt.y)
                                .map(|(nx, ny)| (tab_id, nx, ny))
                        })
                    } else {
                        None
                    }
                };
                if let Some((tab_id, nx, ny)) = chrome_wheel {
                    let _ = float_rc
                        .borrow()
                        .capture
                        .send_chrome_command(ChromeTabCommand::Wheel {
                            tab_id,
                            nx,
                            ny,
                            dx: 0.0,
                            dy: -(delta as f32),
                        });
                    return LRESULT(0);
                }

                let wheel_target = {
                    let f = float_rc.borrow();
                    if f.interact_enabled && !f.cropping_mode && !f.click_through && !alt_down {
                        let mut pt = POINT {
                            x: loword_i32(lparam.0 as usize),
                            y: hiword_i32(lparam.0 as usize),
                        };
                        unsafe {
                            let _ = ScreenToClient(hwnd, &mut pt);
                        }
                        f.map_client_to_source_screen(pt.x, pt.y)
                    } else {
                        None
                    }
                };
                if let Some((sx, sy)) = wheel_target {
                    dispatch_mouse_forward(
                        &float_rc,
                        hwnd,
                        sx,
                        sy,
                        ForwardMouseKind::Wheel {
                            delta,
                            keys_wparam: keys as usize,
                        },
                        false,
                    );
                } else {
                    FloatWindow::scale_by_wheel_rc(&float_rc, delta);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
