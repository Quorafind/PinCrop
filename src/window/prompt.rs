//! 现代深色 Fluent 风格原生输入弹窗：
//! Win11 沉浸深色圆角外框 + Direct2D/DirectWrite 抗锯齿圆角输入框与悬停按钮 + 原生 IME 编辑框。

use std::sync::Once;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F},
                D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_HWND_RENDER_TARGET_PROPERTIES,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, ID2D1HwndRenderTarget,
            },
            DirectWrite::{
                DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteTextFormat,
            },
            Dwm::{
                DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
                DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
                DEFAULT_PITCH, DEFAULT_QUALITY, DeleteObject, EndPaint, FF_DONTCARE, FW_NORMAL,
                GetMonitorInfoW, HBRUSH, HGDIOBJ, HDC, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SetBkColor,
                SetTextColor,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_SETSEL, WM_MOUSELEAVE},
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::{
                SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EN_KILLFOCUS,
                EN_SETFOCUS, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect, GetCursorPos,
                GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, HMENU,
                IDC_ARROW, IDC_HAND, LoadCursorW, MSG, RegisterClassExW, SW_SHOW, SendMessageW,
                SetCursor, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage,
                WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETFONT,
                WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_SYSMENU,
                WS_TABSTOP, WS_VISIBLE,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::graphics::device::GraphicsDevice;

const PROMPT_CLASS: PCWSTR = w!("WinFloat.ModernNamePrompt");
static REGISTER_ONCE: Once = Once::new();

const ID_EDIT: usize = 101;

// 配色（BGR for COLORREF: 0x00BBGGRR）
const BG_RGB: [f32; 3] = [0x1B as f32 / 255.0, 0x1E as f32 / 255.0, 0x26 as f32 / 255.0];
const BG_COLORREF: u32 = 0x00261E1B;
const BORDER_COLORREF: u32 = 0x00473831;
const CAPTION_TEXT_COLORREF: u32 = 0x00F5EDE9;
const EDIT_BG_COLORREF: u32 = 0x001B1512; // #12151B
const EDIT_TEXT_COLORREF: u32 = 0x00FAF6F4; // #F4F6FA

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptBtn {
    Ok,
    Cancel,
}

struct PromptLayout {
    pad_x: f32,
    heading_top: f32,
    sub_top: f32,
    input_box: D2D_RECT_F,
    ok_btn: D2D_RECT_F,
    cancel_btn: D2D_RECT_F,
    dpi: f32,
}

impl PromptLayout {
    fn compute(client_w: f32, client_h: f32, dpi: f32) -> Self {
        let s = dpi.clamp(0.85, 3.0);
        let pad_x = 24.0 * s;
        let heading_top = 18.0 * s;
        let sub_top = 42.0 * s;
        let input_top = 72.0 * s;
        let input_h = 38.0 * s;
        let btn_h = 34.0 * s;
        let btn_gap = 10.0 * s;
        let ok_w = 96.0 * s;
        let cancel_w = 82.0 * s;
        let btn_bottom = (client_h - 18.0 * s).max(input_top + input_h + btn_h + 14.0 * s);
        let btn_top = btn_bottom - btn_h;
        let right = client_w - pad_x;

        let cancel_btn = D2D_RECT_F {
            left: right - cancel_w,
            top: btn_top,
            right,
            bottom: btn_bottom,
        };
        let ok_btn = D2D_RECT_F {
            left: cancel_btn.left - btn_gap - ok_w,
            top: btn_top,
            right: cancel_btn.left - btn_gap,
            bottom: btn_bottom,
        };

        Self {
            pad_x,
            heading_top,
            sub_top,
            input_box: D2D_RECT_F {
                left: pad_x,
                top: input_top,
                right,
                bottom: input_top + input_h,
            },
            ok_btn,
            cancel_btn,
            dpi: s,
        }
    }

    fn hit_btn(&self, x: f32, y: f32) -> Option<PromptBtn> {
        if hit_rect(self.ok_btn, x, y) {
            Some(PromptBtn::Ok)
        } else if hit_rect(self.cancel_btn, x, y) {
            Some(PromptBtn::Cancel)
        } else {
            None
        }
    }
}

fn hit_rect(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

struct PromptState {
    hwnd: HWND,
    edit_hwnd: HWND,
    edit_brush: HBRUSH,
    rt: Option<ID2D1HwndRenderTarget>,
    heading_fmt: IDWriteTextFormat,
    sub_fmt: IDWriteTextFormat,
    btn_fmt: IDWriteTextFormat,
    heading: String,
    subtitle: String,
    layout: PromptLayout,
    edit_focused: bool,
    hovered: Option<PromptBtn>,
    pressed: Option<PromptBtn>,
    tracking_mouse: bool,
    done: bool,
    accepted: bool,
    result: Option<String>,
}

impl PromptState {
    fn render(&self) {
        let Some(rt) = &self.rt else {
            return;
        };
        let s = self.layout.dpi;

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: BG_RGB[0],
                g: BG_RGB[1],
                b: BG_RGB[2],
                a: 1.0,
            }));

            let client_w = self.layout.input_box.right + self.layout.pad_x;

            // 1. 主标题与副说明
            if let Ok(white) = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.95,
                    g: 0.96,
                    b: 0.99,
                    a: 0.98,
                },
                None,
            ) {
                let w_head: Vec<u16> = self.heading.encode_utf16().collect();
                rt.DrawText(
                    &w_head,
                    &self.heading_fmt,
                    &D2D_RECT_F {
                        left: self.layout.pad_x,
                        top: self.layout.heading_top,
                        right: client_w - self.layout.pad_x,
                        bottom: self.layout.heading_top + 24.0 * s,
                    },
                    &white,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            if let Ok(muted) = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.58,
                    g: 0.63,
                    b: 0.71,
                    a: 0.95,
                },
                None,
            ) {
                let w_sub: Vec<u16> = self.subtitle.encode_utf16().collect();
                rt.DrawText(
                    &w_sub,
                    &self.sub_fmt,
                    &D2D_RECT_F {
                        left: self.layout.pad_x,
                        top: self.layout.sub_top,
                        right: client_w - self.layout.pad_x,
                        bottom: self.layout.sub_top + 22.0 * s,
                    },
                    &muted,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // 2. 抗锯齿圆角暗色输入框外壳
            if let (Ok(in_bg), Ok(in_stroke)) = (
                rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0x12 as f32 / 255.0,
                        g: 0x15 as f32 / 255.0,
                        b: 0x1B as f32 / 255.0,
                        a: 1.0,
                    },
                    None,
                ),
                rt.CreateSolidColorBrush(
                    &if self.edit_focused {
                        D2D1_COLOR_F {
                            r: 0.24,
                            g: 0.72,
                            b: 1.0,
                            a: 0.95,
                        }
                    } else {
                        D2D1_COLOR_F {
                            r: 0.22,
                            g: 0.26,
                            b: 0.34,
                            a: 1.0,
                        }
                    },
                    None,
                ),
            ) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: self.layout.input_box,
                    radiusX: 8.0 * s,
                    radiusY: 8.0 * s,
                };
                rt.FillRoundedRectangle(&rr, &in_bg);
                rt.DrawRoundedRectangle(
                    &rr,
                    &in_stroke,
                    if self.edit_focused { 1.6 * s } else { 1.0 * s },
                    None,
                );
            }

            // 3. 主按钮「保存」
            let ok_color = if self.pressed == Some(PromptBtn::Ok) {
                D2D1_COLOR_F {
                    r: 0.13,
                    g: 0.45,
                    b: 0.85,
                    a: 1.0,
                }
            } else if self.hovered == Some(PromptBtn::Ok) {
                D2D1_COLOR_F {
                    r: 0.28,
                    g: 0.62,
                    b: 1.0,
                    a: 1.0,
                }
            } else {
                D2D1_COLOR_F {
                    r: 0.17,
                    g: 0.54,
                    b: 0.97,
                    a: 1.0,
                }
            };
            if let (Ok(bg), Ok(fg)) = (
                rt.CreateSolidColorBrush(&ok_color, None),
                rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.98,
                    },
                    None,
                ),
            ) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: self.layout.ok_btn,
                    radiusX: 7.0 * s,
                    radiusY: 7.0 * s,
                };
                rt.FillRoundedRectangle(&rr, &bg);
                let label: Vec<u16> = "保存".encode_utf16().collect();
                rt.DrawText(
                    &label,
                    &self.btn_fmt,
                    &self.layout.ok_btn,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // 4. 次按钮「取消」
            let cancel_color = if self.pressed == Some(PromptBtn::Cancel) {
                D2D1_COLOR_F {
                    r: 0.14,
                    g: 0.17,
                    b: 0.22,
                    a: 1.0,
                }
            } else if self.hovered == Some(PromptBtn::Cancel) {
                D2D1_COLOR_F {
                    r: 0.21,
                    g: 0.25,
                    b: 0.32,
                    a: 1.0,
                }
            } else {
                D2D1_COLOR_F {
                    r: 0.16,
                    g: 0.19,
                    b: 0.25,
                    a: 1.0,
                }
            };
            if let (Ok(bg), Ok(stroke), Ok(fg)) = (
                rt.CreateSolidColorBrush(&cancel_color, None),
                rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.27,
                        g: 0.31,
                        b: 0.40,
                        a: 1.0,
                    },
                    None,
                ),
                rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.85,
                        g: 0.88,
                        b: 0.94,
                        a: 0.95,
                    },
                    None,
                ),
            ) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: self.layout.cancel_btn,
                    radiusX: 7.0 * s,
                    radiusY: 7.0 * s,
                };
                rt.FillRoundedRectangle(&rr, &bg);
                rt.DrawRoundedRectangle(&rr, &stroke, 1.0 * s, None);
                let label: Vec<u16> = "取消".encode_utf16().collect();
                rt.DrawText(
                    &label,
                    &self.btn_fmt,
                    &self.layout.cancel_btn,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            let _ = rt.EndDraw(None, None);
        }
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

/// 弹出居中的现代深色圆角命名输入弹窗。
pub fn prompt_text(
    gfx: &GraphicsDevice,
    window_title: &str,
    heading: &str,
    subtitle: &str,
    default_text: &str,
) -> Option<String> {
    register_prompt_class();

    let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
        return None;
    };

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (cx, cy) = if unsafe { GetMonitorInfoW(mon, &mut mi).as_bool() } {
        let w = mi.rcWork;
        ((w.left + w.right) / 2, (w.top + w.bottom) / 2)
    } else {
        (960, 540)
    };

    let base_client_w = 456;
    let base_client_h = 176;
    let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_TOPMOST;

    let title_w = to_wide(window_title);
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            ex_style,
            PROMPT_CLASS,
            PCWSTR(title_w.as_ptr()),
            style,
            cx - base_client_w / 2,
            cy - base_client_h / 2,
            base_client_w,
            base_client_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }) else {
        return None;
    };

    // 启用 Win11 原生暗色沉浸标题栏、圆角与统一深色描边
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
            &BG_COLORREF as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &BORDER_COLORREF as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &CAPTION_TEXT_COLORREF as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }

    let dpi_u = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let dpi = dpi_u as f32 / 96.0;
    let cw = (base_client_w as f32 * dpi).round() as i32;
    let ch = (base_client_h as f32 * dpi).round() as i32;

    let mut adj = RECT {
        left: 0,
        top: 0,
        right: cw,
        bottom: ch,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut adj, style, false, ex_style, dpi_u);
        let win_w = adj.right - adj.left;
        let win_h = adj.bottom - adj.top;
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            hwnd,
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
            cx - win_w / 2,
            cy - win_h / 2,
            win_w,
            win_h,
            windows::Win32::UI::WindowsAndMessaging::SWP_FRAMECHANGED,
        );
    }

    let mut crc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut crc) };
    let actual_cw = (crc.right - crc.left).max(1) as u32;
    let actual_ch = (crc.bottom - crc.top).max(1) as u32;
    let layout = PromptLayout::compute(actual_cw as f32, actual_ch as f32, dpi);

    // 嵌在圆角输入框内部正中的无边框原生 EDIT（继承完整中文 IME / 剪贴板体验）
    let font_px = (16.0 * dpi).round() as i32;
    let edit_font = unsafe {
        CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            DEFAULT_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        )
    };
    let edit_brush = unsafe { CreateSolidBrush(COLORREF(EDIT_BG_COLORREF)) };

    let edit_pad_x = (12.0 * dpi).round();
    let edit_h = (22.0 * dpi).round();
    let edit_y = layout.input_box.top + ((layout.input_box.bottom - layout.input_box.top) - edit_h) * 0.5;
    let default_w = to_wide(default_text);
    let Ok(edit_hwnd) = (unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR(default_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            (layout.input_box.left + edit_pad_x).round() as i32,
            edit_y.round() as i32,
            ((layout.input_box.right - layout.input_box.left) - edit_pad_x * 2.0)
                .max(60.0)
                .round() as i32,
            edit_h as i32,
            Some(hwnd),
            Some(HMENU(ID_EDIT as *mut _)),
            Some(hinstance.into()),
            None,
        )
    }) else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(edit_brush.0));
            let _ = DeleteObject(HGDIOBJ(edit_font.0));
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };

    unsafe {
        SendMessageW(
            edit_hwnd,
            WM_SETFONT,
            Some(WPARAM(edit_font.0 as usize)),
            Some(LPARAM(1)),
        );
    }

    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let hwnd_rt_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: actual_cw,
            height: actual_ch,
        },
        ..Default::default()
    };
    let rt = unsafe {
        gfx.d2d_factory
            .CreateHwndRenderTarget(&rt_props, &hwnd_rt_props)
            .ok()
    };

    let (Ok(heading_fmt), Ok(sub_fmt), Ok(btn_fmt)) = (
        make_text_fmt(gfx, 15.5 * dpi, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
        make_text_fmt(gfx, 12.5 * dpi, DWRITE_FONT_WEIGHT_NORMAL, false),
        make_text_fmt(gfx, 13.5 * dpi, DWRITE_FONT_WEIGHT_MEDIUM, true),
    ) else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(edit_brush.0));
            let _ = DeleteObject(HGDIOBJ(edit_font.0));
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };

    let mut state = Box::new(PromptState {
        hwnd,
        edit_hwnd,
        edit_brush,
        rt,
        heading_fmt,
        sub_fmt,
        btn_fmt,
        heading: heading.to_string(),
        subtitle: subtitle.to_string(),
        layout,
        edit_focused: true,
        hovered: None,
        pressed: None,
        tracking_mouse: false,
        done: false,
        accepted: false,
        result: None,
    });
    let state_ptr = &mut *state as *mut PromptState;

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit_hwnd));
        SendMessageW(edit_hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }

    let mut msg = MSG::default();
    unsafe {
        while !state.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == VK_RETURN.0 as usize {
                    accept_prompt(state_ptr);
                    continue;
                } else if msg.wParam.0 == VK_ESCAPE.0 as usize {
                    (*state_ptr).done = true;
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        // 先释放 Direct2D RenderTarget 再销毁 HWND
        state.rt = None;
        let _ = DestroyWindow(hwnd);
        if !edit_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(edit_brush.0));
        }
        if !edit_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(edit_font.0));
        }
    }

    if state.accepted {
        state
            .result
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    }
}

fn make_text_fmt(
    gfx: &GraphicsDevice,
    size_px: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    center: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let f = gfx.dwrite_factory.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_px.clamp(10.0, 32.0),
            w!("zh-CN"),
        )?;
        let _ = f.SetTextAlignment(if center {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = f.SetParagraphAlignment(if center {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        });
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        Ok(f)
    }
}

unsafe fn accept_prompt(state_ptr: *mut PromptState) {
    let st = unsafe { &mut *state_ptr };
    let len = unsafe { GetWindowTextLengthW(st.edit_hwnd) }.max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let got = unsafe { GetWindowTextW(st.edit_hwnd, &mut buf) } as usize;
    st.result = Some(String::from_utf16_lossy(&buf[..got.min(len)]));
    st.accepted = true;
    st.done = true;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_prompt_class() {
    REGISTER_ONCE.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(prompt_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PROMPT_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn loword_i32(v: usize) -> i32 {
    (v & 0xFFFF) as i16 as i32
}

fn hiword_i32(v: usize) -> i32 {
    ((v >> 16) & 0xFFFF) as i16 as i32
}

unsafe extern "system" fn prompt_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PromptState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let st = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            st.render();
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLORREF(EDIT_TEXT_COLORREF));
                SetBkColor(hdc, COLORREF(EDIT_BG_COLORREF));
            }
            LRESULT(st.edit_brush.0 as isize)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == ID_EDIT {
                if code == EN_SETFOCUS {
                    st.edit_focused = true;
                    st.redraw();
                } else if code == EN_KILLFOCUS {
                    st.edit_focused = false;
                    st.redraw();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !st.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                st.tracking_mouse = true;
            }
            let mx = loword_i32(lparam.0 as usize) as f32;
            let my = hiword_i32(lparam.0 as usize) as f32;
            let next = st.layout.hit_btn(mx, my);
            if next != st.hovered {
                st.hovered = next;
                st.redraw();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.tracking_mouse = false;
            if st.hovered.is_some() || st.pressed.is_some() {
                st.hovered = None;
                st.pressed = None;
                st.redraw();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if st.hovered.is_some() {
                if let Ok(cur) = unsafe { LoadCursorW(None, IDC_HAND) } {
                    unsafe {
                        SetCursor(Some(cur));
                    }
                    return LRESULT(1);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let mx = loword_i32(lparam.0 as usize) as f32;
            let my = hiword_i32(lparam.0 as usize) as f32;
            if let Some(btn) = st.layout.hit_btn(mx, my) {
                st.pressed = Some(btn);
                st.redraw();
            } else if hit_rect(st.layout.input_box, mx, my) {
                unsafe {
                    let _ = SetFocus(Some(st.edit_hwnd));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mx = loword_i32(lparam.0 as usize) as f32;
            let my = hiword_i32(lparam.0 as usize) as f32;
            let released_on = st.layout.hit_btn(mx, my);
            let clicked = st.pressed.take().filter(|&p| Some(p) == released_on);
            st.redraw();
            match clicked {
                Some(PromptBtn::Ok) => unsafe { accept_prompt(ptr) },
                Some(PromptBtn::Cancel) => st.done = true,
                None => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            st.done = true;
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
