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
