//! 源窗口最小化保活端到端验证：真实桌面窗口 + 真实 WGC 采集。
//!
//! 会在桌面上弹出一个红绿闪烁的小窗口并最小化 / 还原它，因此默认 `#[ignore]`，
//! 手动运行：`cargo test source_park_e2e -- --ignored --nocapture`。

use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_EXSTYLE,
            GetMessageW, GetWindowLongPtrW, IsIconic, IsZoomed, MSG, PostMessageW, RegisterClassW,
            SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SetTimer, ShowWindow, TranslateMessage, WM_CLOSE,
            WM_DESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TRANSPARENT,
            WS_OVERLAPPEDWINDOW, WS_VISIBLE, PostQuitMessage,
        },
    },
    core::w,
};

use super::source_park::{self, KeepAliveTarget};
use crate::{
    capture::wgc::{CaptureTarget, WgcCapture},
    graphics::device::GraphicsDevice,
};

static TICK: AtomicU32 = AtomicU32::new(0);
const PARK_MASK: isize = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;

unsafe extern "system" fn blink_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                TICK.fetch_add(1, Ordering::Relaxed);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                // 纯红 / 纯绿交替，确认采到的是持续更新且不透明的真实画面
                let color = if TICK.load(Ordering::Relaxed).is_multiple_of(2) {
                    0x0000_00FF
                } else {
                    0x0000_FF00
                };
                let brush = CreateSolidBrush(COLORREF(color));
                let _ = FillRect(hdc, &ps.rcPaint, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn spawn_blinking_window() -> HWND {
    let (tx, rx) = mpsc::channel::<isize>();
    thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(blink_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("PinCropKeepAliveE2E"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("PinCropKeepAliveE2E"),
            w!("PinCrop keep-alive e2e"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            320,
            320,
            400,
            300,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        SetTimer(Some(hwnd), 1, 40, None);
        tx.send(hwnd.0 as isize).unwrap();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    HWND(rx.recv().unwrap() as *mut _)
}

fn center_pixel(gfx: &GraphicsDevice, cap: &WgcCapture) -> Option<[u8; 4]> {
    let (tex, w, h, _) = cap.latest_texture_with_seq()?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    unsafe {
        let mut staging: Option<ID3D11Texture2D> = None;
        gfx.d3d_device.CreateTexture2D(&desc, None, Some(&mut staging)).ok()?;
        let staging = staging?;
        gfx.d3d_context.CopyResource(&staging, &tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        gfx.d3d_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
        let off = (h / 2) as usize * mapped.RowPitch as usize + (w / 2) as usize * 4;
        let p = (mapped.pData as *const u8).add(off);
        let px = [*p, *p.add(1), *p.add(2), *p.add(3)];
        gfx.d3d_context.Unmap(&staging, 0);
        Some(px)
    }
}

/// 1.2 秒内新到的帧数，以及中心像素是否在纯红 / 纯绿之间切换（且不透明）。
fn frames_and_blink(gfx: &GraphicsDevice, cap: &WgcCapture) -> (u64, bool) {
    let seq = || cap.latest_texture_with_seq().map(|t| t.3).unwrap_or(0);
    let s0 = seq();
    let (mut saw_red, mut saw_green) = (false, false);
    for _ in 0..12 {
        thread::sleep(Duration::from_millis(100));
        match center_pixel(gfx, cap) {
            Some([0, 0, 255, 255]) => saw_red = true,
            Some([0, 255, 0, 255]) => saw_green = true,
            _ => {}
        }
    }
    (seq() - s0, saw_red && saw_green)
}

fn ex_style(hwnd: HWND) -> isize {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) }
}

#[test]
#[ignore]
fn source_park_e2e_keeps_frames_flowing_while_minimized() {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let hwnd = spawn_blinking_window();
    thread::sleep(Duration::from_millis(300));
    let orig_ex = ex_style(hwnd);

    let gfx = GraphicsDevice::new().unwrap();
    let cap = WgcCapture::start(&gfx, CaptureTarget::Window(hwnd), hwnd, false).unwrap();
    thread::sleep(Duration::from_millis(300));
    let target = [KeepAliveTarget {
        hwnd,
        send_to_bottom: !cap.border_hidden(),
    }];

    let (n, blink) = frames_and_blink(&gfx, &cap);
    eprintln!("normal: {n} frames, blink={blink}");
    assert!(n > 5 && blink);

    // 1. 最小化：不停放时 WGC 停帧（问题本身）
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    thread::sleep(Duration::from_millis(300));
    let (n, _) = frames_and_blink(&gfx, &cap);
    eprintln!("minimized: {n} frames");
    assert_eq!(n, 0, "minimized windows should not produce frames");

    // 2. 停放：继续出帧、画面不透明，窗口透明 + 穿透
    source_park::reconcile(&target);
    thread::sleep(Duration::from_millis(300));
    assert!(source_park::is_parked(hwnd));
    assert!(unsafe { !IsIconic(hwnd).as_bool() });
    assert_eq!(ex_style(hwnd) & PARK_MASK, PARK_MASK);
    let (n, blink) = frames_and_blink(&gfx, &cap);
    eprintln!("parked: {n} frames, blink={blink}");
    assert!(n > 5 && blink, "parked window must keep producing opaque frames");

    // 3. 用户切回（前台激活）：解除停放，样式复原，窗口保持还原状态
    source_park::release_for_foreground(hwnd);
    thread::sleep(Duration::from_millis(200));
    assert!(!source_park::is_parked(hwnd));
    assert_eq!(ex_style(hwnd), orig_ex);
    assert!(unsafe { !IsIconic(hwnd).as_bool() });

    // 4. 最大化后再最小化：停放时仍还原为最大化（尺寸不变，采集比例不变）
    unsafe {
        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        thread::sleep(Duration::from_millis(300));
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    thread::sleep(Duration::from_millis(300));
    source_park::reconcile(&target);
    thread::sleep(Duration::from_millis(300));
    assert!(source_park::is_parked(hwnd));
    assert!(unsafe { IsZoomed(hwnd).as_bool() });
    let (n, _) = frames_and_blink(&gfx, &cap);
    eprintln!("parked maximized: {n} frames");
    assert!(n > 5);

    // 5. 浮窗关闭（不再需要保活）：恢复样式并重新最小化
    source_park::reconcile(&[]);
    thread::sleep(Duration::from_millis(300));
    assert!(!source_park::is_parked(hwnd));
    assert!(unsafe { IsIconic(hwnd).as_bool() });
    assert_eq!(ex_style(hwnd), orig_ex);

    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    drop(cap);
}

/// 跨进程场景的辅助进程：由下方测试以 `PINCROP_E2E_HELPER=1` 重新拉起本测试二进制运行，
/// 创建闪烁窗口并维持消息循环一段时间（直接运行时什么也不做）。
#[test]
#[ignore]
fn source_park_e2e_helper_window_process() {
    if std::env::var("PINCROP_E2E_HELPER").is_err() {
        return;
    }
    let _hwnd = spawn_blinking_window();
    thread::sleep(Duration::from_secs(20));
}

static PARK_EVENTS: std::sync::Mutex<Vec<(usize, isize)>> = std::sync::Mutex::new(Vec::new());

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == source_park::WM_APP_SOURCE_PARK_EVENT {
        PARK_EVENTS.lock().unwrap().push((wp.0, lp.0));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn pump_for(dur: Duration) {
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW};
    let until = std::time::Instant::now() + dur;
    let mut msg = MSG::default();
    while std::time::Instant::now() < until {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// 真实跨进程：WinEvent 钩子能收到其他进程窗口的最小化事件、能改其他进程窗口的样式，
/// 停放记录会落盘，模拟崩溃后 `recover_stale_parks` 能把遗留的隐形窗口恢复原样并最小化。
#[test]
#[ignore]
fn source_park_e2e_cross_process_hook_and_crash_recovery() {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, HWND_MESSAGE, CreateWindowExW as Cw};

    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args([
            "--ignored",
            "--exact",
            "window::source_park_e2e::source_park_e2e_helper_window_process",
        ])
        .env("PINCROP_E2E_HELPER", "1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();

    let mut hwnd = HWND::default();
    for _ in 0..100 {
        if let Ok(h) = unsafe { FindWindowW(w!("PinCropKeepAliveE2E"), w!("PinCrop keep-alive e2e")) } {
            hwnd = h;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!hwnd.0.is_null(), "helper window did not appear");
    thread::sleep(Duration::from_millis(300));
    let orig_ex = ex_style(hwnd);

    let state_dir = std::env::temp_dir().join(format!("pincrop-park-e2e-{}", std::process::id()));
    let state_file = state_dir.join("parked_windows.txt");
    let host = unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("PinCropKeepAliveE2EHost"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        Cw(
            Default::default(),
            w!("PinCropKeepAliveE2EHost"),
            w!(""),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };
    source_park::install(host, state_dir.clone());

    // 钩子收到其他进程窗口的最小化事件
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    pump_for(Duration::from_millis(800));
    let events = PARK_EVENTS.lock().unwrap().clone();
    eprintln!("hook events: {events:?}");
    assert!(
        events.contains(&(source_park::PARK_EVENT_MINIMIZED, hwnd.0 as isize)),
        "minimize of a foreign window must be reported"
    );

    // 跨进程停放成功并落盘
    source_park::reconcile(&[KeepAliveTarget {
        hwnd,
        send_to_bottom: false,
    }]);
    pump_for(Duration::from_millis(300));
    assert!(source_park::is_parked(hwnd));
    assert!(unsafe { !IsIconic(hwnd).as_bool() });
    assert_eq!(ex_style(hwnd) & PARK_MASK, PARK_MASK);
    let saved = std::fs::read_to_string(&state_file).unwrap();
    eprintln!("state file: {saved}");
    assert!(saved.starts_with(&format!("{} ", hwnd.0 as isize)));

    // 模拟崩溃后重启：仅凭落盘记录恢复
    source_park::recover_stale_parks(state_dir.clone());
    pump_for(Duration::from_millis(300));
    assert_eq!(ex_style(hwnd), orig_ex);
    assert!(unsafe { IsIconic(hwnd).as_bool() });
    assert!(!state_file.exists());

    source_park::shutdown();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&state_dir);
}

struct InputProbeCounters {
    lbtn_down: AtomicU32,
    lbtn_up: AtomicU32,
    lbtn_dblclk: AtomicU32,
    wheel: AtomicU32,
    key_down: AtomicU32,
    unicode_char: AtomicU32,
}

static INPUT_PROBE: InputProbeCounters = InputProbeCounters {
    lbtn_down: AtomicU32::new(0),
    lbtn_up: AtomicU32::new(0),
    lbtn_dblclk: AtomicU32::new(0),
    wheel: AtomicU32::new(0),
    key_down: AtomicU32::new(0),
    unicode_char: AtomicU32::new(0),
};

unsafe extern "system" fn input_probe_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_CHAR, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL,
    };
    match msg {
        WM_LBUTTONDOWN => {
            INPUT_PROBE.lbtn_down.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            INPUT_PROBE.lbtn_up.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            INPUT_PROBE.lbtn_dblclk.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            INPUT_PROBE.wheel.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            INPUT_PROBE.key_down.fetch_add(1, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_CHAR => {
            if wp.0 as u16 == '绿' as u16 {
                INPUT_PROBE.unicode_char.fetch_add(1, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn noop_float_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn ghost_host_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == source_park::WM_APP_SOURCE_PARK_EVENT && wp.0 == source_park::PARK_EVENT_FOREGROUND {
        source_park::handle_foreground_event(HWND(lp.0 as *mut _));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// 真实桌面端到端验证：源窗口最小化透明停放 + 置顶浮窗覆盖在点击点正上方时，
/// 隐身瞬时交互能稳定把点击、双击、滚轮、键盘与中文字符送达目标窗口，且全程保持隐身停放不误弹；
/// 最后主动切回前台时仍可正常解除停放还原显示。
#[test]
#[ignore]
fn source_park_e2e_ghost_interact_delivers_click_dblclick_wheel_and_keys_while_parked() {
    use windows::Win32::{
        Foundation::RECT,
        UI::WindowsAndMessaging::{
            CS_DBLCLKS, DestroyWindow, GetLayeredWindowAttributes, GetWindowRect, HWND_MESSAGE,
            LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, SetForegroundWindow, WS_EX_TOPMOST,
            WS_POPUP,
        },
    };
    use crate::input::{
        ForwardMouseKind, InputForwardMode, forward_char_event, forward_key_event,
        forward_mouse_event, restore_float_bypass,
    };

    INPUT_PROBE.lbtn_down.store(0, Ordering::Relaxed);
    INPUT_PROBE.lbtn_up.store(0, Ordering::Relaxed);
    INPUT_PROBE.lbtn_dblclk.store(0, Ordering::Relaxed);
    INPUT_PROBE.wheel.store(0, Ordering::Relaxed);
    INPUT_PROBE.key_down.store(0, Ordering::Relaxed);
    INPUT_PROBE.unicode_char.store(0, Ordering::Relaxed);

    // 1. 启动带 CS_DBLCLKS 的真实目标窗口（独立线程消息循环）
    let (tx, rx) = mpsc::channel::<isize>();
    thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(input_probe_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("PinCropGhostProbeTarget"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("PinCropGhostProbeTarget"),
            w!("PinCrop Ghost Probe Target"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            260,
            220,
            420,
            320,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        tx.send(hwnd.0 as isize).unwrap();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    let target = HWND(rx.recv().unwrap() as *mut _);
    thread::sleep(Duration::from_millis(250));
    let orig_ex = ex_style(target);

    // 2. 创建宿主消息窗口（挂载 WinEvent 钩子）+ 模拟置顶浮窗（故意盖在目标中心点上方）
    let state_dir = std::env::temp_dir().join(format!("pincrop-ghost-e2e-{}", std::process::id()));
    let (host, float_win) = unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let host_wc = WNDCLASSW {
            lpfnWndProc: Some(ghost_host_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("PinCropGhostHost"),
            ..Default::default()
        };
        RegisterClassW(&host_wc);
        let host = CreateWindowExW(
            Default::default(),
            w!("PinCropGhostHost"),
            w!(""),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();

        let float_wc = WNDCLASSW {
            lpfnWndProc: Some(noop_float_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("PinCropGhostMockFloat"),
            ..Default::default()
        };
        RegisterClassW(&float_wc);
        let float_win = CreateWindowExW(
            WS_EX_TOPMOST,
            w!("PinCropGhostMockFloat"),
            w!("Mock Float"),
            WS_POPUP | WS_VISIBLE,
            340,
            280,
            260,
            180,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        (host, float_win)
    };
    let orig_float_ex = ex_style(float_win);
    source_park::install(host, state_dir.clone());

    // 3. 最小化并透明停放目标窗口
    unsafe {
        let _ = ShowWindow(target, SW_MINIMIZE);
    }
    pump_for(Duration::from_millis(250));
    source_park::reconcile(&[KeepAliveTarget {
        hwnd: target,
        send_to_bottom: false,
    }]);
    pump_for(Duration::from_millis(300));
    assert!(source_park::is_parked(target));

    let mut tr = RECT::default();
    unsafe {
        GetWindowRect(target, &mut tr).unwrap();
    }
    let cx = (tr.left + tr.right) / 2;
    let cy = (tr.top + tr.bottom) / 2;

    let read_alpha = |h: HWND| -> Option<u8> {
        let mut a = 255u8;
        let mut fl = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        unsafe { GetLayeredWindowAttributes(h, None, Some(&mut a), Some(&mut fl)).ok()? };
        (fl.0 & LWA_ALPHA.0 != 0).then_some(a)
    };

    let finish_step = |hint: crate::input::ForwardRestoreHint| {
        pump_for(Duration::from_millis(45));
        if let Some(ex) = hint.float_bypass_orig_ex {
            restore_float_bypass(float_win, ex);
        }
        if let Some(ghost) = hint.ghost_target {
            source_park::end_ghost_interact(ghost);
            unsafe {
                let _ = SetForegroundWindow(float_win);
            }
        }
        pump_for(Duration::from_millis(60));
    };

    // 4. 隐身单击（点击点被置顶浮窗完全遮挡）
    // 先探测当前桌面会话是否允许注入硬件 SendInput（锁屏/非交互会话会返回 E_ACCESSDENIED）
    let can_send_input = unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
    };
    unsafe {
        let _ = SetForegroundWindow(float_win);
    }
    pump_for(Duration::from_millis(50));
    let (_, hint) = forward_mouse_event(
        InputForwardMode::ForegroundSendInput,
        float_win,
        Some(target),
        cx,
        cy,
        ForwardMouseKind::LeftClick,
        false,
        false,
    );
    assert_eq!(hint.ghost_target, Some(target));
    assert!(hint.float_bypass_orig_ex.is_some());

    // 关键物理断言：隐身交互期间 target 为 alpha=1 + 非穿透，置顶浮窗临时穿透，
    // WindowFromPoint 必须穿透浮窗精准命中下方隐身源窗口
    let hit = unsafe {
        windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(
            windows::Win32::Foundation::POINT { x: cx, y: cy },
        )
    };
    assert_eq!(hit, target, "WindowFromPoint must pass through float and hit alpha=1 parked target");
    assert_eq!(read_alpha(target), Some(1));
    assert_eq!(ex_style(target) & WS_EX_TRANSPARENT.0 as isize, 0);

    finish_step(hint);

    assert!(source_park::is_parked(target), "ghost click must NOT unpark target");
    assert_eq!(ex_style(target) & PARK_MASK, PARK_MASK);
    assert_eq!(read_alpha(target), Some(0));
    assert_eq!(ex_style(float_win), orig_float_ex);

    if can_send_input {
        assert!(
            INPUT_PROBE.lbtn_down.load(Ordering::Relaxed) >= 1
                && INPUT_PROBE.lbtn_up.load(Ordering::Relaxed) >= 1,
            "ghost click must hit parked target beneath overlapping float"
        );
    } else {
        eprintln!("[skip SendInput assertions] current desktop session denies GetCursorPos/SendInput (likely locked)");
    }

    // 5. 隐身滚轮
    let (_, hint) = forward_mouse_event(
        InputForwardMode::ForegroundSendInput,
        float_win,
        Some(target),
        cx,
        cy,
        ForwardMouseKind::Wheel {
            delta: 120,
            keys_wparam: 0,
        },
        false,
        false,
    );
    finish_step(hint);
    if can_send_input {
        assert!(
            INPUT_PROBE.wheel.load(Ordering::Relaxed) >= 1,
            "ghost wheel must hit parked target"
        );
    }
    assert!(source_park::is_parked(target));
    assert_eq!(read_alpha(target), Some(0));

    // 6. 隐身键盘 + 中文 Unicode 字符（键盘转发不改 alpha，保持 0 + 穿透）
    let g1 = forward_key_event(
        InputForwardMode::ForegroundSendInput,
        Some(target),
        None,
        b'A' as u16,
        LPARAM(0),
        false,
        false,
    );
    let g2 = forward_key_event(
        InputForwardMode::ForegroundSendInput,
        Some(target),
        None,
        b'A' as u16,
        LPARAM(0),
        true,
        false,
    );
    let g3 = forward_char_event(
        InputForwardMode::ForegroundSendInput,
        Some(target),
        None,
        '绿' as u16,
        LPARAM(0),
    );
    assert_eq!(g1, Some(target));
    assert_eq!(g2, Some(target));
    assert_eq!(g3, Some(target));
    assert_eq!(read_alpha(target), Some(0), "keyboard ghost interact must keep alpha=0");
    assert_eq!(ex_style(target) & PARK_MASK, PARK_MASK);
    finish_step(crate::input::ForwardRestoreHint {
        float_bypass_orig_ex: None,
        ghost_target: g3,
    });
    if can_send_input {
        assert!(
            INPUT_PROBE.key_down.load(Ordering::Relaxed) >= 1,
            "ghost key must hit parked target"
        );
        assert!(
            INPUT_PROBE.unicode_char.load(Ordering::Relaxed) >= 1,
            "ghost unicode char must hit parked target"
        );
    }
    assert!(source_park::is_parked(target));
    assert_eq!(read_alpha(target), Some(0));

    // 7. 过抑制余量后，用户主动切回源窗口：必须正常解除停放并恢复原样式
    if can_send_input {
        pump_for(Duration::from_millis(220));
        unsafe {
            let _ = SetForegroundWindow(target);
        }
        pump_for(Duration::from_millis(250));
        assert!(
            !source_park::is_parked(target),
            "real user foreground activation must unpark target"
        );
        assert_eq!(ex_style(target), orig_ex);
    } else {
        source_park::release_for_foreground(target);
        pump_for(Duration::from_millis(100));
        assert!(!source_park::is_parked(target));
        assert_eq!(ex_style(target), orig_ex);
    }

    source_park::shutdown();
    unsafe {
        let _ = DestroyWindow(float_win);
        let _ = DestroyWindow(host);
        let _ = PostMessageW(Some(target), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let _ = std::fs::remove_dir_all(&state_dir);
}
