//! 收藏项与 Workspace 工作区持久化存储（%APPDATA%\PinCrop\workspaces.json）及跨重启智能目标匹配。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{
    math::{CropUv, RectI},
    terminal::{
        TerminalKind, TerminalSessionInfo,
        buffer::{CropRowAnchor, TerminalCrop},
    },
    window::{
        hotkey::{HotkeyBinding, HotkeyConfig},
        window_list::WindowInfo,
    },
};

#[derive(Debug, Clone, PartialEq)]
pub enum SavedSource {
    Window {
        app_name: String,
        app_key: String,
        title_hint: String,
        last_hwnd: isize,
        last_pid: u32,
        follow_app: bool,
        crop_uv: CropUv,
        show_cursor: bool,
    },
    Monitor {
        monitor_rect: RectI,
        crop_uv: CropUv,
        show_cursor: bool,
    },
    Terminal {
        kind: TerminalKind,
        shell_name: String,
        shell_pid: u32,
        title_hint: String,
        crop: Option<TerminalCrop>,
        focus_tail: bool,
        font_size: f32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedItem {
    pub name: String,
    pub content_rect: RectI,
    pub opacity: f32,
    pub shadow_enabled: bool,
    pub always_on_top: bool,
    pub pin_all_desktops: bool,
    pub source: SavedSource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedWorkspace {
    pub name: String,
    pub saved_at: Option<String>,
    pub items: Vec<SavedItem>,
}

#[repr(C)]
#[derive(Default)]
struct WinSystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(lp_system_time: *mut WinSystemTime);
}

fn local_ymd_hm() -> (i32, u32, u32, u32, u32) {
    let mut st = WinSystemTime::default();
    unsafe {
        GetLocalTime(&mut st);
    }
    (
        st.year as i32,
        st.month as u32,
        st.day as u32,
        st.hour as u32,
        st.minute as u32,
    )
}

/// 返回本地当前时间字符串（格式 `YYYY-MM-DD HH:MM`），用于记录工作区保存时刻。
pub fn current_local_timestamp() -> String {
    let (y, m, d, h, min) = local_ymd_hm();
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}")
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 将 `YYYY-MM-DD HH:MM` 格式化为简洁相对中文时间（今天 / 昨天 / M月D日）。
pub fn format_saved_at_relative(saved_at: &str) -> String {
    let (date_part, time_part) = match saved_at.trim().split_once(' ') {
        Some((d, t)) => (d, t),
        None => return saved_at.trim().to_string(),
    };
    let mut parts = date_part.split('-');
    let (Some(ys), Some(ms), Some(ds)) = (parts.next(), parts.next(), parts.next()) else {
        return saved_at.trim().to_string();
    };
    let (Ok(y), Ok(m), Ok(d)) = (ys.parse::<i32>(), ms.parse::<u32>(), ds.parse::<u32>()) else {
        return saved_at.trim().to_string();
    };
    let (ny, nm, nd, _, _) = local_ymd_hm();
    let diff = days_from_civil(ny, nm, nd) - days_from_civil(y, m, d);
    let hm: String = time_part.chars().take(5).collect();
    if diff == 0 {
        format!("今天 {hm}")
    } else if diff == 1 {
        format!("昨天 {hm}")
    } else if y == ny {
        format!("{m}月{d}日")
    } else {
        format!("{y}年{m}月{d}日")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceStore {
    pub bookmarks: Vec<SavedItem>,
    pub workspaces: Vec<SavedWorkspace>,
    pub hotkeys: HotkeyConfig,
    /// 是否对浮窗启用 `WDA_EXCLUDEFROMCAPTURE`（截屏/录屏/远控时隐藏浮窗，默认关闭以保证远控可见）。
    pub hide_from_capture: bool,
    /// 源窗口最小化后是否透明停放以继续出帧（默认开启：画中画的预期就是最小化后照常播放）。
    pub keep_alive_minimized: bool,
}

impl Default for WorkspaceStore {
    fn default() -> Self {
        Self {
            bookmarks: Vec::new(),
            workspaces: Vec::new(),
            hotkeys: HotkeyConfig::default(),
            hide_from_capture: false,
            keep_alive_minimized: true,
        }
    }
}

impl WorkspaceStore {
    pub fn config_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let p = PathBuf::from(appdata).join("PinCrop");
            return p;
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("workspaces.json")
    }

    pub fn load_default() -> Self {
        Self::load_from_path(&Self::config_path()).unwrap_or_default()
    }

    pub fn save_default(&self) -> std::io::Result<()> {
        self.save_to_path(&Self::config_path())
    }

    pub fn load_from_path(path: &Path) -> std::io::Result<Self> {
        let content = fs::read_to_string(path)?;
        parse_store_json(&content)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid json"))
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serialize_store_json(self);
        fs::write(path, json)
    }

/// 收藏或更新同名单个浮窗（终端若 PID 不同且为通用名则保留各自收藏，不互相覆盖）。
    pub fn upsert_bookmark(&mut self, item: SavedItem) {
        let key = normalize_title_for_match(&item.name);
        let item_pid = match &item.source {
            SavedSource::Terminal { shell_pid, .. } => Some(*shell_pid),
            SavedSource::Window { last_hwnd, .. } => Some(*last_hwnd as u32),
            SavedSource::Monitor { .. } => None,
        };
        if let Some(existing) = self.bookmarks.iter_mut().find(|b| {
            if normalize_title_for_match(&b.name) != key {
                return false;
            }
            match (&b.source, &item.source) {
                (
                    SavedSource::Terminal { shell_pid: p1, .. },
                    SavedSource::Terminal { shell_pid: p2, .. },
                ) => *p1 == *p2 || *p1 == 0 || *p2 == 0,
                (
                    SavedSource::Window { last_hwnd: h1, .. },
                    SavedSource::Window { last_hwnd: h2, .. },
                ) => *h1 == *h2 || *h1 == 0 || *h2 == 0,
                _ => item_pid.is_none(),
            }
        }) {
            *existing = item;
        } else {
            self.bookmarks.push(item);
        }
    }

    /// 保存或更新同名 Workspace。
    pub fn upsert_workspace(&mut self, ws: SavedWorkspace) {
        let key = ws.name.trim().to_lowercase();
        if let Some(existing) = self
            .workspaces
            .iter_mut()
            .find(|w| w.name.trim().to_lowercase() == key)
        {
            *existing = ws;
        } else {
            self.workspaces.push(ws);
        }
    }

    pub fn remove_bookmark(&mut self, idx: usize) -> bool {
        if idx < self.bookmarks.len() {
            self.bookmarks.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn remove_workspace(&mut self, idx: usize) -> bool {
        if idx < self.workspaces.len() {
            self.workspaces.remove(idx);
            true
        } else {
            false
        }
    }
}

/// 剥离终端动态动画前缀（如 `✳ ◐ ◑ ◒ ◓ ⠋..⣿`）和首尾空白，并转为小写供稳健跨重启匹配。
pub fn normalize_title_for_match(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars().peekable();
    while let Some(&ch) = chars.peek() {
        let is_spinner_or_prefix = ch.is_whitespace()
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
                    | '▶'
                    | '⏸'
            )
            || ('\u{2800}'..='\u{28FF}').contains(&ch); // Braille spinner ⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏
        if is_spinner_or_prefix {
            chars.next();
        } else {
            break;
        }
    }
    chars.collect::<String>().trim().to_lowercase()
}

/// 从形如 `"[AppName] Title"` 或 `"[AppName] Title (局部)"` 的浮窗展示名提取纯净原标题。
pub fn strip_float_title_decorations(display_title: &str, app_name: Option<&str>) -> String {
    let mut s = display_title.trim();
    if let Some(app) = app_name {
        let prefix = format!("[{app}] ");
        if let Some(rest) = s.strip_prefix(&prefix) {
            s = rest;
        }
    }
    if let Some(rest) = s.strip_suffix(" (局部)") {
        s = rest;
    }
    s.trim().to_string()
}

fn title_similarity_score(saved_hint: &str, candidate_title: &str) -> i32 {
    let a = normalize_title_for_match(saved_hint);
    let b = normalize_title_for_match(candidate_title);
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    if a == b {
        return 100;
    }
    if b.contains(&a) || a.contains(&b) {
        return 80;
    }
    // 词元重叠度兜底（例如 IDE 切换了当前打开的文件名，但项目名仍在标题末尾）
    let tokens_a: Vec<&str> = a
        .split(|c: char| !c.is_alphanumeric() && (c as u32) < 0x4E00)
        .filter(|t| t.chars().count() >= 2)
        .collect();
    if tokens_a.is_empty() {
        return 0;
    }
    let matched = tokens_a.iter().filter(|&&t| b.contains(t)).count();
    if matched == 0 {
        return 0;
    }
    let ratio = (matched as f32) / (tokens_a.len() as f32);
    (ratio * 60.0).round() as i32
}

/// 在当前活跃窗口列表中按原 HWND / PID 优先、其次按程序名与标题找到最佳未占用窗口。
pub fn match_saved_window<'a>(
    windows: &'a [WindowInfo],
    app_key: &str,
    title_hint: &str,
    preferred_hwnd: isize,
    preferred_pid: u32,
    follow_app: bool,
    excluded_hwnds: &HashSet<isize>,
) -> Option<&'a WindowInfo> {
    let app_key_lower = app_key.to_lowercase();

    // 1. 精确 HWND 优先匹配（同一系统会话内同标题多窗口 100% 精准对号入座）
    if preferred_hwnd != 0 && !excluded_hwnds.contains(&preferred_hwnd) {
        if let Some(exact) = windows
            .iter()
            .find(|w| w.hwnd.0 as isize == preferred_hwnd && w.app_key == app_key_lower)
        {
            return Some(exact);
        }
    }

    let same_app: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| w.app_key == app_key_lower && !excluded_hwnds.contains(&(w.hwnd.0 as isize)))
        .collect();
    if same_app.is_empty() {
        return None;
    }

    let mut best: Option<(&WindowInfo, i32)> = None;
    for &w in &same_app {
        let mut score = title_similarity_score(title_hint, &w.title);
        if preferred_pid != 0 && w.pid == preferred_pid {
            score += 20;
        }
        if !w.minimized {
            score += 5;
        }
        if best.is_none_or(|(_, s)| score > s) {
            best = Some((w, score));
        }
    }

    if let Some((w, score)) = best {
        if score >= 20 || follow_app || same_app.len() == 1 {
            return Some(w);
        }
    }
    None
}

/// 在当前活跃终端会话列表中按原 shell_pid 优先、其次按标题相似度找到最佳未占用终端。
pub fn match_saved_terminal<'a>(
    sessions: &'a [TerminalSessionInfo],
    kind: TerminalKind,
    shell_name: &str,
    preferred_pid: u32,
    title_hint: &str,
    excluded_pids: &HashSet<u32>,
) -> Option<&'a TerminalSessionInfo> {
    // 1. 精确 PID 优先匹配（多个同名 Windows PowerShell 标签页 100% 精准一一找回）
    if preferred_pid != 0 && !excluded_pids.contains(&preferred_pid) {
        if let Some(exact) = sessions.iter().find(|s| s.shell_pid == preferred_pid) {
            return Some(exact);
        }
    }

    let shell_lower = shell_name.to_lowercase();
    let mut best: Option<(&TerminalSessionInfo, i32)> = None;

    for s in sessions {
        if excluded_pids.contains(&s.shell_pid) {
            continue;
        }
        let mut score = title_similarity_score(title_hint, &s.title);
        if score == 0 {
            continue;
        }
        if s.kind == kind {
            score += 10;
        }
        if s.shell_name.to_lowercase() == shell_lower {
            score += 5;
        }
        if best.is_none_or(|(_, sc)| score > sc) {
            best = Some((s, score));
        }
    }

    if let Some((s, score)) = best {
        if score >= 35 {
            return Some(s);
        }
    }

    let same_kind: Vec<&TerminalSessionInfo> = sessions
        .iter()
        .filter(|s| s.kind == kind && !excluded_pids.contains(&s.shell_pid))
        .collect();
    if same_kind.len() == 1 {
        let norm = normalize_title_for_match(title_hint);
        if norm.is_empty()
            || norm == shell_lower
            || norm.contains("powershell")
            || norm == "command prompt"
        {
            return Some(same_kind[0]);
        }
    }
    None
}

// ======================= 零外部依赖极简 JSON 序列化与解析 =======================

fn escape_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_indent(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push_str("  ");
    }
}

fn serialize_rect(r: RectI, out: &mut String) {
    out.push_str(&format!(
        "[{}, {}, {}, {}]",
        r.left, r.top, r.right, r.bottom
    ));
}

fn serialize_uv(uv: CropUv, out: &mut String) {
    out.push_str(&format!(
        "[{:.6}, {:.6}, {:.6}, {:.6}]",
        uv.u0, uv.v0, uv.u1, uv.v1
    ));
}

fn serialize_item(item: &SavedItem, indent: usize, out: &mut String) {
    push_indent(out, indent);
    out.push_str("{\n");

    push_indent(out, indent + 1);
    out.push_str("\"name\": ");
    escape_json_str(&item.name, out);
    out.push_str(",\n");

    push_indent(out, indent + 1);
    out.push_str("\"content_rect\": ");
    serialize_rect(item.content_rect, out);
    out.push_str(",\n");

    push_indent(out, indent + 1);
    out.push_str(&format!("\"opacity\": {:.4},\n", item.opacity));

    push_indent(out, indent + 1);
    out.push_str(&format!("\"shadow_enabled\": {},\n", item.shadow_enabled));

    push_indent(out, indent + 1);
    out.push_str(&format!("\"always_on_top\": {},\n", item.always_on_top));

    push_indent(out, indent + 1);
    out.push_str(&format!("\"pin_all_desktops\": {},\n", item.pin_all_desktops));

    match &item.source {
        SavedSource::Window {
            app_name,
            app_key,
            title_hint,
            last_hwnd,
            last_pid,
            follow_app,
            crop_uv,
            show_cursor,
        } => {
            push_indent(out, indent + 1);
            out.push_str("\"kind\": \"window\",\n");
            push_indent(out, indent + 1);
            out.push_str("\"app_name\": ");
            escape_json_str(app_name, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str("\"app_key\": ");
            escape_json_str(app_key, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str("\"title_hint\": ");
            escape_json_str(title_hint, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str(&format!("\"last_hwnd\": {last_hwnd},\n"));
            push_indent(out, indent + 1);
            out.push_str(&format!("\"last_pid\": {last_pid},\n"));
            push_indent(out, indent + 1);
            out.push_str(&format!("\"follow_app\": {follow_app},\n"));
            push_indent(out, indent + 1);
            out.push_str("\"crop_uv\": ");
            serialize_uv(*crop_uv, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str(&format!("\"show_cursor\": {show_cursor}\n"));
        }
        SavedSource::Monitor {
            monitor_rect,
            crop_uv,
            show_cursor,
        } => {
            push_indent(out, indent + 1);
            out.push_str("\"kind\": \"monitor\",\n");
            push_indent(out, indent + 1);
            out.push_str("\"monitor_rect\": ");
            serialize_rect(*monitor_rect, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str("\"crop_uv\": ");
            serialize_uv(*crop_uv, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str(&format!("\"show_cursor\": {show_cursor}\n"));
        }
        SavedSource::Terminal {
            kind,
            shell_name,
            shell_pid,
            title_hint,
            crop,
            focus_tail,
            font_size,
        } => {
            push_indent(out, indent + 1);
            out.push_str("\"kind\": \"terminal\",\n");
            push_indent(out, indent + 1);
            let tk = match kind {
                TerminalKind::WindowsTerminal => "wt",
                TerminalKind::StandaloneConsole => "console",
            };
            out.push_str(&format!("\"term_kind\": \"{tk}\",\n"));
            push_indent(out, indent + 1);
            out.push_str("\"shell_name\": ");
            escape_json_str(shell_name, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str(&format!("\"shell_pid\": {shell_pid},\n"));
            push_indent(out, indent + 1);
            out.push_str("\"title_hint\": ");
            escape_json_str(title_hint, out);
            out.push_str(",\n");
            push_indent(out, indent + 1);
            out.push_str(&format!("\"focus_tail\": {focus_tail},\n"));
            push_indent(out, indent + 1);
            out.push_str(&format!("\"font_size\": {:.2},\n", font_size));
            push_indent(out, indent + 1);
            if let Some(c) = crop {
                match c.anchor {
                    CropRowAnchor::Absolute { row_start, row_end } => {
                        out.push_str(&format!(
                            "\"term_crop\": {{\"mode\": \"abs\", \"col_start\": {}, \"col_end\": {}, \"row_start\": {}, \"row_end\": {}}}\n",
                            c.col_start, c.col_end, row_start, row_end
                        ));
                    }
                    CropRowAnchor::FromBottom {
                        row_count,
                        bottom_margin,
                    } => {
                        out.push_str(&format!(
                            "\"term_crop\": {{\"mode\": \"bottom\", \"col_start\": {}, \"col_end\": {}, \"row_count\": {}, \"bottom_margin\": {}}}\n",
                            c.col_start, c.col_end, row_count, bottom_margin
                        ));
                    }
                }
            } else {
                out.push_str("\"term_crop\": null\n");
            }
        }
    }

    push_indent(out, indent);
    out.push('}');
}

pub fn serialize_store_json(store: &WorkspaceStore) -> String {
    let mut out = String::from("{\n  \"version\": 1,\n  \"bookmarks\": [\n");
    for (i, item) in store.bookmarks.iter().enumerate() {
        serialize_item(item, 2, &mut out);
        if i + 1 < store.bookmarks.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ],\n  \"workspaces\": [\n");
    for (wi, ws) in store.workspaces.iter().enumerate() {
        out.push_str("    {\n      \"name\": ");
        escape_json_str(&ws.name, &mut out);
        if let Some(ts) = &ws.saved_at {
            out.push_str(",\n      \"saved_at\": ");
            escape_json_str(ts, &mut out);
        }
        out.push_str(",\n      \"items\": [\n");
        for (ii, item) in ws.items.iter().enumerate() {
            serialize_item(item, 4, &mut out);
            if ii + 1 < ws.items.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("      ]\n    }");
        if wi + 1 < store.workspaces.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ],\n  \"hotkeys\": {\n    \"new_float\": ");
    escape_json_str(&store.hotkeys.new_float.format_display(), &mut out);
    out.push_str(",\n    \"smart_crop\": ");
    escape_json_str(&store.hotkeys.smart_crop.format_display(), &mut out);
    out.push_str(",\n    \"toggle_all\": ");
    escape_json_str(&store.hotkeys.toggle_all.format_display(), &mut out);
    out.push_str(",\n    \"escape_through\": ");
    escape_json_str(&store.hotkeys.escape_through.format_display(), &mut out);
    out.push_str("\n  },\n  \"hide_from_capture\": ");
    out.push_str(if store.hide_from_capture { "true" } else { "false" });
    out.push_str(",\n  \"keep_alive_minimized\": ");
    out.push_str(if store.keep_alive_minimized { "true" } else { "false" });
    out.push_str("\n}\n");
    out
}

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn as_obj(&self) -> Option<&[(String, JsonVal)]> {
        match self {
            Self::Obj(v) => Some(v),
            _ => None,
        }
    }
    fn get(&self, key: &str) -> Option<&JsonVal> {
        self.as_obj()?.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Arr(a) => Some(a),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' => self.expect_lit(b"true").then_some(JsonVal::Bool(true)),
            b'f' => self.expect_lit(b"false").then_some(JsonVal::Bool(false)),
            b'n' => self.expect_lit(b"null").then_some(JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            _ => None,
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_num(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<f64>()
            .ok()
    }

    fn parse_str(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?).ok()?;
                        let code = u16::from_str_radix(hex, 16).ok()?;
                        self.pos += 4;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            let hex2 = std::str::from_utf8(self.bytes.get(self.pos + 2..self.pos + 6)?).ok()?;
                            let low = u16::from_str_radix(hex2, 16).ok()?;
                            self.pos += 6;
                            let s = String::from_utf16_lossy(&[code, low]);
                            out.push_str(&s);
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                // 复制完整 UTF-8 字符
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_arr(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_obj(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(JsonVal::Obj(pairs));
        }
        loop {
            self.skip_ws();
            let k = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let v = self.parse_val()?;
            pairs.push((k, v));
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(JsonVal::Obj(pairs));
                }
                _ => return None,
            }
        }
    }
}

fn parse_rect(v: &JsonVal) -> Option<RectI> {
    let arr = v.as_arr()?;
    if arr.len() != 4 {
        return None;
    }
    Some(RectI::new(
        arr[0].as_f64()?.round() as i32,
        arr[1].as_f64()?.round() as i32,
        arr[2].as_f64()?.round() as i32,
        arr[3].as_f64()?.round() as i32,
    ))
}

fn parse_uv(v: &JsonVal) -> Option<CropUv> {
    let arr = v.as_arr()?;
    if arr.len() != 4 {
        return None;
    }
    Some(CropUv::new(
        arr[0].as_f64()? as f32,
        arr[1].as_f64()? as f32,
        arr[2].as_f64()? as f32,
        arr[3].as_f64()? as f32,
    ))
}

fn parse_item(v: &JsonVal) -> Option<SavedItem> {
    let name = v.get("name")?.as_str()?.to_string();
    let content_rect = parse_rect(v.get("content_rect")?)?;
    let opacity = v.get("opacity").and_then(JsonVal::as_f64).unwrap_or(1.0) as f32;
    let shadow_enabled = v.get("shadow_enabled").and_then(JsonVal::as_bool).unwrap_or(true);
    let always_on_top = v.get("always_on_top").and_then(JsonVal::as_bool).unwrap_or(true);
    let pin_all_desktops = v
        .get("pin_all_desktops")
        .and_then(JsonVal::as_bool)
        .unwrap_or(true);

    let kind = v.get("kind")?.as_str()?;
    let source = match kind {
        "window" => SavedSource::Window {
            app_name: v.get("app_name")?.as_str()?.to_string(),
            app_key: v.get("app_key")?.as_str()?.to_string(),
            title_hint: v.get("title_hint")?.as_str()?.to_string(),
            last_hwnd: v.get("last_hwnd").and_then(JsonVal::as_f64).unwrap_or(0.0) as isize,
            last_pid: v.get("last_pid").and_then(JsonVal::as_f64).unwrap_or(0.0) as u32,
            follow_app: v.get("follow_app").and_then(JsonVal::as_bool).unwrap_or(false),
            crop_uv: v.get("crop_uv").and_then(parse_uv).unwrap_or(CropUv::FULL),
            show_cursor: v.get("show_cursor").and_then(JsonVal::as_bool).unwrap_or(false),
        },
        "monitor" => SavedSource::Monitor {
            monitor_rect: parse_rect(v.get("monitor_rect")?)?,
            crop_uv: v.get("crop_uv").and_then(parse_uv).unwrap_or(CropUv::FULL),
            show_cursor: v.get("show_cursor").and_then(JsonVal::as_bool).unwrap_or(false),
        },
        "terminal" => {
            let term_kind = match v.get("term_kind").and_then(JsonVal::as_str) {
                Some("console") => TerminalKind::StandaloneConsole,
                _ => TerminalKind::WindowsTerminal,
            };
            let crop = v.get("term_crop").and_then(|tc| {
                let mode = tc.get("mode")?.as_str()?;
                let col_start = tc.get("col_start")?.as_f64()? as usize;
                let col_end = tc.get("col_end")?.as_f64()? as usize;
                let anchor = match mode {
                    "bottom" => CropRowAnchor::FromBottom {
                        row_count: tc.get("row_count")?.as_f64()? as usize,
                        bottom_margin: tc.get("bottom_margin")?.as_f64()? as usize,
                    },
                    _ => CropRowAnchor::Absolute {
                        row_start: tc.get("row_start")?.as_f64()? as usize,
                        row_end: tc.get("row_end")?.as_f64()? as usize,
                    },
                };
                Some(TerminalCrop {
                    col_start,
                    col_end,
                    anchor,
                })
            });
            SavedSource::Terminal {
                kind: term_kind,
                shell_name: v
                    .get("shell_name")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("powershell")
                    .to_string(),
                shell_pid: v.get("shell_pid").and_then(JsonVal::as_f64).unwrap_or(0.0) as u32,
                title_hint: v.get("title_hint")?.as_str()?.to_string(),
                crop,
                focus_tail: v.get("focus_tail").and_then(JsonVal::as_bool).unwrap_or(true),
                font_size: v.get("font_size").and_then(JsonVal::as_f64).unwrap_or(12.0) as f32,
            }
        }
        _ => return None,
    };

    Some(SavedItem {
        name,
        content_rect,
        opacity,
        shadow_enabled,
        always_on_top,
        pin_all_desktops,
        source,
    })
}

pub fn parse_store_json(raw: &str) -> Option<WorkspaceStore> {
    let mut p = JsonParser::new(raw);
    let root = p.parse_val()?;
    let mut store = WorkspaceStore::default();

    if let Some(arr) = root.get("bookmarks").and_then(JsonVal::as_arr) {
        for v in arr {
            if let Some(item) = parse_item(v) {
                store.bookmarks.push(item);
            }
        }
    }
    if let Some(arr) = root.get("workspaces").and_then(JsonVal::as_arr) {
        for wv in arr {
            let Some(name) = wv.get("name").and_then(JsonVal::as_str) else {
                continue;
            };
            let mut items = Vec::new();
            if let Some(iarr) = wv.get("items").and_then(JsonVal::as_arr) {
                for iv in iarr {
                    if let Some(item) = parse_item(iv) {
                        items.push(item);
                    }
                }
            }
            let saved_at = wv
                .get("saved_at")
                .and_then(JsonVal::as_str)
                .map(|s| s.to_string());
            store.workspaces.push(SavedWorkspace {
                name: name.to_string(),
                saved_at,
                items,
            });
        }
    }
    if let Some(hk) = root.get("hotkeys") {
        if let Some(b) = hk
            .get("new_float")
            .and_then(JsonVal::as_str)
            .and_then(HotkeyBinding::parse)
        {
            store.hotkeys.new_float = b;
        }
        if let Some(b) = hk
            .get("smart_crop")
            .and_then(JsonVal::as_str)
            .and_then(HotkeyBinding::parse)
        {
            store.hotkeys.smart_crop = b;
        }
        if let Some(b) = hk
            .get("toggle_all")
            .and_then(JsonVal::as_str)
            .and_then(HotkeyBinding::parse)
        {
            store.hotkeys.toggle_all = b;
        }
        if let Some(b) = hk
            .get("escape_through")
            .and_then(JsonVal::as_str)
            .and_then(HotkeyBinding::parse)
        {
            store.hotkeys.escape_through = b;
        }
    }
    store.hide_from_capture = root
        .get("hide_from_capture")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    store.keep_alive_minimized = root
        .get("keep_alive_minimized")
        .and_then(JsonVal::as_bool)
        .unwrap_or(true);
    Some(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn json_roundtrip_preserves_chinese_bookmarks_and_workspaces() {
        let mut store = WorkspaceStore::default();
        store.upsert_bookmark(SavedItem {
            name: "前端调试 \"Chrome\"".to_string(),
            content_rect: RectI::new(-1800, 100, -1200, 500),
            opacity: 0.85,
            shadow_enabled: false,
            always_on_top: true,
            pin_all_desktops: true,
            source: SavedSource::Window {
                app_name: "chrome".to_string(),
                app_key: "chrome".to_string(),
                title_hint: "localhost:5173 - Google Chrome".to_string(),
                last_hwnd: 12345,
                last_pid: 6789,
                follow_app: false,
                crop_uv: CropUv::new(0.1, 0.2, 0.8, 0.9),
                show_cursor: true,
            },
        });
        store.upsert_workspace(SavedWorkspace {
            name: "核心研发工作区".to_string(),
            saved_at: Some("2026-12-06 23:10".to_string()),
            items: vec![SavedItem {
                name: "verve-wpt".to_string(),
                content_rect: RectI::new(1200, 500, 1880, 960),
                opacity: 0.96,
                shadow_enabled: true,
                always_on_top: true,
                pin_all_desktops: true,
                source: SavedSource::Terminal {
                    kind: TerminalKind::WindowsTerminal,
                    shell_name: "powershell".to_string(),
                    shell_pid: 5052,
                    title_hint: "✳ verve-wpt HTML 解析器与 CSSOM 改动".to_string(),
                    crop: Some(TerminalCrop {
                        col_start: 2,
                        col_end: 80,
                        anchor: CropRowAnchor::FromBottom {
                            row_count: 10,
                            bottom_margin: 1,
                        },
                    }),
                    focus_tail: true,
                    font_size: 11.5,
                },
            }],
        });

        store.hotkeys.new_float = HotkeyBinding::parse("Ctrl+Shift+Q").unwrap();
        store.hotkeys.smart_crop = HotkeyBinding::parse("Ctrl+Alt+X").unwrap();
        store.hide_from_capture = true;
        store.keep_alive_minimized = false;
        let raw = serialize_store_json(&store);
        let parsed = parse_store_json(&raw).expect("parse roundtrip");
        assert_eq!(parsed.hotkeys.new_float, HotkeyBinding::parse("Ctrl+Shift+Q").unwrap());
        assert_eq!(parsed.hotkeys.smart_crop, HotkeyBinding::parse("Ctrl+Alt+X").unwrap());
        assert_eq!(parsed.hotkeys.toggle_all, HotkeyConfig::default().toggle_all);
        assert!(parsed.hide_from_capture);
        assert!(!parsed.keep_alive_minimized);

        // 旧版配置缺失 smart_crop 与 hide_from_capture 字段时应安全回退默认值
        let legacy_json = r#"{"version":1,"bookmarks":[],"workspaces":[],"hotkeys":{"new_float":"Ctrl+Alt+N","toggle_all":"Ctrl+Alt+H","escape_through":"Ctrl+Alt+T"}}"#;
        let legacy_parsed = parse_store_json(legacy_json).expect("parse legacy");
        assert_eq!(legacy_parsed.hotkeys.smart_crop, HotkeyConfig::default().smart_crop);
        assert!(!legacy_parsed.hide_from_capture);
        assert!(legacy_parsed.keep_alive_minimized);
        assert_eq!(parsed.bookmarks.len(), 1);
        assert_eq!(parsed.bookmarks[0].name, "前端调试 \"Chrome\"");
        assert_eq!(parsed.bookmarks[0].content_rect, RectI::new(-1800, 100, -1200, 500));
        assert_eq!(parsed.workspaces.len(), 1);
        assert_eq!(parsed.workspaces[0].name, "核心研发工作区");
        assert_eq!(parsed.workspaces[0].items.len(), 1);
        if let SavedSource::Terminal { crop, .. } = &parsed.workspaces[0].items[0].source {
            assert_eq!(
                *crop,
                Some(TerminalCrop {
                    col_start: 2,
                    col_end: 80,
                    anchor: CropRowAnchor::FromBottom {
                        row_count: 10,
                        bottom_margin: 1,
                    },
                })
            );
        } else {
            panic!("expected terminal source");
        }
    }

    #[test]
    fn terminal_matcher_ignores_dynamic_spinner_prefix() {
        let sessions = vec![
            TerminalSessionInfo {
                shell_pid: 100,
                host_pid: 0,
                console_hwnd_raw: 0,
                shell_name: "powershell".to_string(),
                title: "Windows PowerShell".to_string(),
                cols: 120,
                rows: 40,
                kind: TerminalKind::WindowsTerminal,
            },
            TerminalSessionInfo {
                shell_pid: 200,
                host_pid: 0,
                console_hwnd_raw: 0,
                shell_name: "powershell".to_string(),
                title: "◑ verve-wpt HTML 解析器与 CSSOM 改动".to_string(),
                cols: 188,
                rows: 49,
                kind: TerminalKind::WindowsTerminal,
            },
        ];

        let empty = HashSet::new();
        // 收藏时是 ✳ 前缀，现在变成了 ◑ 前缀，应精准命中 PID 200
        let hit = match_saved_terminal(
            &sessions,
            TerminalKind::WindowsTerminal,
            "powershell",
            0,
            "✳ verve-wpt HTML 解析器与 CSSOM 改动",
            &empty,
        );
        assert_eq!(hit.map(|s| s.shell_pid), Some(200));

        // 找一个不存在的会话时，绝不乱匹配到别的终端
        let miss = match_saved_terminal(
            &sessions,
            TerminalKind::WindowsTerminal,
            "powershell",
            0,
            "不存在的构建任务XYZ",
            &empty,
        );
        assert!(miss.is_none());
    }

    #[test]
    fn duplicate_title_terminals_match_by_pid_and_never_collide() {
        let sessions = vec![
            TerminalSessionInfo {
                shell_pid: 1001,
                host_pid: 0,
                console_hwnd_raw: 0,
                shell_name: "powershell".to_string(),
                title: "Windows PowerShell".to_string(),
                cols: 120,
                rows: 40,
                kind: TerminalKind::WindowsTerminal,
            },
            TerminalSessionInfo {
                shell_pid: 1002,
                host_pid: 0,
                console_hwnd_raw: 0,
                shell_name: "powershell".to_string(),
                title: "Windows PowerShell".to_string(),
                cols: 120,
                rows: 40,
                kind: TerminalKind::WindowsTerminal,
            },
            TerminalSessionInfo {
                shell_pid: 1003,
                host_pid: 0,
                console_hwnd_raw: 0,
                shell_name: "powershell".to_string(),
                title: "Windows PowerShell".to_string(),
                cols: 120,
                rows: 40,
                kind: TerminalKind::WindowsTerminal,
            },
        ];

        // 1. 同一会话内按 PID 精确对号入座（即使顺序相反）
        let mut used = HashSet::new();
        let h1 = match_saved_terminal(&sessions, TerminalKind::WindowsTerminal, "powershell", 1003, "Windows PowerShell", &used).unwrap();
        assert_eq!(h1.shell_pid, 1003);
        used.insert(h1.shell_pid);

        let h2 = match_saved_terminal(&sessions, TerminalKind::WindowsTerminal, "powershell", 1001, "Windows PowerShell", &used).unwrap();
        assert_eq!(h2.shell_pid, 1001);
        used.insert(h2.shell_pid);

        // 2. 重启后原 PID 9999 不存在时，在未占用池里分配到最后一个未占用的 1002，绝不重复撞车
        let h3 = match_saved_terminal(&sessions, TerminalKind::WindowsTerminal, "powershell", 9999, "Windows PowerShell", &used).unwrap();
        assert_eq!(h3.shell_pid, 1002);
    }

    #[test]
    fn window_matcher_prefers_title_then_falls_back_when_single() {
        let wins = vec![
            WindowInfo {
                hwnd: HWND(1 as *mut _),
                pid: 1,
                app_name: "chrome".to_string(),
                app_key: "chrome".to_string(),
                title: "GitHub - Google Chrome".to_string(),
                rect: RectI::new(0, 0, 1000, 800),
                minimized: false,
            },
            WindowInfo {
                hwnd: HWND(2 as *mut _),
                pid: 2,
                app_name: "chrome".to_string(),
                app_key: "chrome".to_string(),
                title: "Dashboard localhost:5173 - Google Chrome".to_string(),
                rect: RectI::new(0, 0, 1000, 800),
                minimized: false,
            },
        ];

        let empty = HashSet::new();
        let hit = match_saved_window(&wins, "chrome", "localhost:5173", 0, 0, false, &empty);
        assert_eq!(hit.map(|w| w.pid), Some(2));
    }
}
