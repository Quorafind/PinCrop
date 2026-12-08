//! 源窗口最小化「透明停放」保活：让被最小化的源窗口继续向浮窗出帧。
//!
//! DWM 不再合成最小化窗口，WGC 随之停止出帧，浮窗画面冻结在最小化前的一帧。实测
//! （见 `capture::park_probe`）：把源窗口设为分层透明度 0 + 鼠标穿透后**不激活**地还原，
//! WGC 照常满帧出帧且采到的画面完全不透明；移到屏幕外则同样停帧，因此只能走透明停放。
//!
//! 生命周期：
//! - 源窗口被最小化 → 停放（透明 + 穿透 + `SW_SHOWNOACTIVATE` 原样还原，最大化窗口仍还原为最大化）。
//! - 用户从任务栏 / Alt+Tab 激活它，或前台交互模式需要它 → 立即解除停放，窗口原样出现。
//! - 浮窗关闭、暂停、隐藏或关闭本功能 → 恢复原样式并重新最小化，回到用户离开时的状态。
//! - 进程异常退出遗留的停放记录在下次启动时由 [`recover_stale_parks`] 恢复，绝不留下隐形窗口。
//!
//! 所有状态都只在核心 STA 线程上访问（`thread_local`）。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::atomic::{AtomicIsize, Ordering},
};

use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, WPARAM},
    Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            CHILDID_SELF, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetLayeredWindowAttributes,
            GetWindowLongPtrW, GetWindowThreadProcessId, HWND_BOTTOM, IsHungAppWindow, IsIconic,
            IsWindow, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, OBJID_WINDOW, PostMessageW,
            SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
            SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW,
            SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, ShowWindowAsync,
            WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_NULL, WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
        },
    },
};

/// WinEvent 钩子转发给宿主窗口的通知：`WPARAM` 为 [`PARK_EVENT_MINIMIZED`] / [`PARK_EVENT_FOREGROUND`]，`LPARAM` 为窗口句柄。
pub const WM_APP_SOURCE_PARK_EVENT: u32 = WM_APP + 270;
pub const PARK_EVENT_MINIMIZED: usize = 0;
pub const PARK_EVENT_FOREGROUND: usize = 1;

const PARK_MASK: isize = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
const STATE_FILE: &str = "parked_windows.txt";

/// 停放前的原始状态（解除停放时据此精确复原）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParkRecord {
    pid: u32,
    /// 原扩展样式中 `WS_EX_LAYERED | WS_EX_TRANSPARENT` 两位的取值。
    orig_mask_bits: isize,
    /// 停放前本就是 `SetLayeredWindowAttributes` 分层窗口时的原 `(colorkey, alpha, flags)`。
    orig_layered: Option<(u32, u8, u32)>,
}

/// 期望保活的源窗口：`send_to_bottom` 为真表示该采集无法去掉系统黄色采集边框（Win10），
/// 停放后压到 Z 序底部，避免空框浮在桌面上。
#[derive(Debug, Clone, Copy)]
pub struct KeepAliveTarget {
    pub hwnd: HWND,
    pub send_to_bottom: bool,
}

thread_local! {
    static PARKED: RefCell<HashMap<isize, ParkRecord>> = RefCell::new(HashMap::new());
    static HOOKS: RefCell<Vec<HWINEVENTHOOK>> = const { RefCell::new(Vec::new()) };
    static STATE_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);

/// 安装最小化 / 前台切换 WinEvent 钩子（核心线程调用一次），并指定异常恢复记录路径。
pub fn install(host_hwnd: HWND, state_dir: PathBuf) {
    HOST_HWND.store(host_hwnd.0 as isize, Ordering::Release);
    STATE_PATH.with(|p| *p.borrow_mut() = Some(state_dir.join(STATE_FILE)));
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    HOOKS.with(|hooks| {
        let mut hooks = hooks.borrow_mut();
        if !hooks.is_empty() {
            return;
        }
        for (min, max) in [
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        ] {
            let h = unsafe { SetWinEventHook(min, max, None, Some(win_event_proc), 0, 0, flags) };
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
    });
}

/// 退出前调用：解除全部停放（恢复样式并重新最小化）并卸载钩子。
pub fn shutdown() {
    release_all();
    HOOKS.with(|hooks| {
        for h in hooks.borrow_mut().drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    });
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.0.is_null() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    let kind = match event {
        EVENT_SYSTEM_FOREGROUND => {
            // 只关心已停放窗口被激活，避免每次切前台都打扰核心线程
            if !is_parked(hwnd) && !is_parked(unsafe { GetAncestor(hwnd, GA_ROOT) }) {
                return;
            }
            PARK_EVENT_FOREGROUND
        }
        EVENT_SYSTEM_MINIMIZESTART => PARK_EVENT_MINIMIZED,
        _ => return,
    };
    let host = HOST_HWND.load(Ordering::Acquire);
    if host != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(host as *mut _)),
                WM_APP_SOURCE_PARK_EVENT,
                WPARAM(kind),
                LPARAM(hwnd.0 as isize),
            );
        }
    }
}

pub fn is_parked(hwnd: HWND) -> bool {
    PARKED.with(|p| p.borrow().contains_key(&(hwnd.0 as isize)))
}

/// 让停放集合与期望保活的源窗口集合一致：已最小化的目标被停放，不再需要的停放全部解除并重新最小化。
pub fn reconcile(targets: &[KeepAliveTarget]) {
    let wanted: HashSet<isize> = targets.iter().map(|t| t.hwnd.0 as isize).collect();
    let stale: Vec<isize> = PARKED.with(|p| {
        p.borrow()
            .keys()
            .filter(|k| !wanted.contains(k))
            .copied()
            .collect()
    });
    for key in stale {
        unpark(HWND(key as *mut _), true);
    }
    for t in targets {
        if unsafe { IsIconic(t.hwnd).as_bool() } {
            park(t.hwnd, t.send_to_bottom);
        }
    }
}

/// 已停放窗口被用户激活（任务栏 / Alt+Tab）或前台交互模式需要它时调用：解除停放，窗口原样出现。
pub fn release_for_foreground(hwnd: HWND) {
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    for h in [hwnd, root] {
        if !h.0.is_null() && is_parked(h) {
            unpark(h, false);
        }
    }
}

/// 解除全部停放（恢复样式并重新最小化）。
pub fn release_all() {
    let keys: Vec<isize> = PARKED.with(|p| p.borrow().keys().copied().collect());
    for key in keys {
        unpark(HWND(key as *mut _), true);
    }
}

/// 停放一个已最小化的源窗口；已停放的窗口再次被最小化（如 Win+D）时重新不激活地还原。
fn park(hwnd: HWND, send_to_bottom: bool) -> bool {
    if is_parked(hwnd) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                if send_to_bottom {
                    push_to_bottom(hwnd);
                }
            }
        }
        return true;
    }
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || !IsIconic(hwnd).as_bool() {
            return false;
        }
        // 改样式会向目标线程同步发送 WM_STYLECHANGING：目标无响应时放弃，绝不卡住本进程 UI 线程
        if !is_responsive(hwnd) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);

        let orig_layered = if ex & WS_EX_LAYERED.0 as isize != 0 {
            // `UpdateLayeredWindow` 逐像素分层窗口读不到属性，强改会破坏其绘制，直接放弃停放
            let mut key = COLORREF(0);
            let mut alpha = 0u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(hwnd, Some(&mut key), Some(&mut alpha), Some(&mut flags))
                .is_err()
            {
                return false;
            }
            Some((key.0, alpha, flags.0))
        } else {
            None
        };

        // 高权限进程窗口（UIPI）改不动样式：回读校验，失败即放弃，绝不在不可隐身时还原窗口
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | PARK_MASK);
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & PARK_MASK != PARK_MASK {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
            return false;
        }
        if SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA).is_err() {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
            return false;
        }

        let rec = ParkRecord {
            pid,
            orig_mask_bits: ex & PARK_MASK,
            orig_layered,
        };
        PARKED.with(|p| p.borrow_mut().insert(hwnd.0 as isize, rec));
        persist();

        // 样式已同步生效（此刻完全透明），异步还原即可，不必等目标线程处理完
        let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
        if send_to_bottom {
            push_to_bottom(hwnd);
        }
    }
    true
}

fn unpark(hwnd: HWND, reminimize: bool) {
    let Some(rec) = PARKED.with(|p| p.borrow_mut().remove(&(hwnd.0 as isize))) else {
        return;
    };
    persist();
    restore_window_nonblocking(hwnd, rec, reminimize);
}

/// 目标无响应时转到后台线程恢复，避免同步跨进程调用卡死 UI 线程；目标恢复响应后自然完成。
fn restore_window_nonblocking(hwnd: HWND, rec: ParkRecord, reminimize: bool) {
    if is_responsive(hwnd) {
        restore_window(hwnd, &rec, reminimize);
    } else {
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || restore_window(HWND(raw as *mut _), &rec, reminimize));
    }
}

/// 120ms 快速探活（与缩略图采样同款），避免对假死进程做同步跨进程调用。
fn is_responsive(hwnd: HWND) -> bool {
    unsafe {
        if IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        let mut res = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            120,
            Some(&mut res),
        )
        .0 != 0
    }
}

fn restore_window(hwnd: HWND, rec: &ParkRecord, reminimize: bool) {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        // 句柄可能已被系统回收给其他进程的新窗口：进程不符时绝不动它
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != rec.pid {
            return;
        }
        // 先在仍不可见时最小化，再恢复样式，避免窗口闪现一下又缩回任务栏
        if reminimize && !IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
        if let Some((key, alpha, flags)) = rec.orig_layered {
            let _ = SetLayeredWindowAttributes(
                hwnd,
                COLORREF(key),
                alpha,
                LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags),
            );
        }
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (cur & !PARK_MASK) | rec.orig_mask_bits);
        // 去掉分层位后需要整窗重绘，否则部分程序会残留空白
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}

fn push_to_bottom(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

// ---------------------------------------------------------------------------
// 异常退出恢复：停放集合落盘，下次启动时把遗留的隐形窗口恢复原样并最小化
// ---------------------------------------------------------------------------

fn persist() {
    let Some(path) = STATE_PATH.with(|p| p.borrow().clone()) else {
        return;
    };
    let lines = PARKED.with(|p| {
        p.borrow()
            .iter()
            .map(|(&hwnd, rec)| format_record(hwnd, rec))
            .collect::<Vec<_>>()
    });
    if lines.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, lines.join("\n"));
    }
}

fn format_record(hwnd: isize, rec: &ParkRecord) -> String {
    let layered = match rec.orig_layered {
        Some((key, alpha, flags)) => format!("{key} {alpha} {flags}"),
        None => "-".to_string(),
    };
    format!("{hwnd} {} {} {layered}", rec.pid, rec.orig_mask_bits)
}

fn parse_record(line: &str) -> Option<(isize, ParkRecord)> {
    let mut it = line.split_whitespace();
    let hwnd = it.next()?.parse().ok()?;
    let pid = it.next()?.parse().ok()?;
    let orig_mask_bits = it.next()?.parse::<isize>().ok()? & PARK_MASK;
    let orig_layered = match it.next()? {
        "-" => None,
        key => Some((key.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?)),
    };
    Some((
        hwnd,
        ParkRecord {
            pid,
            orig_mask_bits,
            orig_layered,
        },
    ))
}

/// 启动时调用：恢复上次异常退出时仍处于停放状态的源窗口（恢复样式并最小化），然后清空记录。
pub fn recover_stale_parks(state_dir: PathBuf) {
    let path = state_dir.join(STATE_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    for (hwnd, rec) in raw.lines().filter_map(parse_record) {
        let hwnd = HWND(hwnd as *mut _);
        // 仍带着停放样式才说明是我们遗留的，避免误改用户之后自行设置过的窗口
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        if ex & PARK_MASK == PARK_MASK {
            restore_window_nonblocking(hwnd, rec, true);
        }
    }
    let _ = std::fs::remove_file(&path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn park_records_roundtrip_through_state_file_lines() {
        let plain = ParkRecord {
            pid: 4242,
            orig_mask_bits: 0,
            orig_layered: None,
        };
        let layered = ParkRecord {
            pid: 7,
            orig_mask_bits: WS_EX_LAYERED.0 as isize,
            orig_layered: Some((0x00FF00FF, 200, LWA_ALPHA.0)),
        };
        for (hwnd, rec) in [(0x1234_5678isize, plain), (-77isize, layered)] {
            let line = format_record(hwnd, &rec);
            assert_eq!(parse_record(&line), Some((hwnd, rec)), "line: {line}");
        }
        assert_eq!(parse_record(""), None);
        assert_eq!(parse_record("12 34"), None);
        assert_eq!(parse_record("12 34 0 1 2"), None);
    }
}
