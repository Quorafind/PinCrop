//! Windows Terminal 标签页/分屏及独立控制台会话发现、无侵入后台缓冲读取与剪贴板工具。

pub mod buffer;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HGLOBAL, HWND, INVALID_HANDLE_VALUE,
            LPARAM, WPARAM,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        },
        System::{
            Console::{
                AttachConsole, CHAR_INFO, CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFOEX, COORD,
                ENABLE_MOUSE_INPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT,
                ENHANCED_KEY, FROM_LEFT_1ST_BUTTON_PRESSED, FreeConsole, GetConsoleMode,
                GetConsoleScreenBufferInfoEx, GetConsoleTitleW, GetConsoleWindow, INPUT_RECORD,
                INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD, KEY_EVENT_RECORD_0, LEFT_ALT_PRESSED,
                LEFT_CTRL_PRESSED, MOUSE_EVENT, MOUSE_EVENT_RECORD, ReadConsoleOutputW,
                SHIFT_PRESSED, SMALL_RECT, WriteConsoleInputW,
            },
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Threading::{
                GetCurrentProcessId, GetExitCodeProcess, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::WindowsAndMessaging::{IsWindowVisible, PostMessageW, WM_APP},
    },
    core::w,
};

use crate::terminal::buffer::{
    COMMON_LVB_TRAILING_BYTE, DEFAULT_PALETTE_RGB, MAX_SCROLLBACK_ROWS, RawCell,
    ScrollbackTracker, TerminalSnapshot, colorref_to_rgb, hash_snapshot, is_raw_row_blank,
    vt_sequence_for_vk,
};

/// 终端快照已更新通知（发往对应终端浮窗 HWND）。
pub const WM_APP_TERM_UPDATED: u32 = WM_APP + 131;

/// Windows 进程仍在运行的退出码常量 (`STILL_ACTIVE`).
const STILL_ACTIVE_CODE: u32 = 259;
/// Windows 剪贴板 UTF-16 文本格式 (`CF_UNICODETEXT`).
const CF_UNICODETEXT_FMT: u32 = 13;

/// 全局串行锁：Win32 规定同一进程同时只能 Attach 一个 Console。
fn attach_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    WindowsTerminal,
    StandaloneConsole,
}

#[derive(Debug, Clone)]
pub struct TerminalSessionInfo {
    pub shell_pid: u32,
    pub host_pid: u32,
    pub console_hwnd_raw: isize,
    pub shell_name: String,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub kind: TerminalKind,
}

/// 枚举当前系统中所有可跟踪的 Windows Terminal 标签页/分屏以及独立控制台终端。
pub fn discover_terminal_sessions() -> Vec<TerminalSessionInfo> {
    let self_pid = unsafe { GetCurrentProcessId() };
    let procs = snapshot_processes();

    let mut wt_pids: HashSet<u32> = HashSet::new();
    let mut conhost_parents: HashSet<u32> = HashSet::new();
    let mut proc_by_pid: HashMap<u32, (u32, String)> = HashMap::new();

    for (pid, ppid, name) in procs {
        let lower = name.to_lowercase();
        if lower == "windowsterminal.exe" {
            wt_pids.insert(pid);
        } else if lower == "conhost.exe" && ppid != 0 && ppid != self_pid {
            conhost_parents.insert(ppid);
        }
        proc_by_pid.insert(pid, (ppid, name));
    }

    let mut wt_candidates: Vec<(u32, u32, String)> = Vec::new();
    let mut seen_pids: HashSet<u32> = HashSet::new();

    // 1. 收集所有 Windows Terminal 下的直接终端 Shell 子进程（跳过 OpenConsole.exe）
    for (&pid, (ppid, name)) in &proc_by_pid {
        if pid == self_pid || !wt_pids.contains(ppid) {
            continue;
        }
        let lower = name.to_lowercase();
        if lower == "openconsole.exe" || lower == "conhost.exe" {
            continue;
        }
        seen_pids.insert(pid);
        wt_candidates.push((pid, *ppid, strip_exe_suffix(name)));
    }
    wt_candidates.sort_by_key(|(pid, _, _)| *pid);

    // 2. 收集传统独立 conhost 控制台程序（排除已被 WT 覆盖及自身进程）
    let mut standalone_candidates: Vec<(u32, u32, String)> = Vec::new();
    for &ppid in &conhost_parents {
        if ppid == self_pid || seen_pids.contains(&ppid) {
            continue;
        }
        if let Some((_, name)) = proc_by_pid.get(&ppid) {
            let lower = name.to_lowercase();
            if matches!(
                lower.as_str(),
                "openconsole.exe" | "conhost.exe" | "windowsterminal.exe" | "svchost.exe"
            ) {
                continue;
            }
            standalone_candidates.push((ppid, ppid, strip_exe_suffix(name)));
        }
    }
    standalone_candidates.sort_by_key(|(pid, _, _)| *pid);

    let mut sessions = Vec::new();

    for (pid, host_pid, shell_name) in wt_candidates {
        if let Some(info) =
            probe_terminal_session(pid, host_pid, shell_name, TerminalKind::WindowsTerminal)
        {
            sessions.push(info);
        }
    }
    for (pid, host_pid, shell_name) in standalone_candidates {
        if let Some(info) =
            probe_terminal_session(pid, host_pid, shell_name, TerminalKind::StandaloneConsole)
        {
            sessions.push(info);
        }
    }

    sessions
}

fn probe_terminal_session(
    pid: u32,
    host_pid: u32,
    shell_name: String,
    kind: TerminalKind,
) -> Option<TerminalSessionInfo> {
    let _guard = attach_lock().lock().ok()?;
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return None;
        }

        // 独立控制台过滤掉纯后台无可见窗口的静默服务进程，并记录真实控制台窗口 HWND
        let console_hwnd_raw = if kind == TerminalKind::StandaloneConsole {
            let cwnd = GetConsoleWindow();
            if cwnd.is_invalid() || !IsWindowVisible(cwnd).as_bool() {
                let _ = FreeConsole();
                return None;
            }
            cwnd.0 as isize
        } else {
            0
        };

        let title = read_attached_title(&shell_name);
        let dims = open_conout().and_then(|h| {
            let info = read_screen_info(h);
            let _ = CloseHandle(h);
            info.map(|i| {
                let cols = (i.srWindow.Right - i.srWindow.Left + 1).max(1) as usize;
                let rows = (i.srWindow.Bottom - i.srWindow.Top + 1).max(1) as usize;
                (cols, rows)
            })
        });

        let _ = FreeConsole();

        let (cols, rows) = dims?;
        Some(TerminalSessionInfo {
            shell_pid: pid,
            host_pid,
            console_hwnd_raw,
            shell_name,
            title,
            cols,
            rows,
            kind,
        })
    }
}

/// 快速采样指定终端可视区末尾最多 `max_lines` 行非空纯文本，用于管理面板终端卡片实时预览。
pub fn sample_terminal_tail_lines(pid: u32, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let Ok(_guard) = attach_lock().lock() else {
        return Vec::new();
    };
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return Vec::new();
        }
        let lines = open_conout()
            .and_then(|h| {
                let res = read_attached_tail_lines(h, max_lines);
                let _ = CloseHandle(h);
                res
            })
            .unwrap_or_default();
        let _ = FreeConsole();
        lines
    }
}

unsafe fn read_attached_tail_lines(h: HANDLE, max_lines: usize) -> Option<Vec<String>> {
    let info = unsafe { read_screen_info(h)? };
    let cols = (info.srWindow.Right - info.srWindow.Left + 1).clamp(1, 512) as usize;
    let vp_top = info.srWindow.Top.max(0);
    let vp_bottom = info.srWindow.Bottom.max(vp_top);
    let vp_rows = (vp_bottom - vp_top + 1).clamp(1, 256) as usize;

    let buf = unsafe { read_rows_chunked(h, info.srWindow.Left, vp_top, cols, vp_rows)? };
    let mut all_rows: Vec<String> = Vec::with_capacity(vp_rows);
    for row in 0..vp_rows {
        let slice = &buf[row * cols..(row + 1) * cols];
        let mut units: Vec<u16> = Vec::with_capacity(cols);
        for ci in slice {
            if (ci.Attributes & COMMON_LVB_TRAILING_BYTE) != 0 {
                continue;
            }
            let ch = unsafe { ci.Char.UnicodeChar };
            units.push(if ch == 0 { b' ' as u16 } else { ch });
        }
        let text = String::from_utf16_lossy(&units);
        all_rows.push(text.trim_end().to_string());
    }
    Some(extract_meaningful_terminal_lines(&all_rows, max_lines))
}

/// 从终端可视区文本行中智能跳过底部输入框（双横线框、空提示符、TUI 底部状态/快捷键栏），
/// 抽出输入框上方最近 `max_lines` 行真实输出内容；若全屏无其他输出则兜底返回原始末行。
pub fn extract_meaningful_terminal_lines(all_rows: &[String], max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let non_empty: Vec<&str> = all_rows
        .iter()
        .map(|s| s.trim_end())
        .filter(|s| !s.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }

    // 1. 检测底部 TUI 输入框整体（如 Claude Code / Codex：横线 + 输入行 + 横线 + 状态栏）
    let mut end = non_empty.len();
    let tail_window_start = end.saturating_sub(10);
    let bottom_seps: Vec<usize> = (tail_window_start..end)
        .filter(|&idx| is_separator_line(non_empty[idx].trim()))
        .collect();

    if let Some(&first_sep) = bottom_seps.first() {
        // 底部存在双横线（夹住输入框）或单横线下方仅剩提示符/状态栏时，直接越过最上方那条输入框边界线
        let below = &non_empty[first_sep + 1..end];
        let all_below_are_chrome = below.iter().all(|line| {
            let tr = line.trim();
            is_separator_line(tr)
                || is_tui_status_or_hint_line(tr)
                || is_empty_prompt_line(tr)
        });
        let is_double_boxed_input = bottom_seps.len() >= 2 && (end - first_sep) <= 8;
        if is_double_boxed_input || (all_below_are_chrome && (end - first_sep) <= 8) {
            end = first_sep;
        }
    }

    // 2. 从有效内容终点向上收集最多 max_lines 行实质输出（过滤分隔线、底部状态栏与空提示符）
    let mut picked: Vec<String> = Vec::with_capacity(max_lines);
    for &line in non_empty[..end].iter().rev() {
        let tr = line.trim();
        if is_separator_line(tr) || is_tui_status_or_hint_line(tr) || is_empty_prompt_line(tr) {
            continue;
        }
        picked.push(line.to_string());
        if picked.len() >= max_lines {
            break;
        }
    }

    if !picked.is_empty() {
        picked.reverse();
        return picked;
    }

    // 3. 兜底：若为全新空白终端（除提示符/框线外无输出），返回原始最后 max_lines 行非空内容
    let start = non_empty.len().saturating_sub(max_lines);
    non_empty[start..].iter().map(|s| (*s).to_string()).collect()
}

fn is_separator_line(trimmed: &str) -> bool {
    let mut total = 0usize;
    let mut deco = 0usize;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total += 1;
        let is_box = ('\u{2500}'..='\u{257F}').contains(&ch)
            || matches!(ch, '-' | '_' | '=' | '~' | '·' | '•' | '*' | '—' | '–');
        if is_box {
            deco += 1;
        }
    }
    total >= 3 && deco * 4 >= total * 3
}

fn is_tui_status_or_hint_line(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    const HINTS: &[&str] = &[
        "for shortcuts",
        "to cycle",
        "auto mode",
        "esc to cancel",
        "esc to interrupt",
        "esc to ",
        "shift+tab",
        "ctrl+c to",
        "ctrl+d to",
        "bypass permissions",
        "accept edits",
        "plan mode",
        "thinking off",
        "thinking on",
        "? help",
        "tab to ",
    ];
    if HINTS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }
    if trimmed.starts_with("▸▸") || trimmed.starts_with("▶▶") {
        return true;
    }
    false
}

fn is_empty_prompt_line(trimmed: &str) -> bool {
    // 剥离尾部常见非断行空格与零宽字符
    let s = trimmed.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{00A0}' | '\u{200B}' | '\u{FEFF}')
    });
    if s.is_empty() {
        return true;
    }
    if matches!(s, ">" | "❯" | "›" | "$" | "#" | "%" | ">>" | ">>>" | "λ" | "»") {
        return true;
    }
    // 匹配空闲 Shell 提示符（如 `PS F:\dev\PinCrop>`、`C:\Users\bon>`、`user@host:~$`），
    // 若提示符后跟了具体命令（不以提示符结尾）则保留！
    let ends_with_prompt = s.ends_with('>') || s.ends_with('❯') || s.ends_with('$');
    if ends_with_prompt && s.len() <= 96 {
        let lower = s.to_ascii_lowercase();
        let looks_like_shell_prompt = lower.starts_with("ps ")
            || (s.len() >= 3 && s.as_bytes()[1] == b':' && (s.as_bytes()[2] == b'\\' || s.as_bytes()[2] == b'/'))
            || s.contains("@")
            || s.starts_with('(');
        if looks_like_shell_prompt {
            return true;
        }
    }
    false
}

/// 读取指定终端进程当前可视缓冲区的完整快照（文字、16 色调色板、颜色属性、标题、光标）。
pub fn capture_terminal_snapshot(pid: u32, fallback_title: &str) -> Option<TerminalSnapshot> {
    let _guard = attach_lock().lock().ok()?;
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return None;
        }

        let title = read_attached_title(fallback_title);
        let result = open_conout().and_then(|h| {
            let snap = read_attached_buffer(h, title);
            let _ = CloseHandle(h);
            snap
        });

        let _ = FreeConsole();
        result
    }
}

pub fn is_process_alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE_CODE
    }
}

unsafe fn open_conout() -> Option<HANDLE> {
    let handle = unsafe {
        CreateFileW(
            w!("CONOUT$"),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    match handle {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => Some(h),
        _ => None,
    }
}

unsafe fn read_attached_title(fallback: &str) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetConsoleTitleW(&mut buf) } as usize;
    if len == 0 {
        return fallback.to_string();
    }
    let s = String::from_utf16_lossy(&buf[..len.min(buf.len())]).trim().to_string();
    if s.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

unsafe fn read_screen_info(h: HANDLE) -> Option<CONSOLE_SCREEN_BUFFER_INFOEX> {
    let mut info = CONSOLE_SCREEN_BUFFER_INFOEX {
        cbSize: std::mem::size_of::<CONSOLE_SCREEN_BUFFER_INFOEX>() as u32,
        ..Default::default()
    };
    if unsafe { GetConsoleScreenBufferInfoEx(h, &mut info) }.is_ok() {
        Some(info)
    } else {
        None
    }
}

unsafe fn read_rows_chunked(
    h: HANDLE,
    left: i16,
    top: i16,
    cols: usize,
    total_rows: usize,
) -> Option<Vec<CHAR_INFO>> {
    if cols == 0 || total_rows == 0 {
        return None;
    }
    let mut out = vec![CHAR_INFO::default(); cols * total_rows];
    // 分块调用 ReadConsoleOutputW，规避 Win32 控制台单次调用约 64KB 堆限制
    let max_chunk_rows = (32_768 / (cols * std::mem::size_of::<CHAR_INFO>()).max(1)).clamp(1, 64);
    let mut offset_row = 0usize;
    while offset_row < total_rows {
        let chunk = (total_rows - offset_row).min(max_chunk_rows);
        let mut region = SMALL_RECT {
            Left: left,
            Top: top + offset_row as i16,
            Right: left + cols as i16 - 1,
            Bottom: top + (offset_row + chunk) as i16 - 1,
        };
        let slice_start = offset_row * cols;
        if unsafe {
            ReadConsoleOutputW(
                h,
                out.as_mut_ptr().add(slice_start),
                COORD {
                    X: cols as i16,
                    Y: chunk as i16,
                },
                COORD { X: 0, Y: 0 },
                &mut region,
            )
        }
        .is_err()
        {
            return None;
        }
        offset_row += chunk;
    }
    Some(out)
}

unsafe fn read_attached_buffer(h: HANDLE, title: String) -> Option<TerminalSnapshot> {
    let info = unsafe { read_screen_info(h)? };
    let cols = (info.srWindow.Right - info.srWindow.Left + 1).clamp(1, 512) as usize;
    let vp_top_i16 = info.srWindow.Top.max(0);
    let vp_bottom_i16 = info.srWindow.Bottom.max(vp_top_i16);
    let vp_top = vp_top_i16 as usize;
    let vp_rows = (vp_bottom_i16 - vp_top_i16 + 1).clamp(1, 256) as usize;

    // 优先尝试向上读取原生控制台回滚区（conhost 等）；若失败则安全退回仅读当前视口
    let desired_read_top = vp_top.saturating_sub(MAX_SCROLLBACK_ROWS);
    let desired_total_rows = vp_top - desired_read_top + vp_rows;

    let (raw_buf, read_top, total_rows) = if desired_read_top < vp_top {
        if let Some(buf) = unsafe {
            read_rows_chunked(
                h,
                info.srWindow.Left,
                desired_read_top as i16,
                cols,
                desired_total_rows,
            )
        } {
            (buf, desired_read_top, desired_total_rows)
        } else {
            let buf = unsafe { read_rows_chunked(h, info.srWindow.Left, vp_top_i16, cols, vp_rows)? };
            (buf, vp_top, vp_rows)
        }
    } else {
        let buf = unsafe { read_rows_chunked(h, info.srWindow.Left, vp_top_i16, cols, vp_rows)? };
        (buf, vp_top, vp_rows)
    };

    let mut palette = DEFAULT_PALETTE_RGB;
    let has_palette = info.ColorTable.iter().any(|&c| c.0 != 0);
    if has_palette {
        for (i, &cref) in info.ColorTable.iter().enumerate().take(16) {
            palette[i] = colorref_to_rgb(cref.0);
        }
    }

    let mut raw_cells: Vec<RawCell> = raw_buf
        .iter()
        .map(|ci| RawCell {
            ch: unsafe { ci.Char.UnicodeChar },
            attr: ci.Attributes,
        })
        .collect();

    // 裁掉原生历史区最顶端无内容的前导空行，确保滚动条起点精准对齐首行有效历史
    let raw_vp_top_row = vp_top - read_top;
    let mut trim_top = 0usize;
    while trim_top < raw_vp_top_row {
        let base = trim_top * cols;
        if is_raw_row_blank(&raw_cells[base..base + cols]) {
            trim_top += 1;
        } else {
            break;
        }
    }
    if trim_top > 0 {
        raw_cells.drain(0..(trim_top * cols));
    }

    let rows = total_rows - trim_top;
    let viewport_top_row = raw_vp_top_row - trim_top;
    let has_native_history = viewport_top_row > 0;

    let cursor_col = (info.dwCursorPosition.X - info.srWindow.Left).max(0) as usize;
    let rel_cursor_row = (info.dwCursorPosition.Y - vp_top_i16).max(0) as usize;
    let cursor_row = (viewport_top_row + rel_cursor_row).min(rows.saturating_sub(1));
    let content_hash = hash_snapshot(&title, cols, rows, cursor_col, cursor_row, &raw_cells);

    Some(TerminalSnapshot {
        title,
        cols,
        rows,
        viewport_top_row,
        viewport_rows: vp_rows,
        cursor_col: cursor_col.min(cols.saturating_sub(1)),
        cursor_row,
        palette,
        raw_cells,
        content_hash,
        alive: true,
        has_native_history,
        history_anchor: vp_top as u64,
    })
}

fn snapshot_processes() -> Vec<(u32, u32, String)> {
    let mut result = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return result;
        };
        if snap.is_invalid() || snap == INVALID_HANDLE_VALUE {
            return result;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let nul = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                result.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    result
}

fn strip_exe_suffix(name: &str) -> String {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
        .to_string()
}

/// 将 UTF-8 文本写入 Windows 剪贴板（无损 UTF-16）。
pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
        let _ = GlobalUnlock(hmem);

        let ok = SetClipboardData(CF_UNICODETEXT_FMT, Some(HANDLE(hmem.0))).is_ok();
        let _ = CloseClipboard();
        let _ = HGLOBAL(hmem.0);
        ok
    }
}

/// 从 Windows 剪贴板读取纯文本（用于终端小窗内直接 `Ctrl+V` 粘贴）。
pub fn read_clipboard_text(owner: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return None;
        }
        let result = (|| -> Option<String> {
            let h = GetClipboardData(CF_UNICODETEXT_FMT).ok()?;
            let ptr = GlobalLock(HGLOBAL(h.0)) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            // 安全上限 256K UTF-16 字符，防止异常超大剪贴板卡死
            while len < 262_144 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(HGLOBAL(h.0));
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

unsafe fn open_conin() -> Option<HANDLE> {
    let handle = unsafe {
        CreateFileW(
            w!("CONIN$"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    match handle {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => Some(h),
        _ => None,
    }
}

fn make_key_record(down: bool, vk: u16, scan: u16, ch: u16, ctrl_state: u32) -> INPUT_RECORD {
    INPUT_RECORD {
        EventType: KEY_EVENT as u16,
        Event: INPUT_RECORD_0 {
            KeyEvent: KEY_EVENT_RECORD {
                bKeyDown: down.into(),
                wRepeatCount: 1,
                wVirtualKeyCode: vk,
                wVirtualScanCode: scan,
                uChar: KEY_EVENT_RECORD_0 { UnicodeChar: ch },
                dwControlKeyState: ctrl_state,
            },
        },
    }
}

fn push_unicode_records(records: &mut Vec<INPUT_RECORD>, text: &str) {
    let mut prev_cr = false;
    for unit in text.encode_utf16() {
        // 将 \r\n 统一折叠为单个回车 \r，避免粘贴多行文本时出现双空行
        if unit == b'\n' as u16 {
            if prev_cr {
                prev_cr = false;
                continue;
            }
            records.push(make_key_record(true, 0x0D, 0x1C, 0x0D, 0));
            records.push(make_key_record(false, 0x0D, 0x1C, 0x0D, 0));
            continue;
        }
        prev_cr = unit == b'\r' as u16;
        let (vk, scan) = if unit == b'\r' as u16 {
            (0x0D, 0x1C)
        } else {
            (0, 0)
        };
        records.push(make_key_record(true, vk, scan, unit, 0));
        records.push(make_key_record(false, vk, scan, unit, 0));
    }
}

/// 向目标终端后台注入一段文本（支持中英文、符号、换行与粘贴）。
pub fn send_terminal_text(pid: u32, text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    let _guard = match attach_lock().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return false;
        }
        let ok = if let Some(h) = open_conin() {
            let mut records = Vec::with_capacity(text.len() * 2);
            push_unicode_records(&mut records, text);
            let mut written = 0u32;
            let res = WriteConsoleInputW(h, &records, &mut written).is_ok();
            let _ = CloseHandle(h);
            res
        } else {
            false
        };
        let _ = FreeConsole();
        ok
    }
}

/// 向目标终端后台注入单个功能键 / 控制组合键（自动适配普通 Win32 Console 与 VT Raw TUI 模式）。
pub fn send_terminal_key(
    pid: u32,
    vk: u16,
    scan: u16,
    ch: u16,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> bool {
    let _guard = match attach_lock().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return false;
        }
        let ok = if let Some(h) = open_conin() {
            let mut mode = CONSOLE_MODE(0);
            let _ = GetConsoleMode(h, &mut mode);
            let vt_input = (mode.0 & ENABLE_VIRTUAL_TERMINAL_INPUT.0) != 0;

            let mut records: Vec<INPUT_RECORD> = Vec::with_capacity(12);
            if vt_input {
                if let Some(seq) = vt_sequence_for_vk(vk, ctrl, shift) {
                    for b in seq.bytes() {
                        records.push(make_key_record(true, 0, 0, b as u16, 0));
                        records.push(make_key_record(false, 0, 0, b as u16, 0));
                    }
                }
            }

            if records.is_empty() {
                let mut state = 0u32;
                if ctrl {
                    state |= LEFT_CTRL_PRESSED;
                }
                if alt {
                    state |= LEFT_ALT_PRESSED;
                }
                if shift {
                    state |= SHIFT_PRESSED;
                }
                if matches!(vk, 0x21..=0x28 | 0x2D | 0x2E) {
                    state |= ENHANCED_KEY;
                }
                records.push(make_key_record(true, vk, scan, ch, state));
                records.push(make_key_record(false, vk, scan, ch, state));
            }

            let mut written = 0u32;
            let res = WriteConsoleInputW(h, &records, &mut written).is_ok();
            let _ = CloseHandle(h);
            res
        } else {
            false
        };
        let _ = FreeConsole();
        ok
    }
}

/// 当目标终端明确开启了 Win32 鼠标交互且关闭了快速编辑模式时，安全向 `CONIN$` 投递一次左键单击。
/// 普通 Shell 默认带有 `ENABLE_QUICK_EDIT_MODE`，因此不会误发鼠标或产生任何乱码。
pub fn send_terminal_mouse_click(pid: u32, vp_col: u16, vp_row: u16) -> bool {
    let _guard = match attach_lock().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return false;
        }
        let ok = (|| -> bool {
            let Some(hin) = open_conin() else {
                return false;
            };
            let mut mode = CONSOLE_MODE(0);
            let mode_ok = GetConsoleMode(hin, &mut mode).is_ok();
            let wants_mouse = mode_ok
                && (mode.0 & ENABLE_MOUSE_INPUT.0) != 0
                && (mode.0 & ENABLE_QUICK_EDIT_MODE.0) == 0;
            if !wants_mouse {
                let _ = CloseHandle(hin);
                return false;
            }

            let (left, top) = open_conout()
                .and_then(|hout| {
                    let info = read_screen_info(hout);
                    let _ = CloseHandle(hout);
                    info.map(|i| (i.srWindow.Left, i.srWindow.Top))
                })
                .unwrap_or((0, 0));

            let pos = COORD {
                X: left.saturating_add(vp_col as i16),
                Y: top.saturating_add(vp_row as i16),
            };
            let make_mouse = |btn_state: u32| INPUT_RECORD {
                EventType: MOUSE_EVENT as u16,
                Event: INPUT_RECORD_0 {
                    MouseEvent: MOUSE_EVENT_RECORD {
                        dwMousePosition: pos,
                        dwButtonState: btn_state,
                        dwControlKeyState: 0,
                        dwEventFlags: 0,
                    },
                },
            };
            let records = [make_mouse(FROM_LEFT_1ST_BUTTON_PRESSED), make_mouse(0)];
            let mut written = 0u32;
            let res = WriteConsoleInputW(hin, &records, &mut written).is_ok();
            let _ = CloseHandle(hin);
            res
        })();
        let _ = FreeConsole();
        ok
    }
}

/// 单个终端浮窗订阅项。
struct PollSubscription {
    id: usize,
    shell_pid: u32,
    fallback_title: String,
    notify_hwnd_raw: usize,
    paused: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<TerminalSnapshot>>>,
    tracker: Arc<Mutex<ScrollbackTracker>>,
    last_hash: u64,
    last_alive: bool,
}

/// 共享单线程终端后台轮询器：串行高速读取所有已打开的终端浮窗（单次 < 0.5ms），零冲突。
pub struct TerminalPoller {
    subs: Arc<Mutex<Vec<PollSubscription>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TerminalPoller {
    pub fn new() -> Self {
        let subs: Arc<Mutex<Vec<PollSubscription>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let t_subs = Arc::clone(&subs);
        let t_stop = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("pincrop-term-poller".to_string())
            .spawn(move || {
                while !t_stop.load(Ordering::Acquire) {
                    // 拷贝轻量调度清单，避免持锁期间阻塞新订阅或取消订阅
                    type BatchItem = (
                        usize,
                        u32,
                        String,
                        usize,
                        Arc<AtomicBool>,
                        Arc<Mutex<Option<TerminalSnapshot>>>,
                        Arc<Mutex<ScrollbackTracker>>,
                        u64,
                        bool,
                    );
                    let batch: Vec<BatchItem> = {
                        match t_subs.lock() {
                            Ok(guard) => guard
                                .iter()
                                .map(|s| {
                                    (
                                        s.id,
                                        s.shell_pid,
                                        s.fallback_title.clone(),
                                        s.notify_hwnd_raw,
                                        Arc::clone(&s.paused),
                                        Arc::clone(&s.latest),
                                        Arc::clone(&s.tracker),
                                        s.last_hash,
                                        s.last_alive,
                                    )
                                })
                                .collect(),
                            Err(_) => Vec::new(),
                        }
                    };

                    if batch.is_empty() {
                        thread::sleep(Duration::from_millis(300));
                        continue;
                    }

                    let mut updates: Vec<(usize, u64, bool)> = Vec::new();
                    for (
                        id,
                        pid,
                        fallback,
                        hwnd_raw,
                        paused,
                        latest_slot,
                        tracker_slot,
                        prev_hash,
                        prev_alive,
                    ) in batch
                    {
                        if t_stop.load(Ordering::Acquire) {
                            break;
                        }
                        if paused.load(Ordering::Acquire) {
                            continue;
                        }

                        if let Some(raw_snap) = capture_terminal_snapshot(pid, &fallback) {
                            let snap = match tracker_slot.lock() {
                                Ok(mut tr) => tr.integrate(raw_snap),
                                Err(_) => raw_snap,
                            };
                            let new_hash = snap.content_hash;
                            if new_hash != prev_hash || !prev_alive {
                                if let Ok(mut slot) = latest_slot.lock() {
                                    *slot = Some(snap);
                                }
                                updates.push((id, new_hash, true));
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as *mut _)),
                                        WM_APP_TERM_UPDATED,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        } else if prev_alive && !is_process_alive(pid) {
                            // 进程退出时保留最后一屏输出，只标记 alive = false
                            if let Ok(mut slot) = latest_slot.lock() {
                                if let Some(existing) = slot.as_mut() {
                                    existing.alive = false;
                                }
                            }
                            updates.push((id, prev_hash, false));
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd_raw as *mut _)),
                                    WM_APP_TERM_UPDATED,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }

                    if !updates.is_empty() {
                        if let Ok(mut guard) = t_subs.lock() {
                            for (id, h, alive) in updates {
                                if let Some(sub) = guard.iter_mut().find(|s| s.id == id) {
                                    sub.last_hash = h;
                                    sub.last_alive = alive;
                                }
                            }
                        }
                    }

                    thread::sleep(Duration::from_millis(180));
                }
            })
            .ok();

        Self {
            subs,
            stop,
            handle,
        }
    }

    pub fn subscribe(
        &self,
        id: usize,
        shell_pid: u32,
        fallback_title: String,
        notify_hwnd: HWND,
        paused: Arc<AtomicBool>,
        initial: Option<TerminalSnapshot>,
    ) -> Arc<Mutex<Option<TerminalSnapshot>>> {
        let mut tracker = ScrollbackTracker::new();
        let integrated_init = initial.map(|s| tracker.integrate(s));
        let init_hash = integrated_init.as_ref().map(|s| s.content_hash).unwrap_or(0);
        let latest = Arc::new(Mutex::new(integrated_init));
        if let Ok(mut guard) = self.subs.lock() {
            guard.push(PollSubscription {
                id,
                shell_pid,
                fallback_title,
                notify_hwnd_raw: notify_hwnd.0 as usize,
                paused,
                latest: Arc::clone(&latest),
                tracker: Arc::new(Mutex::new(tracker)),
                last_hash: init_hash,
                last_alive: true,
            });
        }
        latest
    }

    /// 立即同步拉取一次最新快照并经由同一增量历史追踪器融合（供敲键后即时回显，避免丢失历史）。
    pub fn refresh_subscription_now(&self, id: usize) -> bool {
        let item = {
            let Ok(guard) = self.subs.lock() else {
                return false;
            };
            guard.iter().find(|s| s.id == id).map(|s| {
                (
                    s.shell_pid,
                    s.fallback_title.clone(),
                    Arc::clone(&s.latest),
                    Arc::clone(&s.tracker),
                )
            })
        };
        let Some((pid, fallback, latest_slot, tracker_slot)) = item else {
            return false;
        };
        let Some(raw_snap) = capture_terminal_snapshot(pid, &fallback) else {
            return false;
        };
        let snap = match tracker_slot.lock() {
            Ok(mut tr) => tr.integrate(raw_snap),
            Err(_) => raw_snap,
        };
        let new_hash = snap.content_hash;
        if let Ok(mut slot) = latest_slot.lock() {
            *slot = Some(snap);
        }
        if let Ok(mut guard) = self.subs.lock() {
            if let Some(sub) = guard.iter_mut().find(|s| s.id == id) {
                sub.last_hash = new_hash;
                sub.last_alive = true;
            }
        }
        true
    }

    pub fn unsubscribe(&self, id: usize) {
        if let Ok(mut guard) = self.subs.lock() {
            guard.retain(|s| s.id != id);
        }
    }
}

impl Drop for TerminalPoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn skips_claude_code_tui_input_box_and_status_bar() {
        let rows: Vec<String> = [
            "● 已完成论文插件布局重构",
            "  ⎿  34/34 tests passed in 0.12s",
            "  正在等待下一步确认",
            "────────────────────────────────────────",
            "> ",
            "────────────────────────────────────────",
            "▸▸ auto mode on · 1 shell · esc to interrupt",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let lines = extract_meaningful_terminal_lines(&rows, 3);
        assert_eq!(
            lines,
            vec![
                "● 已完成论文插件布局重构",
                "  ⎿  34/34 tests passed in 0.12s",
                "  正在等待下一步确认",
            ]
        );
    }

    #[test]
    fn skips_single_divider_with_shortcuts_hint_and_empty_prompt() {
        let rows: Vec<String> = [
            "Epoch 12/20 - loss: 0.142 - val_acc: 0.948",
            "Checkpoint saved to ./runs/ckpt_12.pt",
            "────────────────────────────────────────",
            ">",
            "? for shortcuts",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let lines = extract_meaningful_terminal_lines(&rows, 3);
        assert_eq!(
            lines,
            vec![
                "Epoch 12/20 - loss: 0.142 - val_acc: 0.948",
                "Checkpoint saved to ./runs/ckpt_12.pt",
            ]
        );
    }

    #[test]
    fn skips_idle_powershell_prompt_but_keeps_command_lines() {
        let rows: Vec<String> = [
            "PS F:\\dev\\PinCrop> cargo build --release",
            "   Compiling pincrop v0.1.0",
            "    Finished `release` profile in 38.2s",
            "PS F:\\dev\\PinCrop> ",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let lines = extract_meaningful_terminal_lines(&rows, 3);
        assert_eq!(
            lines,
            vec![
                "PS F:\\dev\\PinCrop> cargo build --release",
                "   Compiling pincrop v0.1.0",
                "    Finished `release` profile in 38.2s",
            ]
        );
    }

    #[test]
    fn falls_back_to_prompt_when_terminal_is_fresh_and_empty() {
        let rows = vec!["PS C:\\Users\\bon>".to_string()];
        let lines = extract_meaningful_terminal_lines(&rows, 3);
        assert_eq!(lines, vec!["PS C:\\Users\\bon>"]);
    }
}
