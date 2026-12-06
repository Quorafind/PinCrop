//! 按程序（进程名）与窗口枚举模块：供托盘菜单、程序跟随模式与屏幕拾取器共用。

use std::collections::HashMap;

use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        },
    },
    core::{BOOL, PWSTR},
};

use crate::math::RectI;

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: HWND,
    #[allow(dead_code)]
    pub pid: u32,
    pub app_name: String,
    pub app_key: String,
    pub title: String,
    pub rect: RectI,
    pub minimized: bool,
}

#[derive(Debug, Clone)]
pub struct AppGroup {
    pub app_name: String,
    pub app_key: String,
    pub windows: Vec<WindowInfo>,
}

/// 当前前台聚焦窗口的完整元信息（含 Win32 窗口类名，用于智能识别终端/浏览器/普通程序）。
#[derive(Debug, Clone)]
pub struct FocusedWindowInfo {
    pub window: WindowInfo,
    pub class_name: String,
}

fn is_system_shell_class(cls_name: &str) -> bool {
    matches!(
        cls_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
    )
}

/// 枚举当前桌面所有可采集顶层窗口（按 Z-Order 从前到后排列）。
pub fn enumerate_windows(include_minimized: bool) -> Vec<WindowInfo> {
    struct Ctx {
        self_pid: u32,
        include_minimized: bool,
        pid_cache: HashMap<u32, (String, String)>,
        list: Vec<WindowInfo>,
    }

    let mut ctx = Ctx {
        self_pid: unsafe { GetCurrentProcessId() },
        include_minimized,
        pid_cache: HashMap::new(),
        list: Vec::new(),
    };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let minimized = IsIconic(hwnd).as_bool();
            if minimized && !ctx.include_minimized {
                return BOOL(1);
            }

            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == ctx.self_pid {
                return BOOL(1);
            }

            // 过滤被系统 DWM 隐藏的 UWP 幽灵窗口或其他虚拟桌面窗口
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                std::mem::size_of::<u32>() as u32,
            );
            if cloaked != 0 {
                return BOOL(1);
            }

            let mut cls_buf = [0u16; 128];
            let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
            let cls_name = String::from_utf16_lossy(&cls_buf[..cls_len]);
            if is_system_shell_class(cls_name.as_str()) {
                return BOOL(1);
            }

            let mut title_buf = [0u16; 256];
            let title_len = GetWindowTextW(hwnd, &mut title_buf) as usize;
            if title_len == 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&title_buf[..title_len]);

            let rect = if minimized {
                RectI::default()
            } else {
                let mut rc = RECT::default();
                let got_dwm = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    &mut rc as *mut RECT as *mut _,
                    std::mem::size_of::<RECT>() as u32,
                )
                .is_ok();
                if !got_dwm && GetWindowRect(hwnd, &mut rc).is_err() {
                    return BOOL(1);
                }
                let r = RectI::new(rc.left, rc.top, rc.right, rc.bottom);
                if r.width() < 40 || r.height() < 40 {
                    return BOOL(1);
                }
                r
            };

            let (app_name, app_key) = ctx
                .pid_cache
                .entry(pid)
                .or_insert_with(|| query_process_name(pid))
                .clone();

            ctx.list.push(WindowInfo {
                hwnd,
                pid,
                app_name,
                app_key,
                title,
                rect,
                minimized,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.list
}

/// 将窗口列表按程序名（不区分大小写）聚合，保留 Z-Order 优先级（最先出现的活跃程序排在前）。
pub fn group_windows_by_app(windows: Vec<WindowInfo>) -> Vec<AppGroup> {
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<AppGroup> = Vec::new();

    for w in windows {
        if let Some(&idx) = index_by_key.get(&w.app_key) {
            groups[idx].windows.push(w);
        } else {
            let idx = groups.len();
            index_by_key.insert(w.app_key.clone(), idx);
            groups.push(AppGroup {
                app_name: w.app_name.clone(),
                app_key: w.app_key.clone(),
                windows: vec![w],
            });
        }
    }
    groups
}

/// 枚举当前所有可采集程序（已按程序名聚合）。
pub fn enumerate_app_groups(include_minimized: bool) -> Vec<AppGroup> {
    group_windows_by_app(enumerate_windows(include_minimized))
}

/// 查询指定窗口所属进程的可读程序名与归一化键。
pub fn query_window_app(hwnd: HWND) -> (String, String) {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return ("Unknown".to_string(), "unknown".to_string());
    }
    query_process_name(pid)
}

/// 查询指定外部顶层窗口的完整聚焦元信息（自动过滤自身进程、最小化、DWM 隐藏与系统外壳窗口）。
pub fn query_external_focused_window(hwnd: HWND) -> Option<FocusedWindowInfo> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return None;
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }

        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return None;
        }

        let mut cls_buf = [0u16; 128];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let class_name = String::from_utf16_lossy(&cls_buf[..cls_len]);
        if is_system_shell_class(&class_name) {
            return None;
        }

        let mut rc = RECT::default();
        let got_dwm = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got_dwm && GetWindowRect(hwnd, &mut rc).is_err() {
            return None;
        }
        let rect = RectI::new(rc.left, rc.top, rc.right, rc.bottom);
        if rect.width() < 40 || rect.height() < 40 {
            return None;
        }

        let (app_name, app_key) = query_process_name(pid);

        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf) as usize;
        let title = if title_len > 0 {
            String::from_utf16_lossy(&title_buf[..title_len])
        } else if matches!(
            class_name.as_str(),
            "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS"
        ) {
            app_name.clone()
        } else {
            return None;
        };

        Some(FocusedWindowInfo {
            window: WindowInfo {
                hwnd,
                pid,
                app_name,
                app_key,
                title,
                rect,
                minimized: false,
            },
            class_name,
        })
    }
}

/// 为“按程序跟随采集”选择当前最合适的活跃窗口：
/// 1. 若当前前台窗口属于该程序且可见未最小化，优先切换到该前台窗口；
/// 2. 否则若当前已绑定的 `current_hwnd` 依然有效且未最小化，保持稳定不抖动；
/// 3. 否则退回到 Z-Order 最前的属于该程序的未最小化窗口。
pub fn find_best_window_for_app(app_key: &str, current_hwnd: HWND) -> Option<WindowInfo> {
    let windows = enumerate_windows(false);
    let fg = unsafe { GetForegroundWindow() };

    if !fg.is_invalid() {
        if let Some(hit) = windows.iter().find(|w| w.hwnd == fg && w.app_key == app_key) {
            return Some(hit.clone());
        }
    }

    if !current_hwnd.is_invalid() && unsafe { IsWindow(Some(current_hwnd)).as_bool() } {
        if let Some(cur) = windows
            .iter()
            .find(|w| w.hwnd == current_hwnd && w.app_key == app_key)
        {
            return Some(cur.clone());
        }
    }

    windows.into_iter().find(|w| w.app_key == app_key)
}

fn query_process_name(pid: u32) -> (String, String) {
    let fallback = format!("PID-{pid}");
    let hproc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
    let Ok(hproc) = hproc else {
        let key = fallback.to_lowercase();
        return (fallback, key);
    };

    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(hproc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .is_ok()
    };
    unsafe {
        let _ = CloseHandle(hproc);
    }

    if !ok || len == 0 {
        let key = fallback.to_lowercase();
        return (fallback, key);
    }

    let path = String::from_utf16_lossy(&buf[..len as usize]);
    normalize_exe_display_name(&path)
}

pub fn normalize_exe_display_name(full_path: &str) -> (String, String) {
    let file_name = full_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(full_path)
        .trim();
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    let display = if stem.is_empty() { "App" } else { stem }.to_string();
    let key = display.to_lowercase();
    (display, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_win(id: usize, app: &str, title: &str) -> WindowInfo {
        WindowInfo {
            hwnd: HWND(id as *mut _),
            pid: id as u32,
            app_name: app.to_string(),
            app_key: app.to_lowercase(),
            title: title.to_string(),
            rect: RectI::new(0, 0, 800, 600),
            minimized: false,
        }
    }

    #[test]
    fn normalize_exe_strips_path_and_extension() {
        assert_eq!(
            normalize_exe_display_name(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            ("Code".to_string(), "code".to_string())
        );
        assert_eq!(
            normalize_exe_display_name(r"D:\Apps\WECHAT.EXE"),
            ("WECHAT".to_string(), "wechat".to_string())
        );
    }

    #[test]
    fn group_windows_merges_case_insensitive_and_preserves_z_order() {
        let list = vec![
            fake_win(1, "Code", "PinCrop - VS Code"),
            fake_win(2, "msedge", "Docs - Edge"),
            fake_win(3, "code", "Other - VS Code"),
        ];
        let groups = group_windows_by_app(list);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].app_name, "Code");
        assert_eq!(groups[0].windows.len(), 2);
        assert_eq!(groups[0].windows[0].title, "PinCrop - VS Code");
        assert_eq!(groups[0].windows[1].title, "Other - VS Code");
        assert_eq!(groups[1].app_name, "msedge");
        assert_eq!(groups[1].windows.len(), 1);
    }
}
