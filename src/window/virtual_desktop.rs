//! 跨虚拟桌面固定与状态检测辅助。

use windows::{
    Win32::{
        Foundation::HWND,
        System::Com::{CLSCTX_ALL, CoCreateInstance},
        UI::{
            Shell::{IVirtualDesktopManager, VirtualDesktopManager},
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetWindowLongPtrW, SW_HIDE, SW_SHOWNOACTIVATE, SetWindowLongPtrW,
                ShowWindow, WS_EX_TOOLWINDOW,
            },
        },
    },
};

pub struct VirtualDesktopHelper {
    manager: Option<IVirtualDesktopManager>,
}

impl VirtualDesktopHelper {
    pub fn new() -> Self {
        let manager = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() };
        Self { manager }
    }

    #[allow(dead_code)]
    pub fn is_on_current_desktop(&self, hwnd: HWND) -> Option<bool> {
        let mgr = self.manager.as_ref()?;
        unsafe { mgr.IsWindowOnCurrentVirtualDesktop(hwnd).ok().map(|b| b.as_bool()) }
    }

    /// 切换浮窗是否跨虚拟桌面显示。
    ///
    /// 在 Windows 10/11（含 Build 26100）中，`WS_EX_TOOLWINDOW` 顶层浮窗由系统 Shell 原生在所有
    /// 虚拟桌面保持可见；移除该样式则仅停留在当前虚拟桌面。通过短暂隐藏再无激活显示促使 Shell 立刻生效。
    pub fn apply_pin_all_desktops(hwnd: HWND, pin: bool, currently_visible: bool) {
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let has_tool = (ex & WS_EX_TOOLWINDOW.0 as isize) != 0;
            if has_tool == pin {
                return;
            }
            let new_ex = if pin {
                ex | WS_EX_TOOLWINDOW.0 as isize
            } else {
                ex & !(WS_EX_TOOLWINDOW.0 as isize)
            };

            if currently_visible {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            if currently_visible {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }
}
