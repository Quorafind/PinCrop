//! 全局应用控制器：管理隐藏宿主窗口、托盘菜单路由、全局热键、拾取器、画中画浮窗、终端跟踪浮窗与 Workspace 持久化。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
                GetMessageW, GetWindowLongPtrW, IsIconic, KillTimer, MSG, PostQuitMessage,
                RegisterClassExW, SW_RESTORE, SW_SHOWNORMAL, SetTimer, SetWindowLongPtrW,
                ShowWindow, TranslateMessage, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP,
                WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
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
        ActiveFloatItem, ActiveFloatKind, DashboardBridge, SavedBookmarkItem, SavedWorkspaceItem,
        TargetChromeTabItem, TargetTerminalItem, TargetWindowItem, UiCommand,
        WM_APP_DASHBOARD_CMD, extract_url_domain,
    },
    graphics::device::GraphicsDevice,
    math::CropUv,
    terminal::{
        TerminalPoller, TerminalSessionInfo, copy_text_to_clipboard, discover_terminal_sessions,
        sample_terminal_tail_lines,
    },
    window::{
        float_window::{
            FloatCreateSpec, FloatWindow, WM_APP_BOOKMARK_REQUEST, WM_APP_FLOAT_DESTROYED,
        },
        hotkey::{
            HOTKEY_ESCAPE_THROUGH, HOTKEY_NEW_FLOAT, HOTKEY_TOGGLE_ALL, HotkeyAction,
            HotkeyBinding, HotkeyConfig, HotkeyManager,
        },
        picker_overlay::{PickResult, PickerOverlay, WM_APP_PICK_DONE},
        prompt::prompt_text,
        terminal_window::{TerminalWindow, WM_APP_TERM_DESTROYED},
        tray::{FloatMenuEntry, TrayIcon, TrayMenuAction, WM_APP_TRAY},
        virtual_desktop::VirtualDesktopHelper,
        window_list::{AppGroup, WindowInfo, enumerate_app_groups, enumerate_windows},
        window_thumb::{WindowPreviewState, sample_window_thumbnail},
    },
    workspace::{
        SavedItem, SavedSource, SavedWorkspace, WorkspaceStore, match_saved_terminal,
        match_saved_window,
    },
};

const HOST_CLASS_NAME: PCWSTR = w!("WinFloat.HostWindow");
const TIMER_DASHBOARD_SYNC: usize = 901;
const DASHBOARD_SYNC_MS: u32 = 900;

pub struct App {
    host_hwnd: HWND,
    gfx: Rc<GraphicsDevice>,
    poller: Rc<TerminalPoller>,
    chrome_bridge: Rc<ChromeBridge>,
    dashboard: DashboardBridge,
    hotkeys: HotkeyManager,
    hotkey_ok: [bool; 3],
    tray: TrayIcon,
    _vdesktop: VirtualDesktopHelper,
    store: WorkspaceStore,
    floats: Vec<Rc<RefCell<FloatWindow>>>,
    terminals: Vec<Rc<RefCell<TerminalWindow>>>,
    chrome_tabs: Vec<ChromeTabInfo>,
    picker: Option<Rc<RefCell<PickerOverlay>>>,
    next_id: usize,
    all_hidden: bool,
    saved_through_ids: Vec<usize>,
    last_sync_sig: (usize, bool, bool, bool, u64),
    preview_gen: Arc<AtomicU64>,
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
                    w!("WinFloat Host"),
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
            let (hotkeys, hotkey_ok) = HotkeyManager::register(host_hwnd, &store.hotkeys);
            let tray = TrayIcon::new(host_hwnd)?;
            tray.update_tip(&store.hotkeys.new_float.format_display());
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
                picker: None,
                next_id: 1,
                all_hidden: false,
                saved_through_ids: Vec::new(),
                last_sync_sig: (0, false, false, false, 0),
                preview_gen: Arc::new(AtomicU64::new(0)),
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
        }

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
            lpszClassName: w!("WinFloat.SmokeHost"),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&wc) };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("WinFloat.SmokeHost"),
                w!("WinFloat Smoke"),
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
            f.set_interact_enabled(true);
            f.set_interact_mode(crate::input::InputForwardMode::ForegroundSendInput);
            f.set_interact_mode(crate::input::InputForwardMode::BackgroundPostMessage);
            f.set_interact_enabled(false);
        }
        let float_hwnd = float_rc.borrow().hwnd;
        drop(float_rc);
        unsafe {
            let _ = DestroyWindow(float_hwnd);
        }

        let sessions = discover_terminal_sessions();
        eprintln!("[WinFloat Smoke] 发现活跃终端会话数: {}", sessions.len());
        if let Some(first) = sessions.first() {
            eprintln!(
                "[WinFloat Smoke] 验证首条终端会话: {:?} '{}' ({} · PID {} · {}x{})",
                first.kind, first.title, first.shell_name, first.shell_pid, first.cols, first.rows
            );
            let term_rc =
                TerminalWindow::create(Rc::clone(&gfx), Rc::clone(&poller), hwnd, 1000, first)?;
            let exported_term = term_rc.borrow().to_saved_item();
            TerminalWindow::apply_saved_item_rc(&term_rc, &exported_term);
            {
                let mut t = term_rc.borrow_mut();
                t.set_input_enabled(true);
                t.scroll_to_bottom();
                t.set_input_enabled(false);
            }
            let mut tmp_store = WorkspaceStore::default();
            tmp_store.upsert_bookmark(exported_float);
            tmp_store.upsert_workspace(SavedWorkspace {
                name: "SmokeWS".to_string(),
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
            Err(e) => eprintln!("[WinFloat] 打开拾取遮罩失败: {e:?}"),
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
                self.floats.push(Rc::clone(&win));
                Some(win)
            }
            Err(e) => {
                eprintln!("[WinFloat] 创建浮窗失败: {e:?}");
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
        self.ensure_visible_if_hidden();
        let id = self.next_id;
        self.next_id += 1;

        match TerminalWindow::create(
            Rc::clone(&self.gfx),
            Rc::clone(&self.poller),
            self.host_hwnd,
            id,
            &session,
        ) {
            Ok(win) => {
                self.terminals.push(Rc::clone(&win));
                Some(win)
            }
            Err(e) => {
                eprintln!("[WinFloat] 创建终端跟踪浮窗失败: {e:?}");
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
                "请确认已将 chrome-extension 文件夹放在 WinFloat 同级目录下，并在 chrome://extensions 加载解压扩展。",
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
                        Ok(f) => self.floats.push(f),
                        Err(e) => eprintln!("[WinFloat] 创建 Chrome 网页浮窗失败: {e:?}"),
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
                ChromeBridgeEvent::TabsUpdated(tabs) => {
                    self.chrome_tabs = tabs;
                }
                ChromeBridgeEvent::ConnectionChanged(connected) => {
                    if connected {
                        let _ = self.chrome_bridge.request_tabs_list();
                    } else {
                        self.chrome_tabs.clear();
                    }
                }
            }
        }
        self.sync_dashboard_snapshot(None);
    }

    fn sync_dashboard_snapshot(&mut self, notice: Option<String>) {
        let mut floats: Vec<ActiveFloatItem> = self
            .floats
            .iter()
            .map(|f| {
                let b = f.borrow();
                let kind = if b.is_chrome_tab() {
                    ActiveFloatKind::ChromeTab
                } else if b.bound_hwnd.is_some() {
                    ActiveFloatKind::Window
                } else {
                    ActiveFloatKind::Monitor
                };
                ActiveFloatItem {
                    id: b.id,
                    kind,
                    title: b.title.clone(),
                    interact_enabled: b.interact_enabled,
                    paused: b.paused,
                    click_through: b.click_through,
                    shadow_enabled: b.shadow_enabled,
                    show_cursor: b.show_cursor,
                    is_cropped: !b.crop_uv.is_full(),
                    follow_app: b.follow_app,
                }
            })
            .collect();
        floats.extend(self.terminals.iter().map(|t| {
            let b = t.borrow();
            ActiveFloatItem {
                id: b.id,
                kind: ActiveFloatKind::Terminal,
                title: b.title.clone(),
                interact_enabled: b.input_enabled,
                paused: b.paused,
                click_through: b.click_through,
                shadow_enabled: b.shadow_enabled,
                show_cursor: false,
                is_cropped: b.crop.is_some(),
                follow_app: false,
            }
        }));
        floats.sort_by_key(|f| f.id);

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
            .map(|(idx, ws)| SavedWorkspaceItem {
                index: idx,
                name: ws.name.clone(),
                item_count: ws.items.len(),
            })
            .collect();
        let bookmarks: Vec<SavedBookmarkItem> = self
            .store
            .bookmarks
            .iter()
            .enumerate()
            .map(|(idx, bm)| SavedBookmarkItem {
                index: idx,
                name: bm.name.clone(),
                kind_label: match bm.source {
                    SavedSource::Terminal { .. } => "终端",
                    SavedSource::Window { .. } => "窗口",
                    SavedSource::Monitor { .. } => "屏幕",
                },
            })
            .collect();

        self.last_sync_sig = self.compute_dashboard_sig(&floats, chrome_connected, has_through);
        let hotkeys_cfg = self.store.hotkeys;
        let hotkey_ok = self.hotkey_ok;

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
            if let Some(msg) = notice {
                s.status_notice = Some(msg);
            }
        });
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
            f.interact_enabled.hash(&mut h);
            f.paused.hash(&mut h);
            f.click_through.hash(&mut h);
            f.shadow_enabled.hash(&mut h);
            f.show_cursor.hash(&mut h);
            f.is_cropped.hash(&mut h);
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
        let mut floats = Vec::with_capacity(self.floats.len() + self.terminals.len());
        for f in &self.floats {
            let b = f.borrow();
            floats.push(ActiveFloatItem {
                id: b.id,
                kind: if b.is_chrome_tab() {
                    ActiveFloatKind::ChromeTab
                } else if b.bound_hwnd.is_some() {
                    ActiveFloatKind::Window
                } else {
                    ActiveFloatKind::Monitor
                },
                title: b.title.clone(),
                interact_enabled: b.interact_enabled,
                paused: b.paused,
                click_through: b.click_through,
                shadow_enabled: b.shadow_enabled,
                show_cursor: b.show_cursor,
                is_cropped: !b.crop_uv.is_full(),
                follow_app: b.follow_app,
            });
        }
        for t in &self.terminals {
            let b = t.borrow();
            floats.push(ActiveFloatItem {
                id: b.id,
                kind: ActiveFloatKind::Terminal,
                title: b.title.clone(),
                interact_enabled: b.input_enabled,
                paused: b.paused,
                click_through: b.click_through,
                shadow_enabled: b.shadow_enabled,
                show_cursor: false,
                is_cropped: b.crop.is_some(),
                follow_app: false,
            });
        }
        floats.sort_by_key(|f| f.id);
        let has_through = floats.iter().any(|f| f.click_through);
        let sig = self.compute_dashboard_sig(&floats, chrome_connected, has_through);
        if sig != self.last_sync_sig {
            self.sync_dashboard_snapshot(None);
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
            .name("winfloat-preview".to_string())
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
        self.tray
            .update_tip(&self.store.hotkeys.new_float.format_display());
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
        self.tray
            .update_tip(&self.store.hotkeys.new_float.format_display());
        let failed: Vec<&str> = HotkeyAction::ALL
            .into_iter()
            .filter(|a| !self.hotkey_ok[a.index()])
            .map(HotkeyAction::title)
            .collect();
        let notice = if failed.is_empty() {
            "已恢复默认全局快捷键（Ctrl+Alt+N / Ctrl+Alt+H / Ctrl+Alt+T）".to_string()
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
        self.sync_dashboard_snapshot(None);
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
                if let Ok(mut app) = app_rc.try_borrow_mut() {
                    app.sync_dashboard_if_visible_and_changed();
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_NEW_FLOAT => app_rc.borrow_mut().open_picker(),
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
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
