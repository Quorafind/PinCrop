//! 单浮窗 GPU 渲染器：DirectComposition 交换链 + D3D11 UV 裁剪圆角着色器 + Direct2D 悬浮胶囊 HUD。

use windows_numerics::Vector2;
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
                D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
                D2D1_BITMAP_PROPERTIES1, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1Bitmap1,
            },
            Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            Direct3D11::{
                D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_VIEWPORT,
                ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
            },
            DirectComposition::{IDCompositionTarget, IDCompositionVisual},
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
                },
                DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
                IDXGISurface, IDXGISwapChain1,
            },
        },
    },
    core::{Error, Result},
};

use crate::{
    graphics::device::{GraphicsDevice, ShaderParams},
    math::{CropUv, RectI},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudButton {
    Interact,
    Pause,
    ClickThrough,
    Crop,
    Close,
}

impl HudButton {
    pub const ALL: [Self; 5] = [
        Self::Interact,
        Self::Pause,
        Self::ClickThrough,
        Self::Crop,
        Self::Close,
    ];
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HudState {
    pub visible: bool,
    pub hovered: Option<HudButton>,
    pub interact_enabled: bool,
    pub paused: bool,
    pub click_through: bool,
    pub is_cropped: bool,
    pub cropping_mode: bool,
    pub crop_drag_rect: Option<RectI>,
    pub content_pad: f32,
    pub dpi_scale: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct RenderParams {
    pub crop_uv: CropUv,
    pub opacity: f32,
    pub interact_enabled: bool,
    pub paused: bool,
    pub click_through: bool,
    pub hovered: bool,
    pub shadow_enabled: bool,
    pub content_pad: f32,
    pub edge_highlight: [f32; 4],
    pub dpi_scale: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct HudButtonRect {
    pub button: HudButton,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct HudLayout {
    pub bar: D2D_RECT_F,
    pub radius: f32,
    pub buttons: [HudButtonRect; 5],
}

/// 唯一数据源：同时供 D2D 渲染和鼠标命中检测使用（坐标相对于整个窗口，自动偏移 `content_pad`）。
pub fn compute_hud_layout(win_w: f32, _win_h: f32, content_pad: f32, dpi_scale: f32) -> HudLayout {
    let s = dpi_scale.clamp(0.75, 3.0);
    let pad = content_pad.max(0.0);
    let content_w = (win_w - pad * 2.0).max(126.0);
    let btn_count = HudButton::ALL.len() as f32;
    let max_bar_w = (content_w - 16.0 * s).max(124.0);
    let btn_size = ((max_bar_w - 32.0 * s) / btn_count).clamp(20.0, 28.0 * s);
    let gap = (6.0 * s).min(btn_size * 0.24);
    let pad_x = (8.0 * s).min(btn_size * 0.3);
    let pad_y = (4.0 * s).min(btn_size * 0.18);

    let bar_w = btn_count * btn_size + (btn_count - 1.0) * gap + pad_x * 2.0;
    let bar_h = btn_size + pad_y * 2.0;
    let left = pad + ((content_w - bar_w) * 0.5).max(4.0);
    let top = pad + 8.0 * s;

    let mut buttons = [HudButtonRect {
        button: HudButton::Interact,
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    }; 5];

    for (i, &btn) in HudButton::ALL.iter().enumerate() {
        let bx = left + pad_x + (i as f32) * (btn_size + gap);
        let by = top + pad_y;
        buttons[i] = HudButtonRect {
            button: btn,
            left: bx,
            top: by,
            right: bx + btn_size,
            bottom: by + btn_size,
        };
    }

    HudLayout {
        bar: D2D_RECT_F {
            left,
            top,
            right: left + bar_w,
            bottom: top + bar_h,
        },
        radius: bar_h * 0.5,
        buttons,
    }
}

/// 内容区是否放得下完整 HUD 胶囊工具条。
///
/// 小裁剪浮窗（如单行状态栏）放不下工具条时整体隐藏并且不参与命中检测，
/// 否则工具条会溢出内容区遮住画面、吞掉拖动；此时所有功能仍可从右键菜单使用。
pub fn hud_fits(win_w: f32, win_h: f32, content_pad: f32, dpi_scale: f32) -> bool {
    let s = dpi_scale.clamp(0.75, 3.0);
    let pad = content_pad.max(0.0);
    let layout = compute_hud_layout(win_w, win_h, content_pad, dpi_scale);
    layout.bar.left >= pad
        && layout.bar.right <= win_w - pad
        && layout.bar.bottom + 4.0 * s <= win_h - pad
}

/// 内容圆角半径：常规尺寸 10 逻辑像素，极小浮窗按最短边收缩，避免被裁成胶囊形。
fn content_corner_radius(win_w: f32, win_h: f32, content_pad: f32, s: f32) -> f32 {
    let pad = content_pad.max(0.0);
    let short = (win_w - pad * 2.0).min(win_h - pad * 2.0).max(0.0);
    (10.0 * s).min(short * 0.25)
}

pub fn hit_test_hud(
    x: f32,
    y: f32,
    win_w: f32,
    win_h: f32,
    content_pad: f32,
    dpi_scale: f32,
) -> Option<HudButton> {
    if !hud_fits(win_w, win_h, content_pad, dpi_scale) {
        return None;
    }
    let layout = compute_hud_layout(win_w, win_h, content_pad, dpi_scale);
    for b in layout.buttons {
        if x >= b.left && x <= b.right && y >= b.top && y <= b.bottom {
            return Some(b.button);
        }
    }
    None
}

pub fn is_point_in_hud_bar(
    x: f32,
    y: f32,
    win_w: f32,
    win_h: f32,
    content_pad: f32,
    dpi_scale: f32,
) -> bool {
    if !hud_fits(win_w, win_h, content_pad, dpi_scale) {
        return false;
    }
    let b = compute_hud_layout(win_w, win_h, content_pad, dpi_scale).bar;
    x >= b.left && x <= b.right && y >= b.top && y <= b.bottom
}

pub struct FloatRenderer {
    swap_chain: IDXGISwapChain1,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    rtv: Option<ID3D11RenderTargetView>,
    d2d_bitmap: Option<ID2D1Bitmap1>,
    width: u32,
    height: u32,
}

impl FloatRenderer {
    pub fn new(gfx: &GraphicsDevice, hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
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

        let mut renderer = Self {
            swap_chain,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            rtv: None,
            d2d_bitmap: None,
            width,
            height,
        };
        renderer.create_targets(gfx)?;
        Ok(renderer)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn resize(&mut self, gfx: &GraphicsDevice, width: u32, height: u32) -> Result<()> {
        let width = width.max(1);
        let height = height.max(1);
        if width == self.width && height == self.height {
            return Ok(());
        }

        unsafe {
            gfx.d2d_context.SetTarget(None);
            gfx.d3d_context.OMSetRenderTargets(None, None);
        }
        self.d2d_bitmap = None;
        self.rtv = None;

        unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        self.width = width;
        self.height = height;
        self.create_targets(gfx)
    }

    fn create_targets(&mut self, gfx: &GraphicsDevice) -> Result<()> {
        let back_buffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
        let mut rtv = None;
        unsafe {
            gfx.d3d_device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;
        }
        self.rtv = Some(rtv.ok_or_else(Error::from_thread)?);

        let dxgi_surface: IDXGISurface = unsafe { self.swap_chain.GetBuffer(0)? };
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
        self.d2d_bitmap = Some(d2d_bitmap);
        Ok(())
    }

    pub fn render(
        &self,
        gfx: &GraphicsDevice,
        frame_srv: Option<&ID3D11ShaderResourceView>,
        params: &RenderParams,
        hud: &HudState,
    ) -> Result<()> {
        let Some(rtv) = &self.rtv else {
            return Ok(());
        };

        let s = params.dpi_scale.clamp(0.75, 3.0);
        let border_color = if hud.cropping_mode {
            [0.25, 0.78, 1.0, 0.95]
        } else if params.click_through {
            [0.35, 0.72, 1.0, 0.85]
        } else if params.interact_enabled {
            [0.22, 0.88, 0.54, 0.94]
        } else if params.paused {
            [1.0, 0.75, 0.22, 0.9]
        } else if params.hovered {
            [1.0, 1.0, 1.0, 0.55]
        } else {
            [1.0, 1.0, 1.0, 0.22]
        };

        let shader_params = ShaderParams {
            crop_uv: [
                params.crop_uv.u0,
                params.crop_uv.v0,
                params.crop_uv.u1,
                params.crop_uv.v1,
            ],
            win_size: [self.width as f32, self.height as f32],
            opacity: params.opacity.clamp(0.15, 1.0),
            corner_radius: content_corner_radius(
                self.width as f32,
                self.height as f32,
                params.content_pad,
                s,
            ),
            border_color,
            border_width: if params.click_through
                || params.interact_enabled
                || params.paused
                || hud.cropping_mode
            {
                2.0 * s
            } else {
                1.25 * s
            },
            has_frame: if frame_srv.is_some() { 1.0 } else { 0.0 },
            content_pad: params.content_pad.max(0.0),
            shadow_enabled: if params.shadow_enabled { 1.0 } else { 0.0 },
            edge_highlight: params.edge_highlight,
            dpi_scale: s,
            _pad: [0.0, 0.0, 0.0],
        };

        unsafe {
            let ctx = &gfx.d3d_context;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&gfx.cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(
                &shader_params as *const ShaderParams,
                mapped.pData as *mut ShaderParams,
                1,
            );
            ctx.Unmap(&gfx.cbuffer, 0);

            let rtvs = [Some(rtv.clone())];
            ctx.OMSetRenderTargets(Some(&rtvs), None);
            ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&gfx.vs, None);
            ctx.PSSetShader(&gfx.ps, None);
            let cbs = [Some(gfx.cbuffer.clone())];
            ctx.PSSetConstantBuffers(0, Some(&cbs));
            let samps = [Some(gfx.sampler.clone())];
            ctx.PSSetSamplers(0, Some(&samps));
            let srvs = [frame_srv.cloned()];
            ctx.PSSetShaderResources(0, Some(&srvs));

            ctx.Draw(3, 0);

            // 立即解绑 SRV 与 RTV，避免影响后续 WGC 帧池复用及 D2D 绘制
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetRenderTargets(None, None);
        }

        // 需要显示胶囊 HUD、裁剪选框、交互状态点或暂停指示点时叠加 D2D
        let need_d2d =
            hud.visible || hud.cropping_mode || hud.paused || hud.click_through || hud.interact_enabled;
        if need_d2d {
            if let Some(bmp) = &self.d2d_bitmap {
                self.draw_d2d_overlay(gfx, bmp, hud, params.opacity)?;
            }
        }

        unsafe {
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
        Ok(())
    }

    /// 渲染圆角背景壳、双层柔和阴影与四边悬停高亮，再将 Direct2D 绘制委托给自定义回调（供原生终端浮窗复用）。
    pub fn render_backdrop_with_d2d<F>(
        &self,
        gfx: &GraphicsDevice,
        params: &RenderParams,
        border_override: Option<[f32; 4]>,
        draw_fn: F,
    ) -> Result<()>
    where
        F: FnOnce(&windows::Win32::Graphics::Direct2D::ID2D1DeviceContext, f32, f32) -> Result<()>,
    {
        let Some(rtv) = &self.rtv else {
            return Ok(());
        };
        let s = params.dpi_scale.clamp(0.75, 3.0);
        let border_color = border_override.unwrap_or(if params.click_through {
            [0.35, 0.72, 1.0, 0.85]
        } else if params.paused {
            [1.0, 0.75, 0.22, 0.90]
        } else if params.hovered {
            [1.0, 1.0, 1.0, 0.45]
        } else {
            [1.0, 1.0, 1.0, 0.22]
        });

        let shader_params = ShaderParams {
            crop_uv: [0.0, 0.0, 1.0, 1.0],
            win_size: [self.width as f32, self.height as f32],
            opacity: params.opacity.clamp(0.15, 1.0),
            corner_radius: content_corner_radius(
                self.width as f32,
                self.height as f32,
                params.content_pad,
                s,
            ),
            border_color,
            border_width: if params.click_through || params.paused || border_override.is_some() {
                2.0 * s
            } else {
                1.25 * s
            },
            has_frame: 0.0,
            content_pad: params.content_pad.max(0.0),
            shadow_enabled: if params.shadow_enabled { 1.0 } else { 0.0 },
            edge_highlight: params.edge_highlight,
            dpi_scale: s,
            _pad: [0.0, 0.0, 0.0],
        };

        unsafe {
            let ctx = &gfx.d3d_context;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&gfx.cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(
                &shader_params as *const ShaderParams,
                mapped.pData as *mut ShaderParams,
                1,
            );
            ctx.Unmap(&gfx.cbuffer, 0);

            let rtvs = [Some(rtv.clone())];
            ctx.OMSetRenderTargets(Some(&rtvs), None);
            ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&gfx.vs, None);
            ctx.PSSetShader(&gfx.ps, None);
            let cbs = [Some(gfx.cbuffer.clone())];
            ctx.PSSetConstantBuffers(0, Some(&cbs));
            let samps = [Some(gfx.sampler.clone())];
            ctx.PSSetSamplers(0, Some(&samps));
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.Draw(3, 0);
            ctx.OMSetRenderTargets(None, None);
        }

        if let Some(bmp) = &self.d2d_bitmap {
            let dc = &gfx.d2d_context;
            unsafe {
                dc.SetTarget(bmp);
                dc.BeginDraw();
            }
            let draw_res = draw_fn(dc, self.width as f32, self.height as f32);
            let end_res = unsafe {
                let r = dc.EndDraw(None, None);
                dc.SetTarget(None);
                r
            };
            draw_res?;
            end_res?;
        }

        unsafe {
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
        Ok(())
    }

    fn draw_d2d_overlay(
        &self,
        gfx: &GraphicsDevice,
        target: &ID2D1Bitmap1,
        hud: &HudState,
        opacity: f32,
    ) -> Result<()> {
        let dc = &gfx.d2d_context;
        let w = self.width as f32;
        let h = self.height as f32;
        let s = hud.dpi_scale.clamp(0.75, 3.0);
        let pad = hud.content_pad.max(0.0);
        let cl = pad;
        let ct = pad;
        let cr = (w - pad).max(cl + 1.0);
        let cb = (h - pad).max(ct + 1.0);
        let show_bar = hud.visible && hud_fits(w, h, pad, s);

        unsafe {
            dc.SetTarget(target);
            dc.BeginDraw();

            // 1. 浮窗内局部裁剪交互蒙版（严格限制在内容区域内，不覆盖外扩透明阴影）
            if hud.cropping_mode {
                let dim_brush = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.45,
                    },
                    None,
                )?;
                let accent_brush = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.25,
                        g: 0.78,
                        b: 1.0,
                        a: 0.95,
                    },
                    None,
                )?;

                if let Some(sel) = hud.crop_drag_rect {
                    let sl = (sel.left as f32).clamp(cl, cr);
                    let st = (sel.top as f32).clamp(ct, cb);
                    let sr = (sel.right as f32).clamp(cl, cr);
                    let sb = (sel.bottom as f32).clamp(ct, cb);
                    dc.FillRectangle(&D2D_RECT_F { left: cl, top: ct, right: cr, bottom: st }, &dim_brush);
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
                        2.0 * s,
                        None,
                    );
                } else {
                    dc.FillRectangle(&D2D_RECT_F { left: cl, top: ct, right: cr, bottom: cb }, &dim_brush);
                }
            }

            // 2. 悬停顶部圆角胶囊工具条
            if show_bar && !hud.cropping_mode {
                let layout = compute_hud_layout(w, h, pad, s);
                let bg = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.09,
                        g: 0.10,
                        b: 0.13,
                        a: 0.84,
                    },
                    None,
                )?;
                let stroke = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.22,
                    },
                    None,
                )?;
                let pill = D2D1_ROUNDED_RECT {
                    rect: layout.bar,
                    radiusX: layout.radius,
                    radiusY: layout.radius,
                };
                dc.FillRoundedRectangle(&pill, &bg);
                dc.DrawRoundedRectangle(&pill, &stroke, 1.0 * s, None);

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
                let interact_active_bg = dc.CreateSolidColorBrush(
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
                        r: 0.96,
                        g: 0.97,
                        b: 0.99,
                        a: 0.96,
                    },
                    None,
                )?;

                for b in layout.buttons {
                    let cx = (b.left + b.right) * 0.5;
                    let cy = (b.top + b.bottom) * 0.5;
                    let r = (b.right - b.left) * 0.5;
                    let is_hovered = hud.hovered == Some(b.button);

                    let btn_bg = match b.button {
                        HudButton::Close if is_hovered => Some(&close_hover_bg),
                        HudButton::Interact if hud.interact_enabled => Some(&interact_active_bg),
                        HudButton::Pause if hud.paused => Some(&pause_active_bg),
                        HudButton::ClickThrough if hud.click_through => Some(&active_bg),
                        HudButton::Crop if hud.is_cropped => Some(&active_bg),
                        _ if is_hovered => Some(&hover_bg),
                        _ => None,
                    };
                    if let Some(brush) = btn_bg {
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2::new(cx, cy),
                                radiusX: r,
                                radiusY: r,
                            },
                            brush,
                        );
                    }

                    let ir = r * 0.44;
                    let sw = (1.6 * s).max(1.2);
                    match b.button {
                        HudButton::Interact => {
                            // 简洁鼠标光标箭头图标
                            let tip = Vector2::new(cx - ir * 0.65, cy - ir * 0.88);
                            let left_tail = Vector2::new(cx - ir * 0.65, cy + ir * 0.85);
                            let mid = Vector2::new(cx - ir * 0.05, cy + ir * 0.28);
                            let right_wing = Vector2::new(cx + ir * 0.78, cy + ir * 0.22);
                            let stem_end = Vector2::new(cx + ir * 0.48, cy + ir * 0.98);
                            dc.DrawLine(tip, left_tail, &icon_brush, sw, None);
                            dc.DrawLine(left_tail, mid, &icon_brush, sw, None);
                            dc.DrawLine(tip, right_wing, &icon_brush, sw, None);
                            dc.DrawLine(right_wing, mid, &icon_brush, sw, None);
                            dc.DrawLine(mid, stem_end, &icon_brush, sw, None);
                        }
                        HudButton::Pause => {
                            if hud.paused {
                                // 播放三角形（以两条粗斜线+左边构成简洁矢量图标）
                                let p0 = Vector2::new(cx - ir * 0.65, cy - ir);
                                let p1 = Vector2::new(cx + ir * 0.95, cy);
                                let p2 = Vector2::new(cx - ir * 0.65, cy + ir);
                                dc.DrawLine(p0, p1, &icon_brush, sw, None);
                                dc.DrawLine(p1, p2, &icon_brush, sw, None);
                                dc.DrawLine(p2, p0, &icon_brush, sw, None);
                            } else {
                                // 双竖杠暂停图标
                                let bar_w = (2.2 * s).max(1.8);
                                let off = ir * 0.52;
                                dc.FillRectangle(
                                    &D2D_RECT_F {
                                        left: cx - off - bar_w * 0.5,
                                        top: cy - ir,
                                        right: cx - off + bar_w * 0.5,
                                        bottom: cy + ir,
                                    },
                                    &icon_brush,
                                );
                                dc.FillRectangle(
                                    &D2D_RECT_F {
                                        left: cx + off - bar_w * 0.5,
                                        top: cy - ir,
                                        right: cx + off + bar_w * 0.5,
                                        bottom: cy + ir,
                                    },
                                    &icon_brush,
                                );
                            }
                        }
                        HudButton::ClickThrough => {
                            // 穿透靶心图标（外圆 + 中心实点）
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
                        HudButton::Crop => {
                            // 经典交错直角裁剪框
                            let l = cx - ir;
                            let t = cy - ir;
                            let rr = cx + ir;
                            let bt = cy + ir;
                            let inset = ir * 0.35;
                            // 左竖线 + 底横线
                            dc.DrawLine(
                                Vector2::new(l + inset, t),
                                Vector2::new(l + inset, bt - inset),
                                &icon_brush,
                                sw,
                                None,
                            );
                            dc.DrawLine(
                                Vector2::new(l + inset, bt - inset),
                                Vector2::new(rr, bt - inset),
                                &icon_brush,
                                sw,
                                None,
                            );
                            // 顶横线 + 右竖线
                            dc.DrawLine(
                                Vector2::new(l, t + inset),
                                Vector2::new(rr - inset, t + inset),
                                &icon_brush,
                                sw,
                                None,
                            );
                            dc.DrawLine(
                                Vector2::new(rr - inset, t + inset),
                                Vector2::new(rr - inset, bt),
                                &icon_brush,
                                sw,
                                None,
                            );
                        }
                        HudButton::Close => {
                            let d = ir * 0.85;
                            dc.DrawLine(
                                Vector2::new(cx - d, cy - d),
                                Vector2::new(cx + d, cy + d),
                                &icon_brush,
                                sw,
                                None,
                            );
                            dc.DrawLine(
                                Vector2::new(cx + d, cy - d),
                                Vector2::new(cx - d, cy + d),
                                &icon_brush,
                                sw,
                                None,
                            );
                        }
                    }
                }
            }

            // 3. 非悬停时的极简状态圆点（右上角：浅蓝=穿透，翠绿=反向交互，琥珀黄=暂停）
            if !show_bar
                && !hud.cropping_mode
                && (hud.paused || hud.click_through || hud.interact_enabled)
            {
                let dot_color = if hud.click_through {
                    D2D1_COLOR_F {
                        r: 0.35,
                        g: 0.72,
                        b: 1.0,
                        a: 0.88 * opacity,
                    }
                } else if hud.interact_enabled {
                    D2D1_COLOR_F {
                        r: 0.22,
                        g: 0.88,
                        b: 0.54,
                        a: 0.92 * opacity,
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 0.75,
                        b: 0.22,
                        a: 0.90 * opacity,
                    }
                };
                let dot_brush = dc.CreateSolidColorBrush(&dot_color, None)?;
                let inset = 10.0 * s;
                let dr = 3.5 * s;
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2::new((cr - inset).max(cl + dr + 2.0), (ct + inset).min(cb - dr - 2.0)),
                        radiusX: dr,
                        radiusY: dr,
                    },
                    &dot_brush,
                );
            }

            let res = dc.EndDraw(None, None);
            dc.SetTarget(None);
            res?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_hides_and_stops_hit_testing_on_tiny_cropped_floats() {
        // 200x40 内容（含 14px 阴影边距）放不下工具条：不绘制、不命中，鼠标落点交给拖动
        let (w, h, pad) = (228.0, 68.0, 14.0);
        assert!(!hud_fits(w, h, pad, 1.0));
        assert_eq!(hit_test_hud(w * 0.5, pad + 16.0, w, h, pad, 1.0), None);
        assert!(!is_point_in_hud_bar(w * 0.5, pad + 16.0, w, h, pad, 1.0));
        // 常规尺寸浮窗照常显示工具条
        assert!(hud_fits(480.0, 300.0, 14.0, 1.0));
        assert!(hud_fits(640.0, 360.0, 21.0, 1.5));
        // 圆角随最短边收缩，常规尺寸保持 10 逻辑像素
        assert!((content_corner_radius(228.0, 68.0, 14.0, 1.0) - 10.0).abs() < 1e-3);
        assert!((content_corner_radius(228.0, 44.0, 14.0, 1.0) - 4.0).abs() < 1e-3);
    }

    #[test]
    fn hud_layout_buttons_do_not_overlap_and_hit_test_matches() {
        for &(w, pad, dpi) in &[
            (160.0, 0.0, 1.0),
            (480.0, 14.0, 1.0),
            (640.0, 21.0, 1.5),
            (900.0, 28.0, 2.0),
        ] {
            let layout = compute_hud_layout(w, 300.0, pad, dpi);
            assert!(layout.bar.left >= pad);
            assert!(layout.bar.top >= pad);

            for i in 0..layout.buttons.len() {
                let b = layout.buttons[i];
                assert!(b.right > b.left && b.bottom > b.top);
                let cx = (b.left + b.right) * 0.5;
                let cy = (b.top + b.bottom) * 0.5;
                assert_eq!(hit_test_hud(cx, cy, w, 300.0, pad, dpi), Some(b.button));
                assert!(is_point_in_hud_bar(cx, cy, w, 300.0, pad, dpi));
                if i + 1 < layout.buttons.len() {
                    assert!(b.right < layout.buttons[i + 1].left);
                }
            }
            // 底部远离 HUD 的点不应命中
            assert_eq!(hit_test_hud(w * 0.5, 260.0, w, 300.0, pad, dpi), None);
        }
    }
}

