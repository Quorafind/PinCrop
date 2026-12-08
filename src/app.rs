//! 全局应用控制器：管理隐藏宿主窗口、托盘菜单路由、全局热键、拾取器、画中画浮窗、终端跟踪浮窗与 Workspace 持久化。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetForegroundWindow,
                GetMessageW, GetWindowLongPtrW, HWND_TOP, HWND_TOPMOST, IsIconic, KillTimer,
                MF_GRAYED, MF_SEPARATOR, MF_STRING, MONITORINFOF_PRIMARY, MSG, PostQuitMessage,
                RegisterClassExW, SW_RESTORE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
                TrackPopupMenuEx, TranslateMessage, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP,
                WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
            },
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    capture::wgc::CaptureTarget,
    chrome::{
        CHROME_WS_PORT, ChromeBridge, ChromeBridgeEvent, ChromeTabCommand, ChromeTabInfo,
        WM_APP_CHROME_EVENT,
    },
    dashboard::{
        ActiveFloatItem, ActiveFloatKind, DashboardBridge, FloatLivePreview, SavedBookmarkItem,
        SavedWorkspaceItem, TargetChromeTabItem, TargetTerminalItem, TargetWindowItem, UiCommand,
        WM_APP_DASHBOARD_CMD, WorkspacePreviewBox, extract_url_domain,
    },
    graphics::device::GraphicsDevice,
    input::{are_hotkey_modifiers_pressed, send_shortcut_to_foreground},
    math::{CropUv, RectI},
    terminal::{
        TerminalKind, TerminalPoller, TerminalSessionInfo, copy_text_to_clipboard,
        discover_terminal_sessions, sample_terminal_tail_lines,
    },
    updater::{UpdateCheckState, check_latest_release},
    window::{
        float_window::{
            FloatCreateSpec, FloatWindow, WM_APP_BOOKMARK_REQUEST, WM_APP_FLOAT_DESTROYED,
        },
        hotkey::{
            HOTKEY_ESCAPE_THROUGH, HOTKEY_NEW_FLOAT, HOTKEY_SMART_CROP, HOTKEY_TOGGLE_ALL,
            HotkeyAction, HotkeyBinding, HotkeyConfig, HotkeyManager,
        },
        picker_overlay::{PickResult, PickerOverlay, WM_APP_PICK_DONE},
        prompt::prompt_text,
        source_park::{
            self, KeepAliveTarget, PARK_EVENT_FOREGROUND, PARK_EVENT_MINIMIZED,
            WM_APP_SOURCE_PARK_EVENT,
        },
        terminal_window::{TerminalWindow, WM_APP_TERM_DESTROYED},
        tray::{FloatMenuEntry, TrayIcon, TrayMenuAction, WM_APP_TRAY},
        virtual_desktop::VirtualDesktopHelper,
        window_list::{
            AppGroup, FocusedWindowInfo, WindowInfo, enumerate_app_groups, enumerate_windows,
            query_external_focused_window,
        },
        window_thumb::{WindowPreviewState, sample_window_thumbnail},
    },
    workspace::{
        SavedItem, SavedSource, SavedWorkspace, WorkspaceStore, current_local_timestamp,
        format_saved_at_relative, match_saved_terminal, match_saved_window,
        normalize_title_for_match,
    },
};

pub const HOST_CLASS_NAME: PCWSTR = w!("PinCrop.HostWindow");
/// 重复启动新实例时发往既有宿主窗口的唤醒消息（`WPARAM(1)` 打开屏幕拾取器，`WPARAM(0)` 唤出主工作台）。
pub const WM_APP_ACTIVATE_EXISTING: u32 = WM_APP_DASHBOARD_CMD + 1;
const TIMER_DASHBOARD_SYNC: usize = 901;
const DASHBOARD_SYNC_MS: u32 = 600;
const TIMER_CHROME_SHORTCUT: usize = 902;
/// 源窗口最小化事件后的停放延迟（等最小化状态落定再不激活地还原，避免打断系统动画）。
const TIMER_SOURCE_PARK: usize = 903;
const SOURCE_PARK_DELAY_MS: u32 = 120;
const CHROME_SHORTCUT_POLL_MS: u32 = 20;
const CHROME_SHORTCUT_MAX_ATTEMPTS: u8 = 20;

struct PendingChromeShortcut {
    target_hwnd: HWND,
    binding: HotkeyBinding,
    attempts: u8,
}

pub struct App {
    host_hwnd: HWND,
    gfx: Rc<GraphicsDevice>,
    poller: Rc<TerminalPoller>,
    chrome_bridge: Rc<ChromeBridge>,
    dashboard: DashboardBridge,
    hotkeys: HotkeyManager,
    hotkey_ok: [bool; HotkeyAction::COUNT],
    tray: TrayIcon,
    _vdesktop: VirtualDesktopHelper,
    store: WorkspaceStore,
    floats: Vec<Rc<RefCell<FloatWindow>>>,
    terminals: Vec<Rc<RefCell<TerminalWindow>>>,
    chrome_tabs: Vec<ChromeTabInfo>,
    chrome_pick_shortcut: Option<String>,
    pending_chrome_shortcut: Option<PendingChromeShortcut>,
    picker: Option<Rc<RefCell<PickerOverlay>>>,
    next_id: usize,
    all_hidden: bool,
    saved_through_ids: Vec<usize>,
    last_sync_sig: (usize, bool, bool, bool, u64),
    preview_gen: Arc<AtomicU64>,
    update_checking: Arc<AtomicBool>,
}

impl App {
    pub fn run_with_bridge(
        dashboard: DashboardBridge,
        ready_tx: mpsc::SyncSender<std::result::Result<(), String>>,
    ) -> Result<()> {
        let init_res = (|| -> Result<Rc<RefCell<Self>>> {
            let hinstance = unsafe { GetModuleHandleW(None)? };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: HOST_CLASS_NAME,
                ..Default::default()
            };
            if unsafe { RegisterClassExW(&wc) } == 0 {
                return Err(Error::from_thread());
            }

            let host_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    HOST_CLASS_NAME,
                    w!("PinCrop Host"),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinstance.into()),
                    None,
                )?
            };

            let gfx = Rc::new(GraphicsDevice::new()?);
            let poller = Rc::new(TerminalPoller::new());
            let chrome_bridge = Rc::new(ChromeBridge::start(host_hwnd, CHROME_WS_PORT));
            let store = WorkspaceStore::load_default();
            // 先恢复上次异常退出遗留的透明停放窗口，再挂上最小化 / 前台切换钩子
            source_park::recover_stale_parks(WorkspaceStore::config_dir());
            source_park::install(host_hwnd, WorkspaceStore::config_dir());
            let (hotkeys, hotkey_ok) = HotkeyManager::register(host_hwnd, &store.hotkeys);
            let tray = TrayIcon::new(host_hwnd)?;
            tray.update_tip(&format!(
                "{} / {}",
                store.hotkeys.new_float.format_display(),
                store.hotkeys.smart_crop.format_display()
            ));
            let vdesktop = VirtualDesktopHelper::new();

            dashboard.set_host_hwnd(host_hwnd);

            let app_rc = Rc::new(RefCell::new(Self {
                host_hwnd,
                gfx,
                poller,
                chrome_bridge,
                dashboard: dashboard.clone(),
                hotkeys,
                hotkey_ok,
                tray,
                _vdesktop: vdesktop,
                store,
                floats: Vec::new(),
                terminals: Vec::new(),
                chrome_tabs: Vec::new(),
                chrome_pick_shortcut: None,
                pending_chrome_shortcut: None,
                picker: None,
                next_id: 1,
                all_hidden: false,
                saved_through_ids: Vec::new(),
                last_sync_sig: (0, false, false, false, 0),
                preview_gen: Arc::new(AtomicU64::new(0)),
                update_checking: Arc::new(AtomicBool::new(false)),
            }));

            let raw = Rc::into_raw(Rc::clone(&app_rc));
            unsafe {
                SetWindowLongPtrW(host_hwnd, GWLP_USERDATA, raw as isize);
                let _ = SetTimer(Some(host_hwnd), TIMER_DASHBOARD_SYNC, DASHBOARD_SYNC_MS, None);
            }
            app_rc.borrow_mut().sync_dashboard_snapshot(None);
            Ok(app_rc)
        })();

        let app_rc = match init_res {
            Ok(rc) => {
                let _ = ready_tx.send(Ok(()));
                rc
            }
            Err(e) => {
                let _ = ready_tx.send(Err(format!("{e:?}")));
                return Err(e);
            }
        };

        let host_hwnd = app_rc.borrow().host_hwnd;
        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(Some(host_hwnd), TIMER_DASHBOARD_SYNC);
            let _ = KillTimer(Some(host_hwnd), TIMER_CHROME_SHORTCUT);
            let _ = KillTimer(Some(host_hwnd), TIMER_SOURCE_PARK);
        }
        // 退出前把所有透明停放的源窗口恢复原样并重新最小化
        source_park::shutdown();

        // 核心线程退出后同步通知主线程 cpui 面板退出
        dashboard.request_quit();

        let ptr =
            unsafe { SetWindowLongPtrW(host_hwnd, GWLP_USERDATA, 0) } as *const RefCell<App>;
        if !ptr.is_null() {
            let _ = unsafe { Rc::from_raw(ptr) };
        }
        Ok(())
    }

    /// 非阻塞冒烟自检：验证图形上下文、WGC、阴影/穿透切换、程序与终端发现、以及 Workspace 导出与恢复链路。
    pub fn smoke_test() -> Result<()> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(smoke_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("PinCrop.SmokeHost"),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("PinCrop.SmokeHost"),
                w!("PinCrop Smoke"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?
        };

        let gfx = Rc::new(GraphicsDevice::new()?);
        let poller = Rc::new(TerminalPoller::new());
        let chrome_bridge = Rc::new(ChromeBridge::start(hwnd, 0));
        assert!(chrome_bridge.port() > 0);
        let _hotkeys = HotkeyManager::register_defaults(hwnd);
        let _tray = TrayIcon::new(hwnd)?;
        let _vd = VirtualDesktopHelper::new();
        let _groups = enumerate_app_groups(true);

        let primary_mon = unsafe {
            MonitorFromPoint(
                POINT { x: 0, y: 0 },
                windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY,
            )
        };
        let float_rc = FloatWindow::create(
            Rc::clone(&gfx),
            hwnd,
            FloatCreateSpec {
                id: 999,
                title: "Smoke Test Monitor".to_string(),
                target: CaptureTarget::Monitor(primary_mon),
                app_info: None,
                follow_app: false,
                crop_uv: CropUv::FULL,
                window_crop_screen_rect: None,
                initial_rect: Some(crate::math::RectI::new(40, 40, 360, 220)),
                show_cursor: false,
            },
        )?;
        let exported_float = float_rc.borrow().to_saved_item();
        FloatWindow::apply_saved_item_rc(&float_rc, &exported_float);
        FloatWindow::set_shadow_enabled_rc(&float_rc, false);
        FloatWindow::set_shadow_enabled_rc(&float_rc, true);
        {
            let mut f = float_rc.borrow_mut();
            f.set_opacity(0.35);
            assert!((f.effective_opacity() - 0.35).abs() < 1e-4);
            f.set_interact_enabled(true);
            assert!((f.effective_opacity() - 1.0).abs() < 1e-4);
            assert!((f.opacity - 0.35).abs() < 1e-4);
            f.set_interact_mode(crate::input::InputForwardMode::ForegroundSendInput);
            f.set_interact_mode(crate::input::InputForwardMode::BackgroundPostMessage);
            f.set_interact_enabled(false);
            assert!((f.effective_opacity() - 0.35).abs() < 1e-4);
            f.set_opacity(1.0);
            let _ = f.sample_live_preview(true);
        }
        let float_hwnd = float_rc.borrow().hwnd;
        drop(float_rc);
        unsafe {
            let _ = DestroyWindow(float_hwnd);
        }

        let sessions = discover_terminal_sessions();
        eprintln!("[PinCrop Smoke] 发现活跃终端会话数: {}", sessions.len());
        if let Some(first) = sessions.first() {
            eprintln!(
                "[PinCrop Smoke] 验证首条终端会话: {:?} '{}' ({} · PID {} · {}x{})",
                first.kind, first.title, first.shell_name, first.shell_pid, first.cols, first.rows
            );
            let term_rc =
                TerminalWindow::create(Rc::clone(&gfx), Rc::clone(&poller), hwnd, 1000, first)?;
            let exported_term = term_rc.borrow().to_saved_item();
            TerminalWindow::apply_saved_item_rc(&term_rc, &exported_term);
            {
                let mut t = term_rc.borrow_mut();
                t.set_opacity(0.40);
                assert!((t.effective_opacity() - 0.40).abs() < 1e-4);
                t.set_input_enabled(true);
                assert!((t.effective_opacity() - 1.0).abs() < 1e-4);
                assert!((t.opacity - 0.40).abs() < 1e-4);
                t.scroll_to_bottom();
                t.set_input_enabled(false);
                assert!((t.effective_opacity() - 0.40).abs() < 1e-4);
                t.set_opacity(0.96);
                let _ = t.sample_live_preview(true);
            }
            let mut tmp_store = WorkspaceStore::default();
            tmp_store.upsert_bookmark(exported_float);
            tmp_store.upsert_workspace(SavedWorkspace {
                name: "SmokeWS".to_string(),
                saved_at: None,
                items: vec![exported_term],
            });
            let json = crate::workspace::serialize_store_json(&tmp_store);
            let parsed = crate::workspace::parse_store_json(&json);
            assert!(parsed.is_some());

            let term_hwnd = term_rc.borrow().hwnd;
            drop(term_rc);
            unsafe {
                let _ = DestroyWindow(term_hwnd);
            }
        }

        drop(chrome_bridge);
        drop(poller);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        Ok(())
    }

    fn has_any_windows(&self) -> bool {
        !self.floats.is_empty() || !self.terminals.is_empty()
    }

    fn ensure_visible_if_hidden(&mut self) {
        if self.all_hidden {
            self.all_hidden = false;
            for f in &self.floats {
                f.borrow_mut().set_visible(true);
            }
            for t in &self.terminals {
                t.borrow_mut().set_visible(true);
            }
        }
    }

    fn open_picker(&mut self) {
        if self.picker.is_some() {
            return;
        }
        match PickerOverlay::open(Rc::clone(&self.gfx), self.host_hwnd) {
            Ok(p) => self.picker = Some(p),
            Err(e) => eprintln!("[PinCrop] 打开拾取遮罩失败: {e:?}"),
        }
    }

    fn open_focused_window_picker(&mut self, target: WindowInfo) {
        if self.picker.is_some() {
            return;
        }
        match PickerOverlay::open_for_window(Rc::clone(&self.gfx), self.host_hwnd, target) {
            Ok(p) => self.picker = Some(p),
            Err(e) => eprintln!("[PinCrop] 打开聚焦窗口裁剪遮罩失败: {e:?}"),
        }
    }

    fn schedule_chrome_shortcut_trigger(&mut self, target_hwnd: HWND, binding: HotkeyBinding) {
        self.pending_chrome_shortcut = Some(PendingChromeShortcut {
            target_hwnd,
            binding,
            attempts: 0,
        });
        unsafe {
            let _ = SetTimer(
                Some(self.host_hwnd),
                TIMER_CHROME_SHORTCUT,
                CHROME_SHORTCUT_POLL_MS,
                None,
            );
        }
    }

    fn poll_pending_chrome_shortcut(&mut self) {
        let Some(mut pending) = self.pending_chrome_shortcut.take() else {
            unsafe {
                let _ = KillTimer(Some(self.host_hwnd), TIMER_CHROME_SHORTCUT);
            }
            return;
        };

        let fg = unsafe { GetForegroundWindow() };
        if fg != pending.target_hwnd {
            unsafe {
                let _ = KillTimer(Some(self.host_hwnd), TIMER_CHROME_SHORTCUT);
            }
            return;
        }

        if !are_hotkey_modifiers_pressed() || pending.attempts >= CHROME_SHORTCUT_MAX_ATTEMPTS {
            unsafe {
                let _ = KillTimer(Some(self.host_hwnd), TIMER_CHROME_SHORTCUT);
            }
            let b = pending.binding;
            let _ = send_shortcut_to_foreground(
                pending.target_hwnd,
                b.ctrl,
                b.alt,
                b.shift,
                b.vk as u16,
            );
        } else {
            pending.attempts += 1;
            self.pending_chrome_shortcut = Some(pending);
        }
    }

    /// 聚焦程序智能裁剪入口：根据当前前台窗口自动切换终端矢量裁剪 / 浏览器扩展框选 / 锁定单窗局部裁剪。
    fn handle_smart_crop(app_rc: &Rc<RefCell<Self>>) {
        let fg = unsafe { GetForegroundWindow() };

        // 1. 先检查自身状态：已有拾取器则跳过；聚焦在 PinCrop 活跃浮窗本身则直接对其开启裁剪态
        let (focused_ext, chrome_connected, chrome_tabs, local_capturing, chrome_pick_shortcut, host_hwnd) = {
            let app = app_rc.borrow();
            if app.picker.is_some() {
                return;
            }
            if let Some(f) = app.floats.iter().find(|f| f.borrow().hwnd == fg).cloned() {
                drop(app);
                f.borrow_mut().start_crop_mode();
                return;
            }
            if let Some(t) = app.terminals.iter().find(|t| t.borrow().hwnd == fg).cloned() {
                drop(app);
                t.borrow_mut().start_crop_mode();
                return;
            }
            let focused_ext = query_external_focused_window(fg);
            let local_capturing: HashSet<u32> = app
                .floats
                .iter()
                .filter_map(|f| f.borrow().chrome_tab_id())
                .collect();
            (
                focused_ext,
                app.chrome_bridge.is_connected(),
                app.chrome_tabs.clone(),
                local_capturing,
                app.chrome_pick_shortcut.clone(),
                app.host_hwnd,
            )
        };

        // 仅当前台窗口为终端类程序时才枚举控制台会话，避免普通程序热键产生多余 AttachConsole 开销
        let sessions = if focused_ext
            .as_ref()
            .is_some_and(is_likely_terminal_window)
        {
            discover_terminal_sessions()
        } else {
            Vec::new()
        };

        let plan = resolve_smart_crop_plan(
            focused_ext.as_ref(),
            &sessions,
            chrome_connected,
            &chrome_tabs,
            &local_capturing,
            chrome_pick_shortcut.as_deref(),
        );

        match plan {
            SmartCropPlan::Terminal {
                session,
                anchor_rect,
            } => {
                let mut app = app_rc.borrow_mut();
                if let Some(term_rc) =
                    app.create_for_terminal_with_anchor(session, Some(anchor_rect))
                {
                    term_rc.borrow_mut().start_crop_mode();
                }
                app.sync_dashboard_snapshot(None);
            }
            SmartCropPlan::TerminalDisambiguate {
                candidates,
                anchor_rect,
                fallback_window,
            } => {
                // 模态选择菜单期间不持有 RefCell 借用，避免重入消息冲突
                match show_terminal_disambiguate_menu(host_hwnd, &candidates) {
                    TerminalPickChoice::Session(sess) => {
                        let mut app = app_rc.borrow_mut();
                        if let Some(term_rc) =
                            app.create_for_terminal_with_anchor(sess, Some(anchor_rect))
                        {
                            term_rc.borrow_mut().start_crop_mode();
                        }
                        app.sync_dashboard_snapshot(None);
                    }
                    TerminalPickChoice::FallbackWindowCrop => {
                        app_rc.borrow_mut().open_focused_window_picker(fallback_window);
                    }
                    TerminalPickChoice::Cancel => {}
                }
            }
            SmartCropPlan::ChromeReselect { tab_id } => {
                let app = app_rc.borrow();
                let _ = app
                    .chrome_bridge
                    .send_command(ChromeTabCommand::ReselectTab { tab_id });
            }
            SmartCropPlan::ChromeTriggerShortcut {
                target_hwnd,
                binding,
            } => {
                app_rc
                    .borrow_mut()
                    .schedule_chrome_shortcut_trigger(target_hwnd, binding);
            }
            SmartCropPlan::FocusedWindow(win) => {
                app_rc.borrow_mut().open_focused_window_picker(win);
            }
            SmartCropPlan::FallbackFullPicker => {
                app_rc.borrow_mut().open_picker();
            }
        }
    }

    fn create_float_from_spec(
        &mut self,
        title: String,
        target: CaptureTarget,
        app_info: Option<(String, String)>,
        follow_app: bool,
        crop_uv: CropUv,
        window_crop_screen_rect: Option<crate::math::RectI>,
        initial_rect: Option<crate::math::RectI>,
    ) -> Option<Rc<RefCell<FloatWindow>>> {
        self.ensure_visible_if_hidden();
        let id = self.next_id;
        self.next_id += 1;

        let spec = FloatCreateSpec {
            id,
            title,
            target,
            app_info,
            follow_app,
            crop_uv,
            window_crop_screen_rect,
            initial_rect,
            show_cursor: false,
        };

        match FloatWindow::create(Rc::clone(&self.gfx), self.host_hwnd, spec) {
            Ok(win) => {
                if self.store.hide_from_capture {
                    win.borrow().set_exclude_from_capture(true);
                }
                self.floats.push(Rc::clone(&win));
                Some(win)
            }
            Err(e) => {
                eprintln!("[PinCrop] 创建浮窗失败: {e:?}");
                self.tray
                    .show_balloon("无法捕获目标", "目标窗口可能受系统保护或不支持画面采集。");
                None
            }
        }
    }

    fn create_for_terminal(
        &mut self,
        session: TerminalSessionInfo,
    ) -> Option<Rc<RefCell<TerminalWindow>>> {
        self.create_for_terminal_with_anchor(session, None)
    }

    fn create_for_terminal_with_anchor(
        &mut self,
        session: TerminalSessionInfo,
        anchor_rect: Option<RectI>,
    ) -> Option<Rc<RefCell<TerminalWindow>>> {
        self.ensure_visible_if_hidden();
        let id = self.next_id;
        self.next_id += 1;

        match TerminalWindow::create_with_anchor(
            Rc::clone(&self.gfx),
            Rc::clone(&self.poller),
            self.host_hwnd,
            id,
            &session,
            anchor_rect,
        ) {
            Ok(win) => {
                if self.store.hide_from_capture {
                    win.borrow().set_exclude_from_capture(true);
                }
                self.terminals.push(Rc::clone(&win));
                Some(win)
            }
            Err(e) => {
                eprintln!("[PinCrop] 创建终端跟踪浮窗失败: {e:?}");
                self.tray
                    .show_balloon("无法跟踪终端会话", "目标终端可能已退出或无访问权限。");
                None
            }
        }
    }

    fn on_pick_done(&mut self, result: Option<PickResult>) {
        self.picker = None;
        let Some(res) = result else {
            return;
        };
        let _ = self.create_float_from_spec(
            res.title,
            res.target,
            res.app_info,
            res.follow_app,
            res.crop_uv,
            res.window_crop_screen_rect,
            res.initial_rect,
        );
    }

    fn create_for_app_group(&mut self, group: AppGroup) {
        let chosen = group
            .windows
            .iter()
            .find(|w| !w.minimized)
            .or_else(|| group.windows.first())
            .cloned();
        let Some(win) = chosen else {
            return;
        };
        restore_if_minimized(win.hwnd);
        let _ = self.create_float_from_spec(
            format!("[{}] {}", group.app_name, win.title),
            CaptureTarget::Window(win.hwnd),
            Some((group.app_name, group.app_key)),
            true,
            CropUv::FULL,
            None,
            None,
        );
    }

    fn create_for_window(&mut self, win: WindowInfo) {
        restore_if_minimized(win.hwnd);
        let _ = self.create_float_from_spec(
            format!("[{}] {}", win.app_name, win.title),
            CaptureTarget::Window(win.hwnd),
            Some((win.app_name, win.app_key)),
            false,
            CropUv::FULL,
            None,
            None,
        );
    }

    /// 收藏指定活跃浮窗（按原名自动去重更新并落盘）。
    fn bookmark_by_id(&mut self, id: usize) {
        let item = self
            .find_float_by_id(id)
            .and_then(|f| {
                let b = f.borrow();
                (!b.is_chrome_tab()).then(|| b.to_saved_item())
            })
            .or_else(|| self.find_term_by_id(id).map(|t| t.borrow().to_saved_item()));
        let Some(item) = item else {
            return;
        };
        let name = item.name.clone();
        self.store.upsert_bookmark(item);
        if self.store.save_default().is_ok() {
            self.tray.show_balloon(
                "已收藏浮窗预设",
                &format!("「{name}」的位置与裁剪配置已保存，下次可在托盘「工作区与收藏」中一键定位打开。"),
            );
        }
    }

    /// 导出当前所有活跃浮窗的建议工作区名与条目列表。
    fn snapshot_current_workspace_items(&self) -> (String, Vec<SavedItem>) {
        let mut items: Vec<(usize, SavedItem)> = self
            .floats
            .iter()
            .filter_map(|f| {
                let b = f.borrow();
                (!b.is_chrome_tab()).then(|| (b.id, b.to_saved_item()))
            })
            .collect();
        items.extend(self.terminals.iter().map(|t| {
            let b = t.borrow();
            (b.id, b.to_saved_item())
        }));
        items.sort_by_key(|(id, _)| *id);
        let items: Vec<SavedItem> = items.into_iter().map(|(_, it)| it).collect();

        let clean_first = items.first().map(|f| clean_display_name_for_default(&f.name));
        let default_name = match clean_first {
            Some(first) if items.len() == 1 => first,
            Some(first) => format!(
                "{} 等 {} 个浮窗",
                first.chars().take(18).collect::<String>().trim_end(),
                items.len()
            ),
            None => "我的工作区".to_string(),
        };
        (default_name, items)
    }

    /// 按原 PID / HWND 优先、再按原名称精准重新定位并还原单个收藏项（已占用目标写入集合防止同名碰撞）。
    fn restore_saved_item(
        &mut self,
        item: &SavedItem,
        windows: &[WindowInfo],
        sessions: &[TerminalSessionInfo],
        used_hwnds: &mut HashSet<isize>,
        used_term_pids: &mut HashSet<u32>,
    ) -> std::result::Result<(), String> {
        match &item.source {
            SavedSource::Window {
                app_name,
                app_key,
                title_hint,
                last_hwnd,
                last_pid,
                follow_app,
                crop_uv,
                ..
            } => {
                let Some(win) = match_saved_window(
                    windows,
                    app_key,
                    title_hint,
                    *last_hwnd,
                    *last_pid,
                    *follow_app,
                    used_hwnds,
                ) else {
                    return Err(item.name.clone());
                };
                used_hwnds.insert(win.hwnd.0 as isize);
                restore_if_minimized(win.hwnd);

                if let Some(existing) = self
                    .floats
                    .iter()
                    .find(|f| f.borrow().bound_hwnd == Some(win.hwnd))
                    .cloned()
                {
                    FloatWindow::apply_saved_item_rc(&existing, item);
                    existing.borrow_mut().set_visible(true);
                    return Ok(());
                }

                let created = self.create_float_from_spec(
                    format!("[{app_name}] {}", win.title),
                    CaptureTarget::Window(win.hwnd),
                    Some((app_name.clone(), app_key.clone())),
                    *follow_app,
                    *crop_uv,
                    None,
                    Some(item.content_rect),
                );
                if let Some(f_rc) = created {
                    FloatWindow::apply_saved_item_rc(&f_rc, item);
                    Ok(())
                } else {
                    Err(item.name.clone())
                }
            }
            SavedSource::Monitor {
                monitor_rect,
                crop_uv,
                ..
            } => {
                let center = POINT {
                    x: (monitor_rect.left + monitor_rect.right) / 2,
                    y: (monitor_rect.top + monitor_rect.bottom) / 2,
                };
                let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
                let created = self.create_float_from_spec(
                    item.name.clone(),
                    CaptureTarget::Monitor(hmon),
                    None,
                    false,
                    *crop_uv,
                    None,
                    Some(item.content_rect),
                );
                if let Some(f_rc) = created {
                    FloatWindow::apply_saved_item_rc(&f_rc, item);
                    Ok(())
                } else {
                    Err(item.name.clone())
                }
            }
            SavedSource::Terminal {
                kind,
                shell_name,
                shell_pid,
                title_hint,
                ..
            } => {
                let Some(sess) = match_saved_terminal(
                    sessions,
                    *kind,
                    shell_name,
                    *shell_pid,
                    title_hint,
                    used_term_pids,
                ) else {
                    return Err(item.name.clone());
                };
                used_term_pids.insert(sess.shell_pid);

                if let Some(existing) = self
                    .terminals
                    .iter()
                    .find(|t| t.borrow().shell_pid == sess.shell_pid)
                    .cloned()
                {
                    TerminalWindow::apply_saved_item_rc(&existing, item);
                    existing.borrow_mut().set_visible(true);
                    return Ok(());
                }

                if let Some(t_rc) = self.create_for_terminal(sess.clone()) {
                    TerminalWindow::apply_saved_item_rc(&t_rc, item);
                    Ok(())
                } else {
                    Err(item.name.clone())
                }
            }
        }
    }

    fn open_bookmark(&mut self, idx: usize) {
        let Some(item) = self.store.bookmarks.get(idx).cloned() else {
            return;
        };
        let windows = enumerate_windows(true);
        let sessions = discover_terminal_sessions();
        let mut used_hwnds = HashSet::new();
        let mut used_pids = HashSet::new();
        if let Err(missing) =
            self.restore_saved_item(&item, &windows, &sessions, &mut used_hwnds, &mut used_pids)
        {
            self.tray.show_balloon(
                "未定位到收藏目标",
                &format!("当前未找到匹配「{missing}」的运行中窗口或终端，请先打开原程序后再试。"),
            );
        }
    }

    fn open_workspace(&mut self, idx: usize) {
        let Some(ws) = self.store.workspaces.get(idx).cloned() else {
            return;
        };
        let windows = enumerate_windows(true);
        let sessions = discover_terminal_sessions();
        let mut used_hwnds: HashSet<isize> = HashSet::new();
        let mut used_term_pids: HashSet<u32> = HashSet::new();

        // 两阶段排序恢复：先恢复原 PID/HWND 依然存活的精确命中条目，防止被前面同名条目抢占，再按名称兜底分配
        let mut exact_indices = Vec::new();
        let mut fallback_indices = Vec::new();
        for (i, item) in ws.items.iter().enumerate() {
            let is_exact_alive = match &item.source {
                SavedSource::Terminal { shell_pid, .. } if *shell_pid != 0 => {
                    sessions.iter().any(|s| s.shell_pid == *shell_pid)
                }
                SavedSource::Window { last_hwnd, .. } if *last_hwnd != 0 => {
                    windows.iter().any(|w| w.hwnd.0 as isize == *last_hwnd)
                }
                SavedSource::Monitor { .. } => true,
                _ => false,
            };
            if is_exact_alive {
                exact_indices.push(i);
            } else {
                fallback_indices.push(i);
            }
        }

        let mut ok_count = 0usize;
        let mut missed = Vec::new();

        for i in exact_indices.into_iter().chain(fallback_indices) {
            let item = &ws.items[i];
            match self.restore_saved_item(
                item,
                &windows,
                &sessions,
                &mut used_hwnds,
                &mut used_term_pids,
            ) {
                Ok(()) => ok_count += 1,
                Err(name) => missed.push(name),
            }
        }

        if !missed.is_empty() {
            let preview = missed
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("、");
            let suffix = if missed.len() > 3 { " 等" } else { "" };
            self.tray.show_balloon(
                &format!("工作区「{}」已恢复 {ok_count}/{}", ws.name, ws.items.len()),
                &format!("未找到运行中的目标：{preview}{suffix}"),
            );
        }
    }

    fn open_config_dir(&self) {
        let dir = WorkspaceStore::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let wide: Vec<u16> = dir
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn open_external_url(&self, url: &str) {
        let trimmed = url.trim();
        if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return;
        }
        let wide: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn trigger_update_check(&self) {
        if self.update_checking.swap(true, Ordering::AcqRel) {
            return;
        }
        self.dashboard.set_update_state(UpdateCheckState::Checking);
        let flag = Arc::clone(&self.update_checking);
        let bridge = self.dashboard.clone();
        let _ = std::thread::Builder::new()
            .name("pincrop-updater".to_string())
            .spawn(move || {
                let result = check_latest_release();
                bridge.set_update_state(result);
                flag.store(false, Ordering::Release);
            });
    }

    /// 增量采集全部活跃浮窗此刻的实际渲染视图（仅在面板可见且位于「活跃浮窗」页时执行）。
    fn refresh_active_float_previews(&mut self, force: bool) {
        let mut live_ids: HashSet<usize> =
            HashSet::with_capacity(self.floats.len() + self.terminals.len());
        let mut updates: Vec<(usize, FloatLivePreview)> = Vec::new();

        for f in &self.floats {
            let id = f.borrow().id;
            live_ids.insert(id);
            if let Ok(mut b) = f.try_borrow_mut() {
                if let Some(preview) = b.sample_live_preview(force) {
                    updates.push((id, preview));
                }
            }
        }
        for t in &self.terminals {
            let id = t.borrow().id;
            live_ids.insert(id);
            if let Ok(mut b) = t.try_borrow_mut() {
                if let Some(preview) = b.sample_live_preview(force) {
                    updates.push((id, preview));
                }
            }
        }

        self.dashboard.merge_float_previews(&live_ids, updates);
    }

    fn open_chrome_extension_dir(&self) {
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            let mut cur = exe.parent().map(|p| p.to_path_buf());
            for _ in 0..4 {
                if let Some(dir) = cur {
                    candidates.push(dir.join("chrome-extension"));
                    cur = dir.parent().map(|p| p.to_path_buf());
                }
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("chrome-extension"));
        }
        let target = candidates
            .into_iter()
            .find(|p| p.join("manifest.json").is_file());
        if let Some(dir) = target {
            let wide: Vec<u16> = dir
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
        } else {
            self.tray.show_balloon(
                "未找到 chrome-extension 目录",
                "请确认已将 chrome-extension 文件夹放在 PinCrop 同级目录下，并在 chrome://extensions 加载解压扩展。",
            );
        }
    }

    fn on_chrome_events(&mut self) {
        for ev in self.chrome_bridge.drain_events() {
            match ev {
                ChromeBridgeEvent::StartTab {
                    tab_id,
                    title,
                    url,
                    width,
                    height,
                } => {
                    self.ensure_visible_if_hidden();
                    if let Some(existing) = self
                        .floats
                        .iter()
                        .find(|f| f.borrow().chrome_tab_id() == Some(tab_id))
                        .cloned()
                    {
                        {
                            let mut f = existing.borrow_mut();
                            f.update_chrome_title(&title);
                            f.crop_uv = CropUv::FULL;
                            f.set_visible(true);
                        }
                        continue;
                    }
                    let id = self.next_id;
                    self.next_id += 1;
                    match FloatWindow::create_chrome_tab(
                        Rc::clone(&self.gfx),
                        Rc::clone(&self.chrome_bridge),
                        self.host_hwnd,
                        id,
                        tab_id,
                        title,
                        url,
                        (width, height),
                    ) {
                        Ok(f) => {
                            if self.store.hide_from_capture {
                                f.borrow().set_exclude_from_capture(true);
                            }
                            self.floats.push(f);
                        }
                        Err(e) => eprintln!("[PinCrop] 创建 Chrome 网页浮窗失败: {e:?}"),
                    }
                }
                ChromeBridgeEvent::UpdateTab { tab_id, title } => {
                    if let Some(existing) = self
                        .floats
                        .iter()
                        .find(|f| f.borrow().chrome_tab_id() == Some(tab_id))
                    {
                        existing.borrow_mut().update_chrome_title(&title);
                    }
                }
                ChromeBridgeEvent::StopTab { .. } => {}
                ChromeBridgeEvent::ClipboardText { text } => {
                    if !text.is_empty() {
                        let _ = copy_text_to_clipboard(self.host_hwnd, &text);
                    }
                }
                ChromeBridgeEvent::TabsUpdated {
                    tabs,
                    pick_shortcut,
                } => {
                    self.chrome_tabs = tabs;
                    if pick_shortcut.is_some() {
                        self.chrome_pick_shortcut = pick_shortcut;
                    }
                }
                ChromeBridgeEvent::ConnectionChanged(connected) => {
                    if connected {
                        let _ = self.chrome_bridge.request_tabs_list();
                    } else {
                        self.chrome_tabs.clear();
                        self.chrome_pick_shortcut = None;
                    }
                }
            }
        }
        self.sync_dashboard_snapshot(None);
    }

    fn build_active_float_items(&self) -> Vec<ActiveFloatItem> {
        let mut floats: Vec<ActiveFloatItem> = self
            .floats
            .iter()
            .map(|f| {
                let b = f.borrow();
                let rect = b.content_screen_rect();
                let width = rect.width().max(1);
                let height = rect.height().max(1);
                let chrome_tab_id = b.chrome_tab_id();
                let kind = if chrome_tab_id.is_some() {
                    ActiveFloatKind::ChromeTab
                } else if b.bound_hwnd.is_some() {
                    ActiveFloatKind::Window
                } else {
                    ActiveFloatKind::Monitor
                };
                let source_desc = match kind {
                    ActiveFloatKind::ChromeTab => {
                        let tab_domain = chrome_tab_id.and_then(|tid| {
                            self.chrome_tabs
                                .iter()
                                .find(|t| t.tab_id == tid)
                                .map(|t| extract_url_domain(&t.url))
                                .filter(|d| !d.is_empty())
                        });
                        match tab_domain {
                            Some(d) => format!("Chrome · {d}"),
                            None => "Chrome · 网页".to_string(),
                        }
                    }
                    ActiveFloatKind::Window => b
                        .app_info
                        .as_ref()
                        .map(|(name, _)| name.clone())
                        .unwrap_or_else(|| "桌面窗口".to_string()),
                    ActiveFloatKind::Monitor => "桌面屏幕区域".to_string(),
                    ActiveFloatKind::Terminal => "终端".to_string(),
                };
                let mode_label = match kind {
                    ActiveFloatKind::ChromeTab => "网页局部刷新",
                    ActiveFloatKind::Monitor => "屏幕区域",
                    ActiveFloatKind::Window => {
                        if !b.crop_uv.is_full() {
                            "局部裁剪"
                        } else {
                            "整窗"
                        }
                    }
                    ActiveFloatKind::Terminal => "终端矢量渲染",
                };
                ActiveFloatItem {
                    id: b.id,
                    kind,
                    title: b.title.clone(),
                    source_desc,
                    width,
                    height,
                    mode_label,
                    opacity_pct: (b.opacity * 100.0).round().clamp(20.0, 100.0) as u8,
                    always_on_top: b.always_on_top,
                    visible: b.visible,
                    interact_enabled: b.interact_enabled,
                    paused: b.paused,
                    click_through: b.click_through,
                    shadow_enabled: b.shadow_enabled,
                    show_cursor: b.show_cursor,
                    is_cropped: !b.crop_uv.is_full(),
                    follow_app: b.follow_app,
                    source_hwnd: b.bound_hwnd.map(|h| h.0 as isize),
                    source_shell_pid: None,
                    source_chrome_tab_id: chrome_tab_id,
                }
            })
            .collect();
        floats.extend(self.terminals.iter().map(|t| {
            let b = t.borrow();
            let rect = b.content_screen_rect();
            let width = rect.width().max(1);
            let height = rect.height().max(1);
            let source_desc = match b.term_kind {
                TerminalKind::WindowsTerminal => format!("Windows Terminal · {}", b.shell_name),
                TerminalKind::StandaloneConsole => format!("控制台 · {}", b.shell_name),
            };
            ActiveFloatItem {
                id: b.id,
                kind: ActiveFloatKind::Terminal,
                title: b.title.clone(),
                source_desc,
                width,
                height,
                mode_label: "终端矢量渲染",
                opacity_pct: (b.opacity * 100.0).round().clamp(20.0, 100.0) as u8,
                always_on_top: b.always_on_top,
                visible: b.visible,
                interact_enabled: b.input_enabled,
                paused: b.paused,
                click_through: b.click_through,
                shadow_enabled: b.shadow_enabled,
                show_cursor: false,
                is_cropped: b.crop.is_some(),
                follow_app: false,
                source_hwnd: None,
                source_shell_pid: Some(b.shell_pid),
                source_chrome_tab_id: None,
            }
        }));
        floats.sort_by_key(|f| f.id);
        floats
    }

    fn sync_dashboard_snapshot(&mut self, notice: Option<String>) {
        let floats = self.build_active_float_items();

        let has_through = floats.iter().any(|f| f.click_through);
        let chrome_connected = self.chrome_bridge.is_connected();
        let chrome_port = self.chrome_bridge.port();
        let all_hidden = self.all_hidden;
        let local_capturing_tabs: HashSet<u32> = self
            .floats
            .iter()
            .filter_map(|f| f.borrow().chrome_tab_id())
            .collect();
        let chrome_tabs: Vec<TargetChromeTabItem> = if chrome_connected {
            self.chrome_tabs
                .iter()
                .map(|t| TargetChromeTabItem {
                    tab_id: t.tab_id,
                    title: t.title.clone(),
                    url: t.url.clone(),
                    domain: extract_url_domain(&t.url),
                    active: t.active,
                    capturing: t.capturing || local_capturing_tabs.contains(&t.tab_id),
                })
                .collect()
        } else {
            Vec::new()
        };

        let workspaces: Vec<SavedWorkspaceItem> = self
            .store
            .workspaces
            .iter()
            .enumerate()
            .map(|(idx, ws)| {
                let (meta, preview_boxes) = build_workspace_preview(ws);
                SavedWorkspaceItem {
                    index: idx,
                    name: ws.name.clone(),
                    meta,
                    preview_boxes,
                }
            })
            .collect();
        let bookmarks: Vec<SavedBookmarkItem> = self
            .store
            .bookmarks
            .iter()
            .enumerate()
            .map(|(idx, bm)| {
                let kind = match bm.source {
                    SavedSource::Terminal { .. } => ActiveFloatKind::Terminal,
                    SavedSource::Window { .. } => ActiveFloatKind::Window,
                    SavedSource::Monitor { .. } => ActiveFloatKind::Monitor,
                };
                SavedBookmarkItem {
                    index: idx,
                    name: bm.name.clone(),
                    kind,
                    kind_label: kind.label(),
                    size_label: format!(
                        "{} × {}",
                        bm.content_rect.width().max(1),
                        bm.content_rect.height().max(1)
                    ),
                }
            })
            .collect();

        self.last_sync_sig = self.compute_dashboard_sig(&floats, chrome_connected, has_through);
        let hotkeys_cfg = self.store.hotkeys;
        let hotkey_ok = self.hotkey_ok;
        let hide_from_capture = self.store.hide_from_capture;
        let keep_alive_minimized = self.store.keep_alive_minimized;

        self.dashboard.update_snapshot(|s| {
            s.floats = floats;
            s.all_hidden = all_hidden;
            s.has_click_through = has_through;
            s.chrome_connected = chrome_connected;
            s.chrome_port = chrome_port;
            s.chrome_tabs = chrome_tabs;
            s.workspaces = workspaces;
            s.bookmarks = bookmarks;
            s.hotkeys = hotkeys_cfg;
            s.hotkey_ok = hotkey_ok;
            s.hide_from_capture = hide_from_capture;
            s.keep_alive_minimized = keep_alive_minimized;
            if let Some(msg) = notice {
                s.status_notice = Some(msg);
            }
        });
        if self.dashboard.is_gui_visible() && self.dashboard.is_active_page_visible() {
            self.refresh_active_float_previews(false);
        }
    }

    fn compute_dashboard_sig(
        &self,
        floats: &[ActiveFloatItem],
        chrome_connected: bool,
        has_through: bool,
    ) -> (usize, bool, bool, bool, u64) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for f in floats {
            f.id.hash(&mut h);
            f.title.hash(&mut h);
            f.width.hash(&mut h);
            f.height.hash(&mut h);
            f.opacity_pct.hash(&mut h);
            f.always_on_top.hash(&mut h);
            f.visible.hash(&mut h);
            f.interact_enabled.hash(&mut h);
            f.paused.hash(&mut h);
            f.click_through.hash(&mut h);
            f.shadow_enabled.hash(&mut h);
            f.show_cursor.hash(&mut h);
            f.is_cropped.hash(&mut h);
            f.follow_app.hash(&mut h);
        }
        self.store.workspaces.len().hash(&mut h);
        self.store.bookmarks.len().hash(&mut h);
        (
            floats.len(),
            self.all_hidden,
            has_through,
            chrome_connected,
            h.finish(),
        )
    }

    fn sync_dashboard_if_visible_and_changed(&mut self) {
        if !self.dashboard.is_gui_visible() {
            return;
        }
        let chrome_connected = self.chrome_bridge.is_connected();
        let floats = self.build_active_float_items();
        let has_through = floats.iter().any(|f| f.click_through);
        let sig = self.compute_dashboard_sig(&floats, chrome_connected, has_through);
        if sig != self.last_sync_sig {
            self.sync_dashboard_snapshot(None);
        } else if self.dashboard.is_active_page_visible() {
            self.refresh_active_float_previews(false);
        }
    }

    fn refresh_dashboard_targets(&mut self) {
        let batch_gen = self.preview_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let mut raw_windows = enumerate_windows(true);
        // 非最小化窗口优先按 Z 序排列在前面，最小化窗口排在末尾，打开面板首屏即满眼真实画面
        raw_windows.sort_by_key(|w| w.minimized);

        let mut app_counts: HashMap<String, usize> = HashMap::new();
        for w in &raw_windows {
            *app_counts.entry(w.app_key.clone()).or_insert(0) += 1;
        }

        let windows: Vec<TargetWindowItem> = raw_windows
            .into_iter()
            .map(|w| {
                let peer_count = app_counts.get(&w.app_key).copied().unwrap_or(1);
                TargetWindowItem {
                    hwnd_raw: w.hwnd.0 as isize,
                    app_name: w.app_name,
                    app_key: w.app_key,
                    title: w.title,
                    minimized: w.minimized,
                    peer_count,
                }
            })
            .collect();

        let sessions = discover_terminal_sessions();
        let term_pids: Vec<u32> = sessions.iter().map(|s| s.shell_pid).collect();
        let sample_targets: Vec<isize> = windows
            .iter()
            .filter(|w| !w.minimized)
            .map(|w| w.hwnd_raw)
            .collect();
        let live_hwnds: HashSet<isize> = windows.iter().map(|w| w.hwnd_raw).collect();

        let chrome_connected = self.chrome_bridge.is_connected();
        let chrome_port = self.chrome_bridge.port();
        if chrome_connected {
            let _ = self.chrome_bridge.request_tabs_list();
        }
        let has_async_work = !sample_targets.is_empty() || !term_pids.is_empty();

        self.dashboard.update_snapshot(|s| {
            // 保留已有终端预览与窗口缩略图缓存避免刷新闪烁，仅清理已消失窗口
            let old_term_lines: HashMap<u32, Vec<String>> = s
                .terminals
                .iter()
                .map(|t| (t.shell_pid, t.preview_lines.clone()))
                .collect();
            s.terminals = sessions
                .into_iter()
                .map(|sess| {
                    let preview_lines = old_term_lines
                        .get(&sess.shell_pid)
                        .cloned()
                        .unwrap_or_default();
                    TargetTerminalItem {
                        shell_pid: sess.shell_pid,
                        shell_name: sess.shell_name,
                        title: sess.title,
                        cols: sess.cols,
                        rows: sess.rows,
                        kind: sess.kind,
                        preview_lines,
                    }
                })
                .collect();

            s.window_previews.retain(|hwnd, _| live_hwnds.contains(hwnd));
            for w in &windows {
                if w.minimized {
                    s.window_previews
                        .insert(w.hwnd_raw, WindowPreviewState::Minimized);
                } else {
                    s.window_previews
                        .entry(w.hwnd_raw)
                        .or_insert(WindowPreviewState::Pending);
                }
            }
            s.windows = windows;
            s.sampling_in_progress = has_async_work;
            if !has_async_work {
                s.last_sampled_at = Some(std::time::Instant::now());
            }
            s.chrome_connected = chrome_connected;
            s.chrome_port = chrome_port;
        });

        if !has_async_work {
            return;
        }

        // 在短生命周期后台线程中流式采样终端末 3 行输出与窗口 16:9 缩略图
        let gen_arc = Arc::clone(&self.preview_gen);
        let bridge = self.dashboard.clone();
        let _ = std::thread::Builder::new()
            .name("pincrop-preview".to_string())
            .spawn(move || {
                // 1. 快速采样所有后台终端最后 3 行真实输出（单个仅 ~1ms）
                if !term_pids.is_empty() {
                    let mut term_updates = Vec::with_capacity(term_pids.len());
                    for pid in term_pids {
                        if gen_arc.load(Ordering::Acquire) != batch_gen {
                            return;
                        }
                        let lines = sample_terminal_tail_lines(pid, 3);
                        term_updates.push((pid, lines));
                    }
                    if gen_arc.load(Ordering::Acquire) != batch_gen {
                        return;
                    }
                    bridge.merge_terminal_previews(term_updates);
                }

                // 2. 流式采样每个可见窗口 320×180 缩略图（每 2 张立刻刷新界面）
                let mut batch: Vec<(isize, WindowPreviewState)> = Vec::with_capacity(2);
                for hwnd_raw in sample_targets {
                    if gen_arc.load(Ordering::Acquire) != batch_gen {
                        return;
                    }
                    let state = sample_window_thumbnail(hwnd_raw);
                    if gen_arc.load(Ordering::Acquire) != batch_gen {
                        return;
                    }
                    batch.push((hwnd_raw, state));
                    if batch.len() >= 2 {
                        bridge.merge_window_previews(std::mem::take(&mut batch), false);
                    }
                }
                if gen_arc.load(Ordering::Acquire) == batch_gen {
                    bridge.merge_window_previews(batch, true);
                }
            });
    }

    fn handle_dashboard_commands(&mut self) {
        for cmd in self.dashboard.drain_commands() {
            match cmd {
                UiCommand::OpenPicker => self.open_picker(),
                UiCommand::RefreshTargets => self.refresh_dashboard_targets(),
                UiCommand::RefreshActivePreviews => self.refresh_active_float_previews(false),
                UiCommand::CreateForTerminal {
                    shell_pid,
                    shell_name,
                    title,
                    cols,
                    rows,
                    kind,
                } => {
                    let sess = TerminalSessionInfo {
                        shell_pid,
                        host_pid: 0,
                        console_hwnd_raw: 0,
                        shell_name,
                        title,
                        cols,
                        rows,
                        kind,
                    };
                    let _ = self.create_for_terminal(sess);
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::CreateForApp { app_key } => {
                    let groups = enumerate_app_groups(true);
                    if let Some(grp) = groups.into_iter().find(|g| g.app_key == app_key) {
                        self.create_for_app_group(grp);
                        self.sync_dashboard_snapshot(None);
                    }
                }
                UiCommand::CreateForWindow { hwnd_raw } => {
                    let windows = enumerate_windows(true);
                    if let Some(win) = windows.into_iter().find(|w| w.hwnd.0 as isize == hwnd_raw) {
                        self.create_for_window(win);
                        self.sync_dashboard_snapshot(None);
                    }
                }
                UiCommand::ChromeFocusTabForCapture { tab_id } => {
                    let _ = self
                        .chrome_bridge
                        .send_command(ChromeTabCommand::FocusForCapture { tab_id });
                }
                UiCommand::ChromeReselectTab { tab_id } => {
                    let _ = self
                        .chrome_bridge
                        .send_command(ChromeTabCommand::ReselectTab { tab_id });
                }
                UiCommand::ChromeFocusTab { tab_id } => {
                    let _ = self
                        .chrome_bridge
                        .send_command(ChromeTabCommand::FocusTab { tab_id });
                }
                UiCommand::ChromeStopTab { tab_id } => {
                    let target = self
                        .floats
                        .iter()
                        .find(|f| f.borrow().chrome_tab_id() == Some(tab_id))
                        .cloned();
                    if let Some(f_rc) = target {
                        let hwnd = {
                            let f = f_rc.borrow();
                            f.stop_chrome_now();
                            f.hwnd
                        };
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    } else {
                        let _ = self
                            .chrome_bridge
                            .send_command(ChromeTabCommand::StopTab { tab_id });
                    }
                }
                UiCommand::ToggleAllVisibility => {
                    self.toggle_all_visibility();
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::EscapeClickThrough => {
                    self.toggle_escape_click_through();
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::CloseAllFloats => {
                    self.close_all_floats();
                }
                UiCommand::FloatToggleInteract(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let mut f = f_rc.borrow_mut();
                        let next = !f.interact_enabled;
                        f.set_interact_enabled(next);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let mut t = t_rc.borrow_mut();
                        let next = !t.input_enabled;
                        t.set_input_enabled(next);
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatTogglePause(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let mut f = f_rc.borrow_mut();
                        let next = !f.paused;
                        f.set_paused(next);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let mut t = t_rc.borrow_mut();
                        let next = !t.paused;
                        t.set_paused(next);
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatToggleThrough(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let mut f = f_rc.borrow_mut();
                        let next = !f.click_through;
                        f.set_click_through(next);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let mut t = t_rc.borrow_mut();
                        let next = !t.click_through;
                        t.set_click_through(next);
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatToggleShadow(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let next = !f_rc.borrow().shadow_enabled;
                        FloatWindow::set_shadow_enabled_rc(&f_rc, next);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let next = !t_rc.borrow().shadow_enabled;
                        TerminalWindow::set_shadow_enabled_rc(&t_rc, next);
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatToggleCursor(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let mut f = f_rc.borrow_mut();
                        let next = !f.show_cursor;
                        f.set_cursor_capture(next);
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatResetCrop(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        FloatWindow::reset_crop_rc(&f_rc);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        t_rc.borrow_mut().reset_crop();
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatLocate(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let (hwnd, topmost) = {
                            let mut f = f_rc.borrow_mut();
                            if !f.visible {
                                f.set_visible(true);
                            }
                            (f.hwnd, f.always_on_top)
                        };
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(if topmost { HWND_TOPMOST } else { HWND_TOP }),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            );
                        }
                        self.all_hidden = false;
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let (hwnd, topmost) = {
                            let mut t = t_rc.borrow_mut();
                            if !t.visible {
                                t.set_visible(true);
                            }
                            (t.hwnd, t.always_on_top)
                        };
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(if topmost { HWND_TOPMOST } else { HWND_TOP }),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            );
                        }
                        self.all_hidden = false;
                    }
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatToggleVisible(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        let mut f = f_rc.borrow_mut();
                        let next = !f.visible;
                        f.set_visible(next);
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        let mut t = t_rc.borrow_mut();
                        let next = !t.visible;
                        t.set_visible(next);
                    }
                    self.all_hidden = self.has_any_windows()
                        && self.floats.iter().all(|f| !f.borrow().visible)
                        && self.terminals.iter().all(|t| !t.borrow().visible);
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::FloatBookmark(id) => {
                    self.bookmark_by_id(id);
                    self.sync_dashboard_snapshot(Some("已添加到单浮窗收藏".to_string()));
                }
                UiCommand::FloatClose(id) => {
                    if let Some(f_rc) = self.find_float_by_id(id) {
                        f_rc.borrow().close();
                    } else if let Some(t_rc) = self.find_term_by_id(id) {
                        t_rc.borrow().close();
                    }
                }
                UiCommand::SaveWorkspace(custom_name) => {
                    let (default_name, items) = self.snapshot_current_workspace_items();
                    if items.is_empty() {
                        continue;
                    }
                    let ws_name = if custom_name.trim().is_empty() {
                        default_name
                    } else {
                        custom_name.trim().to_string()
                    };
                    let count = items.len();
                    self.store.upsert_workspace(SavedWorkspace {
                        name: ws_name.clone(),
                        saved_at: Some(current_local_timestamp()),
                        items,
                    });
                    if self.store.save_default().is_ok() {
                        self.sync_dashboard_snapshot(Some(format!(
                            "已保存工作区「{ws_name}」（共 {count} 个浮窗）"
                        )));
                    }
                }
                UiCommand::OpenWorkspace(idx) => {
                    self.open_workspace(idx);
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::DeleteWorkspace(idx) => {
                    if self.store.remove_workspace(idx) {
                        let _ = self.store.save_default();
                        self.sync_dashboard_snapshot(None);
                    }
                }
                UiCommand::OpenBookmark(idx) => {
                    self.open_bookmark(idx);
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::DeleteBookmark(idx) => {
                    if self.store.remove_bookmark(idx) {
                        let _ = self.store.save_default();
                        self.sync_dashboard_snapshot(None);
                    }
                }
                UiCommand::SetHotkeysSuspended(suspended) => {
                    self.hotkey_ok = self.hotkeys.set_suspended(suspended, &self.store.hotkeys);
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::UpdateHotkey { action, binding } => {
                    self.update_hotkey_binding(action, binding);
                }
                UiCommand::ResetHotkeys => {
                    self.reset_hotkeys_to_default();
                }
                UiCommand::SetKeepAliveMinimized(enabled) => {
                    self.store.keep_alive_minimized = enabled;
                    self.reconcile_source_parking();
                    let _ = self.store.save_default();
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::SetHideFromCapture(enabled) => {
                    self.store.hide_from_capture = enabled;
                    for f in &self.floats {
                        f.borrow().set_exclude_from_capture(enabled);
                    }
                    for t in &self.terminals {
                        t.borrow().set_exclude_from_capture(enabled);
                    }
                    let _ = self.store.save_default();
                    self.sync_dashboard_snapshot(None);
                }
                UiCommand::CheckForUpdates => {
                    self.trigger_update_check();
                }
                UiCommand::OpenExternalUrl(url) => {
                    self.open_external_url(&url);
                }
                UiCommand::CopyText(text) => {
                    let _ = copy_text_to_clipboard(self.host_hwnd, &text);
                    self.dashboard.update_snapshot(|s| {
                        s.hotkey_notice = Some(format!("已复制「{text}」，可粘贴到 Chrome 地址栏打开"));
                    });
                }
                UiCommand::OpenConfigDir => self.open_config_dir(),
                UiCommand::OpenChromeExtensionDir => self.open_chrome_extension_dir(),
                UiCommand::ExitApp => {
                    self.shutdown_all_floats_sync();
                    let host = self.host_hwnd;
                    unsafe {
                        let _ = DestroyWindow(host);
                    }
                    return;
                }
            }
        }
    }

    fn update_hotkey_binding(&mut self, action: HotkeyAction, binding: HotkeyBinding) {
        if !binding.is_valid() {
            self.hotkey_ok = self.hotkeys.set_suspended(false, &self.store.hotkeys);
            self.push_hotkey_notice("该按键组合不可用作全局快捷键（普通键需搭配 Ctrl / Alt / Shift）".to_string());
            return;
        }
        if let Some(other) = self.store.hotkeys.conflict_with(action, binding) {
            self.hotkey_ok = self.hotkeys.set_suspended(false, &self.store.hotkeys);
            self.push_hotkey_notice(format!(
                "快捷键 {} 与「{}」冲突，已保留原设置",
                binding.format_display(),
                other.title()
            ));
            return;
        }

        let prev = self.store.hotkeys;
        let mut candidate = prev;
        candidate.set(action, binding);
        let status = self.hotkeys.set_suspended(false, &candidate);

        if !status[action.index()] {
            // 已被其他程序占用，回退旧配置避免热键失效
            self.hotkey_ok = self.hotkeys.apply_config(&prev);
            self.push_hotkey_notice(format!(
                "快捷键 {} 已被其他程序占用，已保留原设置（{}）",
                binding.format_display(),
                prev.get(action).format_display()
            ));
            return;
        }

        self.store.hotkeys = candidate;
        self.hotkey_ok = status;
        let _ = self.store.save_default();
        self.tray.update_tip(&format!(
            "{} / {}",
            self.store.hotkeys.new_float.format_display(),
            self.store.hotkeys.smart_crop.format_display()
        ));
        self.push_hotkey_notice(format!(
            "已将「{}」更新为 {} 并立即生效",
            action.title(),
            binding.format_display()
        ));
    }

    fn reset_hotkeys_to_default(&mut self) {
        let defaults = HotkeyConfig::default();
        self.store.hotkeys = defaults;
        self.hotkey_ok = self.hotkeys.set_suspended(false, &self.store.hotkeys);
        let _ = self.store.save_default();
        self.tray.update_tip(&format!(
            "{} / {}",
            self.store.hotkeys.new_float.format_display(),
            self.store.hotkeys.smart_crop.format_display()
        ));
        let failed: Vec<&str> = HotkeyAction::ALL
            .into_iter()
            .filter(|a| !self.hotkey_ok[a.index()])
            .map(HotkeyAction::title)
            .collect();
        let notice = if failed.is_empty() {
            "已恢复默认全局快捷键（Ctrl+Alt+N / Ctrl+Alt+C / Ctrl+Alt+H / Ctrl+Alt+T）".to_string()
        } else {
            format!("已恢复默认配置，但以下热键被其他程序占用：{}", failed.join("、"))
        };
        self.push_hotkey_notice(notice);
    }

    fn push_hotkey_notice(&mut self, msg: String) {
        let hotkeys_cfg = self.store.hotkeys;
        let hotkey_ok = self.hotkey_ok;
        self.dashboard.update_snapshot(|s| {
            s.hotkeys = hotkeys_cfg;
            s.hotkey_ok = hotkey_ok;
            s.hotkey_notice = Some(msg);
        });
    }

    fn on_float_destroyed(&mut self, id: usize) {
        self.floats.retain(|f| f.borrow().id != id);
        self.saved_through_ids.retain(|&saved| saved != id);
        if !self.has_any_windows() {
            self.all_hidden = false;
        }
        self.reconcile_source_parking();
        self.sync_dashboard_snapshot(None);
    }

    /// 让透明停放的源窗口集合与「开启了保活、正在显示且未暂停的窗口浮窗」一致。
    fn reconcile_source_parking(&self) {
        if let Some(targets) = self.keep_alive_targets() {
            source_park::reconcile(&targets);
        }
    }

    /// 当前需要保活的源窗口；有浮窗正被借用（处于自身消息处理中）时返回 `None` 跳过本轮，
    /// 否则会把它的源窗口误判为不再需要而重新最小化。
    fn keep_alive_targets(&self) -> Option<Vec<KeepAliveTarget>> {
        let mut targets = Vec::new();
        if self.store.keep_alive_minimized {
            for f in &self.floats {
                targets.extend(f.try_borrow().ok()?.keep_alive_target());
            }
        }
        Some(targets)
    }

    fn on_term_destroyed(&mut self, id: usize) {
        self.terminals.retain(|t| t.borrow().id != id);
        self.saved_through_ids.retain(|&saved| saved != id);
        if !self.has_any_windows() {
            self.all_hidden = false;
        }
        self.sync_dashboard_snapshot(None);
    }

    fn toggle_all_visibility(&mut self) {
        if !self.has_any_windows() {
            return;
        }
        self.all_hidden = !self.all_hidden;
        let show = !self.all_hidden;
        for f in &self.floats {
            f.borrow_mut().set_visible(show);
        }
        for t in &self.terminals {
            t.borrow_mut().set_visible(show);
        }
    }

    fn toggle_escape_click_through(&mut self) {
        let mut active_through: Vec<usize> = self
            .floats
            .iter()
            .filter_map(|f| {
                let b = f.borrow();
                b.click_through.then_some(b.id)
            })
            .collect();
        active_through.extend(self.terminals.iter().filter_map(|t| {
            let b = t.borrow();
            b.click_through.then_some(b.id)
        }));

        if !active_through.is_empty() {
            self.saved_through_ids = active_through;
            for f in &self.floats {
                let mut b = f.borrow_mut();
                if b.click_through {
                    b.set_click_through(false);
                }
            }
            for t in &self.terminals {
                let mut b = t.borrow_mut();
                if b.click_through {
                    b.set_click_through(false);
                }
            }
        } else if !self.saved_through_ids.is_empty() {
            let restore = self.saved_through_ids.clone();
            for f in &self.floats {
                let mut b = f.borrow_mut();
                if restore.contains(&b.id) {
                    b.set_click_through(true);
                }
            }
            for t in &self.terminals {
                let mut b = t.borrow_mut();
                if restore.contains(&b.id) {
                    b.set_click_through(true);
                }
            }
        }
    }

    fn close_all_floats(&self) {
        for f in &self.floats {
            f.borrow().stop_chrome_now();
            f.borrow().close();
        }
        for t in &self.terminals {
            t.borrow().close();
        }
    }

    /// 退出应用前的同步清理：先立即通知 Chrome 扩展停止全部网页捕获并同步销毁窗口，防止退出竞态遗留后台录制。
    fn shutdown_all_floats_sync(&mut self) {
        let floats: Vec<_> = self.floats.drain(..).collect();
        for f in floats {
            let hwnd = {
                let b = f.borrow();
                b.stop_chrome_now();
                b.hwnd
            };
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        let terms: Vec<_> = self.terminals.drain(..).collect();
        for t in terms {
            let hwnd = t.borrow().hwnd;
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn find_float_by_id(&self, id: usize) -> Option<Rc<RefCell<FloatWindow>>> {
        self.floats.iter().find(|f| f.borrow().id == id).cloned()
    }

    fn find_term_by_id(&self, id: usize) -> Option<Rc<RefCell<TerminalWindow>>> {
        self.terminals.iter().find(|t| t.borrow().id == id).cloned()
    }

    fn handle_tray_menu(app_rc: &Rc<RefCell<Self>>) {
        let (
            host_hwnd,
            entries,
            store_snapshot,
            all_hidden,
            has_through,
            chrome_connected,
            chrome_port,
        ) = {
            let app = app_rc.borrow();
            let mut entries: Vec<FloatMenuEntry> = app
                .floats
                .iter()
                .map(|f| {
                    let b = f.borrow();
                    FloatMenuEntry {
                        id: b.id,
                        title: b.title.clone(),
                        interact_enabled: b.interact_enabled,
                        paused: b.paused,
                        click_through: b.click_through,
                        shadow_enabled: b.shadow_enabled,
                        is_cropped: !b.crop_uv.is_full(),
                        follow_app: b.follow_app,
                        is_terminal: false,
                        is_chrome_tab: b.is_chrome_tab(),
                    }
                })
                .collect();
            entries.extend(app.terminals.iter().map(|t| {
                let b = t.borrow();
                FloatMenuEntry {
                    id: b.id,
                    title: b.title.clone(),
                    interact_enabled: b.input_enabled,
                    paused: b.paused,
                    click_through: b.click_through,
                    shadow_enabled: b.shadow_enabled,
                    is_cropped: b.crop.is_some(),
                    follow_app: false,
                    is_terminal: true,
                    is_chrome_tab: false,
                }
            }));
            entries.sort_by_key(|e| e.id);
            let has_through = entries.iter().any(|e| e.click_through);
            (
                app.host_hwnd,
                entries,
                app.store.clone(),
                app.all_hidden,
                has_through,
                app.chrome_bridge.is_connected(),
                app.chrome_bridge.port(),
            )
        };

        let app_groups = enumerate_app_groups(true);
        let term_sessions = discover_terminal_sessions();

        // 模态菜单消息循环期间不持有任何 RefCell 借用，避免重入消息冲突
        let action = TrayIcon::show_menu_for_hwnd(
            host_hwnd,
            &entries,
            &app_groups,
            &term_sessions,
            &store_snapshot,
            all_hidden,
            has_through,
            chrome_connected,
            chrome_port,
        );

        match action {
            TrayMenuAction::None => {}
            TrayMenuAction::OpenDashboard => {
                let mut app = app_rc.borrow_mut();
                app.sync_dashboard_snapshot(None);
                app.dashboard.show_and_focus_gui();
            }
            TrayMenuAction::OpenPicker => app_rc.borrow_mut().open_picker(),
            TrayMenuAction::CreateForTerminal(sess) => {
                let _ = app_rc.borrow_mut().create_for_terminal(sess);
            }
            TrayMenuAction::CreateForApp(grp) => app_rc.borrow_mut().create_for_app_group(grp),
            TrayMenuAction::CreateForWindow(win) => app_rc.borrow_mut().create_for_window(win),
            TrayMenuAction::SaveCurrentWorkspace => {
                let (gfx, default_name, items) = {
                    let app = app_rc.borrow();
                    let (name, items) = app.snapshot_current_workspace_items();
                    (Rc::clone(&app.gfx), name, items)
                };
                if items.is_empty() {
                    return;
                }
                let subtitle = format!(
                    "将保存当前 {} 个浮窗的位置与裁剪区，下次按原名一键定位打开",
                    items.len()
                );
                // 弹窗期间不持有 RefCell 借用
                if let Some(ws_name) = prompt_text(
                    &gfx,
                    "保存 Workspace 工作区",
                    "为当前工作区命名",
                    &subtitle,
                    &default_name,
                ) {
                    let count = items.len();
                    let mut app = app_rc.borrow_mut();
                    app.store.upsert_workspace(SavedWorkspace {
                        name: ws_name.clone(),
                        saved_at: Some(current_local_timestamp()),
                        items,
                    });
                    if app.store.save_default().is_ok() {
                        app.tray.show_balloon(
                            "Workspace 已保存",
                            &format!("工作区「{ws_name}」（共 {count} 个浮窗）已保存。"),
                        );
                    }
                }
            }
            TrayMenuAction::OpenWorkspace(idx) => app_rc.borrow_mut().open_workspace(idx),
            TrayMenuAction::OpenBookmark(idx) => app_rc.borrow_mut().open_bookmark(idx),
            TrayMenuAction::DeleteWorkspace(idx) => {
                let mut app = app_rc.borrow_mut();
                if app.store.remove_workspace(idx) {
                    let _ = app.store.save_default();
                }
            }
            TrayMenuAction::DeleteBookmark(idx) => {
                let mut app = app_rc.borrow_mut();
                if app.store.remove_bookmark(idx) {
                    let _ = app.store.save_default();
                }
            }
            TrayMenuAction::OpenConfigDir => app_rc.borrow().open_config_dir(),
            TrayMenuAction::OpenChromeExtensionDir => {
                app_rc.borrow().open_chrome_extension_dir();
            }
            TrayMenuAction::ToggleAllVisibility => app_rc.borrow_mut().toggle_all_visibility(),
            TrayMenuAction::EscapeClickThrough => {
                app_rc.borrow_mut().toggle_escape_click_through()
            }
            TrayMenuAction::CloseAll => app_rc.borrow().close_all_floats(),
            TrayMenuAction::Exit => {
                app_rc.borrow_mut().shutdown_all_floats_sync();
                let host = app_rc.borrow().host_hwnd;
                unsafe {
                    let _ = DestroyWindow(host);
                }
            }
            TrayMenuAction::FloatToggleInteract(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    let mut f = f_rc.borrow_mut();
                    let next = !f.interact_enabled;
                    f.set_interact_enabled(next);
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    let mut t = t_rc.borrow_mut();
                    let next = !t.input_enabled;
                    t.set_input_enabled(next);
                }
            }
            TrayMenuAction::FloatTogglePause(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    let mut f = f_rc.borrow_mut();
                    let next = !f.paused;
                    f.set_paused(next);
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    let mut t = t_rc.borrow_mut();
                    let next = !t.paused;
                    t.set_paused(next);
                }
            }
            TrayMenuAction::FloatToggleThrough(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    let mut f = f_rc.borrow_mut();
                    let next = !f.click_through;
                    f.set_click_through(next);
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    let mut t = t_rc.borrow_mut();
                    let next = !t.click_through;
                    t.set_click_through(next);
                }
            }
            TrayMenuAction::FloatToggleShadow(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    let next = !f_rc.borrow().shadow_enabled;
                    FloatWindow::set_shadow_enabled_rc(&f_rc, next);
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    let next = !t_rc.borrow().shadow_enabled;
                    TerminalWindow::set_shadow_enabled_rc(&t_rc, next);
                }
            }
            TrayMenuAction::FloatResetCrop(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    FloatWindow::reset_crop_rc(&f_rc);
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    t_rc.borrow_mut().reset_crop();
                }
            }
            TrayMenuAction::FloatBookmark(id) => {
                app_rc.borrow_mut().bookmark_by_id(id);
            }
            TrayMenuAction::FloatClose(id) => {
                if let Some(f_rc) = app_rc.borrow().find_float_by_id(id) {
                    f_rc.borrow().close();
                } else if let Some(t_rc) = app_rc.borrow().find_term_by_id(id) {
                    t_rc.borrow().close();
                }
            }
        }
        if let Ok(mut app) = app_rc.try_borrow_mut() {
            app.sync_dashboard_snapshot(None);
        }
    }
}

fn clean_display_name_for_default(raw: &str) -> String {
    let trimmed = raw.trim();
    let cleaned: String = trimmed
        .chars()
        .skip_while(|&ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '✳' | '✴'
                        | '✶'
                        | '✷'
                        | '✸'
                        | '✹'
                        | '✺'
                        | '◐'
                        | '◑'
                        | '◒'
                        | '◓'
                        | '◔'
                        | '◕'
                        | '●'
                        | '○'
                        | '•'
                        | '·'
                        | '*'
                )
                || ('\u{2800}'..='\u{28FF}').contains(&ch)
        })
        .collect();
    let s = cleaned.trim();
    if s.is_empty() {
        trimmed.to_string()
    } else {
        s.to_string()
    }
}

fn restore_if_minimized(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
}

fn borrow_app_rc(hwnd: HWND) -> Option<Rc<RefCell<App>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<App>;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

unsafe extern "system" fn smoke_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DESTROY {
        unsafe {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }

    let Some(app_rc) = borrow_app_rc(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_TIMER => {
            if wparam.0 == TIMER_DASHBOARD_SYNC {
                // 兜底轮询：暂停/隐藏/取消暂停、按程序跟随切窗等变化都在这里收敛；
                // 跨进程改窗口放在释放 App 借用之后，避免期间重入的消息撞上借用
                let targets = match app_rc.try_borrow_mut() {
                    Ok(mut app) => {
                        app.sync_dashboard_if_visible_and_changed();
                        app.keep_alive_targets()
                    }
                    Err(_) => None,
                };
                if let Some(targets) = targets {
                    source_park::reconcile(&targets);
                }
            } else if wparam.0 == TIMER_SOURCE_PARK {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SOURCE_PARK);
                }
                let targets = app_rc.try_borrow().ok().and_then(|app| app.keep_alive_targets());
                if let Some(targets) = targets {
                    source_park::reconcile(&targets);
                }
            } else if wparam.0 == TIMER_CHROME_SHORTCUT {
                if let Ok(mut app) = app_rc.try_borrow_mut() {
                    app.poll_pending_chrome_shortcut();
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_NEW_FLOAT => app_rc.borrow_mut().open_picker(),
                HOTKEY_SMART_CROP => App::handle_smart_crop(&app_rc),
                HOTKEY_TOGGLE_ALL => {
                    let mut app = app_rc.borrow_mut();
                    app.toggle_all_visibility();
                    app.sync_dashboard_snapshot(None);
                }
                HOTKEY_ESCAPE_THROUGH => {
                    let mut app = app_rc.borrow_mut();
                    app.toggle_escape_click_through();
                    app.sync_dashboard_snapshot(None);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let mouse_msg = (lparam.0 & 0xFFFF) as u32;
            match mouse_msg {
                WM_LBUTTONUP => {
                    let mut app = app_rc.borrow_mut();
                    app.sync_dashboard_snapshot(None);
                    app.dashboard.toggle_gui_visibility();
                }
                WM_RBUTTONUP => {
                    App::handle_tray_menu(&app_rc);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_DASHBOARD_CMD => {
            app_rc.borrow_mut().handle_dashboard_commands();
            LRESULT(0)
        }
        WM_APP_ACTIVATE_EXISTING => {
            if wparam.0 != 0 {
                app_rc.borrow_mut().open_picker();
            } else {
                app_rc.borrow().dashboard.show_and_focus_gui();
            }
            LRESULT(0)
        }
        WM_APP_PICK_DONE => {
            let pick = if lparam.0 != 0 {
                let boxed = unsafe { Box::from_raw(lparam.0 as *mut PickResult) };
                Some(*boxed)
            } else {
                None
            };
            let mut app = app_rc.borrow_mut();
            app.on_pick_done(pick);
            app.sync_dashboard_snapshot(None);
            LRESULT(0)
        }
        WM_APP_FLOAT_DESTROYED => {
            app_rc.borrow_mut().on_float_destroyed(wparam.0);
            LRESULT(0)
        }
        WM_APP_TERM_DESTROYED => {
            app_rc.borrow_mut().on_term_destroyed(wparam.0);
            LRESULT(0)
        }
        WM_APP_BOOKMARK_REQUEST => {
            let mut app = app_rc.borrow_mut();
            app.bookmark_by_id(wparam.0);
            app.sync_dashboard_snapshot(None);
            LRESULT(0)
        }
        WM_APP_CHROME_EVENT => {
            app_rc.borrow_mut().on_chrome_events();
            LRESULT(0)
        }
        WM_APP_SOURCE_PARK_EVENT => {
            match wparam.0 {
                PARK_EVENT_FOREGROUND => {
                    source_park::handle_foreground_event(HWND(lparam.0 as *mut _));
                }
                PARK_EVENT_MINIMIZED => unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_SOURCE_PARK, SOURCE_PARK_DELAY_MS, None);
                },
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ============================================================================
// 聚焦程序智能裁剪路由（纯逻辑，支持独立单元测试）与多同名终端快速选择菜单
// ============================================================================

const DEFAULT_CHROME_PICK_SHORTCUT: &str = "Alt+Shift+P";

#[derive(Debug, Clone)]
enum SmartCropPlan {
    Terminal {
        session: TerminalSessionInfo,
        anchor_rect: RectI,
    },
    TerminalDisambiguate {
        candidates: Vec<TerminalSessionInfo>,
        anchor_rect: RectI,
        fallback_window: WindowInfo,
    },
    ChromeReselect {
        tab_id: u32,
    },
    ChromeTriggerShortcut {
        target_hwnd: HWND,
        binding: HotkeyBinding,
    },
    FocusedWindow(WindowInfo),
    FallbackFullPicker,
}

enum TerminalPickChoice {
    Session(TerminalSessionInfo),
    FallbackWindowCrop,
    Cancel,
}

fn is_likely_terminal_window(fg: &FocusedWindowInfo) -> bool {
    matches!(
        fg.class_name.as_str(),
        "CASCADIA_HOSTING_WINDOW_CLASS" | "ConsoleWindowClass"
    ) || matches!(
        fg.window.app_key.as_str(),
        "windowsterminal" | "conhost" | "openconsole" | "powershell" | "pwsh" | "cmd"
    )
}

fn is_chromium_extension_browser(app_key: &str) -> bool {
    let key = app_key.trim().to_ascii_lowercase();
    let stem = key.strip_suffix(".exe").unwrap_or(&key);
    matches!(
        stem,
        "chrome"
            | "msedge"
            | "brave"
            | "chromium"
            | "vivaldi"
            | "opera"
            | "arc"
            | "360chrome"
            | "360chromex"
            | "centbrowser"
            | "thorium"
    )
}

fn is_restricted_chrome_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "chrome://",
        "edge://",
        "chrome-extension://",
        "edge-extension://",
        "about:",
        "devtools://",
        "view-source:",
        "https://chrome.google.com/webstore",
        "https://chromewebstore.google.com",
        "https://microsoftedge.microsoft.com/addons",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn clean_browser_title(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !matches!(c, '\u{200B}' | '\u{FEFF}'))
        .collect();
    let mut s = cleaned.trim().to_lowercase();
    for suffix in [
        " - google chrome",
        " - microsoft edge",
        " - brave",
        " - chromium",
        " - vivaldi",
        " - opera",
        " - arc",
        " - thorium",
    ] {
        if let Some(pos) = s.rfind(suffix) {
            s.truncate(pos);
            s = s.trim_end().to_string();
            break;
        }
    }
    s
}

fn browser_window_matches_tab_title(fg_title: &str, tab_title: &str) -> bool {
    let fg = clean_browser_title(fg_title);
    let tab = clean_browser_title(tab_title);
    if fg.is_empty() || tab.is_empty() {
        return false;
    }
    if fg == tab || fg.starts_with(&tab) {
        return true;
    }
    if tab.chars().count() >= 3 && fg.contains(&tab) {
        return true;
    }
    fg.chars().count() >= 8 && tab.starts_with(&fg)
}

fn terminal_focus_title_score(fg_title: &str, sess_title: &str) -> i32 {
    let raw_fg = fg_title.trim();
    let raw_sess = sess_title.trim();
    if !raw_fg.is_empty() && raw_fg.eq_ignore_ascii_case(raw_sess) {
        return 200;
    }
    let a = normalize_title_for_match(raw_fg);
    let b = normalize_title_for_match(raw_sess);
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a == b {
        return 160;
    }
    if a.contains(&b) || b.contains(&a) {
        return 100;
    }
    let tokens: Vec<&str> = a
        .split(|c: char| !c.is_alphanumeric() && (c as u32) < 0x4E00)
        .filter(|t| t.chars().count() >= 2)
        .collect();
    if tokens.is_empty() {
        return 0;
    }
    let matched = tokens.iter().filter(|&&t| b.contains(t)).count();
    if matched == 0 {
        return 0;
    }
    ((matched as f32 / tokens.len() as f32) * 60.0).round() as i32
}

/// 根据当前前台聚焦窗口与系统状态，决策最适配的裁剪方案。
fn resolve_smart_crop_plan(
    focused: Option<&FocusedWindowInfo>,
    sessions: &[TerminalSessionInfo],
    chrome_connected: bool,
    chrome_tabs: &[ChromeTabInfo],
    local_capturing_tabs: &HashSet<u32>,
    chrome_pick_shortcut: Option<&str>,
) -> SmartCropPlan {
    let Some(fg) = focused else {
        return SmartCropPlan::FallbackFullPicker;
    };

    // 1. 终端窗口：优先精准匹配独立控制台 HWND 或 Windows Terminal 同进程/同标题会话
    let fg_hwnd_raw = fg.window.hwnd.0 as isize;
    if let Some(exact_console) = sessions
        .iter()
        .find(|s| s.kind == TerminalKind::StandaloneConsole && s.console_hwnd_raw == fg_hwnd_raw)
    {
        return SmartCropPlan::Terminal {
            session: exact_console.clone(),
            anchor_rect: fg.window.rect,
        };
    }

    let is_wt = fg.class_name == "CASCADIA_HOSTING_WINDOW_CLASS"
        || fg.window.app_key == "windowsterminal";
    if is_wt {
        let same_host: Vec<&TerminalSessionInfo> = sessions
            .iter()
            .filter(|s| s.kind == TerminalKind::WindowsTerminal && s.host_pid == fg.window.pid)
            .collect();
        let pool: Vec<&TerminalSessionInfo> = if !same_host.is_empty() {
            same_host
        } else {
            sessions
                .iter()
                .filter(|s| s.kind == TerminalKind::WindowsTerminal)
                .collect()
        };

        if pool.len() == 1 {
            return SmartCropPlan::Terminal {
                session: pool[0].clone(),
                anchor_rect: fg.window.rect,
            };
        }
        if pool.len() > 1 {
            let scored: Vec<(&TerminalSessionInfo, i32)> = pool
                .iter()
                .map(|&s| (s, terminal_focus_title_score(&fg.window.title, &s.title)))
                .collect();
            let max_score = scored.iter().map(|(_, sc)| *sc).max().unwrap_or(0);
            let tied: Vec<TerminalSessionInfo> = scored
                .iter()
                .filter(|(_, sc)| *sc == max_score)
                .map(|(s, _)| (*s).clone())
                .collect();

            if max_score > 0 && tied.len() == 1 {
                return SmartCropPlan::Terminal {
                    session: tied.into_iter().next().unwrap(),
                    anchor_rect: fg.window.rect,
                };
            }
            let candidates = if max_score > 0 {
                tied
            } else {
                pool.into_iter().cloned().collect()
            };
            return SmartCropPlan::TerminalDisambiguate {
                candidates,
                anchor_rect: fg.window.rect,
                fallback_window: fg.window.clone(),
            };
        }
    } else if fg.class_name == "ConsoleWindowClass" {
        if let Some(by_pid) = sessions
            .iter()
            .find(|s| s.kind == TerminalKind::StandaloneConsole && s.shell_pid == fg.window.pid)
        {
            return SmartCropPlan::Terminal {
                session: by_pid.clone(),
                anchor_rect: fg.window.rect,
            };
        }
    }

    // 2. Chromium 浏览器（已连接扩展且窗口匹配扩展活跃普通网页）
    if chrome_connected && is_chromium_extension_browser(&fg.window.app_key) {
        let matched_tab = chrome_tabs
            .iter()
            .filter(|t| t.active)
            .find(|t| browser_window_matches_tab_title(&fg.window.title, &t.title));

        if let Some(tab) = matched_tab {
            if !is_restricted_chrome_url(&tab.url) {
                if tab.capturing || local_capturing_tabs.contains(&tab.tab_id) {
                    return SmartCropPlan::ChromeReselect { tab_id: tab.tab_id };
                }
                let shortcut_raw = match chrome_pick_shortcut {
                    Some(s) => s.trim(),
                    None => DEFAULT_CHROME_PICK_SHORTCUT,
                };
                if !shortcut_raw.is_empty() {
                    if let Some(binding) = HotkeyBinding::parse(shortcut_raw) {
                        return SmartCropPlan::ChromeTriggerShortcut {
                            target_hwnd: fg.window.hwnd,
                            binding,
                        };
                    }
                }
            }
        }
    }

    // 3. 其余任意桌面程序（以及受限网页/未连扩展浏览器/未探测到会话的终端）：锁定当前聚焦窗口 WGC 局部裁剪
    SmartCropPlan::FocusedWindow(fg.window.clone())
}

fn truncate_menu_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn to_wide_menu(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 当同一 Windows Terminal 窗口存在多个同名标签页无法按标题唯一区分时，在鼠标处弹出带末行预览的紧凑选择菜单。
fn show_terminal_disambiguate_menu(
    host_hwnd: HWND,
    candidates: &[TerminalSessionInfo],
) -> TerminalPickChoice {
    const CMD_SESSION_BASE: u32 = 51000;
    const CMD_FALLBACK_WGC: u32 = 51999;

    if candidates.is_empty() {
        return TerminalPickChoice::Cancel;
    }

    let previews: Vec<String> = candidates
        .iter()
        .take(24)
        .map(|s| {
            sample_terminal_tail_lines(s.shell_pid, 1)
                .into_iter()
                .next()
                .unwrap_or_default()
        })
        .collect();

    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return TerminalPickChoice::Cancel;
        };

        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            0,
            w!("当前窗口有多个同名终端，请选择要裁剪的会话："),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        for (idx, sess) in candidates.iter().take(24).enumerate() {
            let tail = previews.get(idx).map(String::as_str).unwrap_or("").trim();
            let label = if tail.is_empty() {
                format!(
                    "[WT] {}  ({} · PID {})",
                    truncate_menu_chars(&sess.title, 26),
                    sess.shell_name,
                    sess.shell_pid
                )
            } else {
                format!(
                    "[WT] {} ({} · PID {}) — {}",
                    truncate_menu_chars(&sess.title, 20),
                    sess.shell_name,
                    sess.shell_pid,
                    truncate_menu_chars(tail, 32)
                )
            };
            let wide = to_wide_menu(&label);
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                (CMD_SESSION_BASE + idx as u32) as usize,
                PCWSTR(wide.as_ptr()),
            );
        }

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_FALLBACK_WGC as usize,
            w!("改为直接框选当前窗口画面 (WGC)"),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(host_hwnd);
        let selected = TrackPopupMenuEx(
            menu,
            (TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
            pt.x,
            pt.y,
            host_hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        selected.0 as u32
    };

    if cmd == CMD_FALLBACK_WGC {
        TerminalPickChoice::FallbackWindowCrop
    } else if cmd >= CMD_SESSION_BASE {
        let idx = (cmd - CMD_SESSION_BASE) as usize;
        candidates
            .get(idx)
            .cloned()
            .map(TerminalPickChoice::Session)
            .unwrap_or(TerminalPickChoice::Cancel)
    } else {
        TerminalPickChoice::Cancel
    }
}

/// 根据已保存工作区中各浮窗的真实屏幕坐标计算缩略布局矩形（0..1 归一化）与元信息描述。
fn build_workspace_preview(ws: &SavedWorkspace) -> (String, Vec<WorkspacePreviewBox>) {
    let count = ws.items.len();
    if count == 0 {
        return ("0 个浮窗".to_string(), Vec::new());
    }

    let mut mon_rects: Vec<(isize, RectI, bool)> = Vec::new();
    for item in &ws.items {
        let cx = (item.content_rect.left + item.content_rect.right) / 2;
        let cy = (item.content_rect.top + item.content_rect.bottom) / 2;
        let hmon = unsafe { MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST) };
        let key = hmon.0 as isize;
        if mon_rects.iter().any(|(k, _, _)| *k == key) {
            continue;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            let r = info.rcMonitor;
            let is_primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
            mon_rects.push((key, RectI::new(r.left, r.top, r.right, r.bottom), is_primary));
        }
    }

    let screen_label = match mon_rects.len() {
        0 => "主屏",
        1 => {
            if mon_rects[0].2 {
                "主屏"
            } else {
                "副屏"
            }
        }
        _ => "多屏",
    };

    let (mut min_x, mut min_y, mut max_x, mut max_y) = if !mon_rects.is_empty() {
        let mut l = i32::MAX;
        let mut t = i32::MAX;
        let mut r = i32::MIN;
        let mut b = i32::MIN;
        for (_, mr, _) in &mon_rects {
            l = l.min(mr.left);
            t = t.min(mr.top);
            r = r.max(mr.right);
            b = b.max(mr.bottom);
        }
        (l, t, r, b)
    } else {
        (0, 0, 1920, 1080)
    };

    for item in &ws.items {
        min_x = min_x.min(item.content_rect.left);
        min_y = min_y.min(item.content_rect.top);
        max_x = max_x.max(item.content_rect.right);
        max_y = max_y.max(item.content_rect.bottom);
    }

    let span_w = (max_x - min_x).max(1) as f32;
    let span_h = (max_y - min_y).max(1) as f32;

    let boxes = ws
        .items
        .iter()
        .map(|item| {
            let kind = match item.source {
                SavedSource::Terminal { .. } => ActiveFloatKind::Terminal,
                SavedSource::Window { .. } => ActiveFloatKind::Window,
                SavedSource::Monitor { .. } => ActiveFloatKind::Monitor,
            };
            let raw_x = ((item.content_rect.left - min_x) as f32 / span_w).clamp(0.02, 0.90);
            let raw_y = ((item.content_rect.top - min_y) as f32 / span_h).clamp(0.04, 0.86);
            let raw_w = (item.content_rect.width().max(1) as f32 / span_w).clamp(0.10, 0.96 - raw_x);
            let raw_h =
                (item.content_rect.height().max(1) as f32 / span_h).clamp(0.14, 0.94 - raw_y);
            WorkspacePreviewBox {
                x: raw_x,
                y: raw_y,
                w: raw_w,
                h: raw_h,
                kind,
            }
        })
        .collect();

    let mut meta = format!("{count} 个浮窗 · {screen_label}");
    if let Some(ts) = ws.saved_at.as_deref().filter(|s| !s.trim().is_empty()) {
        meta.push_str(" · ");
        meta.push_str(&format_saved_at_relative(ts));
    }
    (meta, boxes)
}

#[cfg(test)]
mod smart_crop_tests {
    use super::*;

    fn fake_focused(
        hwnd_id: usize,
        pid: u32,
        app_name: &str,
        title: &str,
        class_name: &str,
    ) -> FocusedWindowInfo {
        FocusedWindowInfo {
            window: WindowInfo {
                hwnd: HWND(hwnd_id as *mut _),
                pid,
                app_name: app_name.to_string(),
                app_key: app_name.to_lowercase(),
                title: title.to_string(),
                rect: RectI::new(100, 100, 1100, 800),
                minimized: false,
            },
            class_name: class_name.to_string(),
        }
    }

    fn fake_term(
        shell_pid: u32,
        host_pid: u32,
        console_hwnd_raw: isize,
        kind: TerminalKind,
        title: &str,
    ) -> TerminalSessionInfo {
        TerminalSessionInfo {
            shell_pid,
            host_pid,
            console_hwnd_raw,
            shell_name: "pwsh".to_string(),
            title: title.to_string(),
            cols: 120,
            rows: 36,
            kind,
        }
    }

    #[test]
    fn routes_standalone_console_by_exact_hwnd() {
        let fg = fake_focused(0x4001, 2001, "conhost", "Windows PowerShell", "ConsoleWindowClass");
        let sessions = vec![
            fake_term(3001, 3001, 0x3001, TerminalKind::StandaloneConsole, "Windows PowerShell"),
            fake_term(3002, 3002, 0x4001, TerminalKind::StandaloneConsole, "Windows PowerShell"),
        ];
        let plan = resolve_smart_crop_plan(Some(&fg), &sessions, false, &[], &HashSet::new(), None);
        match plan {
            SmartCropPlan::Terminal { session, .. } => assert_eq!(session.shell_pid, 3002),
            other => panic!("expected Terminal, got {other:?}"),
        }
    }

    #[test]
    fn routes_windows_terminal_by_host_pid_and_normalized_title() {
        let fg = fake_focused(
            0x5001,
            8800,
            "WindowsTerminal",
            "◐ PinCrop — cargo test",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        let sessions = vec![
            // 另一个 WT 实例中的同名标签页，应被 host_pid 隔离掉
            fake_term(1001, 9900, 0, TerminalKind::WindowsTerminal, "✳ PinCrop — cargo test"),
            // 当前 WT 实例中的其他标签页
            fake_term(1002, 8800, 0, TerminalKind::WindowsTerminal, "Windows PowerShell"),
            // 当前 WT 实例中匹配标题（动态 spinner 前缀不同）
            fake_term(1003, 8800, 0, TerminalKind::WindowsTerminal, "✳ PinCrop — cargo test"),
        ];
        let plan = resolve_smart_crop_plan(Some(&fg), &sessions, false, &[], &HashSet::new(), None);
        match plan {
            SmartCropPlan::Terminal { session, .. } => assert_eq!(session.shell_pid, 1003),
            other => panic!("expected Terminal 1003, got {other:?}"),
        }
    }

    #[test]
    fn disambiguates_duplicate_titled_windows_terminal_tabs() {
        let fg = fake_focused(
            0x5002,
            8800,
            "WindowsTerminal",
            "Windows PowerShell",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        );
        let sessions = vec![
            fake_term(2001, 8800, 0, TerminalKind::WindowsTerminal, "Windows PowerShell"),
            fake_term(2002, 8800, 0, TerminalKind::WindowsTerminal, "Windows PowerShell"),
            fake_term(2003, 8800, 0, TerminalKind::WindowsTerminal, "Ubuntu"),
        ];
        let plan = resolve_smart_crop_plan(Some(&fg), &sessions, false, &[], &HashSet::new(), None);
        match plan {
            SmartCropPlan::TerminalDisambiguate { candidates, .. } => {
                let pids: Vec<u32> = candidates.iter().map(|s| s.shell_pid).collect();
                assert_eq!(pids, vec![2001, 2002]);
            }
            other => panic!("expected TerminalDisambiguate, got {other:?}"),
        }
    }

    #[test]
    fn routes_chrome_active_tabs_and_respects_custom_shortcut_and_restrictions() {
        let fg_chrome = fake_focused(
            0x6001,
            4000,
            "chrome",
            "Claude AI 对话 - Google Chrome",
            "Chrome_WidgetWin_1",
        );
        let tabs = vec![ChromeTabInfo {
            tab_id: 77,
            title: "Claude AI 对话".to_string(),
            url: "https://claude.ai/chat/123".to_string(),
            active: true,
            capturing: false,
            last_accessed: 1000,
        }];

        // 1. 未捕获普通页 + 默认快捷键（旧版扩展未上报）-> Alt+Shift+P
        let plan1 = resolve_smart_crop_plan(Some(&fg_chrome), &[], true, &tabs, &HashSet::new(), None);
        match plan1 {
            SmartCropPlan::ChromeTriggerShortcut {
                target_hwnd,
                binding,
            } => {
                assert_eq!(target_hwnd, fg_chrome.window.hwnd);
                assert_eq!(binding, HotkeyBinding::parse("Alt+Shift+P").unwrap());
            }
            other => panic!("expected ChromeTriggerShortcut default, got {other:?}"),
        }

        // 2. 未捕获普通页 + 自定义扩展快捷键 -> 转发自定义快捷键
        let plan2 = resolve_smart_crop_plan(
            Some(&fg_chrome),
            &[],
            true,
            &tabs,
            &HashSet::new(),
            Some("Ctrl+Shift+U"),
        );
        match plan2 {
            SmartCropPlan::ChromeTriggerShortcut { binding, .. } => {
                assert_eq!(binding, HotkeyBinding::parse("Ctrl+Shift+U").unwrap());
            }
            other => panic!("expected custom ChromeTriggerShortcut, got {other:?}"),
        }

        // 3. 用户在 Chrome 清空了快捷键 -> 平滑降级为锁定窗口 WGC 裁剪
        let plan3 = resolve_smart_crop_plan(
            Some(&fg_chrome),
            &[],
            true,
            &tabs,
            &HashSet::new(),
            Some(""),
        );
        assert!(matches!(plan3, SmartCropPlan::FocusedWindow(_)));

        // 4. 该页已在投送中 -> 直接 WS 重选
        let mut local_cap = HashSet::new();
        local_cap.insert(77);
        let plan4 = resolve_smart_crop_plan(Some(&fg_chrome), &[], true, &tabs, &local_cap, None);
        assert!(matches!(plan4, SmartCropPlan::ChromeReselect { tab_id: 77 }));

        // 5. 受限页面（chrome://settings）-> 自动降级 WGC 窗口裁剪
        let restricted_fg = fake_focused(
            0x6002,
            4000,
            "chrome",
            "设置 - Google Chrome",
            "Chrome_WidgetWin_1",
        );
        let restricted_tabs = vec![ChromeTabInfo {
            tab_id: 88,
            title: "设置".to_string(),
            url: "chrome://settings".to_string(),
            active: true,
            capturing: false,
            last_accessed: 2000,
        }];
        let plan5 = resolve_smart_crop_plan(
            Some(&restricted_fg),
            &[],
            true,
            &restricted_tabs,
            &HashSet::new(),
            None,
        );
        assert!(matches!(plan5, SmartCropPlan::FocusedWindow(_)));

        // 6. 跨浏览器隔离：扩展连在 Chrome，当前聚焦在未连扩展的 Edge -> 降级 WGC 窗口裁剪
        let fg_edge_other = fake_focused(
            0x6003,
            4100,
            "msedge",
            "Rust 文档 - 工作 - Microsoft\u{200B} Edge",
            "Chrome_WidgetWin_1",
        );
        let plan6 = resolve_smart_crop_plan(
            Some(&fg_edge_other),
            &[],
            true,
            &tabs,
            &HashSet::new(),
            None,
        );
        assert!(matches!(plan6, SmartCropPlan::FocusedWindow(_)));

        // 7. Firefox 等非扩展浏览器 -> 始终走锁定窗口 WGC 裁剪
        let fg_ff = fake_focused(
            0x6004,
            4200,
            "firefox",
            "Claude AI 对话 — Mozilla Firefox",
            "MozillaWindowClass",
        );
        let plan7 = resolve_smart_crop_plan(Some(&fg_ff), &[], true, &tabs, &HashSet::new(), None);
        assert!(matches!(plan7, SmartCropPlan::FocusedWindow(_)));
    }

    #[test]
    fn routes_regular_apps_and_empty_focus_fallback() {
        let fg_code = fake_focused(
            0x7001,
            5000,
            "Code",
            "app.rs - PinCrop - Visual Studio Code",
            "Chrome_WidgetWin_1",
        );
        let plan = resolve_smart_crop_plan(Some(&fg_code), &[], true, &[], &HashSet::new(), None);
        match plan {
            SmartCropPlan::FocusedWindow(w) => assert_eq!(w.app_key, "code"),
            other => panic!("expected FocusedWindow, got {other:?}"),
        }

        let fallback = resolve_smart_crop_plan(None, &[], true, &[], &HashSet::new(), None);
        assert!(matches!(fallback, SmartCropPlan::FallbackFullPicker));
    }
}
