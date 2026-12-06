//! 窗口缩略图无黄框异步采样器：基于 `PrintWindow(PW_RENDERFULLCONTENT)` 与高质量盒式下采样，
//! 输出统一 16:9（320×180）纯色暗底 letterbox `cpui::Bitmap`，零 GDI 句柄泄漏。

use std::ffi::c_void;

use cpui::Bitmap;
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DeleteDC,
            DeleteObject, DIB_RGB_COLORS, SelectObject,
        },
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
    UI::WindowsAndMessaging::{
        GetWindowRect, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, SMTO_ABORTIFHUNG,
        SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    },
};

pub const THUMB_WIDTH: u32 = 320;
pub const THUMB_HEIGHT: u32 = 180;
pub const LIVE_PREVIEW_WIDTH: u32 = 288;
pub const LIVE_PREVIEW_HEIGHT: u32 = 162;

/// Win32 `PW_RENDERFULLCONTENT`（支持 DWM 合成与 Chrome / Electron / DirectComposition 现代应用）。
const PW_RENDERFULLCONTENT_FLAG: u32 = 0x0000_0002;
/// 缩略图信箱暗色底（#0D1016，与面板卡片表面 #12151B 形成柔和层次，零渐变）。
const LETTERBOX_BG: [u8; 4] = [0x0D, 0x10, 0x16, 0xFF];
/// 单边安全上限，防止畸形虚拟窗口分配过大 DIB。
const MAX_CAPTURE_DIM: i32 = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum WindowPreviewState {
    /// 后台正在采样中。
    Pending,
    /// 采样成功，持有 `Arc` 零拷贝共享的 16:9 缩略图。
    Ready(Bitmap),
    /// 目标窗口当前处于最小化状态。
    Minimized,
    /// 目标窗口暂不支持静态采样或无响应（仍可直接捕获）。
    Unavailable,
}

/// 在后台工作线程中对单个桌面窗口执行一次无黄框、防卡死的缩略图采样。
pub fn sample_window_thumbnail(hwnd_raw: isize) -> WindowPreviewState {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return WindowPreviewState::Unavailable;
        }
        if IsIconic(hwnd).as_bool() {
            return WindowPreviewState::Minimized;
        }
        if IsHungAppWindow(hwnd).as_bool() {
            return WindowPreviewState::Unavailable;
        }
        // 120ms 快速探活，避免阻塞在假死进程上
        let mut _res = 0usize;
        if SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            120,
            Some(&mut _res),
        )
        .0 == 0
        {
            return WindowPreviewState::Unavailable;
        }

        let mut win_rc = RECT::default();
        if GetWindowRect(hwnd, &mut win_rc).is_err() {
            return WindowPreviewState::Unavailable;
        }
        let raw_w = (win_rc.right - win_rc.left).clamp(0, MAX_CAPTURE_DIM);
        let raw_h = (win_rc.bottom - win_rc.top).clamp(0, MAX_CAPTURE_DIM);
        if raw_w < 16 || raw_h < 16 {
            return WindowPreviewState::Unavailable;
        }

        // 计算不含 Win10/11 透明阴影边距的有效可视区域
        let mut ext_rc = win_rc;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut ext_rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        );
        let crop_x = (ext_rc.left - win_rc.left).clamp(0, raw_w - 1) as u32;
        let crop_y = (ext_rc.top - win_rc.top).clamp(0, raw_h - 1) as u32;
        let crop_w = ((ext_rc.right - win_rc.left).clamp(crop_x as i32 + 1, raw_w) - crop_x as i32)
            as u32;
        let crop_h = ((ext_rc.bottom - win_rc.top).clamp(crop_y as i32 + 1, raw_h) - crop_y as i32)
            as u32;

        // 创建 32bpp Top-Down DIBSection 并通过 PrintWindow 抓取画面
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return WindowPreviewState::Unavailable;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: raw_w,
                biHeight: -raw_h, // Top-down，首行即画面顶部
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            return WindowPreviewState::Unavailable;
        };
        if hbmp.is_invalid() || bits_ptr.is_null() {
            let _ = DeleteDC(mem_dc);
            return WindowPreviewState::Unavailable;
        }

        let old_obj = SelectObject(mem_dc, hbmp.into());
        let byte_len = (raw_w as usize) * (raw_h as usize) * 4;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

        let mut ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT_FLAG)).as_bool();
        if !ok {
            ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(0)).as_bool();
        }

        let preview = if ok {
            let bgra = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
            match downsample_bgra_to_letterbox_rgba(
                bgra,
                raw_w as u32,
                raw_h as u32,
                (crop_x, crop_y, crop_w, crop_h),
                THUMB_WIDTH,
                THUMB_HEIGHT,
            ) {
                Some(rgba) => Bitmap::from_rgba(THUMB_WIDTH, THUMB_HEIGHT, rgba)
                    .map(WindowPreviewState::Ready)
                    .unwrap_or(WindowPreviewState::Unavailable),
                None => WindowPreviewState::Unavailable,
            }
        } else {
            WindowPreviewState::Unavailable
        };

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        preview
    }
}

/// 将源 BGRA 缓冲的有效子矩形等比 letterbox 缩放至 `dst_w × dst_h` RGBA 位图。
/// 采用 2×2 超采样盒式滤波兼顾清晰度与低开销；若画面全黑未绘出则返回 `None`。
pub fn downsample_bgra_to_letterbox_rgba(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    crop: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    let stride = (src_w as usize).checked_mul(4)?;
    downsample_pixels_to_letterbox_rgba(
        src_bgra, src_w, src_h, stride, crop, dst_w, dst_h, true, true,
    )
}

/// 将带行步距（如 D3D11 Staging 纹理 `RowPitch`）的 BGRA 缓冲按裁剪子矩形下采样为 RGBA 位图。
pub fn downsample_bgra_strided_to_letterbox_rgba(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride_bytes: usize,
    crop: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    downsample_pixels_to_letterbox_rgba(
        src_bgra,
        src_w,
        src_h,
        src_stride_bytes,
        crop,
        dst_w,
        dst_h,
        true,
        false,
    )
}

/// 将紧致 RGBA 缓冲（如 Chrome 扩展视频帧）按裁剪子矩形下采样为 letterbox RGBA 位图。
pub fn downsample_rgba_to_letterbox_rgba(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    crop: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    let stride = (src_w as usize).checked_mul(4)?;
    downsample_pixels_to_letterbox_rgba(
        src_rgba, src_w, src_h, stride, crop, dst_w, dst_h, false, false,
    )
}

#[allow(clippy::too_many_arguments)]
fn downsample_pixels_to_letterbox_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride_bytes: usize,
    crop: (u32, u32, u32, u32),
    dst_w: u32,
    dst_h: u32,
    is_bgra: bool,
    reject_blank: bool,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let min_row_bytes = (src_w as usize).checked_mul(4)?;
    if src_stride_bytes < min_row_bytes {
        return None;
    }
    let required_bytes = src_stride_bytes
        .checked_mul((src_h - 1) as usize)?
        .checked_add(min_row_bytes)?;
    if src.len() < required_bytes {
        return None;
    }

    let (cx, cy, cw, ch) = crop;
    let cw = cw.min(src_w.saturating_sub(cx));
    let ch = ch.min(src_h.saturating_sub(cy));
    if cw < 2 || ch < 2 {
        return None;
    }

    // 计算居中 letterbox 目标矩形
    let scale = (dst_w as f32 / cw as f32).min(dst_h as f32 / ch as f32);
    let fit_w = ((cw as f32 * scale).round() as u32).clamp(1, dst_w);
    let fit_h = ((ch as f32 * scale).round() as u32).clamp(1, dst_h);
    let off_x = (dst_w - fit_w) / 2;
    let off_y = (dst_h - fit_h) / 2;

    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for px in out.chunks_exact_mut(4) {
        px.copy_from_slice(&LETTERBOX_BG);
    }

    let mut non_black_pixels = 0usize;
    let step_x = cw as f32 / fit_w as f32;
    let step_y = ch as f32 / fit_h as f32;
    let (r_off, b_off) = if is_bgra { (2usize, 0usize) } else { (0usize, 2usize) };

    for dy in 0..fit_h {
        let sy0 = cy as f32 + dy as f32 * step_y;
        let sy1 = (sy0 + step_y * 0.5).min((cy + ch - 1) as f32);
        let y0 = (sy0 as u32).min(src_h - 1) as usize;
        let y1 = (sy1 as u32).min(src_h - 1) as usize;
        let row0 = y0 * src_stride_bytes;
        let row1 = y1 * src_stride_bytes;
        let dst_row = ((off_y + dy) as usize) * (dst_w as usize);

        for dx in 0..fit_w {
            let sx0 = cx as f32 + dx as f32 * step_x;
            let sx1 = (sx0 + step_x * 0.5).min((cx + cw - 1) as f32);
            let x0 = (sx0 as u32).min(src_w - 1) as usize;
            let x1 = (sx1 as u32).min(src_w - 1) as usize;

            let i00 = row0 + x0 * 4;
            let i01 = row0 + x1 * 4;
            let i10 = row1 + x0 * 4;
            let i11 = row1 + x1 * 4;

            let r = ((src[i00 + r_off] as u32
                + src[i01 + r_off] as u32
                + src[i10 + r_off] as u32
                + src[i11 + r_off] as u32)
                >> 2) as u8;
            let g = ((src[i00 + 1] as u32
                + src[i01 + 1] as u32
                + src[i10 + 1] as u32
                + src[i11 + 1] as u32)
                >> 2) as u8;
            let b = ((src[i00 + b_off] as u32
                + src[i01 + b_off] as u32
                + src[i10 + b_off] as u32
                + src[i11 + b_off] as u32)
                >> 2) as u8;

            if (r | g | b) != 0 {
                non_black_pixels += 1;
            }

            let dst_idx = (dst_row + (off_x + dx) as usize) * 4;
            out[dst_idx] = r;
            out[dst_idx + 1] = g;
            out[dst_idx + 2] = b;
            out[dst_idx + 3] = 0xFF;
        }
    }

    // 静态 PrintWindow 采样若全部像素都是 0（未绘制/纯黑空表面），判定为采样不可用
    if reject_blank && non_black_pixels < 8 {
        return None;
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_downsampler_preserves_aspect_converts_bgra_and_rejects_blank() {
        // 40×80 竖屏窗口（纯蓝 BGRA: B=240, G=120, R=40, A=0 -> RGBA: 40, 120, 240, 255）
        let mut src = vec![0u8; 40 * 80 * 4];
        for px in src.chunks_exact_mut(4) {
            px[0] = 240; // B
            px[1] = 120; // G
            px[2] = 40;  // R
            px[3] = 0;   // GDI PrintWindow 常见 alpha=0
        }
        let rgba = downsample_bgra_to_letterbox_rgba(&src, 40, 80, (0, 0, 40, 80), 32, 18)
            .expect("valid vertical window");
        assert_eq!(rgba.len(), 32 * 18 * 4);
        // 左侧留白区应为 letterbox 背景色
        assert_eq!(&rgba[0..4], &LETTERBOX_BG);
        // 中心点应为正确转换后的 RGBA 且 Alpha=255
        let center = (9 * 32 + 16) * 4;
        assert_eq!(&rgba[center..center + 4], &[40, 120, 240, 255]);

        // 全零画面应被识别并拒绝
        let blank = vec![0u8; 40 * 40 * 4];
        assert!(downsample_bgra_to_letterbox_rgba(&blank, 40, 40, (0, 0, 40, 40), 32, 18).is_none());

        // RGBA 模式保留通道顺序且允许活跃实时画面的暗色帧
        let mut rgba_src = vec![0u8; 20 * 20 * 4];
        for px in rgba_src.chunks_exact_mut(4) {
            px.copy_from_slice(&[200, 90, 30, 255]);
        }
        let rgba_out = downsample_rgba_to_letterbox_rgba(&rgba_src, 20, 20, (2, 2, 16, 16), 32, 18)
            .expect("valid rgba crop");
        assert_eq!(&rgba_out[center..center + 4], &[200, 90, 30, 255]);

        // 带行步距 padding 的 BGRA 纹理应正确跳过行尾对齐字节
        let stride = 20 * 4 + 16;
        let mut strided = vec![0u8; stride * 20];
        for y in 0..20 {
            for x in 0..20 {
                let off = y * stride + x * 4;
                strided[off] = 60;      // B
                strided[off + 1] = 180; // G
                strided[off + 2] = 90;  // R
                strided[off + 3] = 255;
            }
        }
        let strided_out = downsample_bgra_strided_to_letterbox_rgba(
            &strided,
            20,
            20,
            stride,
            (0, 0, 20, 20),
            32,
            18,
        )
        .expect("strided bgra");
        assert_eq!(&strided_out[center..center + 4], &[90, 180, 60, 255]);
    }
}
