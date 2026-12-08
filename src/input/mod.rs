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
            ChildWindowFromPointEx, EnumChildWindows, GWL_EXSTYLE, GetClassNameW, GetCursorPos,
            GetForegroundWindow, GetMessageExtraInfo, GetSystemMetrics, GetWindowLongPtrW,
            GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW,
            SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
            SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_ACTIVE,
            WM_ACTIVATE, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
            WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
        },
    },
};
use windows::core::BOOL;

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

/// 根据 Win32 窗口类名判断是否属于 Chromium / Electron / WebView2 / Gecko / UWP / WinUI3 等
/// 依赖真实硬件级输入（而非后台 `PostMessageW`）的现代界面框架。
pub fn class_name_needs_foreground(class_name: &str) -> bool {
    matches!(
        class_name,
        "Chrome_WidgetWin_0"
            | "Chrome_WidgetWin_1"
            | "Chrome_RenderWidgetHostHWND"
            | "MozillaWindowClass"
            | "ApplicationFrameWindow"
            | "ApplicationFrameInputSinkWindow"
            | "Windows.UI.Core.CoreWindow"
            | "Windows.UI.Input.InputSite.WindowClass"
            | "Windows.UI.Composition.DesktopWindowContentBridge"
    )
}

fn query_window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn window_tree_needs_foreground(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    if class_name_needs_foreground(&query_window_class_name(hwnd)) {
        return true;
    }

    // 兼容 WebView2 / UWP / WinUI3 等外壳：扫描前 64 个子窗口，避免超深控件树耗时
    struct Probe {
        found: bool,
        scanned: usize,
    }
    unsafe extern "system" fn enum_child(child: HWND, lparam: LPARAM) -> BOOL {
        let p = unsafe { &mut *(lparam.0 as *mut Probe) };
        p.scanned += 1;
        if class_name_needs_foreground(&query_window_class_name(child)) {
            p.found = true;
            return BOOL(0);
        }
        BOOL(i32::from(p.scanned < 64))
    }

    let mut probe = Probe {
        found: false,
        scanned: 0,
    };
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(enum_child), LPARAM(&mut probe as *mut Probe as isize));
    }
    probe.found
}

/// 综合目标窗口类名（含子窗口）与程序名推荐默认反向交互模式：
/// 任何 Electron / Chromium / WebView2 / UWP / WinUI3 应用（不论 exe 名称，如绿联云 NAS 等）
/// 均自动启用 `ForegroundSendInput`；传统 Win32 与远程桌面客户端默认保持后台静默不抢屏。
pub fn recommended_forward_mode_for_window(
    hwnd: Option<HWND>,
    app_key: Option<&str>,
) -> InputForwardMode {
    if recommended_forward_mode(app_key) == InputForwardMode::ForegroundSendInput {
        return InputForwardMode::ForegroundSendInput;
    }
    if hwnd.is_some_and(window_tree_needs_foreground) {
        return InputForwardMode::ForegroundSendInput;
    }
    InputForwardMode::BackgroundPostMessage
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

/// 一次 `SendInput` 转发后需要由调用方（经短延迟定时器）异步收尾清理的临时状态。
#[derive(Debug, Clone, Copy, Default)]
pub struct ForwardRestoreHint {
    /// 目标点击点被浮窗遮挡时临时设置的穿透原 `GWL_EXSTYLE`，需待内核派发完成后还原。
    pub float_bypass_orig_ex: Option<isize>,
    /// 对已停放源窗口开启了「隐身瞬时交互」时的根窗口句柄，需待派发完成后恢复透明穿透。
    pub ghost_target: Option<HWND>,
}

impl ForwardRestoreHint {
    pub fn needs_restore(&self) -> bool {
        self.float_bypass_orig_ex.is_some() || self.ghost_target.is_some()
    }
}

/// 恢复浮窗因重叠转发而临时开启的点击穿透样式。
pub fn restore_float_bypass(float_hwnd: HWND, orig_ex: isize) {
    unsafe {
        if !IsWindow(Some(float_hwnd)).as_bool() {
            return;
        }
        SetWindowLongPtrW(float_hwnd, GWL_EXSTYLE, orig_ex);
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

/// 转发鼠标事件到目标窗口（或显示器屏幕坐标）。
/// 返回 `(后台命中的子控件句柄, 前台/停放模式需延迟收尾的临时状态)`。
#[allow(clippy::too_many_arguments)]
pub fn forward_mouse_event(
    mode: InputForwardMode,
    float_hwnd: HWND,
    target_window: Option<HWND>,
    screen_x: i32,
    screen_y: i32,
    event: ForwardMouseKind,
    dragging: bool,
    float_already_bypassed: bool,
) -> (Option<HWND>, ForwardRestoreHint) {
    // 若采集源是显示器（无具体 HWND），自动走前台 SendInput 坐标注入
    let effective_mode = if target_window.is_none() {
        InputForwardMode::ForegroundSendInput
    } else {
        mode
    };

    match effective_mode {
        InputForwardMode::BackgroundPostMessage => {
            let Some(root) = target_window else {
                return (None, ForwardRestoreHint::default());
            };
            if unsafe { !IsWindow(Some(root)).as_bool() } {
                return (None, ForwardRestoreHint::default());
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
            (Some(leaf), ForwardRestoreHint::default())
        }
        InputForwardMode::ForegroundSendInput => {
            // 前台模式下不转发悬停空移动，避免无故把物理鼠标拉离浮窗
            if matches!(event, ForwardMouseKind::Move { .. }) && !dragging {
                return (target_window, ForwardRestoreHint::default());
            }

            let mut hint = ForwardRestoreHint::default();
            if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return (None, hint);
                }
                hint.ghost_target = prepare_target_for_sendinput(root, true);
            }

            let mut orig_pt = POINT::default();
            let has_orig = unsafe { GetCursorPos(&mut orig_pt).is_ok() };

            // 若目标屏幕点（或拖拽起点）正好被本浮窗遮住，临时开启穿透（交由调用方定时器在派发后还原，
            // 绝不在 SendInput 返回的同一微秒立即撤销，避免异步点击被浮窗自己吞掉）
            let need_bypass = !float_already_bypassed
                && match event {
                    ForwardMouseKind::LeftDrag { start_x, start_y } => {
                        should_temp_bypass_float(float_hwnd, start_x, start_y)
                            || should_temp_bypass_float(float_hwnd, screen_x, screen_y)
                    }
                    _ => should_temp_bypass_float(float_hwnd, screen_x, screen_y),
                };
            if need_bypass {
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
                    hint.float_bypass_orig_ex = Some(ex);
                }
            }

            let (vx, vy, vw, vh) = virtual_desktop_metrics();
            let (ax, ay) = screen_to_sendinput_abs(screen_x, screen_y, vx, vy, vw, vh);
            let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

            let mut inputs: Vec<INPUT> = Vec::with_capacity(6);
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

            // 把光标归位作为同一批 SendInput 的最后一项，保证内核队列严格按「移动→点击→归位」顺序执行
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
                let (ox, oy) = screen_to_sendinput_abs(orig_pt.x, orig_pt.y, vx, vy, vw, vh);
                inputs.push(make_mouse_input(ox, oy, 0, move_flags));
            }

            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }

            (target_window, hint)
        }
    }
}

/// 转发键盘按下/抬起事件（如方向键、退格、回车、功能键、Alt 系统键及组合键）。
/// 若触发了停放源窗口的隐身瞬时交互，返回对应根窗口句柄供调用方延迟收尾。
pub fn forward_key_event(
    mode: InputForwardMode,
    target_window: Option<HWND>,
    target_child: Option<HWND>,
    vk: u16,
    lparam: LPARAM,
    key_up: bool,
    sys_key: bool,
) -> Option<HWND> {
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
                return None;
            };
            if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
                return None;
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
            None
        }
        InputForwardMode::ForegroundSendInput => {
            let ghost_target = if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return None;
                }
                prepare_target_for_sendinput(root, false)
            } else {
                None
            };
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
            ghost_target
        }
    }
}

/// 转发 Unicode 字符（支持英文、标点及系统中文 IME 上屏文字）。
/// 若触发了停放源窗口的隐身瞬时交互，返回对应根窗口句柄供调用方延迟收尾。
pub fn forward_char_event(
    mode: InputForwardMode,
    target_window: Option<HWND>,
    target_child: Option<HWND>,
    utf16_unit: u16,
    lparam: LPARAM,
) -> Option<HWND> {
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
                return None;
            };
            if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
                return None;
            }
            notify_background_focus(target_window, hwnd);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CHAR, WPARAM(utf16_unit as usize), lparam);
            }
            None
        }
        InputForwardMode::ForegroundSendInput => {
            let ghost_target = if let Some(root) = target_window {
                if unsafe { !IsWindow(Some(root)).as_bool() } {
                    return None;
                }
                prepare_target_for_sendinput(root, false)
            } else {
                None
            };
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
            ghost_target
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

/// 为 `SendInput` 准备目标窗口：
/// - 若目标处于最小化「透明停放」状态，开启隐身瞬时交互并直接激活（绝不把源窗口弹回不透明可见），返回停放根句柄；
/// - 否则按常规前台兼容模式把源窗口拉到前台，返回 `None`。
fn prepare_target_for_sendinput(hwnd: HWND, for_mouse: bool) -> Option<HWND> {
    if let Some(ghost_root) = crate::window::source_park::begin_ghost_interact(hwnd, for_mouse) {
        activate_window_to_foreground(ghost_root);
        return Some(ghost_root);
    }
    ensure_foreground_window(hwnd);
    None
}

/// 将目标源窗口稳定激活至前台键盘焦点（若处于透明停放则先解除停放）。
pub fn ensure_foreground_window(hwnd: HWND) {
    crate::window::source_park::release_for_foreground(hwnd);
    activate_window_to_foreground(hwnd);
}

/// 纯前台激活（不改变停放透明状态；必要时短时桥接前台线程输入队列以越过前台锁）。
fn activate_window_to_foreground(hwnd: HWND) {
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

    #[test]
    fn class_name_detector_identifies_electron_chromium_and_winui_without_affecting_rdp() {
        // 绿联云 NAS 等任意未知 exe 名的 Electron / Chromium / WebView2 / WinUI3 窗口
        assert!(class_name_needs_foreground("Chrome_WidgetWin_1"));
        assert!(class_name_needs_foreground("Chrome_WidgetWin_0"));
        assert!(class_name_needs_foreground("Chrome_RenderWidgetHostHWND"));
        assert!(class_name_needs_foreground("MozillaWindowClass"));
        assert!(class_name_needs_foreground("ApplicationFrameWindow"));
        assert!(class_name_needs_foreground("Windows.UI.Input.InputSite.WindowClass"));
        assert!(class_name_needs_foreground(
            "Windows.UI.Composition.DesktopWindowContentBridge"
        ));

        // 传统 Win32 与远程桌面客户端不得被误判为前台抢屏
        assert!(!class_name_needs_foreground("TscShellContainerClass"));
        assert!(!class_name_needs_foreground("Notepad"));
        assert!(!class_name_needs_foreground("CabinetWClass"));
        assert!(!class_name_needs_foreground(""));
    }

    #[test]
    fn recommended_mode_for_window_detects_unknown_exe_electron_via_class_name() {
        use windows::Win32::{
            Foundation::LRESULT,
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW,
                WNDCLASSW,
            },
        };
        use windows::core::w;

        unsafe extern "system" fn noop_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let parent_wc = WNDCLASSW {
                lpfnWndProc: Some(noop_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("PinCropUnknownElectronHost"),
                ..Default::default()
            };
            let _ = RegisterClassW(&parent_wc);
            let child_wc = WNDCLASSW {
                lpfnWndProc: Some(noop_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("Chrome_RenderWidgetHostHWND"),
                ..Default::default()
            };
            let _ = RegisterClassW(&child_wc);

            let parent = CreateWindowExW(
                Default::default(),
                w!("PinCropUnknownElectronHost"),
                w!("UGREEN NAS"),
                Default::default(),
                0,
                0,
                100,
                100,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap();

            // 无 Electron 子窗口时，未知 exe 默认走后台静默
            assert_eq!(
                recommended_forward_mode_for_window(Some(parent), Some("ugreen_nas")),
                InputForwardMode::BackgroundPostMessage
            );

            // 挂上 Chromium/Electron 渲染子窗口后，哪怕 exe 不在白名单也能自动识别为 ForegroundSendInput
            let child = CreateWindowExW(
                Default::default(),
                w!("Chrome_RenderWidgetHostHWND"),
                w!("Chrome Legacy Window"),
                windows::Win32::UI::WindowsAndMessaging::WS_CHILD,
                0,
                0,
                100,
                100,
                Some(parent),
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap();

            assert_eq!(
                recommended_forward_mode_for_window(Some(parent), Some("ugreen_nas")),
                InputForwardMode::ForegroundSendInput
            );

            let _ = DestroyWindow(child);
            let _ = DestroyWindow(parent);
        }
    }
}
