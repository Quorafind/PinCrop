#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod capture;
mod chrome;
mod dashboard;
mod graphics;
mod input;
mod math;
mod terminal;
mod updater;
mod window;
mod workspace;

use std::{sync::mpsc, thread};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM},
        System::{
            Threading::CreateMutexW,
            WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MB_ICONERROR,
                MB_OK, MessageBoxW, PostMessageW,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::dashboard::{DashboardBridge, UiCommand};

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\PinCrop.SingleInstance")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

fn notify_existing_instance(open_picker: bool) {
    unsafe {
        if let Ok(host_hwnd) = FindWindowW(app::HOST_CLASS_NAME, PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(host_hwnd, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
            let _ = PostMessageW(
                Some(host_hwnd),
                app::WM_APP_ACTIVATE_EXISTING,
                WPARAM(usize::from(open_picker)),
                LPARAM(0),
            );
        }
    }
}

fn main() {
    // 必须在创建任何窗口之前启用 Per-Monitor V2 DPI 感知
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().collect();
    let is_smoke = args.iter().any(|a| a == "--smoke-test");
    let open_picker = args.iter().any(|a| a == "--pick");

    let _guard = if !is_smoke {
        match acquire_single_instance() {
            Some(g) => Some(g),
            None => {
                notify_existing_instance(open_picker);
                return;
            }
        }
    } else {
        None
    };

    if is_smoke {
        if let Err(e) = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
            report_fatal(&format!("WinRT 初始化失败: {e:?}"), true);
            std::process::exit(1);
        }
        let result = app::App::smoke_test();
        unsafe {
            RoUninitialize();
        }
        if let Err(e) = result {
            report_fatal(&format!("PinCrop 启动失败: {e:?}"), true);
            std::process::exit(1);
        }
        println!("PinCrop smoke test OK");
        return;
    }

    // 正常桌面模式：专用 STA 核心线程运行 Win32 浮窗/托盘/WGC/终端/Chrome 桥接，
    // 主线程运行 cpui 桌面管理面板（启动即显示，点关闭缩回系统托盘）。
    let bridge = DashboardBridge::new();
    let core_bridge = bridge.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);

    let core_thread = match thread::Builder::new()
        .name("pincrop-core".to_string())
        .spawn(move || {
            if let Err(e) = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
                let _ = ready_tx.send(Err(format!("WinRT 初始化失败: {e:?}")));
                return;
            }
            let _ = app::App::run_with_bridge(core_bridge, ready_tx);
            unsafe {
                RoUninitialize();
            }
        }) {
        Ok(h) => h,
        Err(e) => {
            report_fatal(&format!("启动核心线程失败: {e}"), false);
            std::process::exit(1);
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => {
            report_fatal(&format!("PinCrop 启动失败: {msg}"), false);
            let _ = core_thread.join();
            std::process::exit(1);
        }
        Err(_) => {
            report_fatal("PinCrop 核心线程异常中止", false);
            let _ = core_thread.join();
            std::process::exit(1);
        }
    }

    if let Err(e) = dashboard::run_dashboard(bridge.clone(), open_picker) {
        report_fatal(&format!("PinCrop 管理面板运行失败: {e}"), false);
    }

    // 面板真正退出时确保核心线程同步销毁浮窗并退出
    bridge.send_command(UiCommand::ExitApp);
    let _ = core_thread.join();
}

fn report_fatal(msg: &str, silent_stderr_only: bool) {
    eprintln!("[PinCrop] {msg}");
    if !silent_stderr_only {
        let wide: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MessageBoxW(None, PCWSTR(wide.as_ptr()), w!("PinCrop 错误"), MB_OK | MB_ICONERROR);
        }
    }
}
