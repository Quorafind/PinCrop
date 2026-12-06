//! Chrome 扩展标签页纹理采集源：将 WebSocket 接收的 RGBA 帧直接上传至 D3D11 纹理供 `FloatRenderer` 复用。

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{
                D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                ID3D11Device, ID3D11ShaderResourceView, ID3D11Texture2D,
            },
            Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC},
        },
    },
    core::Result,
};

use crate::{
    chrome::{ChromeBridge, ChromeRawFrame, ChromeTabCommand},
    graphics::device::GraphicsDevice,
};

struct UploadedTexture {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
    seq: u64,
}

/// 单个 Chrome 后台标签页（或局部区域）的视频流采集管线。
pub struct ChromeTabCapture {
    pub tab_id: u32,
    gfx: Rc<GraphicsDevice>,
    bridge: Rc<ChromeBridge>,
    slot: Arc<Mutex<Option<ChromeRawFrame>>>,
    paused: Arc<AtomicBool>,
    uploaded: RefCell<Option<UploadedTexture>>,
    closed_by_remote: AtomicBool,
    stopped: AtomicBool,
}

impl ChromeTabCapture {
    pub fn start(
        gfx: Rc<GraphicsDevice>,
        bridge: Rc<ChromeBridge>,
        tab_id: u32,
        notify_hwnd: HWND,
    ) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let slot = bridge.register_tab(tab_id, notify_hwnd, Arc::clone(&paused));
        Self {
            tab_id,
            gfx,
            bridge,
            slot,
            paused,
            uploaded: RefCell::new(None),
            closed_by_remote: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn mark_closed_by_remote(&self) {
        self.closed_by_remote.store(true, Ordering::Release);
    }

    /// 幂等立即停止并向 Chrome 扩展发送 `stop_tab`（窗口销毁或应用退出时即刻调用，不等待 Rc 回收）。
    pub fn stop_now(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let notify_stop = !self.closed_by_remote.load(Ordering::Acquire);
        self.bridge.unregister_tab(self.tab_id, notify_stop);
    }

    pub fn send_command(&self, cmd: ChromeTabCommand) -> bool {
        self.bridge.send_command(cmd)
    }

    /// 返回当前已缓存原始 RGBA 帧的序号与尺寸（零克隆，用于活跃浮窗预览脏检查）。
    pub fn latest_raw_meta(&self) -> Option<(u64, u32, u32)> {
        let guard = self.slot.lock().ok()?;
        let f = guard.as_ref()?;
        Some((f.seq, f.width, f.height))
    }

    /// 取出最新 CPU 侧原始 RGBA 帧供活跃浮窗实时预览下采样。
    pub fn latest_raw_frame(&self) -> Option<ChromeRawFrame> {
        self.slot.lock().ok().and_then(|g| g.clone())
    }

    /// 若有新 RGBA 帧到达则按需上传至 D3D11 纹理，返回最新 SRV 与纹理尺寸。
    pub fn latest_srv(&self) -> Option<(ID3D11ShaderResourceView, u32, u32)> {
        let pending = self.slot.lock().ok().and_then(|g| g.clone());
        let mut cache = self.uploaded.borrow_mut();

        if let Some(frame) = pending {
            let need_upload = cache
                .as_ref()
                .is_none_or(|cur| cur.seq != frame.seq || cur.width != frame.width || cur.height != frame.height);
            if need_upload {
                let need_recreate = cache
                    .as_ref()
                    .is_none_or(|cur| cur.width != frame.width || cur.height != frame.height);
                if need_recreate {
                    if let Ok((tex, srv)) =
                        create_rgba_texture(&self.gfx.d3d_device, frame.width, frame.height)
                    {
                        *cache = Some(UploadedTexture {
                            texture: tex,
                            srv,
                            width: frame.width,
                            height: frame.height,
                            seq: 0,
                        });
                    }
                }
                if let Some(cur) = cache.as_mut() {
                    let row_pitch = frame.width.saturating_mul(4);
                    if frame.rgba.len() >= (row_pitch as usize) * (frame.height as usize) {
                        unsafe {
                            self.gfx.d3d_context.UpdateSubresource(
                                &cur.texture,
                                0,
                                None,
                                frame.rgba.as_ptr() as *const _,
                                row_pitch,
                                0,
                            );
                        }
                        cur.seq = frame.seq;
                    }
                }
            }
        }

        cache
            .as_ref()
            .map(|cur| (cur.srv.clone(), cur.width, cur.height))
    }
}

impl Drop for ChromeTabCapture {
    fn drop(&mut self) {
        self.stop_now();
    }
}

fn create_rgba_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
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
    Ok((texture, srv))
}
