//! 反向键鼠交互转发引擎：支持后台静默 `PostMessageW` 与前台兼容 `SendInput` 双模式。

use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    System::Threading::{AttachThreadInput, GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
            KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
            MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
            MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
            MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
            VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_SHIFT,
        },
        WindowsAndMessaging::{
            BringWindowToTop, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT,
            ChildWindowFromPointEx, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow,
            GetMessageExtraInfo, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW, SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursorPos,
            SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_ACTIVE,
            WM_ACTIVATE, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
            WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
        },
    },
};

use crate::math::screen_to_sendinput_abs;

/// PinCrop 通过 `SendInput` 注入的键鼠事件哨兵标记，用于防止极端重叠场景下的自触发递归。
pub const PINCROP_INJECT_TAG: usize = 0x5043_494E;

/// 检查当前正在处理的 Win32 消息是否由 PinCrop 自身的 `SendInput` 注入产生。
pub fn is_injected_message() -> bool {
    unsafe { GetMessageExtraInfo().0 as usize == PINCROP_INJECT_TAG }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputForwardMode {
    /// 后台静默模式：纯 `PostMessageW` 投递键鼠，完全不改变源窗口焦点与 Z 序，绝不挡屏、绝不闪烁。
    BackgroundPostMessage,
    /// 前台兼容模式：通过 `SendInput` 注入真实硬件级输入，100% 兼容 Chrome / Electron / 游戏 / UWP。
    ForegroundSendInput,
}

/// 根据目标程序名/路径键推荐默认的反向交互模式：
/// Chromium / Electron / UWP 等现代本地应用默认启用前台兼容；远程客户端与其他窗口默认后台静默，不擅自抢屏。
pub fn recommended_forward_mode(app_key: Option<&str>) -> InputForwardMode {
    let Some(raw) = app_key else {
        return InputForwardMode::BackgroundPostMessage;
    };
    let lower = raw.to_ascii_lowercase();
    let exe = lower
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&lower);
    let stem = exe.strip_suffix(".exe").unwrap_or(exe);

    let needs_foreground = matches!(
        stem,
        "windowsterminal"
            | "chrome"
            | "msedge"
            | "firefox"
            | "brave"
            | "opera"
            | "vivaldi"
            | "arc"
            | "code"
            | "cursor"
            | "windsurf"
            | "electron"
            | "obsidian"
            | "notion"
            | "wechat"
            | "weixin"
            | "feishu"
            | "lark"
            | "dingtalk"
            | "discord"
            | "slack"
            | "telegram"
            | "qq"
            | "applicationframehost"
    );
    if needs_foreground {
        InputForwardMode::ForegroundSendInput
    } else {
        InputForwardMode::BackgroundPostMessage
    }
}

/// 纯后台静默唤醒目标窗口与子控件的激活/焦点标志（仅 `PostMessageW`，绝不改变 Z 序或弹到前台）。
fn notify_background_focus(root: Option<HWND>, leaf: HWND) {
    unsafe {
        if let Some(r) = root {
            if IsWindow(Some(r)).as_bool() {
                let _ = PostMessageW(Some(r), WM_ACTIVATE, WPARAM(WA_ACTIVE as usize), LPARAM(0));
            }
        }
        if IsWindow(Some(leaf)).as_bool() {
            let _ = PostMessageW(Some(leaf), WM_SETFOCUS, WPARAM(0), LPARAM(0));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardMouseKind {
    Move { buttons_wparam: usize },
    LeftDown { wparam: usize },
    LeftUp { wparam: usize },
    LeftClick,
    LeftDrag { start_x: i32, start_y: i32 },
    LeftDoubleClick { wparam: usize },
    RightDown { wparam: usize },
    RightUp { wparam: usize },
    RightClick,
    MiddleDown { wparam: usize },
    MiddleUp { wparam: usize },
    MiddleClick,
    Wheel { delta: i16, keys_wparam: usize },
}

fn pack_xy_lparam(x: i32, y: i32) -> LPARAM {
    let lx = (x as i16 as u16) as usize;
    let ly = (y as i16 as u16) as usize;
    LPARAM(((ly << 16) | lx) as isize)
}

/// 递归查找目标窗口在屏幕点 `(screen_x, screen_y)` 处最深层可见子控件及其客户区坐标。
pub fn resolve_deepest_child(root_hwnd: HWND, screen_x: i32, screen_y: i32) -> (HWND, i32, i32) {
    let mut cur = root_hwnd;
    let flags = CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT;

    for _ in 0..16 {
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        if unsafe { !ScreenToClient(cur, &mut pt).as_bool() } {
            return (cur, 0, 0);
        }
        let child = unsafe { ChildWindowFromPointEx(cur, pt, flags) };
        if child.is_invalid() || child == cur {
            return (cur, pt.x, pt.y);
        }
        cur = child;
    }

    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    unsafe {
        let _ = ScreenToClient(cur, &mut pt);
    }
    (cur, pt.x, pt.y)
}

/// 转发鼠标事件到目标窗口（或显示器屏幕坐标）。
/// 返回后台模式下实际命中的最深层子控件句柄，供后续键盘输入复用。
pub fn forward_mouse_event(
    mode: InputForwardMode,
    float_hwnd: HWND,
    target_window: Option<HWND>,
    screen_x: i32,
    screen_y: i32,
    event: ForwardMouseKind,
    dragging: bool,
) -> Option<HWND> {
    // 若采集源是显示器（无具体 HWND），自动走前台 SendInput 坐标注入
    let effective_mode = if target_window.is_none() {
        InputForwardMode::ForegroundSendInput
    } else {
        mode
    };

    match effective_mode {
        InputForwardMode::BackgroundPostMessage => {
            let root = target_window?;
            if unsafe { !IsWindow(Some(root)).as_bool() } {
                return None;
            }
            let (leaf, cx, cy) = resolve_deepest_child(root, screen_x, screen_y);
            let client_lp = pack_xy_lparam(cx, cy);
            let screen_lp = pack_xy_lparam(screen_x, screen_y);

            unsafe {
                match event {
                    ForwardMouseKind::Move { buttons_wparam } => {
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(buttons_wparam), client_lp);
                    }
                    ForwardMouseKind::LeftDown { wparam } => {
                        notify_background_focus(Some(root), leaf);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(0), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONDOWN, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::LeftUp { wparam } => {
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONUP, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::LeftClick => {
                        notify_background_focus(Some(root), leaf);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(0), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONDOWN, WPARAM(1), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONUP, WPARAM(0), client_lp);
                    }
                    ForwardMouseKind::LeftDrag { start_x, start_y } => {
                        let (s_leaf, scx, scy) = resolve_deepest_child(root, start_x, start_y);
                        notify_background_focus(Some(root), s_leaf);
                        let slp = pack_xy_lparam(scx, scy);
                        let _ = PostMessageW(Some(s_leaf), WM_MOUSEMOVE, WPARAM(0), slp);
                        let _ = PostMessageW(Some(s_leaf), WM_LBUTTONDOWN, WPARAM(1), slp);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(1), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONUP, WPARAM(0), client_lp);
                    }
                    ForwardMouseKind::LeftDoubleClick { wparam } => {
                        notify_background_focus(Some(root), leaf);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(0), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_LBUTTONDBLCLK, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::RightDown { wparam } => {
                        notify_background_focus(Some(root), leaf);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(0), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_RBUTTONDOWN, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::RightUp { wparam } => {
                        let _ = PostMessageW(Some(leaf), WM_RBUTTONUP, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::RightClick => {
                        notify_background_focus(Some(root), leaf);
                        let _ = PostMessageW(Some(leaf), WM_MOUSEMOVE, WPARAM(0), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_RBUTTONDOWN, WPARAM(2), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_RBUTTONUP, WPARAM(0), client_lp);
                    }
                    ForwardMouseKind::MiddleDown { wparam } => {
                        let _ = PostMessageW(Some(leaf), WM_MBUTTONDOWN, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::MiddleUp { wparam } => {
                        let _ = PostMessageW(Some(leaf), WM_MBUTTONUP, WPARAM(wparam), client_lp);
                    }
                    ForwardMouseKind::MiddleClick => {
                        let _ = PostMessageW(Some(leaf), WM_MBUTTONDOWN, WPARAM(0x10), client_lp);
                        let _ = PostMessageW(Some(leaf), WM_MBUTTONUP, WPARAM(0), client_lp);
                    }
                    ForwardMouseKind::Wheel { delta, keys_wparam } => {
                        let wp = (((delta as u16) as usize) << 16) | (keys_wparam & 0xFFFF);
                        // Win32 规范：WM_MOUSEWHEEL 的 lParam 必须是屏幕物理坐标
                        let _ = PostMessageW(Some(leaf), WM_MOUSEWHEEL, WPARAM(wp), screen_lp);
                    }
                }
            }
            Some(leaf)
        }
        InputForwardMode::ForegroundSendInput => {
            // 前台模式下不转发悬停空移动，避免无故把物理鼠标拉离浮窗
            if matches!(event, ForwardMouseKind::Move { .. }) && !dragging {
                return target_window;
            }

            if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return None;
                }
                ensure_foreground_window(root);
            }

            let mut orig_pt = POINT::default();
            let has_orig = unsafe { GetCursorPos(&mut orig_pt).is_ok() };

            // 若目标屏幕点（或拖拽起点）正好被本浮窗遮住，短暂开启穿透并刷新样式，避免硬件点击自己
            let need_bypass = match event {
                ForwardMouseKind::LeftDrag { start_x, start_y } => {
                    should_temp_bypass_float(float_hwnd, start_x, start_y)
                        || should_temp_bypass_float(float_hwnd, screen_x, screen_y)
                }
                _ => should_temp_bypass_float(float_hwnd, screen_x, screen_y),
            };
            let old_ex = if need_bypass {
                unsafe {
                    let ex = GetWindowLongPtrW(float_hwnd, GWL_EXSTYLE);
                    let mask = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
                    SetWindowLongPtrW(float_hwnd, GWL_EXSTYLE, ex | mask);
                    let _ = SetWindowPos(
                        float_hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                    Some(ex)
                }
            } else {
                None
            };

            let (vx, vy, vw, vh) = virtual_desktop_metrics();
            let (ax, ay) = screen_to_sendinput_abs(screen_x, screen_y, vx, vy, vw, vh);
            let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

            let mut inputs: Vec<INPUT> = Vec::with_capacity(5);
            match event {
                ForwardMouseKind::LeftDrag { start_x, start_y } => {
                    let (sx, sy) = screen_to_sendinput_abs(start_x, start_y, vx, vy, vw, vh);
                    inputs.push(make_mouse_input(sx, sy, 0, move_flags));
                    inputs.push(make_mouse_input(sx, sy, 0, MOUSEEVENTF_LEFTDOWN));
                    inputs.push(make_mouse_input(ax, ay, 0, move_flags));
                    inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_LEFTUP));
                }
                _ => {
                    inputs.push(make_mouse_input(ax, ay, 0, move_flags));
                    match event {
                        ForwardMouseKind::Move { .. } => {}
                        ForwardMouseKind::LeftDown { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_LEFTDOWN));
                        }
                        ForwardMouseKind::LeftUp { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_LEFTUP));
                        }
                        ForwardMouseKind::LeftClick | ForwardMouseKind::LeftDoubleClick { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_LEFTDOWN));
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_LEFTUP));
                        }
                        ForwardMouseKind::RightDown { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_RIGHTDOWN));
                        }
                        ForwardMouseKind::RightUp { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_RIGHTUP));
                        }
                        ForwardMouseKind::RightClick => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_RIGHTDOWN));
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_RIGHTUP));
                        }
                        ForwardMouseKind::MiddleDown { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_MIDDLEDOWN));
                        }
                        ForwardMouseKind::MiddleUp { .. } => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_MIDDLEUP));
                        }
                        ForwardMouseKind::MiddleClick => {
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_MIDDLEDOWN));
                            inputs.push(make_mouse_input(ax, ay, 0, MOUSEEVENTF_MIDDLEUP));
                        }
                        ForwardMouseKind::Wheel { delta, .. } => {
                            inputs.push(make_mouse_input(
                                ax,
                                ay,
                                delta as i32 as u32,
                                MOUSEEVENTF_WHEEL,
                            ));
                        }
                        ForwardMouseKind::LeftDrag { .. } => unreachable!(),
                    }
                }
            }

            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }

            if let Some(ex) = old_ex {
                unsafe {
                    SetWindowLongPtrW(float_hwnd, GWL_EXSTYLE, ex);
                    let _ = SetWindowPos(
                        float_hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }

            // 原子点击/拖拽/滚轮完成后立即把物理鼠标归位回浮窗原位，手感顺滑不乱飞
            let should_restore = !dragging
                && matches!(
                    event,
                    ForwardMouseKind::LeftClick
                        | ForwardMouseKind::LeftDrag { .. }
                        | ForwardMouseKind::LeftUp { .. }
                        | ForwardMouseKind::RightClick
                        | ForwardMouseKind::RightUp { .. }
                        | ForwardMouseKind::MiddleClick
                        | ForwardMouseKind::MiddleUp { .. }
                        | ForwardMouseKind::LeftDoubleClick { .. }
                        | ForwardMouseKind::Wheel { .. }
                );
            if should_restore && has_orig {
                unsafe {
                    let _ = SetCursorPos(orig_pt.x, orig_pt.y);
                }
            }

            target_window
        }
    }
}

/// 转发键盘按下/抬起事件（如方向键、退格、回车、功能键、Alt 系统键及组合键）。
pub fn forward_key_event(
    mode: InputForwardMode,
    target_window: Option<HWND>,
    target_child: Option<HWND>,
    vk: u16,
    lparam: LPARAM,
    key_up: bool,
    sys_key: bool,
) {
    let effective_mode = if target_window.is_none() {
        InputForwardMode::ForegroundSendInput
    } else {
        mode
    };

    match effective_mode {
        InputForwardMode::BackgroundPostMessage => {
            let dest = target_child
                .filter(|&h| unsafe { IsWindow(Some(h)).as_bool() })
                .or(target_window);
            let Some(hwnd) = dest else {
                return;
            };
            if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
                return;
            }
            if !key_up {
                notify_background_focus(target_window, hwnd);
            }
            let msg = match (sys_key, key_up) {
                (false, false) => WM_KEYDOWN,
                (false, true) => WM_KEYUP,
                (true, false) => WM_SYSKEYDOWN,
                (true, true) => WM_SYSKEYUP,
            };
            unsafe {
                let _ = PostMessageW(Some(hwnd), msg, WPARAM(vk as usize), lparam);
            }
        }
        InputForwardMode::ForegroundSendInput => {
            if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return;
                }
                ensure_foreground_window(root);
            }
            let raw_scan = ((lparam.0 >> 16) & 0xFF) as u16;
            let scan = if raw_scan != 0 {
                raw_scan
            } else {
                unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
            };
            let is_extended = ((lparam.0 >> 24) & 1) != 0;
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if is_extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if key_up {
                flags |= KEYEVENTF_KEYUP;
            }
            let inp = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(vk),
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: PINCROP_INJECT_TAG,
                    },
                },
            };
            unsafe {
                let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

/// 转发 Unicode 字符（支持英文、标点及系统中文 IME 上屏文字）。
pub fn forward_char_event(
    mode: InputForwardMode,
    target_window: Option<HWND>,
    target_child: Option<HWND>,
    utf16_unit: u16,
    lparam: LPARAM,
) {
    let effective_mode = if target_window.is_none() {
        InputForwardMode::ForegroundSendInput
    } else {
        mode
    };

    match effective_mode {
        InputForwardMode::BackgroundPostMessage => {
            let dest = target_child
                .filter(|&h| unsafe { IsWindow(Some(h)).as_bool() })
                .or(target_window);
            let Some(hwnd) = dest else {
                return;
            };
            if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
                return;
            }
            notify_background_focus(target_window, hwnd);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CHAR, WPARAM(utf16_unit as usize), lparam);
            }
        }
        InputForwardMode::ForegroundSendInput => {
            if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return;
                }
                ensure_foreground_window(root);
            }
            let down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: utf16_unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: PINCROP_INJECT_TAG,
                    },
                },
            };
            let up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: utf16_unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: PINCROP_INJECT_TAG,
                    },
                },
            };
            unsafe {
                let _ = SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

/// 检查 Ctrl / Alt / Shift 任一全局热键修饰键当前是否仍处于按下状态。
pub fn are_hotkey_modifiers_pressed() -> bool {
    unsafe {
        GetAsyncKeyState(VK_CONTROL.0 as i32) < 0
            || GetAsyncKeyState(VK_MENU.0 as i32) < 0
            || GetAsyncKeyState(VK_SHIFT.0 as i32) < 0
    }
}

fn make_kb_input(vk: u16, key_up: bool, extended: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: PINCROP_INJECT_TAG,
            },
        },
    }
}

/// 在目标窗口仍处于前台聚焦时，向其注入一条干净的组合快捷键（自动隔离任何残留的物理修饰键）。
pub fn send_shortcut_to_foreground(
    target_hwnd: HWND,
    ctrl: bool,
    alt: bool,
    shift: bool,
    vk: u16,
) -> bool {
    unsafe {
        if !IsWindow(Some(target_hwnd)).as_bool() || GetForegroundWindow() != target_hwnd {
            return false;
        }
    }

    let mut inputs: Vec<INPUT> = Vec::with_capacity(14);
    let key_down = |v: VIRTUAL_KEY| unsafe { GetAsyncKeyState(v.0 as i32) < 0 };

    // 若超时强发时仍残留不需要的物理修饰键，先注入抬起避免串键
    if !ctrl {
        if key_down(VK_LCONTROL) {
            inputs.push(make_kb_input(VK_LCONTROL.0, true, false));
        }
        if key_down(VK_RCONTROL) {
            inputs.push(make_kb_input(VK_RCONTROL.0, true, true));
        }
    }
    if !alt {
        if key_down(VK_LMENU) {
            inputs.push(make_kb_input(VK_LMENU.0, true, false));
        }
        if key_down(VK_RMENU) {
            inputs.push(make_kb_input(VK_RMENU.0, true, true));
        }
    }
    if !shift {
        if key_down(VK_LSHIFT) {
            inputs.push(make_kb_input(VK_LSHIFT.0, true, false));
        }
        if key_down(VK_RSHIFT) {
            inputs.push(make_kb_input(VK_RSHIFT.0, true, true));
        }
    }

    if ctrl {
        inputs.push(make_kb_input(VK_LCONTROL.0, false, false));
    }
    if alt {
        inputs.push(make_kb_input(VK_LMENU.0, false, false));
    }
    if shift {
        inputs.push(make_kb_input(VK_LSHIFT.0, false, false));
    }

    let ext = matches!(vk, 0x21..=0x28 | 0x2D | 0x2E);
    inputs.push(make_kb_input(vk, false, ext));
    inputs.push(make_kb_input(vk, true, ext));

    if shift {
        inputs.push(make_kb_input(VK_LSHIFT.0, true, false));
    }
    if alt {
        inputs.push(make_kb_input(VK_LMENU.0, true, false));
    }
    if ctrl {
        inputs.push(make_kb_input(VK_LCONTROL.0, true, false));
    }

    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    sent == inputs.len() as u32
}

/// 将目标源窗口稳定激活至前台键盘焦点（必要时短时桥接前台线程输入队列以越过前台锁）。
pub fn ensure_foreground_window(hwnd: HWND) {
    // 透明停放中的源窗口带鼠标穿透：必须先同步解除停放，否则 SendInput 会点穿到它下面的窗口
    crate::window::source_park::release_for_foreground(hwnd);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return;
        }
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            return;
        }

        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.is_invalid() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn should_temp_bypass_float(float_hwnd: HWND, screen_x: i32, screen_y: i32) -> bool {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(float_hwnd, &mut rc) }.is_err() {
        return false;
    }
    screen_x >= rc.left && screen_x < rc.right && screen_y >= rc.top && screen_y < rc.bottom
}

fn virtual_desktop_metrics() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

fn make_mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: PINCROP_INJECT_TAG,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_mode_selects_foreground_for_modern_apps() {
        assert_eq!(
            recommended_forward_mode(Some(r"C:\Program Files\WindowsApps\WindowsTerminal.exe")),
            InputForwardMode::ForegroundSendInput
        );
        assert_eq!(
            recommended_forward_mode(Some("chrome")),
            InputForwardMode::ForegroundSendInput
        );
        assert_eq!(
            recommended_forward_mode(Some("windowsterminal")),
            InputForwardMode::ForegroundSendInput
        );
        assert_eq!(
            recommended_forward_mode(Some("GameViewer")),
            InputForwardMode::BackgroundPostMessage
        );
        assert_eq!(
            recommended_forward_mode(Some("notepad")),
            InputForwardMode::BackgroundPostMessage
        );
        assert_eq!(
            recommended_forward_mode(None),
            InputForwardMode::BackgroundPostMessage
        );
    }
}
