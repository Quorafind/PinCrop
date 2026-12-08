pub mod chrome_tab;
pub mod wgc;

use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, ID3D11Texture2D};

use crate::chrome::{ChromeRawFrame, ChromeTabCommand};

/// 浮窗统一采集源抽象：支持原生 WGC 窗口/显示器采集与 Chrome 扩展标签页视频流。
pub enum FloatCapture {
    Wgc(wgc::WgcCapture),
    ChromeTab(chrome_tab::ChromeTabCapture),
}

impl FloatCapture {
    pub fn set_paused(&self, paused: bool) {
        match self {
            Self::Wgc(c) => c.set_paused(paused),
            Self::ChromeTab(c) => c.set_paused(paused),
        }
    }

    pub fn set_cursor_capture(&self, enabled: bool) {
        match self {
            Self::Wgc(c) => c.set_cursor_capture(enabled),
            Self::ChromeTab(c) => {
                let _ = c.send_command(ChromeTabCommand::SetCursorCapture {
                    tab_id: c.tab_id,
                    enabled,
                });
            }
        }
    }

    pub fn latest_srv(&self) -> Option<(ID3D11ShaderResourceView, u32, u32)> {
        match self {
            Self::Wgc(c) => c.latest_srv(),
            Self::ChromeTab(c) => c.latest_srv(),
        }
    }

    pub fn latest_wgc_texture(&self) -> Option<(ID3D11Texture2D, u32, u32, u64)> {
        match self {
            Self::Wgc(c) => c.latest_texture_with_seq(),
            Self::ChromeTab(_) => None,
        }
    }

    pub fn latest_chrome_meta(&self) -> Option<(u64, u32, u32)> {
        match self {
            Self::ChromeTab(c) => c.latest_raw_meta(),
            Self::Wgc(_) => None,
        }
    }

    pub fn latest_chrome_frame(&self) -> Option<ChromeRawFrame> {
        match self {
            Self::ChromeTab(c) => c.latest_raw_frame(),
            Self::Wgc(_) => None,
        }
    }

    /// WGC 采集是否已去掉系统黄色采集边框（Chrome 标签页流无此边框）。
    pub fn border_hidden(&self) -> bool {
        match self {
            Self::Wgc(c) => c.border_hidden(),
            Self::ChromeTab(_) => true,
        }
    }

    pub fn chrome_tab_id(&self) -> Option<u32> {
        match self {
            Self::ChromeTab(c) => Some(c.tab_id),
            Self::Wgc(_) => None,
        }
    }

    pub fn mark_chrome_closed_by_remote(&self) {
        if let Self::ChromeTab(c) = self {
            c.mark_closed_by_remote();
        }
    }

    pub fn stop_chrome_now(&self) {
        if let Self::ChromeTab(c) = self {
            c.stop_now();
        }
    }

    pub fn send_chrome_command(&self, cmd: ChromeTabCommand) -> bool {
        match self {
            Self::ChromeTab(c) => c.send_command(cmd),
            Self::Wgc(_) => false,
        }
    }
}
