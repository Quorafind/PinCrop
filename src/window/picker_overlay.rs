//! 全屏统一拾取遮罩：支持多显示器，一次交互统一覆盖
//! 1. 单击捕获目标程序（默认按程序跟随活跃窗口）；
//! 2. 拖拽框选屏幕自定义区域；
//! 3. 按住 Alt 拖拽框选目标窗口局部相对区域。

use std::{cell::RefCell, rc::Rc, sync::Once};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
                },
                D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
                D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT,
                ID2D1Bitmap1,
            },
            DirectComposition::{IDCompositionTarget, IDCompositionVisual},
            DirectWrite::{
                DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
                IDWriteTextFormat,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
                },
                DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISurface,
                IDXGISwapChain1,
            },
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_MENU},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos,
                GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, IDC_CROSS, LoadCursorW,
                PostMessageW,
                RegisterClassExW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN, SW_SHOW, SetForegroundWindow, SetWindowDisplayAffinity,
                SetWindowLongPtrW, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_KEYDOWN,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_RBUTTONUP,
                WM_SYSKEYDOWN, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    capture::wgc::CaptureTarget,
    graphics::device::GraphicsDevice,
    math::{CropUv, RectI},
    window::window_list::{WindowInfo, enumerate_windows},
};

const PICKER_CLASS_NAME: PCWSTR = w!("PinCrop.PickerOverlay");
static REGISTER_ONCE: Once = Once::new();

/// 拾取完成通知（发往 host_hwnd；LPARAM = Box::into_raw(Box<PickResult>) 或 0 表示取消）。
pub const WM_APP_PICK_DONE: u32 = WM_APP + 210;

pub struct PickResult {
    pub target: CaptureTarget,
    pub title: String,
    pub app_info: Option<(String, String)>, // (app_name, app_key)
    pub follow_app: bool,
    pub crop_uv: CropUv,
    /// 若是对具体窗口的屏幕框选，保留原始屏幕物理像素矩形，交由 WGC 获取真实纹理尺寸后精准对齐边框。
    pub window_crop_screen_rect: Option<RectI>,
    pub initial_rect: Option<RectI>,
}

pub struct PickerOverlay {
    pub hwnd: HWND,
    host_hwnd: HWND,
    gfx: Rc<GraphicsDevice>,
    swap_chain: IDXGISwapChain1,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    d2d_bitmap: ID2D1Bitmap1,
    text_format: IDWriteTextFormat,
    virtual_origin: (i32, i32),
    size: (u32, u32),
    focused_only: bool,
    candidates: Vec<WindowInfo>,
    hovered_idx: Option<usize>,
    dragging: bool,
    alt_window_crop: bool,
    drag_window_idx: Option<usize>,
    drag_start: (i32, i32),
    drag_current: (i32, i32),
    finished: bool,
}

impl PickerOverlay {
    pub fn open(gfx: Rc<GraphicsDevice>, host_hwnd: HWND) -> Result<Rc<RefCell<Self>>> {
        let candidates = enumerate_windows(false);
        Self::open_internal(gfx, host_hwnd, candidates, false)
    }

    /// 锁定单个聚焦窗口直接局部裁剪模式：高亮该窗口、无需按住 Alt 直接拖拽即可裁局部，单击/Enter 捕整窗。
    pub fn open_for_window(
        gfx: Rc<GraphicsDevice>,
        host_hwnd: HWND,
        target: WindowInfo,
    ) -> Result<Rc<RefCell<Self>>> {
        Self::open_internal(gfx, host_hwnd, vec![target], true)
    }

    fn open_internal(
        gfx: Rc<GraphicsDevice>,
        host_hwnd: HWND,
        candidates: Vec<WindowInfo>,
        focused_only: bool,
    ) -> Result<Rc<RefCell<Self>>> {
        register_picker_class()?;

        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PICKER_CLASS_NAME,
                w!("PinCrop Picker"),
                WS_POPUP,
                vx,
                vy,
                vw,
                vh,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };

        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        // 以操作系统实际分配的窗口物理矩形为准，避免多屏负坐标下原点偏移导致选框错位
        let mut actual_rc = windows::Win32::Foundation::RECT {
            left: vx,
            top: vy,
            right: vx + vw,
            bottom: vy + vh,
        };
        let _ = unsafe { GetWindowRect(hwnd, &mut actual_rc) };
        let ox = actual_rc.left;
        let oy = actual_rc.top;
        let actual_w = (actual_rc.right - actual_rc.left).max(1) as u32;
        let actual_h = (actual_rc.bottom - actual_rc.top).max(1) as u32;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: actual_w,
            Height: actual_h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain = unsafe {
            gfx.dxgi_factory
                .CreateSwapChainForComposition(&gfx.d3d_device, &desc, None)?
        };
        let dcomp_target = unsafe { gfx.dcomp_device.CreateTargetForHwnd(hwnd, true)? };
        let dcomp_visual = unsafe { gfx.dcomp_device.CreateVisual()? };
        unsafe {
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            gfx.dcomp_device.Commit()?;
        }

        let dxgi_surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0)? };
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let d2d_bitmap = unsafe {
            gfx.d2d_context
                .CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&bmp_props))?
        };

        let text_format = unsafe {
            let fmt = gfx.dwrite_factory.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                14.0,
                w!("zh-CN"),
            )?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            fmt
        };

        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let initial_hover = if focused_only {
            (!candidates.is_empty()).then_some(0)
        } else {
            find_candidate_at(&candidates, pt.x, pt.y)
        };

        let overlay = Rc::new(RefCell::new(Self {
            hwnd,
            host_hwnd,
            gfx,
            swap_chain,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            d2d_bitmap,
            text_format,
            virtual_origin: (ox, oy),
            size: (actual_w, actual_h),
            focused_only,
            candidates,
            hovered_idx: initial_hover,
            dragging: false,
            alt_window_crop: false,
            drag_window_idx: None,
            drag_start: (pt.x, pt.y),
            drag_current: (pt.x, pt.y),
            finished: false,
        }));

        let raw = Rc::into_raw(Rc::clone(&overlay));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }

        overlay.borrow().render();
        Ok(overlay)
    }

    fn render(&self) {
        let dc = &self.gfx.d2d_context;
        let w = self.size.0 as f32;
        let h = self.size.1 as f32;
        let (ox, oy) = self.virtual_origin;

        unsafe {
            dc.SetTarget(&self.d2d_bitmap);
            dc.BeginDraw();
            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let Ok(dim_brush) = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.02,
                    g: 0.04,
                    b: 0.08,
                    a: 0.44,
                },
                None,
            ) else {
                let _ = dc.EndDraw(None, None);
                dc.SetTarget(None);
                return;
            };

            let Ok(accent_brush) = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.25,
                    g: 0.78,
                    b: 1.0,
                    a: 0.96,
                },
                None,
            ) else {
                let _ = dc.EndDraw(None, None);
                dc.SetTarget(None);
                return;
            };

            let Ok(alt_brush) = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 0.76,
                    b: 0.24,
                    a: 0.96,
                },
                None,
            ) else {
                let _ = dc.EndDraw(None, None);
                dc.SetTarget(None);
                return;
            };

            let (highlight_rect, border_brush, badge_text): (Option<RectI>, _, String) =
                if self.dragging {
                    let sel = RectI::from_points(
                        self.drag_start.0,
                        self.drag_start.1,
                        self.drag_current.0,
                        self.drag_current.1,
                    );
                    if self.alt_window_crop {
                        let (name, clamped_sel) = self
                            .drag_window_idx
                            .and_then(|i| self.candidates.get(i))
                            .map(|c| {
                                let clamped = c.rect.intersect(sel);
                                let shown = if clamped.is_empty() { sel } else { clamped };
                                (format!("[{}] {}", c.app_name, c.title), shown)
                            })
                            .unwrap_or_else(|| ("窗口".to_string(), sel));
                        (
                            Some(clamped_sel),
                            &alt_brush,
                            format!(
                                "窗口局部裁剪: {name}  {} × {}",
                                clamped_sel.width(),
                                clamped_sel.height()
                            ),
                        )
                    } else {
                        (
                            Some(sel),
                            &accent_brush,
                            format!("屏幕区域: {} × {}", sel.width(), sel.height()),
                        )
                    }
                } else if let Some(idx) = self.hovered_idx {
                    let c = &self.candidates[idx];
                    if self.focused_only {
                        (
                            Some(c.rect),
                            &alt_brush,
                            format!(
                                "智能裁剪 [{}] {} ({}×{})  ·  拖拽框选局部 / 单击或 Enter 捕整窗 / Esc 取消",
                                c.app_name,
                                c.title,
                                c.rect.width(),
                                c.rect.height()
                            ),
                        )
                    } else {
                        (
                            Some(c.rect),
                            &accent_brush,
                            format!(
                                "[{}] {} ({}×{})  ·  单击采集程序 / 拖拽选区域 / Alt+拖拽裁窗口 / Esc 取消",
                                c.app_name,
                                c.title,
                                c.rect.width(),
                                c.rect.height()
                            ),
                        )
                    }
                } else {
                    (
                        None,
                        &accent_brush,
                        "单击捕获显示器  ·  拖拽框选屏幕区域  ·  Esc / 右键取消".to_string(),
                    )
                };

            if let Some(hr) = highlight_rect {
                let sl = ((hr.left - ox) as f32).clamp(0.0, w);
                let st = ((hr.top - oy) as f32).clamp(0.0, h);
                let sr = ((hr.right - ox) as f32).clamp(0.0, w);
                let sb = ((hr.bottom - oy) as f32).clamp(0.0, h);

                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: st,
                    },
                    &dim_brush,
                );
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: sb,
                        right: w,
                        bottom: h,
                    },
                    &dim_brush,
                );
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: st,
                        right: sl,
                        bottom: sb,
                    },
                    &dim_brush,
                );
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: sr,
                        top: st,
                        right: w,
                        bottom: sb,
                    },
                    &dim_brush,
                );
                dc.DrawRectangle(
                    &D2D_RECT_F {
                        left: sl,
                        top: st,
                        right: sr,
                        bottom: sb,
                    },
                    border_brush,
                    2.5,
                    None,
                );

                self.draw_badge(dc, &badge_text, (sl + sr) * 0.5, st, sb, w, h);
            } else {
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: h,
                    },
                    &dim_brush,
                );
                self.draw_badge(dc, &badge_text, w * 0.5, 64.0, 64.0, w, h);
            }

            let _ = dc.EndDraw(None, None);
            dc.SetTarget(None);
        }

        unsafe {
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
    }

    fn draw_badge(
        &self,
        dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
        text: &str,
        center_x: f32,
        anchor_top: f32,
        anchor_bottom: f32,
        max_w: f32,
        max_h: f32,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let est_w =
            (text.chars().count() as f32 * 10.5 + 36.0).clamp(220.0, (max_w - 32.0).max(220.0));
        let pill_h = 34.0;
        let left = (center_x - est_w * 0.5).clamp(16.0, (max_w - est_w - 16.0).max(16.0));
        let top = if anchor_top >= pill_h + 18.0 {
            anchor_top - pill_h - 10.0
        } else if anchor_bottom + pill_h + 18.0 <= max_h {
            anchor_bottom + 10.0
        } else {
            (anchor_top + 12.0).clamp(16.0, (max_h - pill_h - 16.0).max(16.0))
        };

        let rect = D2D_RECT_F {
            left,
            top,
            right: left + est_w,
            bottom: top + pill_h,
        };
        unsafe {
            if let (Ok(bg), Ok(fg), Ok(stroke)) = (
                dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.07,
                        g: 0.09,
                        b: 0.13,
                        a: 0.90,
                    },
                    None,
                ),
                dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.96,
                        g: 0.98,
                        b: 1.0,
                        a: 0.98,
                    },
                    None,
                ),
                dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.24,
                    },
                    None,
                ),
            ) {
                let rr = D2D1_ROUNDED_RECT {
                    rect,
                    radiusX: 17.0,
                    radiusY: 17.0,
                };
                dc.FillRoundedRectangle(&rr, &bg);
                dc.DrawRoundedRectangle(&rr, &stroke, 1.0, None);
                dc.DrawText(
                    &wide,
                    &self.text_format,
                    &rect,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    fn finish_and_take_hwnd(&mut self, result: Option<PickResult>) -> Option<HWND> {
        if self.finished {
            return None;
        }
        self.finished = true;
        let payload = match result {
            Some(res) => Box::into_raw(Box::new(res)) as isize,
            None => 0,
        };
        let host = self.host_hwnd;
        unsafe {
            let _ = PostMessageW(Some(host), WM_APP_PICK_DONE, WPARAM(0), LPARAM(payload));
        }
        Some(self.hwnd)
    }
}

fn find_candidate_at(candidates: &[WindowInfo], x: i32, y: i32) -> Option<usize> {
    candidates.iter().position(|c| {
        x >= c.rect.left && x < c.rect.right && y >= c.rect.top && y < c.rect.bottom
    })
}

fn register_picker_class() -> Result<()> {
    let mut reg_res: Result<()> = Ok(());
    REGISTER_ONCE.call_once(|| {
        reg_res = (|| -> Result<()> {
            let hinstance = unsafe { GetModuleHandleW(None)? };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(picker_wnd_proc),
                hInstance: hinstance.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_CROSS)? },
                lpszClassName: PICKER_CLASS_NAME,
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

fn borrow_picker_rc(hwnd: HWND) -> Option<Rc<RefCell<PickerOverlay>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PickerOverlay>;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let ptr =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<PickerOverlay>;
        if !ptr.is_null() {
            let _ = unsafe { Rc::from_raw(ptr) };
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let Some(picker_rc) = borrow_picker_rc(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            if let Ok(mut p) = picker_rc.try_borrow_mut() {
                if p.dragging {
                    p.drag_current = (pt.x, pt.y);
                    p.render();
                } else if !p.focused_only {
                    let next = find_candidate_at(&p.candidates, pt.x, pt.y);
                    if next != p.hovered_idx {
                        p.hovered_idx = next;
                        p.render();
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
            if let Ok(mut p) = picker_rc.try_borrow_mut() {
                p.dragging = true;
                p.drag_start = (pt.x, pt.y);
                p.drag_current = (pt.x, pt.y);
                if p.focused_only {
                    p.drag_window_idx = (!p.candidates.is_empty()).then_some(0);
                    p.alt_window_crop = p.drag_window_idx.is_some();
                } else {
                    p.drag_window_idx = find_candidate_at(&p.candidates, pt.x, pt.y);
                    p.alt_window_crop = alt_down && p.drag_window_idx.is_some();
                }
            }
            unsafe {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };

            let pick_result = {
                let mut p = picker_rc.borrow_mut();
                if !p.dragging {
                    return LRESULT(0);
                }
                p.dragging = false;
                p.drag_current = (pt.x, pt.y);

                let dx = (p.drag_current.0 - p.drag_start.0).abs();
                let dy = (p.drag_current.1 - p.drag_start.1).abs();

                if dx < 8 && dy < 8 {
                    if p.focused_only {
                        // 锁定单窗模式：点击窗口内捕获整窗，点击窗口外暗区取消
                        p.candidates.first().and_then(|c| {
                            let inside = pt.x >= c.rect.left
                                && pt.x < c.rect.right
                                && pt.y >= c.rect.top
                                && pt.y < c.rect.bottom;
                            inside.then(|| PickResult {
                                target: CaptureTarget::Window(c.hwnd),
                                title: format!("[{}] {}", c.app_name, c.title),
                                app_info: Some((c.app_name.clone(), c.app_key.clone())),
                                follow_app: false,
                                crop_uv: CropUv::FULL,
                                window_crop_screen_rect: None,
                                initial_rect: None,
                            })
                        })
                    } else if let Some(idx) = p.drag_window_idx.or(p.hovered_idx) {
                        // 单击：默认以程序为标准采集（自动跟随该程序活跃窗口）
                        let c = &p.candidates[idx];
                        Some(PickResult {
                            target: CaptureTarget::Window(c.hwnd),
                            title: format!("[{}] {}", c.app_name, c.title),
                            app_info: Some((c.app_name.clone(), c.app_key.clone())),
                            follow_app: true,
                            crop_uv: CropUv::FULL,
                            window_crop_screen_rect: None,
                            initial_rect: None,
                        })
                    } else {
                        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
                        Some(PickResult {
                            target: CaptureTarget::Monitor(hmon),
                            title: "显示器画面".to_string(),
                            app_info: None,
                            follow_app: false,
                            crop_uv: CropUv::FULL,
                            window_crop_screen_rect: None,
                            initial_rect: None,
                        })
                    }
                } else {
                    let sel = RectI::from_points(
                        p.drag_start.0,
                        p.drag_start.1,
                        p.drag_current.0,
                        p.drag_current.1,
                    );
                    if sel.width() < 16 || sel.height() < 16 {
                        None
                    } else if p.alt_window_crop {
                        // 窗口局部裁剪：绑定具体窗口局部相对区域，并保留屏幕选区待 WGC 按真实纹理边框校准
                        if let Some(idx) = p.drag_window_idx {
                            let c = &p.candidates[idx];
                            let clamped = c.rect.intersect(sel);
                            if p.focused_only && (clamped.width() < 16 || clamped.height() < 16) {
                                None
                            } else {
                                let uv = CropUv::from_sub_rect(c.rect, sel);
                                Some(PickResult {
                                    target: CaptureTarget::Window(c.hwnd),
                                    title: format!("[{}] {} (局部)", c.app_name, c.title),
                                    app_info: Some((c.app_name.clone(), c.app_key.clone())),
                                    follow_app: false,
                                    crop_uv: uv,
                                    window_crop_screen_rect: Some(if clamped.is_empty() {
                                        sel
                                    } else {
                                        clamped
                                    }),
                                    initial_rect: if clamped.is_empty() {
                                        None
                                    } else {
                                        Some(clamped)
                                    },
                                })
                            }
                        } else {
                            None
                        }
                    } else {
                        // 普通拖拽：捕获所属显示器并按选区 UV 裁剪
                        let center = POINT {
                            x: (sel.left + sel.right) / 2,
                            y: (sel.top + sel.bottom) / 2,
                        };
                        let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
                        let mut info = MONITORINFO {
                            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                            ..Default::default()
                        };
                        let mon_rect = if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
                            let r = info.rcMonitor;
                            RectI::new(r.left, r.top, r.right, r.bottom)
                        } else {
                            RectI::new(0, 0, 1920, 1080)
                        };
                        let uv = CropUv::from_sub_rect(mon_rect, sel);
                        let clipped = mon_rect.intersect(sel);
                        Some(PickResult {
                            target: CaptureTarget::Monitor(hmon),
                            title: format!("屏幕区域 ({}×{})", clipped.width(), clipped.height()),
                            app_info: None,
                            follow_app: false,
                            crop_uv: uv,
                            window_crop_screen_rect: None,
                            initial_rect: if clipped.is_empty() {
                                None
                            } else {
                                Some(clipped)
                            },
                        })
                    }
                }
            };

            let to_destroy = picker_rc.borrow_mut().finish_and_take_hwnd(pick_result);
            if let Some(h) = to_destroy {
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let to_destroy = picker_rc.borrow_mut().finish_and_take_hwnd(None);
            if let Some(h) = to_destroy {
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if wparam.0 == 0x1B {
                let to_destroy = picker_rc.borrow_mut().finish_and_take_hwnd(None);
                if let Some(h) = to_destroy {
                    unsafe {
                        let _ = DestroyWindow(h);
                    }
                }
            } else if wparam.0 == 0x0D {
                let whole_window = {
                    let p = picker_rc.borrow();
                    if p.focused_only {
                        p.candidates.first().map(|c| PickResult {
                            target: CaptureTarget::Window(c.hwnd),
                            title: format!("[{}] {}", c.app_name, c.title),
                            app_info: Some((c.app_name.clone(), c.app_key.clone())),
                            follow_app: false,
                            crop_uv: CropUv::FULL,
                            window_crop_screen_rect: None,
                            initial_rect: None,
                        })
                    } else {
                        None
                    }
                };
                if whole_window.is_some() {
                    let to_destroy = picker_rc.borrow_mut().finish_and_take_hwnd(whole_window);
                    if let Some(h) = to_destroy {
                        unsafe {
                            let _ = DestroyWindow(h);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
