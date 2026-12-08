//! 纯几何、UV 裁剪与等比缩放数学工具模块。

/// 浮窗内容宽高比允许范围：要容纳单行状态栏、细长侧边栏这类极扁/极窄裁剪，
/// 范围过窄会把内容强行拉伸变形（旧值 0.1..10 会把 900×72 的状态栏压成 10:1）。
pub const MIN_ASPECT: f32 = 0.02;
pub const MAX_ASPECT: f32 = 50.0;

/// 浮窗内容区最短边下限（逻辑像素，调用方按 DPI 缩放）。
///
/// 只作为防止窗口塌缩到无法抓取的兜底：小选区应按 1:1 原尺寸显示，也必须能继续缩小，
/// 因此这里刻意取得很小，不能再像旧版那样把小裁剪强行放大到 48~110px。
pub const MIN_CONTENT_SHORT_EDGE: f32 = 16.0;

/// 整数矩形（与 Win32 `RECT` 坐标系一致：左上包含、右下不包含）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn from_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self {
            left: x0.min(x1),
            top: y0.min(y1),
            right: x0.max(x1),
            bottom: y0.max(y1),
        }
    }

    pub const fn width(self) -> i32 {
        let d = self.right - self.left;
        if d > 0 { d } else { 0 }
    }

    pub const fn height(self) -> i32 {
        let d = self.bottom - self.top;
        if d > 0 { d } else { 0 }
    }

    pub const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn intersect(self, other: Self) -> Self {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        if right <= left || bottom <= top {
            Self::default()
        } else {
            Self {
                left,
                top,
                right,
                bottom,
            }
        }
    }
}

/// 归一化纹理裁剪区域 `[0.0, 1.0]`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropUv {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl CropUv {
    pub const FULL: Self = Self {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    };

    pub fn new(u0: f32, v0: f32, u1: f32, v1: f32) -> Self {
        let u0 = u0.clamp(0.0, 1.0);
        let v0 = v0.clamp(0.0, 1.0);
        let u1 = u1.clamp(0.0, 1.0);
        let v1 = v1.clamp(0.0, 1.0);
        if u1 - u0 < 1e-4 || v1 - v0 < 1e-4 {
            Self::FULL
        } else {
            Self { u0, v0, u1, v1 }
        }
    }

    /// 将子矩形 `sub` 映射为容器矩形 `container` 内的归一化裁剪 UV。
    pub fn from_sub_rect(container: RectI, sub: RectI) -> Self {
        let cw = container.width() as f32;
        let ch = container.height() as f32;
        if cw <= 0.0 || ch <= 0.0 {
            return Self::FULL;
        }
        let clipped = container.intersect(sub);
        if clipped.is_empty() {
            return Self::FULL;
        }
        Self::new(
            (clipped.left - container.left) as f32 / cw,
            (clipped.top - container.top) as f32 / ch,
            (clipped.right - container.left) as f32 / cw,
            (clipped.bottom - container.top) as f32 / ch,
        )
    }

    /// 嵌套二次裁剪：在当前 `CropUv` 基础上再套用子区域 `sub_uv`。
    pub fn compose(self, sub_uv: Self) -> Self {
        let du = self.u1 - self.u0;
        let dv = self.v1 - self.v0;
        Self::new(
            self.u0 + sub_uv.u0 * du,
            self.v0 + sub_uv.v0 * dv,
            self.u0 + sub_uv.u1 * du,
            self.v0 + sub_uv.v1 * dv,
        )
    }

    pub fn is_full(self) -> bool {
        self.u0 <= 1e-4 && self.v0 <= 1e-4 && self.u1 >= 1.0 - 1e-4 && self.v1 >= 1.0 - 1e-4
    }

    /// 计算裁剪后内容的真实宽高比（宽 / 高）。
    pub fn aspect_ratio(self, tex_w: u32, tex_h: u32) -> f32 {
        let w = (tex_w.max(1) as f32) * (self.u1 - self.u0).max(1e-4);
        let h = (tex_h.max(1) as f32) * (self.v1 - self.v0).max(1e-4);
        (w / h).clamp(MIN_ASPECT, MAX_ASPECT)
    }

    /// 将浮窗内归一化坐标 `(nx, ny)` 映射回源纹理归一化坐标（供阶段三反向交互使用）。
    #[allow(dead_code)]
    pub fn map_norm_to_source(self, nx: f32, ny: f32) -> (f32, f32) {
        let u = self.u0 + nx.clamp(0.0, 1.0) * (self.u1 - self.u0);
        let v = self.v0 + ny.clamp(0.0, 1.0) * (self.v1 - self.v0);
        (u, v)
    }

    /// 计算当前裁剪区对应的源纹理像素区域 `(x, y, width, height)`（供阶段二 OCR 使用）。
    #[allow(dead_code)]
    pub fn to_texel_rect(self, tex_w: u32, tex_h: u32) -> (u32, u32, u32, u32) {
        let tw = tex_w.max(1);
        let th = tex_h.max(1);
        let x0 = ((self.u0 * tw as f32).floor() as u32).min(tw - 1);
        let y0 = ((self.v0 * th as f32).floor() as u32).min(th - 1);
        let x1 = ((self.u1 * tw as f32).ceil() as u32).clamp(x0 + 1, tw);
        let y1 = ((self.v1 * th as f32).ceil() as u32).clamp(y0 + 1, th);
        (x0, y0, x1 - x0, y1 - y0)
    }
}

/// 窗口拖拽缩放边缘（对应 Win32 `WM_SIZING` 的 `wParam`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    pub fn from_wmsz(wmsz: usize) -> Option<Self> {
        match wmsz {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Top),
            4 => Some(Self::TopLeft),
            5 => Some(Self::TopRight),
            6 => Some(Self::Bottom),
            7 => Some(Self::BottomLeft),
            8 => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// 按给定宽高比与最小尺寸约束 `WM_SIZING` 拖拽矩形。
pub fn constrain_aspect_rect(
    rect: RectI,
    edge: ResizeEdge,
    aspect: f32,
    min_short_edge: i32,
) -> RectI {
    let aspect = aspect.clamp(MIN_ASPECT, MAX_ASPECT);
    let min_short = min_short_edge.max(8) as f32;
    let (min_w, min_h) = if aspect >= 1.0 {
        ((min_short * aspect).round() as i32, min_short as i32)
    } else {
        (min_short as i32, (min_short / aspect).round() as i32)
    };

    let cur_w = rect.width().max(min_w);
    let cur_h = rect.height().max(min_h);

    match edge {
        ResizeEdge::Left => {
            let w = cur_w;
            let h = ((w as f32) / aspect).round().max(min_h as f32) as i32;
            RectI::new(rect.right - w, rect.top, rect.right, rect.top + h)
        }
        ResizeEdge::Right => {
            let w = cur_w;
            let h = ((w as f32) / aspect).round().max(min_h as f32) as i32;
            RectI::new(rect.left, rect.top, rect.left + w, rect.top + h)
        }
        ResizeEdge::Top => {
            let h = cur_h;
            let w = ((h as f32) * aspect).round().max(min_w as f32) as i32;
            RectI::new(rect.left, rect.bottom - h, rect.left + w, rect.bottom)
        }
        ResizeEdge::Bottom => {
            let h = cur_h;
            let w = ((h as f32) * aspect).round().max(min_w as f32) as i32;
            RectI::new(rect.left, rect.top, rect.left + w, rect.top + h)
        }
        ResizeEdge::TopLeft | ResizeEdge::TopRight | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => {
            // 取与目标宽高比相比面积更大的轴，手感更稳定、无抖动
            let w_from_h = ((cur_h as f32) * aspect).round() as i32;
            let (w, h) = if cur_w >= w_from_h {
                let w = cur_w.max(min_w);
                let h = ((w as f32) / aspect).round().max(min_h as f32) as i32;
                (w, h)
            } else {
                let h = cur_h.max(min_h);
                let w = ((h as f32) * aspect).round().max(min_w as f32) as i32;
                (w, h)
            };

            match edge {
                ResizeEdge::TopLeft => RectI::new(rect.right - w, rect.bottom - h, rect.right, rect.bottom),
                ResizeEdge::TopRight => RectI::new(rect.left, rect.bottom - h, rect.left + w, rect.bottom),
                ResizeEdge::BottomLeft => RectI::new(rect.right - w, rect.top, rect.right, rect.top + h),
                ResizeEdge::BottomRight => RectI::new(rect.left, rect.top, rect.left + w, rect.top + h),
                _ => unreachable!(),
            }
        }
    }
}

/// 带外扩透明阴影边距的等比缩放约束：严格保持内容本体纵横比不变。
pub fn constrain_aspect_rect_with_pad(
    rect: RectI,
    edge: ResizeEdge,
    aspect: f32,
    min_short_edge: i32,
    pad: i32,
) -> RectI {
    if pad <= 0 {
        return constrain_aspect_rect(rect, edge, aspect, min_short_edge);
    }
    let inner = RectI::new(
        rect.left + pad,
        rect.top + pad,
        rect.right - pad,
        rect.bottom - pad,
    );
    let adjusted = constrain_aspect_rect(inner, edge, aspect, min_short_edge);
    RectI::new(
        adjusted.left - pad,
        adjusted.top - pad,
        adjusted.right + pad,
        adjusted.bottom + pad,
    )
}

/// 根据 WGC 捕获的真实纹理尺寸，在 `GetWindowRect` 与 `DWMWA_EXTENDED_FRAME_BOUNDS` 之间
/// 自动选择与纹理坐标系一致的屏幕物理矩形（供窗口框选裁剪与反向键鼠坐标逆映射共用）。
pub fn resolve_wgc_window_screen_rect(
    win_rect: RectI,
    dwm_rect: RectI,
    tex_size: (u32, u32),
) -> RectI {
    let tw = tex_size.0 as i32;
    let th = tex_size.1 as i32;
    if tw <= 0 || th <= 0 {
        return if !dwm_rect.is_empty() {
            dwm_rect
        } else {
            win_rect
        };
    }

    let err_win = (win_rect.width() - tw).abs() + (win_rect.height() - th).abs();
    let err_dwm = (dwm_rect.width() - tw).abs() + (dwm_rect.height() - th).abs();

    if !win_rect.is_empty() && err_win < err_dwm {
        win_rect
    } else if !dwm_rect.is_empty() {
        dwm_rect
    } else {
        win_rect
    }
}

/// 根据 WGC 捕获的真实纹理尺寸，在 `GetWindowRect` 与 `DWMWA_EXTENDED_FRAME_BOUNDS` 之间
/// 自动选择与纹理坐标系一致的源矩形，将屏幕选区精准换算为归一化 `CropUv`。
pub fn calibrate_window_crop_uv(
    win_rect: RectI,
    dwm_rect: RectI,
    tex_size: (u32, u32),
    screen_sel: RectI,
) -> CropUv {
    let source_rect = resolve_wgc_window_screen_rect(win_rect, dwm_rect, tex_size);
    CropUv::from_sub_rect(source_rect, screen_sel)
}

/// 将浮窗客户区物理坐标 `(mx, my)` 经由内容边距 `pad` 与 `crop_uv` 精确逆映射为源矩形上的屏幕物理坐标。
pub fn map_float_client_to_source_screen(
    mx: i32,
    my: i32,
    win_w: u32,
    win_h: u32,
    pad: i32,
    crop_uv: CropUv,
    source_screen_rect: RectI,
) -> Option<(i32, i32)> {
    let cw = (win_w as i32) - pad * 2;
    let ch = (win_h as i32) - pad * 2;
    if cw <= 0 || ch <= 0 || source_screen_rect.is_empty() {
        return None;
    }
    let nx = ((mx - pad) as f32 / cw as f32).clamp(0.0, 1.0);
    let ny = ((my - pad) as f32 / ch as f32).clamp(0.0, 1.0);
    let (u, v) = crop_uv.map_norm_to_source(nx, ny);
    let sx = source_screen_rect.left
        + (u * (source_screen_rect.width().saturating_sub(1)) as f32).round() as i32;
    let sy = source_screen_rect.top
        + (v * (source_screen_rect.height().saturating_sub(1)) as f32).round() as i32;
    Some((sx, sy))
}

/// 将屏幕物理坐标换算为 `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`) 的 `[0..65535]` 归一化坐标，
/// 完整支持副屏位于主屏左侧/上方的负坐标虚拟桌面。
pub fn screen_to_sendinput_abs(
    screen_x: i32,
    screen_y: i32,
    virt_x: i32,
    virt_y: i32,
    virt_w: i32,
    virt_h: i32,
) -> (i32, i32) {
    let vw = virt_w.max(2) as f64;
    let vh = virt_h.max(2) as f64;
    let nx = (((screen_x - virt_x) as f64 + 0.5) * 65535.0 / vw)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ny = (((screen_y - virt_y) as f64 + 0.5) * 65535.0 / vh)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

/// 在严格保持宽高比 `aspect` 的前提下，将期望内容宽度 `preferred_w` 拟合到
/// `[min_short_edge, (max_w, max_h)]` 允许范围内（双轴联动约束，绝不单边硬拉破坏比例）。
pub fn fit_content_size_with_aspect(
    preferred_w: f32,
    aspect: f32,
    min_short_edge: f32,
    max_w: f32,
    max_h: f32,
) -> (i32, i32) {
    let aspect = aspect.clamp(MIN_ASPECT, MAX_ASPECT);
    let max_w = max_w.max(64.0);
    let max_h = max_h.max(64.0);
    let min_short = min_short_edge.max(8.0);

    // 满足 w <= max_w 且 w / aspect <= max_h 的最大允许宽度
    let hi_w = max_w.min(max_h * aspect).max(8.0);
    // 满足 min(w, w / aspect) >= min_short 的最小允许宽度；若超出上限则优先保比例与不溢屏
    let min_w_for_short = if aspect >= 1.0 {
        min_short * aspect
    } else {
        min_short
    };
    let lo_w = min_w_for_short.min(hi_w);

    let w = preferred_w.max(1.0).clamp(lo_w, hi_w);
    let h = w / aspect;
    (w.round().max(8.0) as i32, h.round().max(8.0) as i32)
}

/// 根据源内容尺寸与工作区范围计算新建浮窗的合理初始矩形（严格保持内容宽高比）。
pub fn compute_initial_float_rect(
    content_w: i32,
    content_h: i32,
    work_area: RectI,
    prefer_x: Option<i32>,
    prefer_y: Option<i32>,
) -> RectI {
    let raw_w = content_w.max(8) as f32;
    let raw_h = content_h.max(8) as f32;
    let aspect = (raw_w / raw_h).clamp(MIN_ASPECT, MAX_ASPECT);

    let max_w = ((work_area.width() as f32) * 0.42).clamp(360.0, 640.0);
    let max_h = ((work_area.height() as f32) * 0.42).clamp(240.0, 480.0);

    // 大于画中画默认上限时等比缩小；小内容一律按 1:1 原尺寸显示，绝不放大
    let min_short = raw_w.min(raw_h).min(MIN_CONTENT_SHORT_EDGE);
    let (w, h) = fit_content_size_with_aspect(raw_w, aspect, min_short, max_w, max_h);

    let margin = 24;
    let default_x = work_area.right - w - margin;
    let default_y = work_area.bottom - h - margin;

    let max_x = (work_area.right - w).max(work_area.left);
    let max_y = (work_area.bottom - h).max(work_area.top);
    let x = prefer_x.unwrap_or(default_x).clamp(work_area.left, max_x);
    let y = prefer_y.unwrap_or(default_y).clamp(work_area.top, max_y);

    RectI::new(x, y, x + w, y + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_uv_from_sub_rect_and_compose() {
        let screen = RectI::new(0, 0, 1920, 1080);
        let sub = RectI::new(480, 270, 1440, 810);
        let uv = CropUv::from_sub_rect(screen, sub);
        assert!((uv.u0 - 0.25).abs() < 1e-5);
        assert!((uv.v0 - 0.25).abs() < 1e-5);
        assert!((uv.u1 - 0.75).abs() < 1e-5);
        assert!((uv.v1 - 0.75).abs() < 1e-5);

        // 在中心区域再次裁剪右下半部分
        let nested = uv.compose(CropUv::new(0.5, 0.5, 1.0, 1.0));
        assert!((nested.u0 - 0.5).abs() < 1e-5);
        assert!((nested.v0 - 0.5).abs() < 1e-5);
        assert!((nested.u1 - 0.75).abs() < 1e-5);
        assert!((nested.v1 - 0.75).abs() < 1e-5);

        let (x, y, w, h) = nested.to_texel_rect(1920, 1080);
        assert_eq!((x, y, w, h), (960, 540, 480, 270));
    }

    #[test]
    fn crop_uv_negative_monitor_coords() {
        // 多显示器副屏位于主屏左侧，坐标为负数
        let monitor = RectI::new(-1920, 0, 0, 1080);
        let sub = RectI::new(-960, 0, 0, 540);
        let uv = CropUv::from_sub_rect(monitor, sub);
        assert!((uv.u0 - 0.5).abs() < 1e-5);
        assert!((uv.u1 - 1.0).abs() < 1e-5);
        assert!((uv.v0 - 0.0).abs() < 1e-5);
        assert!((uv.v1 - 0.5).abs() < 1e-5);
    }

    #[test]
    fn aspect_ratio_resize_preserves_anchor() {
        let aspect = 16.0 / 9.0;
        let rect = RectI::new(100, 100, 500, 400);
        let out = constrain_aspect_rect(rect, ResizeEdge::BottomRight, aspect, 120);
        assert_eq!(out.left, 100);
        assert_eq!(out.top, 100);
        let got_aspect = out.width() as f32 / out.height() as f32;
        assert!((got_aspect - aspect).abs() < 0.02);

        let tl = constrain_aspect_rect(rect, ResizeEdge::TopLeft, aspect, 120);
        assert_eq!(tl.right, 500);
        assert_eq!(tl.bottom, 400);

        // 带阴影外扩边距时，扣除边距后的内容区必须精确保持纵横比
        let pad = 16;
        let padded = RectI::new(100 - pad, 100 - pad, 500 + pad, 400 + pad);
        let padded_out = constrain_aspect_rect_with_pad(
            padded,
            ResizeEdge::BottomRight,
            aspect,
            120,
            pad,
        );
        let inner_w = padded_out.width() - pad * 2;
        let inner_h = padded_out.height() - pad * 2;
        assert_eq!(padded_out.left, padded.left);
        assert_eq!(padded_out.top, padded.top);
        assert!(((inner_w as f32 / inner_h as f32) - aspect).abs() < 0.02);
    }

    #[test]
    fn initial_float_rect_keeps_small_region_and_scales_large_window() {
        let work = RectI::new(0, 0, 1920, 1040);
        // 1920x1080 窗口应等比缩小到合理画中画尺寸
        let large = compute_initial_float_rect(1920, 1080, work, None, None);
        assert!(large.width() <= 640 && large.height() <= 480);
        assert!(((large.width() as f32 / large.height() as f32) - 16.0 / 9.0).abs() < 0.03);

        // 300x200 选区保持 1:1 原尺寸
        let small = compute_initial_float_rect(300, 200, work, Some(100), Some(100));
        assert_eq!(small.width(), 300);
        assert_eq!(small.height(), 200);

        // 小于旧版 140px 放大阈值的小内容同样 1:1，绝不放大
        let tiny = compute_initial_float_rect(120, 40, work, Some(100), Some(100));
        assert_eq!((tiny.width(), tiny.height()), (120, 40));
        let thin = compute_initial_float_rect(320, 24, work, Some(100), Some(100));
        assert_eq!((thin.width(), thin.height()), (320, 24));
    }

    #[test]
    fn small_cropped_float_can_shrink_and_never_snaps_larger() {
        // 200x40（5:1）小裁剪浮窗：旧版最短边下限 110px 会一拖动就弹成 550x110，只能放大
        let aspect = 5.0;
        let min_short = MIN_CONTENT_SHORT_EDGE as i32;
        let start = RectI::new(100, 100, 300, 140);
        let shrunk = RectI::new(100, 100, 200, 120);
        let out = constrain_aspect_rect(shrunk, ResizeEdge::BottomRight, aspect, min_short);
        assert_eq!((out.left, out.top), (100, 100));
        assert!(out.width() < start.width() && out.height() < start.height());
        assert!(((out.width() as f32 / out.height() as f32) - aspect).abs() < 0.3);

        // 下限只兜底防塌缩：最短边不低于 MIN_CONTENT_SHORT_EDGE
        let collapse = RectI::new(100, 100, 110, 102);
        let floor = constrain_aspect_rect(collapse, ResizeEdge::BottomRight, aspect, min_short);
        assert_eq!(floor.height(), min_short);
        assert_eq!(floor.width(), min_short * 5);

        // 滚轮缩小同理：40px 高的内容缩小 8% 后必须真的变小
        let (cw, ch) = fit_content_size_with_aspect(200.0 / 1.08, aspect, MIN_CONTENT_SHORT_EDGE, 1600.0, 900.0);
        assert!(cw < 200 && ch < 40);
    }

    #[test]
    fn calibrate_window_crop_picks_matching_wgc_frame_bounds() {
        // 典型 Win10/11 最大化窗口：GetWindowRect 外扩 8px，DWM 可见框是 (0,0,1920,1040)
        let wr = RectI::new(-8, -8, 1928, 1048);
        let dwm = RectI::new(0, 0, 1920, 1040);
        let sel = RectI::new(0, 0, 960, 520);

        // 若 WGC 实际抓取了含 8px 边框的 1936x1056，u0 应从 8/1936 开始，而不是 0.0
        let uv_wr = calibrate_window_crop_uv(wr, dwm, (1936, 1056), sel);
        assert!((uv_wr.u0 - (8.0 / 1936.0)).abs() < 1e-4);
        assert!((uv_wr.v0 - (8.0 / 1056.0)).abs() < 1e-4);

        // 若 WGC 实际抓取了不含边框的 1920x1040，u0 应精确为 0.0
        let uv_dwm = calibrate_window_crop_uv(wr, dwm, (1920, 1040), sel);
        assert!((uv_dwm.u0 - 0.0).abs() < 1e-5);
        assert!((uv_dwm.u1 - 0.5).abs() < 1e-5);
    }

    #[test]
    fn reverse_input_maps_padded_cropped_float_to_source_screen() {
        // 浮窗 428x228（含 14px 阴影边距 -> 内容 400x200），只显示源窗口的右下半区域 [0.5..1.0, 0.5..1.0]
        let src = RectI::new(100, 200, 1100, 1000); // 1000x800
        let crop = CropUv::new(0.5, 0.5, 1.0, 1.0);

        // 点击内容区正中心 (pad + 200, pad + 100) -> 源纹理 (0.75, 0.75) -> (100+750, 200+600)
        let (sx, sy) =
            map_float_client_to_source_screen(214, 114, 428, 228, 14, crop, src).unwrap();
        assert!((sx - 849).abs() <= 1);
        assert!((sy - 799).abs() <= 1);
    }

    #[test]
    fn sendinput_abs_handles_negative_left_secondary_monitor() {
        // 3840x1080 双屏，副屏在左 (-1920, 0)
        let (ax0, ay0) = screen_to_sendinput_abs(-1920, 0, -1920, 0, 3840, 1080);
        assert!(ax0 <= 20 && ay0 <= 40);

        // 主屏左上角 (0, 0) 恰好位于虚拟桌面水平正中 (~32768)
        let (ax_mid, _) = screen_to_sendinput_abs(0, 540, -1920, 0, 3840, 1080);
        assert!((ax_mid - 32768).abs() <= 20);
    }

    #[test]
    fn fit_content_size_preserves_extreme_aspect_ratios_within_bounds() {
        // 超窄竖条（如程序侧边栏 120x720，aspect = 1/6）：压缩高度时宽度必须联动缩放
        let aspect_tall = 120.0 / 720.0;
        let (tw, th) = fit_content_size_with_aspect(400.0, aspect_tall, 64.0, 1600.0, 840.0);
        assert!(th <= 840 && tw <= 1600);
        assert!(((tw as f32 / th as f32) - aspect_tall).abs() < 0.02);

        // 超扁横条（如底部状态栏 900x72，aspect = 12.5）：必须保持真实比例 1:1 呈现，不得被夹到 10:1 而拉伸变形
        let aspect_wide = 900.0_f32 / 72.0;
        let (ww, wh) = fit_content_size_with_aspect(900.0, aspect_wide, 16.0, 1600.0, 840.0);
        assert_eq!((ww, wh), (900, 72));
        let uv_wide = CropUv::from_sub_rect(RectI::new(0, 0, 1920, 1080), RectI::new(0, 1000, 900, 1072));
        assert!((uv_wide.aspect_ratio(1920, 1080) - aspect_wide).abs() < 0.05);

        // 窄长局部框选创建浮窗也必须保比例且位于工作区内
        let work = RectI::new(0, 0, 1920, 1040);
        let narrow = compute_initial_float_rect(90, 540, work, None, None);
        assert!(narrow.height() <= 480);
        assert!(((narrow.width() as f32 / narrow.height() as f32) - (90.0 / 540.0)).abs() < 0.03);
    }
}
