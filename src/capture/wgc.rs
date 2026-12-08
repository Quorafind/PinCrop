//! Windows.Graphics.Capture (WGC) 多路零拷贝采集管线。

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::DirectXPixelFormat,
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                ID3D11Device, ID3D11ShaderResourceView, ID3D11Texture2D,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::IDirect3DDxgiInterfaceAccess,
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{Interface, Result, factory},
};

use crate::graphics::device::GraphicsDevice;

/// 新帧就绪通知（发往对应浮窗 HWND）。
pub const WM_APP_FRAME_READY: u32 = WM_APP + 101;
/// 源窗口或采集项已关闭通知（发往对应浮窗 HWND）。
pub const WM_APP_CAPTURE_CLOSED: u32 = WM_APP + 102;

#[derive(Debug, Clone, Copy)]
pub enum CaptureTarget {
    Window(HWND),
    Monitor(HMONITOR),
}

/// 跨线程传递受保护的 COM/WinRT 图形接口包装器。
///
/// SAFETY: `GraphicsDevice` 在创建时已开启 `ID3D11Multithread::SetMultithreadProtected(true)`，
/// 且 `IDirect3DDevice` 与 WGC `CreateFreeThreaded` 均为自由线程安全对象。
struct SendInterface<T>(T);
unsafe impl<T> Send for SendInterface<T> {}
unsafe impl<T> Sync for SendInterface<T> {}

impl<T> SendInterface<T> {
    #[inline]
    fn get(&self) -> &T {
        &self.0
    }
}

/// 浮窗持有的最新显存帧（GPU-only，零 CPU 拷贝）。
pub struct LatestFrame {
    pub texture: ID3D11Texture2D,
    pub srv: ID3D11ShaderResourceView,
    pub width: u32,
    pub height: u32,
}

unsafe impl Send for LatestFrame {}

struct SharedFrameState {
    latest: Option<LatestFrame>,
    pool_size: SizeInt32,
}

pub struct WgcCapture {
    item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_token: i64,
    closed_token: i64,
    state: Arc<Mutex<SharedFrameState>>,
    paused: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    frame_pending: Arc<AtomicBool>,
    frame_seq: Arc<AtomicU64>,
    initial_size: (u32, u32),
    border_hidden: bool,
}

impl WgcCapture {
    pub fn start(
        gfx: &GraphicsDevice,
        target: CaptureTarget,
        notify_hwnd: HWND,
        show_cursor: bool,
    ) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe {
            match target {
                CaptureTarget::Window(hwnd) => interop.CreateForWindow(hwnd)?,
                CaptureTarget::Monitor(hmon) => interop.CreateForMonitor(hmon)?,
            }
        };

        let raw_size = item.Size()?;
        let init_size = SizeInt32 {
            Width: raw_size.Width.max(1),
            Height: raw_size.Height.max(1),
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &gfx.winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            init_size,
        )?;
        let session = frame_pool.CreateCaptureSession(&item)?;

        // Windows 10 20348+ / Windows 11 支持去掉系统黄色采集边框（更早的 Win10 会失败，边框始终可见）
        let border_hidden = session.SetIsBorderRequired(false).is_ok();
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);

        let state = Arc::new(Mutex::new(SharedFrameState {
            latest: None,
            pool_size: init_size,
        }));
        let paused = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let frame_pending = Arc::new(AtomicBool::new(false));
        let frame_seq = Arc::new(AtomicU64::new(0));

        let notify_raw = notify_hwnd.0 as usize;

        // 注册帧到达回调
        let d3d_device = SendInterface(gfx.d3d_device.clone());
        let d3d_context = SendInterface(gfx.d3d_context.clone());
        let winrt_device = SendInterface(gfx.winrt_device.clone());
        let cb_state = Arc::clone(&state);
        let cb_paused = Arc::clone(&paused);
        let cb_stopped = Arc::clone(&stopped);
        let cb_pending = Arc::clone(&frame_pending);
        let cb_seq = Arc::clone(&frame_seq);

        let frame_token = frame_pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                if cb_stopped.load(Ordering::Acquire) {
                    return Ok(());
                }
                let Some(pool) = pool.as_ref() else {
                    return Ok(());
                };
                let Ok(frame) = pool.TryGetNextFrame() else {
                    return Ok(());
                };

                // 暂停时直接丢弃新帧，保留显存中已锁存的上一帧
                if cb_paused.load(Ordering::Acquire) {
                    let _ = frame.Close();
                    return Ok(());
                }

                let content_size = frame.ContentSize().unwrap_or(init_size);
                let cw = content_size.Width.max(1) as u32;
                let ch = content_size.Height.max(1) as u32;

                let mut need_recreate = false;
                if let Ok(surface) = frame.Surface() {
                    if let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() {
                        if let Ok(src_tex) = unsafe { access.GetInterface::<ID3D11Texture2D>() } {
                            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                            unsafe { src_tex.GetDesc(&mut src_desc) };

                            let copy_w = cw.min(src_desc.Width).max(1);
                            let copy_h = ch.min(src_desc.Height).max(1);

                            if let Ok(mut guard) = cb_state.lock() {
                                if content_size.Width != guard.pool_size.Width
                                    || content_size.Height != guard.pool_size.Height
                                {
                                    guard.pool_size = SizeInt32 {
                                        Width: content_size.Width.max(1),
                                        Height: content_size.Height.max(1),
                                    };
                                    need_recreate = true;
                                }

                                let need_alloc = match &guard.latest {
                                    Some(f) => f.width != copy_w || f.height != copy_h,
                                    None => true,
                                };
                                if need_alloc {
                                    if let Ok(new_frame) =
                                        create_gpu_texture(d3d_device.get(), copy_w, copy_h)
                                    {
                                        guard.latest = Some(new_frame);
                                    }
                                }

                                if let Some(dst) = &guard.latest {
                                    let src_box = D3D11_BOX {
                                        left: 0,
                                        top: 0,
                                        front: 0,
                                        right: copy_w,
                                        bottom: copy_h,
                                        back: 1,
                                    };
                                    unsafe {
                                        d3d_context.get().CopySubresourceRegion(
                                            &dst.texture,
                                            0,
                                            0,
                                            0,
                                            0,
                                            &src_tex,
                                            0,
                                            Some(&src_box),
                                        );
                                    }
                                    cb_seq.fetch_add(1, Ordering::Release);
                                }
                            }
                        }
                    }
                }

                let _ = frame.Close();

                if need_recreate {
                    let target_size = SizeInt32 {
                        Width: cw as i32,
                        Height: ch as i32,
                    };
                    let _ = pool.Recreate(
                        winrt_device.get(),
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        target_size,
                    );
                }

                // 合并同一刷新周期内的重复帧消息，防止淹没主线程队列
                if !cb_pending.swap(true, Ordering::AcqRel) {
                    let hwnd = HWND(notify_raw as *mut _);
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_APP_FRAME_READY, WPARAM(0), LPARAM(0));
                    }
                }
                Ok(())
            },
        ))?;

        // 监听源窗口关闭事件
        let closed_stopped = Arc::clone(&stopped);
        let closed_token = item.Closed(&TypedEventHandler::new(move |_, _| {
            if !closed_stopped.load(Ordering::Acquire) {
                let hwnd = HWND(notify_raw as *mut _);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_CAPTURE_CLOSED, WPARAM(0), LPARAM(0));
                }
            }
            Ok(())
        }))?;

        session.StartCapture()?;

        Ok(Self {
            item,
            frame_pool,
            session,
            frame_token,
            closed_token,
            state,
            paused,
            stopped,
            frame_pending,
            frame_seq,
            initial_size: (init_size.Width as u32, init_size.Height as u32),
            border_hidden,
        })
    }

    /// 是否成功去掉了系统黄色采集边框（旧版 Win10 不支持）。
    pub fn border_hidden(&self) -> bool {
        self.border_hidden
    }

    pub fn initial_size(&self) -> (u32, u32) {
        self.initial_size
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn set_cursor_capture(&self, enabled: bool) {
        let _ = self.session.SetIsCursorCaptureEnabled(enabled);
    }

    /// 清除帧就绪去抖标志并返回最新显存 SRV 及真实纹理尺寸。
    pub fn latest_srv(&self) -> Option<(ID3D11ShaderResourceView, u32, u32)> {
        self.frame_pending.store(false, Ordering::Release);
        let guard = self.state.lock().ok()?;
        let f = guard.latest.as_ref()?;
        Some((f.srv.clone(), f.width, f.height))
    }

    /// 获取最新锁存帧的底层纹理与帧序号（供工作台活跃浮窗实时渲染视图按需增量采样）。
    pub fn latest_texture_with_seq(&self) -> Option<(ID3D11Texture2D, u32, u32, u64)> {
        let guard = self.state.lock().ok()?;
        let f = guard.latest.as_ref()?;
        let seq = self.frame_seq.load(Ordering::Acquire);
        Some((f.texture.clone(), f.width, f.height, seq))
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.frame_pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

fn create_gpu_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<LatestFrame> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };

    let mut texture = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
    }
    let texture = texture.ok_or_else(windows::core::Error::from_thread)?;

    let mut srv = None;
    unsafe {
        device.CreateShaderResourceView(&texture, None, Some(&mut srv))?;
    }
    let srv = srv.ok_or_else(windows::core::Error::from_thread)?;

    Ok(LatestFrame {
        texture,
        srv,
        width,
        height,
    })
}
