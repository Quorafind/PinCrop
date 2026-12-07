//! 原生 GPU 终端跟踪浮窗：直接矢量渲染 Windows Terminal / 独立控制台实时缓冲区，
//! 支持 16 色主题高亮、精确中文列对齐与网格吸附框选裁剪、一键无损复制、
//! 双击进入交互态后的上下历史滚动/字符划选复制/Ctrl+点击链接/安全鼠标与中文 IME 直接输入。

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use windows_numerics::Vector2;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D1_COLOR_F},
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
                D2D1_ROUNDED_RECT, ID2D1DeviceContext,
            },
            DirectWrite::{
                DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteTextFormat,
            },
            Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
                MonitorFromWindow, ScreenToClient,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::GetDpiForWindow,
            Input::{
                Ime::{
                    CANDIDATEFORM, CFS_EXCLUDE, CFS_FORCE_POSITION, COMPOSITIONFORM,
                    ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow,
                    ImmSetCompositionWindow,
                },
                KeyboardAndMouse::{
                    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TME_NONCLIENT,
                    TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_MENU, VK_SHIFT,
                },
            },
            WindowsAndMessaging::{
                AppendMenuW, CS_DBLCLKS, CreateCaret, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyCaret, DestroyMenu, DestroyWindow, GWL_EXSTYLE,
                GWLP_USERDATA, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
                HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP,
                HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM,
                KillTimer, LoadCursorW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
                PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SendMessageW, SetCaretPos, SetCursor, SetForegroundWindow, SetTimer,
                SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
                TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
                WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_CAPTURECHANGED, WM_CHAR,
                WM_DPICHANGED,
                WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_IME_COMPOSITION, WM_IME_STARTCOMPOSITION,
                WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
                WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN,
                WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE,
                WM_SIZING, WM_TIMER,
                WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
            Shell::ShellExecuteW,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    dashboard::{FloatLivePreview, TerminalPreviewLine, TerminalPreviewSpan},
    graphics::{
        device::GraphicsDevice,
        renderer::{FloatRenderer, RenderParams},
    },
    math::{CropUv, RectI, ResizeEdge},
    terminal::{
        TerminalKind, TerminalPoller, TerminalSessionInfo, WM_APP_TERM_UPDATED,
        buffer::{
            CropRowAnchor, TerminalCrop, TerminalSelection, TerminalSnapshot,
            build_crop_from_grid_selection, extract_lines, extract_plain_text_scrolled,
            extract_selection_text, find_url_at, find_word_col_bounds,
            resolve_visible_grid_scrolled, split_positioned_runs,
        },
        capture_terminal_snapshot, copy_text_to_clipboard, read_clipboard_text, send_terminal_key,
        send_terminal_mouse_click, send_terminal_text,
    },
    window::{
        float_window::WM_APP_BOOKMARK_REQUEST,
        virtual_desktop::VirtualDesktopHelper,
    },
    workspace::{SavedItem, SavedSource},
};

const TERM_CLASS_NAME: PCWSTR = w!("PinCrop.TerminalWindow");
static REGISTER_ONCE: Once = Once::new();

/// 终端浮窗已销毁通知（发往 host_hwnd，WPARAM = float_id）。
pub const WM_APP_TERM_DESTROYED: u32 = WM_APP + 202;

const SHADOW_PAD_BASE: f32 = 14.0;
const HEADER_H_BASE: f32 = 28.0;
const BODY_INSET_X_BASE: f32 = 10.0;
const BODY_INSET_Y_BASE: f32 = 6.0;
const MIN_FONT_SIZE_PT: f32 = 6.5;
const MAX_FONT_SIZE_PT: f32 = 32.0;

#[derive(Debug, Clone, Copy)]
struct CornerZoomAnchor {
    start_content_w: f32,
    start_content_h: f32,
    start_font_size: f32,
}

/// 键盘输入后快速拉取最新输出的一次性刷新定时器。
const TIMER_QUICK_REFRESH: usize = 2;
const QUICK_REFRESH_MS: u32 = 35;

// 右键菜单命令 ID
const CMD_TOGGLE_INPUT: u32 = 3000;
const CMD_TOGGLE_PAUSE: u32 = 3001;
const CMD_COPY_TEXT: u32 = 3002;
const CMD_PASTE_TEXT: u32 = 3011;
const CMD_START_CROP: u32 = 3003;
const CMD_RESET_CROP: u32 = 3004;
const CMD_TOGGLE_FOCUS_TAIL: u32 = 3005;
const CMD_SCROLL_BOTTOM: u32 = 3013;
const CMD_TOGGLE_CLICK_THROUGH: u32 = 3006;
const CMD_TOGGLE_SHADOW: u32 = 3007;
const CMD_TOGGLE_TOPMOST: u32 = 3008;
const CMD_TOGGLE_PIN_DESKTOPS: u32 = 3009;
const CMD_BOOKMARK: u32 = 3012;
const CMD_CLOSE: u32 = 3010;
const CMD_FONT_10: u32 = 3110;
const CMD_FONT_11: u32 = 3111;
const CMD_FONT_12: u32 = 3112;
const CMD_FONT_14: u32 = 3114;
const CMD_FONT_16: u32 = 3116;
const CMD_OPACITY_100: u32 = 3200;
const CMD_OPACITY_85: u32 = 3185;
const CMD_OPACITY_70: u32 = 3170;
const CMD_OPACITY_50: u32 = 3150;
const CMD_OPACITY_30: u32 = 3130;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TermHudButton {
    Input,
    Pause,
    Copy,
    Crop,
    ClickThrough,
    Close,
}

impl TermHudButton {
    const ALL: [Self; 6] = [
        Self::Input,
        Self::Pause,
        Self::Copy,
        Self::Crop,
        Self::ClickThrough,
        Self::Close,
    ];
}

#[derive(Debug, Clone, Copy)]
struct TermBtnRect {
    button: TermHudButton,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// 缓存一次渲染时的网格几何参数，用于鼠标框选裁剪、字符划选与滚动条的精准逆映射。
#[derive(Debug, Clone, Copy, Default)]
struct LastGridMetrics {
    body_left: f32,
    body_top: f32,
    body_right: f32,
    body_bottom: f32,
    cell_w: f32,
    line_h: f32,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
    scroll_offset: usize,
    max_scroll: usize,
    total_rows: usize,
}

impl LastGridMetrics {
    /// 将客户区像素点转换为终端快照绝对坐标系内的字符缝隙位置 `(abs_row, abs_col_edge)`（用于流式划选）。
    fn pixel_to_selection_pos(self, px: i32, py: i32) -> Option<(usize, usize)> {
        if self.cell_w <= 0.5 || self.line_h <= 0.5 {
            return None;
        }
        let vis_rows = self.row_end.saturating_sub(self.row_start);
        let vis_cols = self.col_end.saturating_sub(self.col_start);
        if vis_rows == 0 || vis_cols == 0 {
            return None;
        }
        let rel_r = (((py as f32 - self.body_top) / self.line_h)
            .floor()
            .max(0.0) as usize)
            .min(vis_rows - 1);
        let rel_c = (((px as f32 - self.body_left) / self.cell_w)
            .round()
            .max(0.0) as usize)
            .min(vis_cols);
        Some((self.row_start + rel_r, self.col_start + rel_c))
    }

    /// 将客户区像素点转换为精确命中的字符格坐标 `(abs_row, abs_col)`（用于双击选词、URL 点击与 TUI 单击）。
    fn pixel_to_cell(self, px: i32, py: i32) -> Option<(usize, usize)> {
        if self.cell_w <= 0.5 || self.line_h <= 0.5 {
            return None;
        }
        let vis_rows = self.row_end.saturating_sub(self.row_start);
        let vis_cols = self.col_end.saturating_sub(self.col_start);
        if vis_rows == 0 || vis_cols == 0 {
            return None;
        }
        if (px as f32) < self.body_left
            || (py as f32) < self.body_top
            || (px as f32) > self.body_right
            || (py as f32) > self.body_bottom
        {
            return None;
        }
        let rel_r = (((py as f32 - self.body_top) / self.line_h).floor() as isize)
            .clamp(0, vis_rows as isize - 1) as usize;
        let rel_c = (((px as f32 - self.body_left) / self.cell_w).floor() as isize)
            .clamp(0, vis_cols as isize - 1) as usize;
        Some((self.row_start + rel_r, self.col_start + rel_c))
    }

    /// 计算右侧极简滚动条滑块矩形（无滚动空间时返回 `None`）。
    fn scrollbar_rects(self, dpi: f32) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
        if self.max_scroll == 0 {
            return None;
        }
        let track_w = (4.5 * dpi).max(4.0);
        let track_right = self.body_right - 1.0 * dpi;
        let track_left = (track_right - track_w).max(self.body_left);
        let track_top = self.body_top + 2.0 * dpi;
        let track_bottom = (self.body_bottom - 2.0 * dpi).max(track_top + 16.0);
        let track_h = track_bottom - track_top;

        let vis_rows = self.row_end.saturating_sub(self.row_start).max(1) as f32;
        let total = self.total_rows.max(1) as f32;
        let thumb_h = ((vis_rows / total) * track_h).clamp(18.0 * dpi, track_h);
        // scroll_offset == 0 贴底；scroll_offset == max_scroll 贴顶
        let ratio_from_top = 1.0 - (self.scroll_offset as f32 / self.max_scroll as f32).clamp(0.0, 1.0);
        let thumb_top = track_top + (track_h - thumb_h) * ratio_from_top;
        let track = D2D_RECT_F {
            left: track_left,
            top: track_top,
            right: track_right,
            bottom: track_bottom,
        };
        let thumb = D2D_RECT_F {
            left: track_left,
            top: thumb_top,
            right: track_right,
            bottom: thumb_top + thumb_h,
        };
        Some((track, thumb))
    }

    /// 计算交互态回看历史时右下角「↓ 底部」悬浮胶囊按钮的矩形。
    fn jump_bottom_rect(self, dpi: f32) -> Option<D2D_RECT_F> {
        if self.scroll_offset == 0 {
            return None;
        }
        let w = 62.0 * dpi;
        let h = 22.0 * dpi;
        let right = self.body_right - 10.0 * dpi;
        let bottom = self.body_bottom - 6.0 * dpi;
        let left = (right - w).max(self.body_left + 4.0);
        let top = (bottom - h).max(self.body_top + 4.0);
        if right - left < 36.0 * dpi || bottom - top < 16.0 * dpi {
            return None;
        }
        Some(D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        })
    }
    /// 将客户区像素拖拽矩形精确转换为当前可见网格内的整数行列区间 `(r0, r1, c0, c1)`。
    fn pixel_rect_to_grid_sel(self, sel: RectI) -> Option<(usize, usize, usize, usize)> {
        if self.cell_w <= 0.5 || self.line_h <= 0.5 {
            return None;
        }
        let vis_rows = self.row_end.saturating_sub(self.row_start);
        let vis_cols = self.col_end.saturating_sub(self.col_start);
        if vis_rows == 0 || vis_cols == 0 {
            return None;
        }
        let c0 = (((sel.left as f32 - self.body_left) / self.cell_w)
            .floor()
            .max(0.0) as usize)
            .min(vis_cols - 1);
        let c1 = (((sel.right as f32 - self.body_left) / self.cell_w)
            .ceil()
            .max(1.0) as usize)
            .clamp(c0 + 1, vis_cols);
        let r0 = (((sel.top as f32 - self.body_top) / self.line_h)
            .floor()
            .max(0.0) as usize)
            .min(vis_rows - 1);
        let r1 = (((sel.bottom as f32 - self.body_top) / self.line_h)
            .ceil()
            .max(1.0) as usize)
            .clamp(r0 + 1, vis_rows);
        Some((r0, r1, c0, c1))
    }

    /// 将网格整数行列区间反向换算为精确像素框（用于框选预览时的实时网格吸附，做到所见即所得）。
    fn grid_sel_to_pixel_rect(self, r0: usize, r1: usize, c0: usize, c1: usize) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.body_left + (c0 as f32) * self.cell_w,
            top: self.body_top + (r0 as f32) * self.line_h,
            right: self.body_left + (c1 as f32) * self.cell_w,
            bottom: self.body_top + (r1 as f32) * self.line_h,
        }
    }
}

pub struct TerminalWindow {
    pub id: usize,
    pub shell_pid: u32,
    pub shell_name: String,
    pub term_kind: TerminalKind,
    pub title: String,
    pub hwnd: HWND,
    host_hwnd: HWND,
    gfx: Rc<GraphicsDevice>,
    poller: Rc<TerminalPoller>,
    renderer: FloatRenderer,
    snapshot_slot: Arc<Mutex<Option<TerminalSnapshot>>>,
    paused_flag: Arc<AtomicBool>,
    pub paused: bool,
    pub input_enabled: bool,
    focused: bool,
    pending_high_surrogate: Option<u16>,
    pub opacity: f32,
    edit_opacity_boost: bool,
    pub click_through: bool,
    pub shadow_enabled: bool,
    pub always_on_top: bool,
    pub pin_all_desktops: bool,
    pub visible: bool,
    pub focus_tail: bool,
    pub crop: Option<TerminalCrop>,
    font_size: f32,
    text_format: IDWriteTextFormat,
    wide_char_format: IDWriteTextFormat,
    header_format: IDWriteTextFormat,
    cell_w: f32,
    line_h: f32,
    last_grid: LastGridMetrics,
    last_caret_px: (i32, i32),
    hovered: bool,
    hovered_edge: [f32; 4],
    hud_hovered: Option<TermHudButton>,
    tracking_mouse: bool,
    tracking_nc_mouse: bool,
    cropping_mode: bool,
    crop_anchor: Option<(i32, i32)>,
    crop_drag_rect: Option<RectI>,
    scroll_offset: usize,
    wheel_accum: i32,
    last_history_anchor: u64,
    scrollbar_dragging: bool,
    selection: Option<TerminalSelection>,
    selecting_text: bool,
    press_client_px: Option<(i32, i32)>,
    hovered_url: Option<(usize, usize, usize, String)>,
    suppress_next_ctrl_c_char: bool,
    copied_flash_until: Option<Instant>,
    copied_flash_label: &'static str,
    last_preview_sig: Option<(u64, Option<TerminalCrop>, bool, usize, usize)>,
    corner_zoom_anchor: Option<CornerZoomAnchor>,
}

impl TerminalWindow {
    pub fn create(
        gfx: Rc<GraphicsDevice>,
        poller: Rc<TerminalPoller>,
        host_hwnd: HWND,
        id: usize,
        session: &TerminalSessionInfo,
    ) -> Result<Rc<RefCell<Self>>> {
        Self::create_with_anchor(gfx, poller, host_hwnd, id, session, None)
    }

    /// 创建终端矢量跟踪浮窗；若指定 `anchor_rect`（如原终端窗口矩形），则在其所在显示器工作区就近弹出。
    pub fn create_with_anchor(
        gfx: Rc<GraphicsDevice>,
        poller: Rc<TerminalPoller>,
        host_hwnd: HWND,
        id: usize,
        session: &TerminalSessionInfo,
        anchor_rect: Option<RectI>,
    ) -> Result<Rc<RefCell<Self>>> {
        register_term_class()?;

        let initial_snap = capture_terminal_snapshot(session.shell_pid, &session.title);
        let init_title = initial_snap
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| session.title.clone());

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE;

        let (seed_x, seed_y) = anchor_rect
            .map(|r| (r.left + 40, r.top + 40))
            .unwrap_or((160, 160));
        let wide_title: Vec<u16> = init_title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                TERM_CLASS_NAME,
                PCWSTR(wide_title.as_ptr()),
                WS_POPUP,
                seed_x,
                seed_y,
                640,
                380,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };

        let dpi = dpi_scale_for_hwnd(hwnd);
        let shadow_enabled = true;
        let pad = shadow_pad_for(shadow_enabled, dpi);

        let work = anchor_rect
            .map(work_area_for_rect)
            .unwrap_or_else(|| work_area_for_window(hwnd));
        let content_w = if anchor_rect.is_some() {
            (640.0 * dpi).round().min((work.width() as f32) * 0.58) as i32
        } else {
            (580.0 * dpi).round().min((work.width() as f32) * 0.52) as i32
        };
        let content_h = if anchor_rect.is_some() {
            (380.0 * dpi).round().min((work.height() as f32) * 0.54) as i32
        } else {
            (340.0 * dpi).round().min((work.height() as f32) * 0.48) as i32
        };
        let offset = ((id.saturating_sub(1) % 6) as i32) * 28;
        let (cx, cy) = if let Some(anchor) = anchor_rect {
            let min_x = work.left + pad;
            let min_y = work.top + pad;
            let max_x = (work.right - content_w - pad).max(min_x);
            let max_y = (work.bottom - content_h - pad).max(min_y);
            let target_x = (anchor.left + anchor.right - content_w) / 2;
            let target_y = (anchor.top + anchor.bottom - content_h) / 2;
            (target_x.clamp(min_x, max_x), target_y.clamp(min_y, max_y))
        } else {
            let cx = (work.right - content_w - 28 - offset).max(work.left + pad);
            let cy = (work.bottom - content_h - 28 - offset).max(work.top + pad);
            (cx, cy)
        };

        let win_w = content_w + pad * 2;
        let win_h = content_h + pad * 2;
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                cx - pad,
                cy - pad,
                win_w,
                win_h,
                SWP_NOACTIVATE,
            );
        }

        let mut actual_client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut actual_client) };
        let init_w = (actual_client.right - actual_client.left).max(1) as u32;
        let init_h = (actual_client.bottom - actual_client.top).max(1) as u32;
        let renderer = FloatRenderer::new(&gfx, hwnd, init_w, init_h)?;

        let font_size = 12.0;
        let (text_format, wide_char_format, cell_w, line_h) =
            create_mono_formats(&gfx, font_size * dpi)?;
        let header_format = create_header_format(&gfx, 12.0 * dpi)?;

        let init_history_anchor = initial_snap.as_ref().map(|s| s.history_anchor).unwrap_or(0);
        let paused_flag = Arc::new(AtomicBool::new(false));
        let snapshot_slot = poller.subscribe(
            id,
            session.shell_pid,
            init_title.clone(),
            hwnd,
            Arc::clone(&paused_flag),
            initial_snap,
        );

        let term_rc = Rc::new(RefCell::new(Self {
            id,
            shell_pid: session.shell_pid,
            shell_name: session.shell_name.clone(),
            term_kind: session.kind,
            title: init_title,
            hwnd,
            host_hwnd,
            gfx,
            poller,
            renderer,
            snapshot_slot,
            paused_flag,
            paused: false,
            input_enabled: false,
            focused: false,
            pending_high_surrogate: None,
            opacity: 0.96,
            edit_opacity_boost: false,
            click_through: false,
            shadow_enabled,
            always_on_top: true,
            pin_all_desktops: true,
            visible: true,
            focus_tail: true,
            crop: None,
            font_size,
            text_format,
            wide_char_format,
            header_format,
            cell_w,
            line_h,
            last_grid: LastGridMetrics::default(),
            last_caret_px: (32, 64),
            hovered: false,
            hovered_edge: [0.0; 4],
            hud_hovered: None,
            tracking_mouse: false,
            tracking_nc_mouse: false,
            cropping_mode: false,
            crop_anchor: None,
            crop_drag_rect: None,
            scroll_offset: 0,
            wheel_accum: 0,
            last_history_anchor: init_history_anchor,
            scrollbar_dragging: false,
            selection: None,
            selecting_text: false,
            press_client_px: None,
            hovered_url: None,
            suppress_next_ctrl_c_char: false,
            copied_flash_until: None,
            copied_flash_label: "✓ 已复制当前终端文本到剪贴板",
            last_preview_sig: None,
            corner_zoom_anchor: None,
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&term_rc));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        term_rc.borrow_mut().render_now();
        Ok(term_rc)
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
            return RectI::new(160, 160, 740, 500);
        }
        let pad = self.content_pad_px();
        RectI::new(rc.left + pad, rc.top + pad, rc.right - pad, rc.bottom - pad)
    }

    /// 导出当前终端浮窗为可持久化的收藏项 / Workspace 条目。
    pub fn to_saved_item(&self) -> SavedItem {
        SavedItem {
            name: self.title.clone(),
            content_rect: self.content_screen_rect(),
            opacity: self.opacity,
            shadow_enabled: self.shadow_enabled,
            always_on_top: self.always_on_top,
            pin_all_desktops: self.pin_all_desktops,
            source: SavedSource::Terminal {
                kind: self.term_kind,
                shell_name: self.shell_name.clone(),
                shell_pid: self.shell_pid,
                title_hint: self.title.clone(),
                crop: self.crop,
                focus_tail: self.focus_tail,
                font_size: self.font_size,
            },
        }
    }

    /// 应用已保存的终端布局、裁剪、字号、透明度、阴影与置顶属性。
    pub fn apply_saved_item_rc(term_rc: &Rc<RefCell<Self>>, item: &SavedItem) {
        let (hwnd, target_rect) = {
            let mut t = term_rc.borrow_mut();
            if let SavedSource::Terminal {
                crop,
                focus_tail,
                font_size,
                ..
            } = &item.source
            {
                t.crop = *crop;
                t.focus_tail = *focus_tail;
                t.set_font_size(*font_size);
            }
            t.opacity = item.opacity.clamp(0.20, 1.0);
            t.shadow_enabled = item.shadow_enabled;
            t.set_always_on_top(item.always_on_top);
            t.set_pin_all_desktops(item.pin_all_desktops);

            let pad = shadow_pad_for(t.shadow_enabled, t.dpi_scale());
            let r = item.content_rect;
            let wr = RectI::new(r.left - pad, r.top - pad, r.right + pad, r.bottom + pad);
            (t.hwnd, wr)
        };

        if !target_rect.is_empty() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    target_rect.left,
                    target_rect.top,
                    target_rect.width().max(200),
                    target_rect.height().max(100),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        term_rc.borrow_mut().render_now();
    }

    pub fn set_visible(&mut self, show: bool) {
        self.visible = show;
        unsafe {
            let _ = ShowWindow(self.hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        if show {
            self.render_now();
        }
    }

    /// 切换是否对系统截屏 / 录屏 / 远控隐藏本终端浮窗（`WDA_EXCLUDEFROMCAPTURE` vs `WDA_NONE`）。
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
        self.paused = paused;
        self.paused_flag.store(paused, Ordering::Release);
        self.render_now();
    }

    pub fn effective_opacity(&self) -> f32 {
        if self.edit_opacity_boost && (self.input_enabled || self.cropping_mode) {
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

    /// 提取当前终端浮窗实际显示的裁剪文本与 16 色着色片段（零 GPU 拷贝；未变化时返回 `None`）。
    pub fn sample_live_preview(&mut self, force: bool) -> Option<FloatLivePreview> {
        const MAX_PREVIEW_LINES: usize = 7;
        const MAX_LINE_CHARS: usize = 56;

        let snap = self.snapshot_slot.lock().ok().and_then(|g| g.clone())?;
        let max_rows = self.compute_max_body_rows();
        let sig = (
            snap.content_hash,
            self.crop,
            self.focus_tail,
            self.scroll_offset,
            max_rows,
        );
        if !force && self.last_preview_sig == Some(sig) {
            return None;
        }

        let vis = resolve_visible_grid_scrolled(
            &snap,
            self.crop,
            self.focus_tail,
            max_rows,
            self.scroll_offset,
        );
        let raw_lines = extract_lines(
            &snap,
            vis.row_start,
            vis.row_end,
            vis.col_start,
            vis.col_end,
        );

        let mut end = raw_lines.len();
        while end > 0
            && raw_lines[end - 1]
                .spans
                .iter()
                .all(|sp| sp.text.trim().is_empty())
        {
            end -= 1;
        }
        let start = end.saturating_sub(MAX_PREVIEW_LINES);

        let mut out_lines = Vec::with_capacity(end.saturating_sub(start));
        for line in &raw_lines[start..end] {
            let mut spans: Vec<TerminalPreviewSpan> = Vec::new();
            let mut used_chars = 0usize;
            for sp in &line.spans {
                if used_chars >= MAX_LINE_CHARS {
                    break;
                }
                let rgb_f = snap.palette[(sp.fg_idx & 0x0F) as usize];
                let mut rgb = [
                    (rgb_f[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb_f[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb_f[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                ];
                // 过暗前景色在暗色终端卡片底上提亮，保证可读性
                if rgb[0] < 72 && rgb[1] < 72 && rgb[2] < 72 {
                    rgb = [196, 206, 224];
                }
                let remain = MAX_LINE_CHARS - used_chars;
                let chunk: String = sp.text.chars().take(remain).collect();
                used_chars += chunk.chars().count();
                if chunk.is_empty() {
                    continue;
                }
                if let Some(last) = spans.last_mut() {
                    if last.rgb == rgb {
                        last.text.push_str(&chunk);
                        continue;
                    }
                }
                spans.push(TerminalPreviewSpan { text: chunk, rgb });
            }
            // 裁去行尾多余空白，保留行首缩进
            while let Some(last) = spans.last_mut() {
                let trimmed = last.text.trim_end();
                if trimmed.is_empty() {
                    spans.pop();
                } else {
                    if trimmed.len() != last.text.len() {
                        last.text.truncate(trimmed.len());
                    }
                    break;
                }
            }
            out_lines.push(TerminalPreviewLine { spans });
        }

        self.last_preview_sig = Some(sig);
        Some(FloatLivePreview::Terminal { lines: out_lines })
    }

    pub fn set_input_enabled(&mut self, enabled: bool) {
        if enabled && self.click_through {
            self.set_click_through(false);
        }
        self.input_enabled = enabled;
        if enabled {
            self.edit_opacity_boost = true;
        } else if !self.cropping_mode {
            self.edit_opacity_boost = false;
        }
        self.pending_high_surrogate = None;
        self.wheel_accum = 0;
        self.suppress_next_ctrl_c_char = false;
        if !enabled {
            self.selection = None;
            self.selecting_text = false;
            self.scrollbar_dragging = false;
            self.press_client_px = None;
            self.hovered_url = None;
        }

        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let no_act = WS_EX_NOACTIVATE.0 as isize;
            let new_ex = if enabled { ex & !no_act } else { ex | no_act };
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
            if enabled {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
                let lh = self.line_h.round().max(14.0) as i32;
                let _ = CreateCaret(self.hwnd, None, 1, lh);
            } else {
                let _ = DestroyCaret();
            }
        }
        self.focused = enabled;
        self.render_now();
        if enabled {
            self.sync_ime_position();
        }
    }

    fn schedule_quick_refresh(&self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_QUICK_REFRESH, QUICK_REFRESH_MS, None);
        }
    }

    fn refresh_snapshot_now(&mut self) {
        if self.paused {
            return;
        }
        if self.poller.refresh_subscription_now(self.id) {
            self.render_now();
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.wheel_accum = 0;
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.render_now();
        }
    }

    fn scroll_by_lines(&mut self, delta_lines: isize) {
        let max_scroll = self.last_grid.max_scroll;
        if max_scroll == 0 {
            self.scroll_offset = 0;
            return;
        }
        let next = if delta_lines > 0 {
            self.scroll_offset
                .saturating_add(delta_lines as usize)
                .min(max_scroll)
        } else {
            self.scroll_offset.saturating_sub((-delta_lines) as usize)
        };
        if next != self.scroll_offset {
            self.scroll_offset = next;
            self.render_now();
        }
    }

    fn scroll_from_scrollbar_y(&mut self, py: f32) {
        let dpi = self.dpi_scale();
        let Some((track, thumb)) = self.last_grid.scrollbar_rects(dpi) else {
            return;
        };
        let thumb_h = thumb.bottom - thumb.top;
        let usable = (track.bottom - track.top - thumb_h).max(1.0);
        let ratio_from_top = ((py - track.top - thumb_h * 0.5) / usable).clamp(0.0, 1.0);
        let next = ((1.0 - ratio_from_top) * self.last_grid.max_scroll as f32).round() as usize;
        let clamped = next.min(self.last_grid.max_scroll);
        if clamped != self.scroll_offset {
            self.scroll_offset = clamped;
            self.render_now();
        }
    }

    fn hit_test_scrollbar(&self, px: f32, py: f32) -> bool {
        let dpi = self.dpi_scale();
        let Some((track, _)) = self.last_grid.scrollbar_rects(dpi) else {
            return false;
        };
        let hit_pad = (5.0 * dpi).max(4.0);
        px >= track.left - hit_pad
            && px <= track.right + hit_pad
            && py >= track.top
            && py <= track.bottom
    }

    fn hit_test_jump_bottom(&self, px: f32, py: f32) -> bool {
        if !self.input_enabled || self.last_grid.scroll_offset == 0 {
            return false;
        }
        let dpi = self.dpi_scale();
        let Some(r) = self.last_grid.jump_bottom_rect(dpi) else {
            return false;
        };
        px >= r.left && px <= r.right && py >= r.top && py <= r.bottom
    }

    pub fn copy_selection_or_visible(&mut self, only_if_selected: bool) -> bool {
        let snap = self.snapshot_slot.lock().ok().and_then(|g| g.clone());
        let Some(snap) = snap else {
            return false;
        };
        if let Some(sel) = self.selection {
            if !sel.is_empty() {
                let text = extract_selection_text(&snap, sel);
                if !text.is_empty() && copy_text_to_clipboard(self.hwnd, &text) {
                    self.selection = None;
                    self.copied_flash_label = "✓ 已复制选中终端文本";
                    self.copied_flash_until =
                        Some(Instant::now() + std::time::Duration::from_millis(1200));
                    self.render_now();
                    return true;
                }
            }
        }
        if only_if_selected {
            return false;
        }
        self.copy_visible_text();
        true
    }

    pub fn paste_from_clipboard(&mut self) {
        if let Some(text) = read_clipboard_text(self.hwnd) {
            self.scroll_to_bottom();
            if send_terminal_text(self.shell_pid, &text) {
                self.schedule_quick_refresh();
            }
        }
    }

    fn apply_font_size_no_render(&mut self, size_pt: f32, threshold: f32) -> bool {
        let clamped = size_pt.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);
        if (clamped - self.font_size).abs() < threshold {
            return false;
        }
        self.font_size = clamped;
        let dpi = self.dpi_scale();
        if let Ok((fmt, wfmt, cw, lh)) = create_mono_formats(&self.gfx, self.font_size * dpi) {
            self.text_format = fmt;
            self.wide_char_format = wfmt;
            self.cell_w = cw;
            self.line_h = lh;
        }
        true
    }

    pub fn set_font_size(&mut self, size_pt: f32) {
        if self.apply_font_size_no_render(size_pt, 0.08) {
            self.render_now();
        }
    }

    fn capture_corner_zoom_anchor(&mut self) -> Option<CornerZoomAnchor> {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_err() {
            return None;
        }
        let pad = self.content_pad_px() as f32;
        let anchor = CornerZoomAnchor {
            start_content_w: ((rc.right - rc.left) as f32 - pad * 2.0).max(1.0),
            start_content_h: ((rc.bottom - rc.top) as f32 - pad * 2.0).max(1.0),
            start_font_size: self.font_size.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT),
        };
        self.corner_zoom_anchor = Some(anchor);
        Some(anchor)
    }

    pub fn set_shadow_enabled_rc(term_rc: &Rc<RefCell<Self>>, enabled: bool) {
        let change = {
            let mut t = term_rc.borrow_mut();
            if t.shadow_enabled == enabled {
                None
            } else {
                let dpi = t.dpi_scale();
                let old_p = shadow_pad_for(t.shadow_enabled, dpi);
                t.shadow_enabled = enabled;
                let new_p = shadow_pad_for(enabled, dpi);
                Some((old_p, new_p, t.hwnd))
            }
        };
        if let Some((old_p, new_p, hwnd)) = change {
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
                let delta = new_p - old_p;
                let nl = rc.left - delta;
                let nt = rc.top - delta;
                let nw = ((rc.right - rc.left) + delta * 2).max(200 + new_p * 2);
                let nh = ((rc.bottom - rc.top) + delta * 2).max(110 + new_p * 2);
                unsafe {
                    let _ = SetWindowPos(hwnd, None, nl, nt, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            term_rc.borrow_mut().render_now();
        }
    }

    pub fn set_click_through(&mut self, enabled: bool) {
        self.click_through = enabled;
        if enabled {
            if self.input_enabled {
                self.input_enabled = false;
                self.focused = false;
            }
            self.hovered = false;
            self.hovered_edge = [0.0; 4];
            self.hud_hovered = None;
            self.cropping_mode = false;
            self.edit_opacity_boost = false;
            self.crop_anchor = None;
            self.crop_drag_rect = None;
            self.selection = None;
            self.selecting_text = false;
            self.scrollbar_dragging = false;
            self.hovered_url = None;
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

    fn sync_activation_style(&self, focus_now: bool) {
        let allow_activate = self.input_enabled || self.cropping_mode;
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let no_act = WS_EX_NOACTIVATE.0 as isize;
            let new_ex = if allow_activate {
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
            if focus_now && allow_activate {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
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
        self.sync_activation_style(true);
        self.render_now();
    }

    fn finish_crop_mode(&mut self) {
        self.cropping_mode = false;
        if !self.input_enabled {
            self.edit_opacity_boost = false;
        }
        self.crop_anchor = None;
        self.crop_drag_rect = None;
        self.sync_activation_style(false);
    }

    pub fn reset_crop(&mut self) {
        self.crop = None;
        self.finish_crop_mode();
        self.scroll_offset = 0;
        self.selection = None;
        self.render_now();
    }

    pub fn copy_visible_text(&mut self) {
        let snap = self.snapshot_slot.lock().ok().and_then(|g| g.clone());
        let Some(snap) = snap else {
            return;
        };
        let max_rows = self.compute_max_body_rows();
        let text = extract_plain_text_scrolled(
            &snap,
            self.crop,
            self.focus_tail,
            max_rows,
            self.scroll_offset,
        );
        if copy_text_to_clipboard(self.hwnd, &text) {
            self.copied_flash_label = "✓ 已复制当前终端文本到剪贴板";
            self.copied_flash_until = Some(Instant::now() + std::time::Duration::from_millis(1200));
            self.render_now();
        }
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

    fn layout_origin_and_header(&self) -> (f32, f32, f32, f32) {
        let dpi = self.dpi_scale().clamp(0.75, 3.0);
        let pad = self.content_pad_px() as f32;
        let inset_border = (2.2 * dpi).max(2.0);
        let header_h = HEADER_H_BASE * dpi;
        let body_left = pad + inset_border + BODY_INSET_X_BASE * dpi;
        let body_top = pad + inset_border + header_h + BODY_INSET_Y_BASE * dpi;
        (inset_border, header_h, body_left, body_top)
    }

    fn compute_max_body_rows(&self) -> usize {
        let (_, rh) = self.renderer.size();
        let dpi = self.dpi_scale().clamp(0.75, 3.0);
        let pad = self.content_pad_px() as f32;
        let (inset_border, _, _, body_top) = self.layout_origin_and_header();
        let cb = (rh as f32 - pad - inset_border).max(body_top + self.line_h);
        let body_h = (cb - body_top - 4.0 * dpi).max(self.line_h);
        (body_h / self.line_h).floor().max(1.0) as usize
    }

    fn header_buttons(&self, win_w: f32) -> [TermBtnRect; 6] {
        let dpi = self.dpi_scale().clamp(0.75, 3.0);
        let pad = self.content_pad_px() as f32;
        let (inset_border, header_h, _, _) = self.layout_origin_and_header();
        let btn_s = (20.0 * dpi).min(header_h - 4.0);
        let gap = 4.0 * dpi;
        let right_edge = win_w - pad - inset_border - 6.0 * dpi;
        let top = pad + inset_border + (header_h - btn_s) * 0.5;

        let mut out = [TermBtnRect {
            button: TermHudButton::Input,
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        }; 6];
        let count = TermHudButton::ALL.len();
        for (i, &btn) in TermHudButton::ALL.iter().enumerate() {
            let from_right = (count - 1 - i) as f32;
            let right = right_edge - from_right * (btn_s + gap);
            let left = right - btn_s;
            out[i] = TermBtnRect {
                button: btn,
                left,
                top,
                right,
                bottom: top + btn_s,
            };
        }
        out
    }

    fn hit_test_header_btn(&self, x: f32, y: f32) -> Option<TermHudButton> {
        let (rw, _) = self.renderer.size();
        for b in self.header_buttons(rw as f32) {
            if x >= b.left && x <= b.right && y >= b.top && y <= b.bottom {
                return Some(b.button);
            }
        }
        None
    }

    fn is_in_body_area(&self, y: i32) -> bool {
        let pad = self.content_pad_px() as f32;
        let (inset_border, header_h, _, _) = self.layout_origin_and_header();
        (y as f32) >= pad + inset_border + header_h
    }

    fn scale_by_wheel_rc(term_rc: &Rc<RefCell<Self>>, delta: i16) {
        let target = {
            let mut t = term_rc.borrow_mut();
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(t.hwnd, &mut rc) }.is_err() {
                None
            } else {
                let work = work_area_for_window(t.hwnd);
                let dpi = t.dpi_scale().clamp(0.75, 3.0);
                let pad = t.content_pad_px() as f32;
                let cur_cw = ((rc.right - rc.left) as f32 - pad * 2.0).max(120.0);
                let cur_ch = ((rc.bottom - rc.top) as f32 - pad * 2.0).max(80.0);
                let cx = (rc.left + rc.right) as f32 * 0.5;
                let cy = (rc.top + rc.bottom) as f32 * 0.5;

                let factor = if delta > 0 { 1.08 } else { 1.0 / 1.08 };
                let min_cw = 180.0 * dpi;
                let min_ch = 96.0 * dpi;
                let max_cw = ((work.width() as f32 - pad * 2.0) * 0.94).max(min_cw);
                let max_ch = ((work.height() as f32 - pad * 2.0) * 0.94).max(min_ch);

                let (new_cw, new_ch, new_font) = compute_terminal_wheel_zoom(
                    cur_cw,
                    cur_ch,
                    t.font_size,
                    factor,
                    min_cw,
                    min_ch,
                    max_cw,
                    max_ch,
                );
                let font_changed = t.apply_font_size_no_render(new_font, 0.05);
                let size_changed =
                    (new_cw - cur_cw).abs() >= 1.0 || (new_ch - cur_ch).abs() >= 1.0;
                if !size_changed {
                    if font_changed {
                        t.render_now();
                    }
                    None
                } else {
                    let new_w = new_cw + pad * 2.0;
                    let new_h = new_ch + pad * 2.0;
                    let left = (cx - new_w * 0.5).round() as i32;
                    let top = (cy - new_h * 0.5).round() as i32;
                    Some((t.hwnd, left, top, new_w.round() as i32, new_h.round() as i32))
                }
            }
        };
        if let Some((hwnd, left, top, nw, nh)) = target {
            unsafe {
                let _ = SetWindowPos(hwnd, None, left, top, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    fn resize_to_fit_crop_rc(term_rc: &Rc<RefCell<Self>>, row_count: usize, col_count: usize) {
        let target = {
            let t = term_rc.borrow();
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(t.hwnd, &mut rc) }.is_err() {
                None
            } else {
                let work = work_area_for_window(t.hwnd);
                let dpi = t.dpi_scale().clamp(0.75, 3.0);
                let pad = t.content_pad_px() as f32;
                let (inset_border, header_h, _, _) = t.layout_origin_and_header();
                let inset_x = BODY_INSET_X_BASE * dpi;
                let inset_y = BODY_INSET_Y_BASE * dpi;

                let target_cw = (col_count as f32 * t.cell_w
                    + (inset_border + inset_x) * 2.0
                    + 8.0 * dpi)
                    .clamp(240.0 * dpi, work.width() as f32 * 0.85);
                let target_ch = (row_count as f32 * t.line_h
                    + header_h
                    + (inset_border + inset_y) * 2.0
                    + 6.0 * dpi)
                    .clamp(100.0 * dpi, work.height() as f32 * 0.85);
                let nw = (target_cw + pad * 2.0).round() as i32;
                let nh = (target_ch + pad * 2.0).round() as i32;
                let max_left = (work.right - target_cw.round() as i32 - pad.round() as i32)
                    .max(work.left - pad.round() as i32);
                let max_top = (work.bottom - target_ch.round() as i32 - pad.round() as i32)
                    .max(work.top - pad.round() as i32);
                let left = rc.left.clamp(work.left - pad.round() as i32, max_left);
                let top = rc.top.clamp(work.top - pad.round() as i32, max_top);
                Some((t.hwnd, left, top, nw, nh))
            }
        };
        if let Some((hwnd, left, top, nw, nh)) = target {
            unsafe {
                let _ = SetWindowPos(hwnd, None, left, top, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    pub fn render_now(&mut self) {
        if !self.visible {
            return;
        }
        let snap = self.snapshot_slot.lock().ok().and_then(|g| g.clone());
        if let Some(s) = &snap {
            if !s.title.is_empty() && s.title != self.title {
                self.title = s.title.clone();
            }
            // 用户正在向上回看历史时，若后台产生新滚出历史行，则同步补偿滚动偏移，防止正在读的行跳动
            if s.history_anchor > self.last_history_anchor {
                let delta = (s.history_anchor - self.last_history_anchor) as usize;
                if self.scroll_offset > 0 {
                    self.scroll_offset = self.scroll_offset.saturating_add(delta);
                }
            }
            self.last_history_anchor = s.history_anchor;
        }

        let dpi = self.dpi_scale().clamp(0.75, 3.0);
        let pad = self.content_pad_px() as f32;
        let opacity = self.effective_opacity();
        let max_body_rows = self.compute_max_body_rows();

        let vis = snap.as_ref().map(|s| {
            resolve_visible_grid_scrolled(
                s,
                self.crop,
                self.focus_tail,
                max_body_rows,
                self.scroll_offset,
            )
        });
        let (rs, re, cs, ce, clamped_scroll, max_scroll, total_rows) = vis
            .map(|v| {
                (
                    v.row_start,
                    v.row_end,
                    v.col_start,
                    v.col_end,
                    v.scroll_offset,
                    v.max_scroll,
                    v.total_rows,
                )
            })
            .unwrap_or((0, 0, 0, 0, 0, 0, 0));
        self.scroll_offset = clamped_scroll;

        let (inset_border, header_h, body_left, body_top) = self.layout_origin_and_header();
        let (rw, rh) = self.renderer.size();
        let cr = (rw as f32 - pad - inset_border).max(body_left + self.cell_w);
        let cb = (rh as f32 - pad - inset_border).max(body_top + self.line_h);
        let body_right = (cr - 6.0 * dpi).max(body_left + self.cell_w);
        let body_bottom = (cb - 4.0 * dpi).max(body_top + self.line_h);

        self.last_grid = LastGridMetrics {
            body_left,
            body_top,
            body_right,
            body_bottom,
            cell_w: self.cell_w,
            line_h: self.line_h,
            row_start: rs,
            row_end: re,
            col_start: cs,
            col_end: ce,
            scroll_offset: clamped_scroll,
            max_scroll,
            total_rows,
        };

        // 计算当前终端光标在浮窗客户区中的精确像素位置，供中文 IME 候选框就近锚定
        let max_cx = ((rw as f32) - pad - inset_border - 20.0 * dpi).max(body_left);
        let max_cy = ((rh as f32) - pad - inset_border - self.line_h - 4.0 * dpi).max(body_top);
        let caret_pos = if let Some(s) = &snap {
            if s.cursor_row >= rs && s.cursor_row < re && s.cursor_col >= cs && s.cursor_col < ce {
                let cx = (body_left + ((s.cursor_col - cs) as f32) * self.cell_w).clamp(body_left, max_cx);
                let cy = (body_top + ((s.cursor_row - rs) as f32) * self.line_h).clamp(body_top, max_cy);
                (cx.round() as i32, cy.round() as i32)
            } else {
                // 光标落在裁剪区外时，稳稳锚定在当前可见正文最后一行左下位置
                let last_vis = re.saturating_sub(rs).saturating_sub(1);
                let cy = (body_top + (last_vis as f32) * self.line_h).clamp(body_top, max_cy);
                (body_left.round() as i32, cy.round() as i32)
            }
        } else {
            (body_left.round() as i32, body_top.round() as i32)
        };
        self.last_caret_px = caret_pos;
        if self.focused && self.input_enabled {
            self.sync_ime_position();
        }

        let params = RenderParams {
            crop_uv: CropUv::FULL,
            opacity,
            interact_enabled: false,
            paused: self.paused,
            click_through: self.click_through,
            hovered: self.hovered,
            shadow_enabled: self.shadow_enabled,
            content_pad: pad,
            edge_highlight: if self.click_through || self.cropping_mode {
                [0.0; 4]
            } else {
                self.hovered_edge
            },
            dpi_scale: dpi,
        };

        let border_override = if self.cropping_mode {
            Some([0.25, 0.78, 1.0, 0.96])
        } else if self.input_enabled && self.focused {
            Some([0.22, 0.88, 0.54, 0.96])
        } else if self.input_enabled {
            Some([0.22, 0.80, 0.52, 0.55])
        } else {
            None
        };

        let copied_flash = self.copied_flash_until.is_some_and(|t| Instant::now() < t);
        if !copied_flash {
            self.copied_flash_until = None;
        }
        let copied_flash_label = self.copied_flash_label;
        let selection = self.selection;
        let hovered_url_span = self
            .hovered_url
            .as_ref()
            .map(|(r, c0, c1, _)| (*r, *c0, *c1));
        let hovered = self.hovered;

        let header_btns = self.header_buttons(self.renderer.size().0 as f32);
        let hovered_btn = self.hud_hovered;
        let show_btns = self.hovered && !self.click_through && !self.cropping_mode;
        let title_str = self.title.clone();
        let crop_copy = self.crop;
        let cropping_mode = self.cropping_mode;
        let crop_drag = self.crop_drag_rect;
        let paused = self.paused;
        let input_enabled = self.input_enabled;
        let focused = self.focused;
        let click_through = self.click_through;
        let cell_w = self.cell_w;
        let line_h = self.line_h;
        let text_format = self.text_format.clone();
        let wide_char_format = self.wide_char_format.clone();
        let header_format = self.header_format.clone();
        let grid_metrics = self.last_grid;

        let _ = self
            .renderer
            .render_backdrop_with_d2d(&self.gfx, &params, border_override, |dc, win_w, win_h| {
                draw_terminal_content(
                    dc,
                    win_w,
                    win_h,
                    pad,
                    inset_border,
                    dpi,
                    opacity,
                    header_h,
                    body_left,
                    body_top,
                    cell_w,
                    line_h,
                    &text_format,
                    &wide_char_format,
                    &header_format,
                    snap.as_ref(),
                    &title_str,
                    paused,
                    input_enabled,
                    focused,
                    click_through,
                    hovered,
                    crop_copy,
                    cropping_mode,
                    crop_drag,
                    selection,
                    hovered_url_span,
                    copied_flash,
                    copied_flash_label,
                    show_btns,
                    &header_btns,
                    hovered_btn,
                    grid_metrics,
                )
            });
    }

    /// 同步系统输入法（IME 组合窗 + 候选窗 + Win32 Caret）到终端当前光标正下方，彻底防止输入法飞到屏幕角落。
    fn sync_ime_position(&self) {
        let (cx, cy) = self.last_caret_px;
        let lh = self.line_h.round().max(14.0) as i32;
        let cw = self.cell_w.round().max(8.0) as i32;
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
                        right: cx + cw,
                        bottom: cy + lh,
                    },
                };
                let _ = ImmSetCandidateWindow(himc, &cand);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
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
        let inside = pt.x >= rc.left + pad - outer_slop
            && pt.x < rc.right - pad + outer_slop
            && pt.y >= rc.top + pad - outer_slop
            && pt.y < rc.bottom - pad + outer_slop;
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

    fn show_context_menu(term_rc: &Rc<RefCell<Self>>) {
        let (
            hwnd,
            input_enabled,
            paused,
            has_crop,
            focus_tail,
            scrolled_up,
            click_through,
            shadow_enabled,
            topmost,
            pin_desktops,
            font_size,
            opacity,
        ) = {
            let t = term_rc.borrow();
            (
                t.hwnd,
                t.input_enabled,
                t.paused,
                t.crop.is_some(),
                t.focus_tail,
                t.scroll_offset > 0,
                t.click_through,
                t.shadow_enabled,
                t.always_on_top,
                t.pin_all_desktops,
                t.font_size,
                t.opacity,
            )
        };

        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let Ok(font_menu) = CreatePopupMenu() else {
                let _ = DestroyMenu(menu);
                return;
            };
            let Ok(opacity_menu) = CreatePopupMenu() else {
                let _ = DestroyMenu(font_menu);
                let _ = DestroyMenu(menu);
                return;
            };

            let fsz = font_size.round() as i32;
            for (id, label, checked) in [
                (CMD_FONT_10, w!("10 pt（紧凑）"), fsz <= 10),
                (CMD_FONT_11, w!("11 pt"), fsz == 11),
                (CMD_FONT_12, w!("12 pt（默认）"), fsz == 12),
                (CMD_FONT_14, w!("14 pt"), fsz == 13 || fsz == 14),
                (CMD_FONT_16, w!("16 pt（大字）"), fsz >= 15),
            ] {
                let flags = MF_STRING | if checked { MF_CHECKED } else { Default::default() };
                let _ = AppendMenuW(font_menu, flags, id as usize, label);
            }

            let pct = (opacity * 100.0).round() as i32;
            for (id, label, checked) in [
                (CMD_OPACITY_100, w!("100%（不透明）"), pct >= 96),
                (CMD_OPACITY_85, w!("85%"), (pct - 85).abs() <= 6),
                (CMD_OPACITY_70, w!("70%"), (pct - 70).abs() <= 6),
                (CMD_OPACITY_50, w!("50%"), (pct - 50).abs() <= 6),
                (CMD_OPACITY_30, w!("30%"), pct <= 38),
            ] {
                let flags = MF_STRING | if checked { MF_CHECKED } else { Default::default() };
                let _ = AppendMenuW(opacity_menu, flags, id as usize, label);
            }

            let _ = AppendMenuW(
                menu,
                MF_STRING | if input_enabled { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_INPUT as usize,
                w!("交互模式：滚动 / 划选复制 / 键盘输入（双击进入）"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if !scrolled_up { MF_GRAYED } else { Default::default() },
                CMD_SCROLL_BOTTOM as usize,
                w!("回到底部最新输出"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if paused { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_PAUSE as usize,
                if paused { w!("恢复实时跟踪") } else { w!("暂停更新") },
            );
            let _ = AppendMenuW(menu, MF_STRING, CMD_COPY_TEXT as usize, w!("复制当前显示文本"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_PASTE_TEXT as usize, w!("粘贴剪贴板文本到终端"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_START_CROP as usize,
                w!("框选裁剪终端区域"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if !has_crop { MF_GRAYED } else { Default::default() },
                CMD_RESET_CROP as usize,
                w!("重置裁剪为完整终端"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if focus_tail { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_FOCUS_TAIL as usize,
                w!("自动聚焦尾部最新输出"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_POPUP, font_menu.0 as usize, w!("字体大小（Alt+滚轮）"));
            let _ = AppendMenuW(menu, MF_POPUP, opacity_menu.0 as usize, w!("不透明度"));
            let _ = AppendMenuW(
                menu,
                MF_STRING | if shadow_enabled { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_SHADOW as usize,
                w!("显示背景阴影"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING | if click_through { MF_CHECKED } else { Default::default() },
                CMD_TOGGLE_CLICK_THROUGH as usize,
                w!("点击穿透（Ctrl+Alt+T 可解除）"),
            );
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
                MF_STRING,
                CMD_BOOKMARK as usize,
                w!("⭐ 收藏此终端浮窗（记住位置与裁剪）"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_CLOSE as usize, w!("关闭终端浮窗"));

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
            CMD_TOGGLE_INPUT => {
                let mut t = term_rc.borrow_mut();
                let next = !t.input_enabled;
                t.set_input_enabled(next);
            }
            CMD_SCROLL_BOTTOM => term_rc.borrow_mut().scroll_to_bottom(),
            CMD_TOGGLE_PAUSE => {
                let mut t = term_rc.borrow_mut();
                let next = !t.paused;
                t.set_paused(next);
            }
            CMD_COPY_TEXT => term_rc.borrow_mut().copy_visible_text(),
            CMD_PASTE_TEXT => term_rc.borrow_mut().paste_from_clipboard(),
            CMD_START_CROP => term_rc.borrow_mut().start_crop_mode(),
            CMD_RESET_CROP => term_rc.borrow_mut().reset_crop(),
            CMD_TOGGLE_FOCUS_TAIL => {
                let mut t = term_rc.borrow_mut();
                t.focus_tail = !t.focus_tail;
                t.render_now();
            }
            CMD_TOGGLE_CLICK_THROUGH => {
                let mut t = term_rc.borrow_mut();
                let next = !t.click_through;
                t.set_click_through(next);
            }
            CMD_TOGGLE_SHADOW => {
                let next = !term_rc.borrow().shadow_enabled;
                Self::set_shadow_enabled_rc(term_rc, next);
            }
            CMD_TOGGLE_TOPMOST => {
                let mut t = term_rc.borrow_mut();
                let next = !t.always_on_top;
                t.set_always_on_top(next);
            }
            CMD_TOGGLE_PIN_DESKTOPS => {
                let mut t = term_rc.borrow_mut();
                let next = !t.pin_all_desktops;
                t.set_pin_all_desktops(next);
            }
            CMD_BOOKMARK => {
                let (host, id) = {
                    let t = term_rc.borrow();
                    (t.host_hwnd, t.id)
                };
                unsafe {
                    let _ = PostMessageW(Some(host), WM_APP_BOOKMARK_REQUEST, WPARAM(id), LPARAM(1));
                }
            }
            CMD_FONT_10 => term_rc.borrow_mut().set_font_size(10.0),
            CMD_FONT_11 => term_rc.borrow_mut().set_font_size(11.0),
            CMD_FONT_12 => term_rc.borrow_mut().set_font_size(12.0),
            CMD_FONT_14 => term_rc.borrow_mut().set_font_size(14.0),
            CMD_FONT_16 => term_rc.borrow_mut().set_font_size(16.0),
            CMD_OPACITY_100 => term_rc.borrow_mut().set_opacity(1.0),
            CMD_OPACITY_85 => term_rc.borrow_mut().set_opacity(0.85),
            CMD_OPACITY_70 => term_rc.borrow_mut().set_opacity(0.70),
            CMD_OPACITY_50 => term_rc.borrow_mut().set_opacity(0.50),
            CMD_OPACITY_30 => term_rc.borrow_mut().set_opacity(0.30),
            CMD_CLOSE => unsafe {
                let _ = DestroyWindow(hwnd);
            },
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_terminal_content(
    dc: &ID2D1DeviceContext,
    win_w: f32,
    win_h: f32,
    pad: f32,
    inset_border: f32,
    dpi: f32,
    opacity: f32,
    header_h: f32,
    body_left: f32,
    body_top: f32,
    cell_w: f32,
    line_h: f32,
    text_format: &IDWriteTextFormat,
    wide_char_format: &IDWriteTextFormat,
    header_format: &IDWriteTextFormat,
    snap: Option<&TerminalSnapshot>,
    title: &str,
    paused: bool,
    input_enabled: bool,
    focused: bool,
    click_through: bool,
    hovered: bool,
    crop: Option<TerminalCrop>,
    cropping_mode: bool,
    crop_drag: Option<RectI>,
    selection: Option<TerminalSelection>,
    hovered_url: Option<(usize, usize, usize)>,
    copied_flash: bool,
    copied_flash_label: &str,
    show_btns: bool,
    header_btns: &[TermBtnRect; 6],
    hovered_btn: Option<TermHudButton>,
    grid: LastGridMetrics,
) -> Result<()> {
    let cl = pad + inset_border;
    let ct = pad + inset_border;
    let cr = (win_w - pad - inset_border).max(cl + 1.0);
    let cb = (win_h - pad - inset_border).max(ct + 1.0);
    let alpha = opacity.clamp(0.15, 1.0);

    unsafe {
        dc.PushAxisAlignedClip(
            &D2D_RECT_F {
                left: cl,
                top: ct,
                right: cr,
                bottom: cb,
            },
            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        );

        let bg_rgb = snap
            .map(|s| s.palette[0])
            .unwrap_or([0.047, 0.047, 0.047]);
        let body_bg = dc.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: bg_rgb[0],
                g: bg_rgb[1],
                b: bg_rgb[2],
                a: 0.96 * alpha,
            },
            None,
        )?;
        let header_bg = dc.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: (bg_rgb[0] + if input_enabled && focused { 0.03 } else { 0.045 }).min(1.0),
                g: (bg_rgb[1] + if input_enabled && focused { 0.09 } else { 0.052 }).min(1.0),
                b: (bg_rgb[2] + if input_enabled && focused { 0.06 } else { 0.072 }).min(1.0),
                a: 0.98 * alpha,
            },
            None,
        )?;
        let divider_brush = dc.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.09 * alpha,
            },
            None,
        )?;

        let r_inner = (8.0 * dpi).min((cr - cl) * 0.5).min((cb - ct) * 0.5);
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cl,
                    top: ct,
                    right: cr,
                    bottom: cb,
                },
                radiusX: r_inner,
                radiusY: r_inner,
            },
            &body_bg,
        );
        let hdr_bottom = (ct + header_h).min(cb);
        let r_hdr = r_inner.min((hdr_bottom - ct) * 0.5);
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cl,
                    top: ct,
                    right: cr,
                    bottom: hdr_bottom,
                },
                radiusX: r_hdr,
                radiusY: r_hdr,
            },
            &header_bg,
        );
        if hdr_bottom - ct > r_hdr {
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: cl,
                    top: hdr_bottom - r_hdr,
                    right: cr,
                    bottom: hdr_bottom,
                },
                &header_bg,
            );
        }
        dc.DrawLine(
            Vector2::new(cl, hdr_bottom),
            Vector2::new(cr, hdr_bottom),
            &divider_brush,
            1.0,
            None,
        );

        // 2. 顶部状态指示灯与动态标题
        let alive = snap.is_none_or(|s| s.alive);
        let dot_color = if click_through {
            D2D1_COLOR_F {
                r: 0.35,
                g: 0.75,
                b: 1.0,
                a: 0.95 * alpha,
            }
        } else if paused {
            D2D1_COLOR_F {
                r: 1.0,
                g: 0.76,
                b: 0.22,
                a: 0.95 * alpha,
            }
        } else if alive {
            D2D1_COLOR_F {
                r: 0.22,
                g: 0.88,
                b: 0.50,
                a: 0.95 * alpha,
            }
        } else {
            D2D1_COLOR_F {
                r: 0.56,
                g: 0.60,
                b: 0.66,
                a: 0.90 * alpha,
            }
        };
        let dot_brush = dc.CreateSolidColorBrush(&dot_color, None)?;
        let dot_x = cl + 12.0 * dpi;
        let dot_y = ct + header_h * 0.5;
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2::new(dot_x, dot_y),
                radiusX: 3.6 * dpi,
                radiusY: 3.6 * dpi,
            },
            &dot_brush,
        );

        let header_text_color = dc.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 0.90,
                g: 0.93,
                b: 0.98,
                a: 0.92 * alpha,
            },
            None,
        )?;
        let header_label = if copied_flash {
            copied_flash_label.to_string()
        } else if cropping_mode {
            if let Some((r0, r1, c0, c1)) = crop_drag.and_then(|s| grid.pixel_rect_to_grid_sel(s)) {
                format!(
                    "框选区域: {} 行 × {} 列  ·  松开确认 / 右键取消",
                    r1 - r0,
                    c1 - c0
                )
            } else {
                "拖拽框选需要保留的终端区域  ·  右键 / Esc 取消".to_string()
            }
        } else {
            let mut s = title.to_string();
            if input_enabled {
                if focused {
                    s.push_str("  [⌨ 交互中]");
                } else {
                    s.push_str("  [⌨ 点击正文交互]");
                }
            }
            if grid.scroll_offset > 0 {
                s.push_str(&format!("  [↑ -{}行]", grid.scroll_offset));
            }
            if !alive {
                s.push_str("  [已结束]");
            } else if paused {
                s.push_str("  [已暂停]");
            }
            if let Some(c) = crop {
                match c.anchor {
                    CropRowAnchor::FromBottom { .. } => s.push_str("  [裁剪·随底]"),
                    CropRowAnchor::Absolute { .. } => s.push_str("  [已裁剪]"),
                }
            }
            s
        };
        let title_right = if show_btns {
            (header_btns[0].left - 6.0 * dpi).max(dot_x + 20.0 * dpi)
        } else {
            cr - 10.0 * dpi
        };
        let title_wide: Vec<u16> = header_label.encode_utf16().collect();
        dc.DrawText(
            &title_wide,
            header_format,
            &D2D_RECT_F {
                left: dot_x + 9.0 * dpi,
                top: ct,
                right: title_right,
                bottom: hdr_bottom,
            },
            &header_text_color,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // 3. 悬停顶栏快捷按钮（⌨输入 / 暂停 / 复制 / 裁剪 / 穿透 / 关闭）
        if show_btns {
            let hover_bg = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.16,
                },
                None,
            )?;
            let close_hover_bg = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.90,
                    g: 0.26,
                    b: 0.28,
                    a: 0.85,
                },
                None,
            )?;
            let active_bg = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.22,
                    g: 0.56,
                    b: 0.96,
                    a: 0.55,
                },
                None,
            )?;
            let input_active_bg = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.18,
                    g: 0.78,
                    b: 0.46,
                    a: 0.65,
                },
                None,
            )?;
            let pause_active_bg = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.92,
                    g: 0.65,
                    b: 0.16,
                    a: 0.55,
                },
                None,
            )?;
            let icon_brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.95,
                    g: 0.97,
                    b: 1.0,
                    a: 0.95,
                },
                None,
            )?;

            for b in header_btns {
                let cx = (b.left + b.right) * 0.5;
                let cy = (b.top + b.bottom) * 0.5;
                let r = (b.right - b.left) * 0.5;
                let is_hov = hovered_btn == Some(b.button);

                let bg = match b.button {
                    TermHudButton::Close if is_hov => Some(&close_hover_bg),
                    TermHudButton::Input if input_enabled => Some(&input_active_bg),
                    TermHudButton::Pause if paused => Some(&pause_active_bg),
                    TermHudButton::Crop if crop.is_some() => Some(&active_bg),
                    TermHudButton::ClickThrough if click_through => Some(&active_bg),
                    _ if is_hov => Some(&hover_bg),
                    _ => None,
                };
                if let Some(brush) = bg {
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy),
                            radiusX: r,
                            radiusY: r,
                        },
                        brush,
                    );
                }

                let ir = r * 0.45;
                let sw = (1.45 * dpi).max(1.1);
                match b.button {
                    TermHudButton::Input => {
                        // 简洁键盘轮廓图标（圆角矩形 + 底部空格条）
                        let kw = ir * 1.12;
                        let kh = ir * 0.78;
                        dc.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: cx - kw,
                                    top: cy - kh,
                                    right: cx + kw,
                                    bottom: cy + kh,
                                },
                                radiusX: 1.5 * dpi,
                                radiusY: 1.5 * dpi,
                            },
                            &icon_brush,
                            sw,
                            None,
                        );
                        dc.DrawLine(
                            Vector2::new(cx - kw * 0.52, cy + kh * 0.35),
                            Vector2::new(cx + kw * 0.52, cy + kh * 0.35),
                            &icon_brush,
                            sw,
                            None,
                        );
                        for dx in [-0.45f32, 0.0, 0.45] {
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2::new(cx + kw * dx, cy - kh * 0.22),
                                    radiusX: 0.9 * dpi,
                                    radiusY: 0.9 * dpi,
                                },
                                &icon_brush,
                            );
                        }
                    }
                    TermHudButton::Pause => {
                        if paused {
                            let p0 = Vector2::new(cx - ir * 0.6, cy - ir);
                            let p1 = Vector2::new(cx + ir * 0.9, cy);
                            let p2 = Vector2::new(cx - ir * 0.6, cy + ir);
                            dc.DrawLine(p0, p1, &icon_brush, sw, None);
                            dc.DrawLine(p1, p2, &icon_brush, sw, None);
                            dc.DrawLine(p2, p0, &icon_brush, sw, None);
                        } else {
                            let bw = (1.9 * dpi).max(1.5);
                            let off = ir * 0.5;
                            dc.FillRectangle(
                                &D2D_RECT_F {
                                    left: cx - off - bw * 0.5,
                                    top: cy - ir,
                                    right: cx - off + bw * 0.5,
                                    bottom: cy + ir,
                                },
                                &icon_brush,
                            );
                            dc.FillRectangle(
                                &D2D_RECT_F {
                                    left: cx + off - bw * 0.5,
                                    top: cy - ir,
                                    right: cx + off + bw * 0.5,
                                    bottom: cy + ir,
                                },
                                &icon_brush,
                            );
                        }
                    }
                    TermHudButton::Copy => {
                        let d = ir * 0.85;
                        dc.DrawRectangle(
                            &D2D_RECT_F {
                                left: cx - d * 0.35,
                                top: cy - d * 0.35,
                                right: cx + d,
                                bottom: cy + d,
                            },
                            &icon_brush,
                            sw,
                            None,
                        );
                        dc.DrawLine(
                            Vector2::new(cx - d, cy + d * 0.4),
                            Vector2::new(cx - d, cy - d),
                            &icon_brush,
                            sw,
                            None,
                        );
                        dc.DrawLine(
                            Vector2::new(cx - d, cy - d),
                            Vector2::new(cx + d * 0.4, cy - d),
                            &icon_brush,
                            sw,
                            None,
                        );
                    }
                    TermHudButton::Crop => {
                        let l = cx - ir;
                        let t = cy - ir;
                        let rr = cx + ir;
                        let bt = cy + ir;
                        let inset = ir * 0.35;
                        dc.DrawLine(Vector2::new(l + inset, t), Vector2::new(l + inset, bt - inset), &icon_brush, sw, None);
                        dc.DrawLine(Vector2::new(l + inset, bt - inset), Vector2::new(rr, bt - inset), &icon_brush, sw, None);
                        dc.DrawLine(Vector2::new(l, t + inset), Vector2::new(rr - inset, t + inset), &icon_brush, sw, None);
                        dc.DrawLine(Vector2::new(rr - inset, t + inset), Vector2::new(rr - inset, bt), &icon_brush, sw, None);
                    }
                    TermHudButton::ClickThrough => {
                        dc.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2::new(cx, cy),
                                radiusX: ir,
                                radiusY: ir,
                            },
                            &icon_brush,
                            sw,
                            None,
                        );
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2::new(cx, cy),
                                radiusX: ir * 0.34,
                                radiusY: ir * 0.34,
                            },
                            &icon_brush,
                        );
                    }
                    TermHudButton::Close => {
                        let d = ir * 0.85;
                        dc.DrawLine(Vector2::new(cx - d, cy - d), Vector2::new(cx + d, cy + d), &icon_brush, sw, None);
                        dc.DrawLine(Vector2::new(cx + d, cy - d), Vector2::new(cx - d, cy + d), &icon_brush, sw, None);
                    }
                }
            }
        }

        // 4. 终端 16 色矢量正文渲染（逐列精确对齐，ASCII 合并、中文/符号按精确列锚定）
        if let Some(s) = snap {
            let mut palette_brushes = Vec::with_capacity(16);
            for rgb in s.palette {
                let b = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: rgb[0],
                        g: rgb[1],
                        b: rgb[2],
                        a: alpha,
                    },
                    None,
                )?;
                palette_brushes.push(b);
            }

            let lines = extract_lines(s, grid.row_start, grid.row_end, grid.col_start, grid.col_end);
            let body_right = grid.body_right;
            let body_bottom = grid.body_bottom;
            let sel_brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.22,
                    g: 0.54,
                    b: 0.96,
                    a: 0.44 * alpha,
                },
                None,
            )?;
            let url_brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.32,
                    g: 0.80,
                    b: 1.0,
                    a: 0.92 * alpha,
                },
                None,
            )?;

            dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: body_left,
                    top: body_top,
                    right: body_right,
                    bottom: body_bottom,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );

            for (row_idx, line) in lines.iter().enumerate() {
                let y = body_top + (row_idx as f32) * line_h;
                if y >= body_bottom {
                    break;
                }
                let abs_row = grid.row_start + row_idx;

                // 若当前行存在字符划选，先绘制柔和蓝色选区底色
                if let Some(sel) = selection {
                    if let Some((abs_c0, abs_c1)) = sel.col_range_for_row(abs_row, s.cols) {
                        let vis_c0 = abs_c0.max(grid.col_start);
                        let vis_c1 = abs_c1.min(grid.col_end);
                        if vis_c1 > vis_c0 {
                            let sx0 = body_left + ((vis_c0 - grid.col_start) as f32) * cell_w;
                            let sx1 = (body_left + ((vis_c1 - grid.col_start) as f32) * cell_w)
                                .min(body_right);
                            if sx1 > sx0 {
                                dc.FillRectangle(
                                    &D2D_RECT_F {
                                        left: sx0,
                                        top: y,
                                        right: sx1,
                                        bottom: y + line_h,
                                    },
                                    &sel_brush,
                                );
                            }
                        }
                    }
                }

                for span in &line.spans {
                    let span_x = body_left + (span.start_col as f32) * cell_w;
                    if span_x >= body_right {
                        break;
                    }
                    let span_w = (span.col_width as f32) * cell_w;

                    if span.bg_idx != 0 {
                        if let Some(bg_b) = palette_brushes.get(span.bg_idx as usize) {
                            dc.FillRectangle(
                                &D2D_RECT_F {
                                    left: span_x,
                                    top: y,
                                    right: (span_x + span_w).min(body_right),
                                    bottom: y + line_h,
                                },
                                bg_b,
                            );
                        }
                    }

                    if !span.text.chars().all(|c| c == ' ') {
                        let fg_idx = if span.fg_idx == 0 && span.bg_idx == 0 {
                            7
                        } else {
                            span.fg_idx as usize
                        };
                        if let Some(fg_b) = palette_brushes.get(fg_idx) {
                            for run in split_positioned_runs(span) {
                                let rx = body_left + (run.col as f32) * cell_w;
                                if rx >= body_right {
                                    break;
                                }
                                let wide: Vec<u16> = run.text.encode_utf16().collect();
                                if run.is_single_wide_or_non_ascii {
                                    let slot_w = (run.col_width as f32) * cell_w;
                                    dc.DrawText(
                                        &wide,
                                        wide_char_format,
                                        &D2D_RECT_F {
                                            left: rx - 1.0,
                                            top: y,
                                            right: rx + slot_w + 1.0,
                                            bottom: y + line_h + 2.0,
                                        },
                                        fg_b,
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        DWRITE_MEASURING_MODE_NATURAL,
                                    );
                                } else {
                                    dc.DrawText(
                                        &wide,
                                        text_format,
                                        &D2D_RECT_F {
                                            left: rx,
                                            top: y,
                                            right: body_right + cell_w * 4.0,
                                            bottom: y + line_h + 2.0,
                                        },
                                        fg_b,
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        DWRITE_MEASURING_MODE_NATURAL,
                                    );
                                }
                            }
                        }
                    }
                }
                // 按住 Ctrl 悬停在 URL 上时绘制青蓝色下划线提示可点击打开
                if let Some((url_row, uc0, uc1)) = hovered_url {
                    if url_row == abs_row {
                        let vc0 = uc0.max(grid.col_start);
                        let vc1 = uc1.min(grid.col_end);
                        if vc1 > vc0 {
                            let ux0 = body_left + ((vc0 - grid.col_start) as f32) * cell_w;
                            let ux1 = (body_left + ((vc1 - grid.col_start) as f32) * cell_w)
                                .min(body_right);
                            let uy = y + line_h - (1.5 * dpi).max(1.0);
                            dc.DrawLine(
                                Vector2::new(ux0, uy),
                                Vector2::new(ux1, uy),
                                &url_brush,
                                (1.2 * dpi).max(1.0),
                                None,
                            );
                        }
                    }
                }
            }

            // 光标指示：输入聚焦态显示醒目竖块光标，观察态显示细下划线
            if s.alive
                && s.cursor_row >= grid.row_start
                && s.cursor_row < grid.row_end
                && s.cursor_col >= grid.col_start
                && s.cursor_col < grid.col_end
            {
                let cx = body_left + ((s.cursor_col - grid.col_start) as f32) * cell_w;
                let cy = body_top + ((s.cursor_row - grid.row_start) as f32) * line_h;
                let cur_color = if input_enabled && focused {
                    D2D1_COLOR_F {
                        r: 0.25,
                        g: 0.92,
                        b: 0.56,
                        a: 0.75 * alpha,
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 0.35,
                        g: 0.85,
                        b: 1.0,
                        a: 0.85 * alpha,
                    }
                };
                let cur_brush = dc.CreateSolidColorBrush(&cur_color, None)?;
                if input_enabled && focused {
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: cx,
                            top: cy + 1.0,
                            right: cx + (2.4 * dpi).max(2.0),
                            bottom: cy + line_h - 1.0,
                        },
                        &cur_brush,
                    );
                } else {
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: cx,
                            top: cy + line_h - (2.0 * dpi).max(1.5),
                            right: cx + cell_w,
                            bottom: cy + line_h,
                        },
                        &cur_brush,
                    );
                }
            }

            // 右侧极简滚动条（内容超出可视高度时显示）
            if let Some((track, thumb)) = grid.scrollbar_rects(dpi) {
                let track_brush = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: if input_enabled || hovered {
                            0.08 * alpha
                        } else {
                            0.03 * alpha
                        },
                    },
                    None,
                )?;
                let thumb_alpha = if input_enabled {
                    0.58 * alpha
                } else if hovered {
                    0.42 * alpha
                } else {
                    0.22 * alpha
                };
                let thumb_brush = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: if grid.scroll_offset > 0 { 0.35 } else { 0.85 },
                        g: if grid.scroll_offset > 0 { 0.82 } else { 0.90 },
                        b: if grid.scroll_offset > 0 { 1.0 } else { 0.96 },
                        a: thumb_alpha,
                    },
                    None,
                )?;
                let r_bar = (track.right - track.left) * 0.5;
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: track,
                        radiusX: r_bar,
                        radiusY: r_bar,
                    },
                    &track_brush,
                );
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: thumb,
                        radiusX: r_bar,
                        radiusY: r_bar,
                    },
                    &thumb_brush,
                );
            }

            // 交互态向上回看历史时，右下角显示小巧「↓ 底部」悬浮按钮，一键回到最新输出
            if input_enabled && !cropping_mode {
                if let Some(btn_rc) = grid.jump_bottom_rect(dpi) {
                    let pill_bg = dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 0.12,
                            g: 0.24,
                            b: 0.36,
                            a: 0.88 * alpha,
                        },
                        None,
                    )?;
                    let pill_border = dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 0.32,
                            g: 0.78,
                            b: 1.0,
                            a: 0.72 * alpha,
                        },
                        None,
                    )?;
                    let pill_text = dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 0.92,
                            g: 0.97,
                            b: 1.0,
                            a: 0.96 * alpha,
                        },
                        None,
                    )?;
                    let rr = (btn_rc.bottom - btn_rc.top) * 0.5;
                    let rrect = D2D1_ROUNDED_RECT {
                        rect: btn_rc,
                        radiusX: rr,
                        radiusY: rr,
                    };
                    dc.FillRoundedRectangle(&rrect, &pill_bg);
                    dc.DrawRoundedRectangle(&rrect, &pill_border, (1.0 * dpi).max(1.0), None);
                    let label: Vec<u16> = "↓ 底部".encode_utf16().collect();
                    dc.DrawText(
                        &label,
                        header_format,
                        &D2D_RECT_F {
                            left: btn_rc.left + 10.0 * dpi,
                            top: btn_rc.top,
                            right: btn_rc.right - 4.0 * dpi,
                            bottom: btn_rc.bottom,
                        },
                        &pill_text,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            dc.PopAxisAlignedClip();
        }

        // 5. 终端交互式行列框选裁剪遮罩（实时吸附到整数字符网格，所见即所得）
        if cropping_mode {
            let dim_brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.48,
                },
                None,
            )?;
            let accent_brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.28,
                    g: 0.82,
                    b: 1.0,
                    a: 0.96,
                },
                None,
            )?;
            let body_t = hdr_bottom;
            if let Some((r0, r1, c0, c1)) = crop_drag.and_then(|s| grid.pixel_rect_to_grid_sel(s)) {
                let snapped = grid.grid_sel_to_pixel_rect(r0, r1, c0, c1);
                let sl = snapped.left.clamp(cl, cr);
                let st = snapped.top.clamp(body_t, cb);
                let sr = snapped.right.clamp(sl + 1.0, cr);
                let sb = snapped.bottom.clamp(st + 1.0, cb);
                dc.FillRectangle(&D2D_RECT_F { left: cl, top: body_t, right: cr, bottom: st }, &dim_brush);
                dc.FillRectangle(&D2D_RECT_F { left: cl, top: sb, right: cr, bottom: cb }, &dim_brush);
                dc.FillRectangle(&D2D_RECT_F { left: cl, top: st, right: sl, bottom: sb }, &dim_brush);
                dc.FillRectangle(&D2D_RECT_F { left: sr, top: st, right: cr, bottom: sb }, &dim_brush);
                dc.DrawRectangle(
                    &D2D_RECT_F {
                        left: sl,
                        top: st,
                        right: sr,
                        bottom: sb,
                    },
                    &accent_brush,
                    2.0 * dpi,
                    None,
                );
            } else {
                dc.FillRectangle(&D2D_RECT_F { left: cl, top: body_t, right: cr, bottom: cb }, &dim_brush);
            }
        }

        dc.PopAxisAlignedClip();
    }

    Ok(())
}

fn create_mono_formats(
    gfx: &GraphicsDevice,
    px_size: f32,
) -> Result<(IDWriteTextFormat, IDWriteTextFormat, f32, f32)> {
    let size = px_size.clamp(9.0, 36.0);
    let make_fmt = |center: bool| -> Result<IDWriteTextFormat> {
        unsafe {
            let f = gfx
                .dwrite_factory
                .CreateTextFormat(
                    w!("Cascadia Mono"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )
                .or_else(|_| {
                    gfx.dwrite_factory.CreateTextFormat(
                        w!("Consolas"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("zh-CN"),
                    )
                })?;
            let _ = f.SetTextAlignment(if center {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            });
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(f)
        }
    };

    let fmt = make_fmt(false)?;
    let wide_fmt = make_fmt(true)?;

    let sample: [u16; 1] = [b'M' as u16];
    let (cell_w, line_h) = unsafe {
        if let Ok(layout) = gfx
            .dwrite_factory
            .CreateTextLayout(&sample, &fmt, 200.0, 200.0)
        {
            let mut metrics = Default::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                (
                    metrics.widthIncludingTrailingWhitespace.max(size * 0.55),
                    (metrics.height * 1.12).max(size * 1.28),
                )
            } else {
                (size * 0.60, size * 1.35)
            }
        } else {
            (size * 0.60, size * 1.35)
        }
    };

    Ok((fmt, wide_fmt, cell_w, line_h))
}

fn create_header_format(gfx: &GraphicsDevice, px_size: f32) -> Result<IDWriteTextFormat> {
    let fmt = unsafe {
        let f = gfx.dwrite_factory.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            px_size.clamp(10.0, 24.0),
            w!("zh-CN"),
        )?;
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        f
    };
    Ok(fmt)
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

fn work_area_for_rect(rect: RectI) -> RectI {
    unsafe {
        let pt = POINT {
            x: (rect.left + rect.right) / 2,
            y: (rect.top + rect.bottom) / 2,
        };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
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

fn register_term_class() -> Result<()> {
    let mut reg_res: Result<()> = Ok(());
    REGISTER_ONCE.call_once(|| {
        reg_res = (|| -> Result<()> {
            let hinstance = unsafe { GetModuleHandleW(None)? };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(term_wnd_proc),
                hInstance: hinstance.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
                lpszClassName: TERM_CLASS_NAME,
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

fn borrow_term_rc(hwnd: HWND) -> Option<Rc<RefCell<TerminalWindow>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<TerminalWindow>;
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

fn open_external_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

unsafe extern "system" fn term_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_QUICK_REFRESH);
        }
        let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) }
            as *const RefCell<TerminalWindow>;
        if !ptr.is_null() {
            let rc = unsafe { Rc::from_raw(ptr) };
            let (id, host_hwnd) = {
                let t = rc.borrow();
                t.poller.unsubscribe(t.id);
                (t.id, t.host_hwnd)
            };
            drop(rc);
            unsafe {
                let _ = PostMessageW(
                    Some(host_hwnd),
                    WM_APP_TERM_DESTROYED,
                    WPARAM(id),
                    LPARAM(0),
                );
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let Some(term_rc) = borrow_term_rc(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_APP_TERM_UPDATED => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.render_now();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_QUICK_REFRESH {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_QUICK_REFRESH);
                }
                if let Ok(mut t) = term_rc.try_borrow_mut() {
                    t.refresh_snapshot_now();
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.focused = true;
                let lh = t.line_h.round().max(14.0) as i32;
                unsafe {
                    let _ = CreateCaret(hwnd, None, 1, lh);
                }
                t.sync_ime_position();
                t.render_now();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            unsafe {
                let _ = DestroyCaret();
            }
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.focused = false;
                t.pending_high_surrogate = None;
                t.render_now();
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION => {
            if let Ok(t) = term_rc.try_borrow() {
                if t.input_enabled {
                    t.sync_ime_position();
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

            let (cropping_mode, pad, dpi_scale, in_btn) = {
                let t = term_rc.borrow();
                let btn = t.hovered
                    && !t.click_through
                    && t.hit_test_header_btn(pt.x as f32, pt.y as f32).is_some();
                (t.cropping_mode, t.content_pad_px(), t.dpi_scale(), btn)
            };

            let cl = pad;
            let ct = pad;
            let cr = w - pad;
            let cb = h - pad;
            let outer_slop = (4.0 * dpi_scale).round() as i32;
            let inner_band = (7.0 * dpi_scale).round() as i32;

            if pt.x < cl - outer_slop
                || pt.x >= cr + outer_slop
                || pt.y < ct - outer_slop
                || pt.y >= cb + outer_slop
            {
                return LRESULT(HTTRANSPARENT as isize);
            }
            if cropping_mode || in_btn {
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
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                if !t.tracking_nc_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    t.tracking_nc_mouse = true;
                }
                if !t.click_through && !t.cropping_mode {
                    let next_edge = edge_highlight_from_ht(wparam.0);
                    if !t.hovered || t.hovered_edge != next_edge || t.hud_hovered.is_some() {
                        t.hovered = true;
                        t.hovered_edge = next_edge;
                        t.hud_hovered = None;
                        t.render_now();
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCMOUSELEAVE => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.tracking_nc_mouse = false;
                t.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.capture_corner_zoom_anchor();
            }
            LRESULT(0)
        }
        WM_SIZING => {
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            let rect_ptr = lparam.0 as *mut RECT;
            if !rect_ptr.is_null() {
                if let Some(edge) = ResizeEdge::from_wmsz(wparam.0) {
                    let is_corner = matches!(
                        edge,
                        ResizeEdge::TopLeft
                            | ResizeEdge::TopRight
                            | ResizeEdge::BottomLeft
                            | ResizeEdge::BottomRight
                    );
                    if let Ok(mut t) = term_rc.try_borrow_mut() {
                        let dpi = t.dpi_scale().clamp(0.75, 3.0);
                        let pad = t.content_pad_px();
                        let min_cw = 180.0 * dpi;
                        let min_ch = 96.0 * dpi;
                        let cur = unsafe { *rect_ptr };
                        let raw = RectI::new(cur.left, cur.top, cur.right, cur.bottom);

                        if is_corner && !shift_down {
                            let anchor = t
                                .corner_zoom_anchor
                                .or_else(|| t.capture_corner_zoom_anchor());
                            if let Some(anchor) = anchor {
                                let work = work_area_for_window(hwnd);
                                let max_cw =
                                    ((work.width() - pad * 2) as f32 * 0.96).max(min_cw);
                                let max_ch =
                                    ((work.height() - pad * 2) as f32 * 0.96).max(min_ch);
                                let (adjusted, new_font) = compute_terminal_corner_zoom(
                                    raw, edge, anchor, pad, min_cw, min_ch, max_cw, max_ch,
                                );
                                t.apply_font_size_no_render(new_font, 0.08);
                                unsafe {
                                    (*rect_ptr).left = adjusted.left;
                                    (*rect_ptr).top = adjusted.top;
                                    (*rect_ptr).right = adjusted.right;
                                    (*rect_ptr).bottom = adjusted.bottom;
                                }
                            }
                        } else {
                            // 拖四边或按住 Shift 拖角：自由调整可视行列（不改字号），仅限制最小尺寸防压扁
                            t.corner_zoom_anchor = None;
                            let adjusted = clamp_free_resize_rect(
                                raw,
                                edge,
                                min_cw.round() as i32 + pad * 2,
                                min_ch.round() as i32 + pad * 2,
                            );
                            unsafe {
                                (*rect_ptr).left = adjusted.left;
                                (*rect_ptr).top = adjusted.top;
                                (*rect_ptr).right = adjusted.right;
                                (*rect_ptr).bottom = adjusted.bottom;
                            }
                        }
                    }
                }
            }
            LRESULT(1)
        }
        WM_EXITSIZEMOVE => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.corner_zoom_anchor = None;
                t.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.scrollbar_dragging = false;
                t.selecting_text = false;
                t.press_client_px = None;
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = loword_i32(lparam.0 as usize) as u32;
            if hit == HTCLIENT {
                enum CursorKind {
                    Default,
                    Cross,
                    Hand,
                    IBeam,
                }
                let kind = {
                    let t = term_rc.borrow();
                    let mut pt = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut pt) };
                    let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                    if t.cropping_mode {
                        CursorKind::Cross
                    } else if t.input_enabled && t.is_in_body_area(pt.y) {
                        if t.hit_test_jump_bottom(pt.x as f32, pt.y as f32)
                            || t.hovered_url.is_some()
                        {
                            CursorKind::Hand
                        } else if t.hit_test_scrollbar(pt.x as f32, pt.y as f32) {
                            CursorKind::Default
                        } else {
                            CursorKind::IBeam
                        }
                    } else {
                        CursorKind::Default
                    }
                };
                let idc = match kind {
                    CursorKind::Cross => Some(IDC_CROSS),
                    CursorKind::Hand => Some(IDC_HAND),
                    CursorKind::IBeam => Some(IDC_IBEAM),
                    CursorKind::Default => None,
                };
                if let Some(res_id) = idc {
                    if let Ok(cur) = unsafe { LoadCursorW(None, res_id) } {
                        unsafe {
                            SetCursor(Some(cur));
                        }
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZE => {
            let new_w = loword_i32(lparam.0 as usize).max(1) as u32;
            let new_h = hiword_i32(lparam.0 as usize).max(1) as u32;
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                let gfx = Rc::clone(&t.gfx);
                let _ = t.renderer.resize(&gfx, new_w, new_h);
                t.render_now();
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
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                let dpi = t.dpi_scale();
                if let Ok((fmt, wfmt, cw, lh)) = create_mono_formats(&t.gfx, t.font_size * dpi) {
                    t.text_format = fmt;
                    t.wide_char_format = wfmt;
                    t.cell_w = cw;
                    t.line_h = lh;
                }
                if let Ok(hfmt) = create_header_format(&t.gfx, 12.0 * dpi) {
                    t.header_format = hfmt;
                }
                t.render_now();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let mut need_render = false;
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                if !t.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    t.tracking_mouse = true;
                }
                if t.hovered_edge != [0.0; 4] {
                    t.hovered_edge = [0.0; 4];
                    need_render = true;
                }

                let pad = t.content_pad_px();
                let (rw, rh) = t.renderer.size();
                let (inset_border, header_h, _, _) = t.layout_origin_and_header();
                let header_bottom = (pad as f32 + inset_border + header_h).round() as i32;

                if t.cropping_mode {
                    if let Some((ax, ay)) = t.crop_anchor {
                        let nx = mx.clamp(pad, (rw as i32 - pad).max(pad + 1));
                        let ny = my.clamp(header_bottom, (rh as i32 - pad).max(header_bottom + 1));
                        t.crop_drag_rect = Some(RectI::from_points(ax, ay, nx, ny));
                        need_render = true;
                    }
                } else if t.scrollbar_dragging {
                    t.scroll_from_scrollbar_y(my as f32);
                    return LRESULT(0);
                } else if t.selecting_text {
                    // 拖拽划选超出正文上下沿时顺带平滑滚动历史
                    if (my as f32) < t.last_grid.body_top && t.scroll_offset < t.last_grid.max_scroll {
                        t.scroll_offset = (t.scroll_offset + 1).min(t.last_grid.max_scroll);
                        need_render = true;
                    } else if (my as f32) > t.last_grid.body_bottom && t.scroll_offset > 0 {
                        t.scroll_offset = t.scroll_offset.saturating_sub(1);
                        need_render = true;
                    }
                    if let Some((ar, ac)) = t.last_grid.pixel_to_selection_pos(mx, my) {
                        if let Some(sel) = t.selection.as_mut() {
                            if sel.active_row != ar || sel.active_col != ac {
                                sel.active_row = ar;
                                sel.active_col = ac;
                                need_render = true;
                            }
                        }
                    }
                } else if !t.click_through {
                    let next_btn = t.hit_test_header_btn(mx as f32, my as f32);
                    if !t.hovered || t.hud_hovered != next_btn {
                        t.hovered = true;
                        t.hud_hovered = next_btn;
                        need_render = true;
                    }

                    // 交互态下按住 Ctrl 悬停在 URL 上时实时高亮下划线
                    let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                    let next_url = if t.input_enabled && ctrl_down && t.is_in_body_area(my) {
                        t.last_grid.pixel_to_cell(mx, my).and_then(|(r, c)| {
                            let snap = t.snapshot_slot.lock().ok().and_then(|g| g.clone())?;
                            find_url_at(&snap, r, c).map(|(url, c0, c1)| (r, c0, c1, url))
                        })
                    } else {
                        None
                    };
                    if t.hovered_url != next_url {
                        t.hovered_url = next_url;
                        need_render = true;
                    }
                }

                if need_render {
                    t.render_now();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut t) = term_rc.try_borrow_mut() {
                t.tracking_mouse = false;
                if t.hovered_url.take().is_some() {
                    t.render_now();
                }
                t.clear_hover_if_cursor_outside();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let mut t = term_rc.borrow_mut();
            if t.cropping_mode || t.click_through {
                return LRESULT(0);
            }
            if t.hit_test_header_btn(mx as f32, my as f32).is_some() {
                return LRESULT(0);
            }
            if !t.input_enabled {
                // 观察态双击浮窗任意非按钮区 → 进入交互态（可滚动、划选复制、点击交互元素与键盘输入）
                t.set_input_enabled(true);
            } else if !t.is_in_body_area(my) {
                // 交互态双击标题栏 → 退出交互态
                t.set_input_enabled(false);
            } else {
                // 交互态双击正文：命中单词则整词选中便于复制；双击纯空白区则退出交互态
                let word_sel = t.last_grid.pixel_to_cell(mx, my).and_then(|(r, c)| {
                    let snap = t.snapshot_slot.lock().ok().and_then(|g| g.clone())?;
                    find_word_col_bounds(&snap, r, c).map(|(c0, c1)| TerminalSelection {
                        anchor_row: r,
                        anchor_col: c0,
                        active_row: r,
                        active_col: c1,
                    })
                });
                if let Some(sel) = word_sel {
                    t.selecting_text = false;
                    t.press_client_px = None;
                    t.selection = Some(sel);
                    t.render_now();
                } else {
                    t.set_input_enabled(false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);

            enum Action {
                DragMove,
                StartSelectText,
                StartScrollbarDrag,
                JumpBottom,
                StartCropDrag,
                ToggleInput,
                Pause,
                Copy,
                Crop,
                ClickThrough,
                Close,
            }

            let action = {
                let mut t = term_rc.borrow_mut();
                if t.cropping_mode {
                    let pad = t.content_pad_px();
                    let (rw, rh) = t.renderer.size();
                    let (inset_border, header_h, _, _) = t.layout_origin_and_header();
                    let header_bottom = (pad as f32 + inset_border + header_h).round() as i32;
                    let sx = mx.clamp(pad, (rw as i32 - pad).max(pad + 1));
                    let sy = my.clamp(header_bottom, (rh as i32 - pad).max(header_bottom + 1));
                    t.crop_anchor = Some((sx, sy));
                    t.crop_drag_rect = Some(RectI::new(sx, sy, sx, sy));
                    t.render_now();
                    Action::StartCropDrag
                } else {
                    match t.hit_test_header_btn(mx as f32, my as f32) {
                        Some(TermHudButton::Input) => Action::ToggleInput,
                        Some(TermHudButton::Pause) => Action::Pause,
                        Some(TermHudButton::Copy) => Action::Copy,
                        Some(TermHudButton::Crop) => Action::Crop,
                        Some(TermHudButton::ClickThrough) => Action::ClickThrough,
                        Some(TermHudButton::Close) => Action::Close,
                        None if t.input_enabled && t.is_in_body_area(my) => {
                            if t.hit_test_jump_bottom(mx as f32, my as f32) {
                                Action::JumpBottom
                            } else if t.hit_test_scrollbar(mx as f32, my as f32) {
                                t.scrollbar_dragging = true;
                                t.scroll_from_scrollbar_y(my as f32);
                                Action::StartScrollbarDrag
                            } else {
                                t.press_client_px = Some((mx, my));
                                if let Some((ar, ac)) = t.last_grid.pixel_to_selection_pos(mx, my) {
                                    t.selecting_text = true;
                                    t.selection = Some(TerminalSelection {
                                        anchor_row: ar,
                                        anchor_col: ac,
                                        active_row: ar,
                                        active_col: ac,
                                    });
                                    t.render_now();
                                } else if t.selection.take().is_some() {
                                    t.render_now();
                                }
                                Action::StartSelectText
                            }
                        }
                        None => Action::DragMove,
                    }
                }
            };

            match action {
                Action::StartCropDrag | Action::StartScrollbarDrag => unsafe {
                    SetCapture(hwnd);
                },
                Action::JumpBottom => {
                    term_rc.borrow_mut().scroll_to_bottom();
                }
                Action::StartSelectText => unsafe {
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                    SetCapture(hwnd);
                },
                Action::ToggleInput => {
                    let mut t = term_rc.borrow_mut();
                    let next = !t.input_enabled;
                    t.set_input_enabled(next);
                }
                Action::Pause => {
                    let mut t = term_rc.borrow_mut();
                    let next = !t.paused;
                    t.set_paused(next);
                }
                Action::Copy => {
                    let _ = term_rc.borrow_mut().copy_selection_or_visible(false);
                }
                Action::Crop => term_rc.borrow_mut().start_crop_mode(),
                Action::ClickThrough => {
                    let mut t = term_rc.borrow_mut();
                    let next = !t.click_through;
                    t.set_click_through(next);
                }
                Action::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                Action::DragMove => unsafe {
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
            let mx = loword_i32(lparam.0 as usize);
            let my = hiword_i32(lparam.0 as usize);
            let mut fit_size: Option<(usize, usize)> = None;
            let mut open_url: Option<String> = None;
            let mut tui_click: Option<(u32, u16, u16)> = None;

            if let Ok(mut t) = term_rc.try_borrow_mut() {
                if t.cropping_mode && t.crop_anchor.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if let Some(sel) = t.crop_drag_rect.take() {
                        if sel.width() >= 10 && sel.height() >= 8 {
                            if let Some((r0, r1, c0, c1)) = t.last_grid.pixel_rect_to_grid_sel(sel) {
                                let snap_opt = t.snapshot_slot.lock().ok().and_then(|s| s.clone());
                                if let Some(snap) = snap_opt {
                                    let new_crop = build_crop_from_grid_selection(
                                        &snap,
                                        t.last_grid.row_start,
                                        t.last_grid.col_start,
                                        r0,
                                        r1,
                                        c0,
                                        c1,
                                    );
                                    t.crop = Some(new_crop);
                                    t.scroll_offset = 0;
                                    fit_size = Some((r1 - r0, c1 - c0));
                                }
                            }
                        }
                    }
                    t.finish_crop_mode();
                    t.render_now();
                } else if t.scrollbar_dragging {
                    t.scrollbar_dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                } else if t.selecting_text {
                    t.selecting_text = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let press_pt = t.press_client_px.take();
                    let is_click = press_pt.is_some_and(|(dx, dy)| {
                        (mx - dx).abs().max((my - dy).abs()) <= 3
                    });
                    if is_click {
                        // 纯单击：清空空选区；支持 Ctrl+点击打开 URL，或向启用鼠标交互的 TUI 转发单击
                        t.selection = None;
                        let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                        if let Some((r, c)) = t.last_grid.pixel_to_cell(mx, my) {
                            let snap_opt = t.snapshot_slot.lock().ok().and_then(|s| s.clone());
                            if let Some(snap) = snap_opt {
                                if ctrl_down {
                                    if let Some((url, _, _)) = find_url_at(&snap, r, c) {
                                        open_url = Some(url);
                                    }
                                } else if r >= snap.viewport_top_row
                                    && r < snap.viewport_top_row + snap.viewport_rows
                                {
                                    let vp_row = (r - snap.viewport_top_row) as u16;
                                    let vp_col = c.min(snap.cols.saturating_sub(1)) as u16;
                                    tui_click = Some((t.shell_pid, vp_col, vp_row));
                                }
                            }
                        }
                        t.render_now();
                    } else if t.selection.is_some_and(|s| s.is_empty()) {
                        t.selection = None;
                        t.render_now();
                    }
                }
            }

            if let Some(url) = open_url {
                open_external_url(&url);
            } else if let Some((pid, vp_col, vp_row)) = tui_click {
                if send_terminal_mouse_click(pid, vp_col, vp_row) {
                    term_rc.borrow().schedule_quick_refresh();
                }
            }
            if let Some((rows, cols)) = fit_size {
                TerminalWindow::resize_to_fit_crop_rc(&term_rc, rows, cols);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let handled = {
                let mut t = term_rc.borrow_mut();
                if t.cropping_mode {
                    t.finish_crop_mode();
                    t.render_now();
                    true
                } else if t.input_enabled && t.selection.is_some_and(|s| !s.is_empty()) {
                    // 交互态存在文字选区时，右键直接复制选区并清空选区（与 Windows Terminal 一致）
                    t.copy_selection_or_visible(true)
                } else {
                    false
                }
            };
            if !handled {
                TerminalWindow::show_context_menu(&term_rc);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let scan = ((lparam.0 >> 16) & 0xFF) as u16;

            // 处于框选裁剪模式时 Esc 优先取消裁剪
            if vk == 0x1B && term_rc.borrow().cropping_mode {
                let mut t = term_rc.borrow_mut();
                t.finish_crop_mode();
                t.render_now();
                return LRESULT(0);
            }

            let input_on = term_rc.borrow().input_enabled;
            if !input_on {
                return LRESULT(0);
            }

            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            // Shift+PgUp / Shift+PgDn：在交互态下按页快速翻看历史（不发往终端）
            if shift && !ctrl && !alt && (vk == 0x21 || vk == 0x22) {
                let mut t = term_rc.borrow_mut();
                let page = t.compute_max_body_rows().saturating_sub(2).max(3) as isize;
                t.scroll_by_lines(if vk == 0x21 { page } else { -page });
                return LRESULT(0);
            }

            // Ctrl+C：有文字选区时复制选中文本并拦截中断信号；无选区时放行到 WM_CHAR 发送真正的 ^C
            if ctrl && !shift && !alt && vk == b'C' as u16 {
                let copied = term_rc.borrow_mut().copy_selection_or_visible(true);
                if copied {
                    term_rc.borrow_mut().suppress_next_ctrl_c_char = true;
                    return LRESULT(0);
                }
            }

            // Ctrl+V：直接粘贴剪贴板文本到后台目标终端
            if ctrl && !alt && vk == b'V' as u16 {
                term_rc.borrow_mut().paste_from_clipboard();
                return LRESULT(0);
            }
            // Ctrl+Shift+C：有选区复制选区，无选区复制当前显示的终端文本
            if ctrl && shift && !alt && vk == b'C' as u16 {
                let _ = term_rc.borrow_mut().copy_selection_or_visible(false);
                return LRESULT(0);
            }

            // 仅在此处发送不产生 WM_CHAR 的导航/功能键与 Shift+Tab，字符及 Ctrl+字母统一交 WM_CHAR 防重复
            let is_nav_key = matches!(
                vk,
                0x21..=0x28 // PgUp, PgDn, End, Home, Left, Up, Right, Down
                | 0x2D      // Insert
                | 0x2E      // Delete
                | 0x70..=0x7B // F1..F12
            ) || (vk == 0x09 && shift);

            if is_nav_key {
                let pid = {
                    let mut t = term_rc.borrow_mut();
                    t.scroll_to_bottom();
                    t.shell_pid
                };
                if send_terminal_key(pid, vk, scan, 0, ctrl, alt, shift) {
                    term_rc.borrow().schedule_quick_refresh();
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let unit = wparam.0 as u16;
            let scan = ((lparam.0 >> 16) & 0xFF) as u16;

            let (input_on, pid) = {
                let t = term_rc.borrow();
                (t.input_enabled && !t.cropping_mode, t.shell_pid)
            };
            if !input_on {
                return LRESULT(0);
            }

            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            // 拦截已在 WM_KEYDOWN 中作为“复制选区”消费掉的 Ctrl+C
            if unit == 0x03 {
                let mut t = term_rc.borrow_mut();
                if t.suppress_next_ctrl_c_char {
                    t.suppress_next_ctrl_c_char = false;
                    return LRESULT(0);
                }
            }
            // 过滤已在 WM_KEYDOWN 中处理的 Ctrl+V (0x16) 与 Ctrl+Shift+C (0x03+shift)
            if (unit == 0x16 && ctrl && !alt) || (unit == 0x03 && ctrl && shift && !alt) {
                return LRESULT(0);
            }
            // Shift+Tab 已在 WM_KEYDOWN 发出，跳过后续重复 WM_CHAR
            if unit == 0x09 && shift {
                return LRESULT(0);
            }

            // 处理 UTF-16 代理对（如 Emoji / 扩展区汉字）
            if (0xD800..=0xDBFF).contains(&unit) {
                if let Ok(mut t) = term_rc.try_borrow_mut() {
                    t.pending_high_surrogate = Some(unit);
                }
                return LRESULT(0);
            }
            if (0xDC00..=0xDFFF).contains(&unit) {
                let high = term_rc.borrow_mut().pending_high_surrogate.take();
                if let Some(hi) = high {
                    term_rc.borrow_mut().scroll_to_bottom();
                    let s = String::from_utf16_lossy(&[hi, unit]);
                    if send_terminal_text(pid, &s) {
                        term_rc.borrow().schedule_quick_refresh();
                    }
                }
                return LRESULT(0);
            }

            let sent = match unit {
                0x08 => send_terminal_key(pid, 0x08, scan, 0x08, ctrl, alt, shift), // Backspace
                0x09 => send_terminal_key(pid, 0x09, scan, 0x09, ctrl, alt, shift), // Tab
                0x0D => send_terminal_key(pid, 0x0D, scan, 0x0D, ctrl, alt, shift), // Enter
                0x1B => send_terminal_key(pid, 0x1B, scan, 0x1B, ctrl, alt, shift), // Escape
                0x01..=0x1A if ctrl => {
                    // Ctrl+A..Z（如 Ctrl+C = 0x03, Ctrl+D = 0x04, Ctrl+L = 0x0C）
                    let vk = (b'A' as u16) + (unit - 1);
                    send_terminal_key(pid, vk, scan, unit, true, alt, shift)
                }
                u if u >= 0x20 => {
                    let s = String::from_utf16_lossy(&[u]);
                    send_terminal_text(pid, &s)
                }
                _ => false,
            };

            if sent {
                let mut t = term_rc.borrow_mut();
                t.selection = None;
                t.scroll_to_bottom();
                t.schedule_quick_refresh();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            const MK_CONTROL_FLAG: u32 = 0x0008;
            const MK_SHIFT_FLAG: u32 = 0x0004;
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let keys = (wparam.0 & 0xFFFF) as u32;
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
            let shift_down =
                (keys & MK_SHIFT_FLAG) != 0 || unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            if (keys & MK_CONTROL_FLAG) != 0 {
                if let Ok(mut t) = term_rc.try_borrow_mut() {
                    let step = if delta > 0 { 0.05 } else { -0.05 };
                    let next = t.effective_opacity() + step;
                    t.set_opacity(next);
                }
            } else if alt_down {
                if let Ok(mut t) = term_rc.try_borrow_mut() {
                    let step = if delta > 0 { 1.0 } else { -1.0 };
                    let next = t.font_size + step;
                    t.set_font_size(next);
                }
            } else if shift_down {
                TerminalWindow::scale_by_wheel_rc(&term_rc, delta);
            } else {
                let is_interact = term_rc.borrow().input_enabled;
                if is_interact {
                    if let Ok(mut t) = term_rc.try_borrow_mut() {
                        // 每 120 格滚轮平滑滚动 3 行（每 40 delta 滚 1 行，兼容高精度触摸板）
                        t.wheel_accum += delta as i32;
                        let lines = t.wheel_accum / 40;
                        if lines != 0 {
                            t.wheel_accum -= lines * 40;
                            t.scroll_by_lines(lines as isize);
                        }
                    }
                } else {
                    TerminalWindow::scale_by_wheel_rc(&term_rc, delta);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 计算终端等比缩放的合法缩放倍数区间 `[min_scale, max_scale]`，
/// 同时满足字号上下限、最小窗口尺寸与工作区最大尺寸约束，并确保 `1.0` 始终合法避免起手跳变。
fn compute_terminal_scale_bounds(
    start_cw: f32,
    start_ch: f32,
    start_font: f32,
    min_cw: f32,
    min_ch: f32,
    max_cw: f32,
    max_ch: f32,
) -> (f32, f32) {
    let sw = start_cw.max(1.0);
    let sh = start_ch.max(1.0);
    let sf = start_font.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);

    let font_min_scale = MIN_FONT_SIZE_PT / sf;
    let font_max_scale = MAX_FONT_SIZE_PT / sf;
    let size_min_scale = (min_cw / sw).max(min_ch / sh);
    let size_max_scale = (max_cw / sw).min(max_ch / sh);

    let min_scale = font_min_scale.max(size_min_scale).min(1.0);
    let max_scale = font_max_scale.min(size_max_scale).max(1.0);
    (min_scale, max_scale)
}

/// 终端浮窗四角拖拽等比缩放：保持起点宽高比与对角锚点不变，同步按缩放倍数计算目标字号。
fn compute_terminal_corner_zoom(
    raw_rect: RectI,
    edge: ResizeEdge,
    anchor: CornerZoomAnchor,
    pad: i32,
    min_cw: f32,
    min_ch: f32,
    max_cw: f32,
    max_ch: f32,
) -> (RectI, f32) {
    let sw = anchor.start_content_w.max(1.0);
    let sh = anchor.start_content_h.max(1.0);
    let sf = anchor.start_font_size.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);

    let (min_scale, max_scale) =
        compute_terminal_scale_bounds(sw, sh, sf, min_cw, min_ch, max_cw, max_ch);

    let raw_cw = (raw_rect.width() - pad * 2).max(1) as f32;
    let raw_ch = (raw_rect.height() - pad * 2).max(1) as f32;
    let scale = (raw_cw / sw).max(raw_ch / sh).clamp(min_scale, max_scale);

    let new_w = (sw * scale).round().max(1.0) as i32 + pad * 2;
    let new_h = (sh * scale).round().max(1.0) as i32 + pad * 2;
    let new_font = (sf * scale).clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);

    let adjusted = match edge {
        ResizeEdge::TopLeft => {
            RectI::new(raw_rect.right - new_w, raw_rect.bottom - new_h, raw_rect.right, raw_rect.bottom)
        }
        ResizeEdge::TopRight => {
            RectI::new(raw_rect.left, raw_rect.bottom - new_h, raw_rect.left + new_w, raw_rect.bottom)
        }
        ResizeEdge::BottomLeft => {
            RectI::new(raw_rect.right - new_w, raw_rect.top, raw_rect.right, raw_rect.top + new_h)
        }
        ResizeEdge::BottomRight => {
            RectI::new(raw_rect.left, raw_rect.top, raw_rect.left + new_w, raw_rect.top + new_h)
        }
        _ => raw_rect,
    };

    (adjusted, new_font)
}

/// 终端浮窗滚轮等比缩放：窗口宽高与字号按同一缩放倍数联动变化，避免撞边后宽高比变形。
fn compute_terminal_wheel_zoom(
    cur_cw: f32,
    cur_ch: f32,
    cur_font: f32,
    factor: f32,
    min_cw: f32,
    min_ch: f32,
    max_cw: f32,
    max_ch: f32,
) -> (f32, f32, f32) {
    let (min_scale, max_scale) =
        compute_terminal_scale_bounds(cur_cw, cur_ch, cur_font, min_cw, min_ch, max_cw, max_ch);
    let scale = factor.clamp(min_scale, max_scale);
    let new_cw = cur_cw * scale;
    let new_ch = cur_ch * scale;
    let new_font = (cur_font * scale).clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);
    (new_cw, new_ch, new_font)
}

/// 终端浮窗自由拖边（或 Shift+拖角）的最小尺寸钳制，保持对应固定边不动。
fn clamp_free_resize_rect(raw: RectI, edge: ResizeEdge, min_w: i32, min_h: i32) -> RectI {
    let mut r = raw;
    if r.width() < min_w {
        match edge {
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => {
                r.left = r.right - min_w;
            }
            _ => {
                r.right = r.left + min_w;
            }
        }
    }
    if r.height() < min_h {
        match edge {
            ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => {
                r.top = r.bottom - min_h;
            }
            _ => {
                r.bottom = r.top + min_h;
            }
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_zoom_scales_window_and_font_proportionally() {
        let pad = 14;
        let anchor = CornerZoomAnchor {
            start_content_w: 600.0,
            start_content_h: 360.0,
            start_font_size: 12.0,
        };
        // 拖动右下角放大至 1.5 倍
        let raw = RectI::new(100, 100, 100 + 900 + pad * 2, 100 + 540 + pad * 2);
        let (adj, font) = compute_terminal_corner_zoom(
            raw,
            ResizeEdge::BottomRight,
            anchor,
            pad,
            180.0,
            96.0,
            1800.0,
            1000.0,
        );
        assert_eq!(adj.left, 100);
        assert_eq!(adj.top, 100);
        assert_eq!(adj.width() - pad * 2, 900);
        assert_eq!(adj.height() - pad * 2, 540);
        assert!((font - 18.0).abs() < 0.01);
    }

    #[test]
    fn corner_zoom_bottom_left_keeps_top_right_anchored_and_clamps_to_font_bounds() {
        let pad = 14;
        let anchor = CornerZoomAnchor {
            start_content_w: 600.0,
            start_content_h: 360.0,
            start_font_size: 12.0,
        };
        // 拖动左下角疯狂往外拉到超过最大字号（32pt -> 2.6667x）
        let right = 2500;
        let top = 100;
        let raw = RectI::new(right - 2200 - pad * 2, top, right, top + 1400 + pad * 2);
        let (adj, font) = compute_terminal_corner_zoom(
            raw,
            ResizeEdge::BottomLeft,
            anchor,
            pad,
            180.0,
            96.0,
            3000.0,
            2000.0,
        );
        assert_eq!(adj.right, right);
        assert_eq!(adj.top, top);
        assert!((font - MAX_FONT_SIZE_PT).abs() < 0.01);
        // 窗口宽应停在 600 * (32 / 12) = 1600，绝不继续空拉
        assert_eq!(adj.width() - pad * 2, 1600);
        assert_eq!(adj.height() - pad * 2, 960);

        // 拖动左下角往内缩小到低于最小字号（6.5pt）
        let raw_small = RectI::new(right - 100 - pad * 2, top, right, top + 60 + pad * 2);
        let (adj_small, font_small) = compute_terminal_corner_zoom(
            raw_small,
            ResizeEdge::BottomLeft,
            anchor,
            pad,
            180.0,
            96.0,
            3000.0,
            2000.0,
        );
        assert_eq!(adj_small.right, right);
        assert_eq!(adj_small.top, top);
        assert!((font_small - MIN_FONT_SIZE_PT).abs() < 0.01);
        assert_eq!(adj_small.width() - pad * 2, 325);
        assert_eq!(adj_small.height() - pad * 2, 195);
    }

    #[test]
    fn wheel_zoom_preserves_aspect_and_clamps_jointly() {
        let (cw, ch, font) = compute_terminal_wheel_zoom(
            600.0,
            360.0,
            12.0,
            1.08,
            180.0,
            96.0,
            1800.0,
            1000.0,
        );
        assert!((cw / ch - 600.0 / 360.0).abs() < 1e-4);
        assert!((font - 12.0 * 1.08).abs() < 1e-3);

        // 接近屏幕上限时宽高同步受限，比例不畸变
        let (cw2, ch2, font2) = compute_terminal_wheel_zoom(
            900.0,
            540.0,
            18.0,
            1.5,
            180.0,
            96.0,
            1080.0,
            800.0,
        );
        assert!((cw2 - 1080.0).abs() < 1e-3);
        assert!((ch2 - 648.0).abs() < 1e-3);
        assert!((font2 - 21.6).abs() < 1e-3);
    }

    #[test]
    fn free_resize_clamps_minimum_without_moving_opposite_edges() {
        let r = clamp_free_resize_rect(RectI::new(350, 260, 400, 300), ResizeEdge::TopLeft, 200, 120);
        assert_eq!(r, RectI::new(200, 180, 400, 300));
    }
}
