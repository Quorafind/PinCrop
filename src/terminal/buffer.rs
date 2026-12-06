//! 终端字符缓冲区解析、CJK 全角处理、16 色合并片段、增量回滚历史与字符划选模型（纯逻辑，易于单测）。

use std::{
    collections::VecDeque,
    hash::{Hash, Hasher},
};

/// 终端回滚历史最大保留行数（兼顾长日志回看与极低内存占用）。
pub const MAX_SCROLLBACK_ROWS: usize = 2000;

/// Windows Console `CHAR_INFO::Attributes` 标志位。
pub const COMMON_LVB_LEADING_BYTE: u16 = 0x0100;
pub const COMMON_LVB_TRAILING_BYTE: u16 = 0x0200;

/// Campbell (Windows Terminal 默认深色主题) 16 色 BGR 回退表。
pub const DEFAULT_PALETTE_RGB: [[f32; 3]; 16] = [
    [0x0C as f32 / 255.0, 0x0C as f32 / 255.0, 0x0C as f32 / 255.0], // 0 Black
    [0x00 as f32 / 255.0, 0x37 as f32 / 255.0, 0xDA as f32 / 255.0], // 1 Dark Blue
    [0x13 as f32 / 255.0, 0xA1 as f32 / 255.0, 0x0E as f32 / 255.0], // 2 Dark Green
    [0x3A as f32 / 255.0, 0x96 as f32 / 255.0, 0xDD as f32 / 255.0], // 3 Dark Cyan
    [0xC5 as f32 / 255.0, 0x0F as f32 / 255.0, 0x1F as f32 / 255.0], // 4 Dark Red
    [0x88 as f32 / 255.0, 0x17 as f32 / 255.0, 0x98 as f32 / 255.0], // 5 Dark Magenta
    [0xC1 as f32 / 255.0, 0x9C as f32 / 255.0, 0x00 as f32 / 255.0], // 6 Dark Yellow
    [0xCC as f32 / 255.0, 0xCC as f32 / 255.0, 0xCC as f32 / 255.0], // 7 Gray
    [0x76 as f32 / 255.0, 0x76 as f32 / 255.0, 0x76 as f32 / 255.0], // 8 Dark Gray
    [0x3B as f32 / 255.0, 0x78 as f32 / 255.0, 0xFF as f32 / 255.0], // 9 Bright Blue
    [0x16 as f32 / 255.0, 0xC6 as f32 / 255.0, 0x0C as f32 / 255.0], // 10 Bright Green
    [0x61 as f32 / 255.0, 0xD6 as f32 / 255.0, 0xD6 as f32 / 255.0], // 11 Bright Cyan
    [0xE7 as f32 / 255.0, 0x48 as f32 / 255.0, 0x56 as f32 / 255.0], // 12 Bright Red
    [0xB4 as f32 / 255.0, 0x00 as f32 / 255.0, 0x9E as f32 / 255.0], // 13 Bright Magenta
    [0xF9 as f32 / 255.0, 0xF1 as f32 / 255.0, 0xA5 as f32 / 255.0], // 14 Bright Yellow
    [0xF2 as f32 / 255.0, 0xF2 as f32 / 255.0, 0xF2 as f32 / 255.0], // 15 White
];

/// 原始单元格（与 Win32 `CHAR_INFO` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCell {
    pub ch: u16,
    pub attr: u16,
}

/// 单行中颜色相同的连续文本片段，按起始视觉列定位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorSpan {
    pub start_col: usize,
    pub col_width: usize,
    pub fg_idx: u8,
    pub bg_idx: u8,
    pub text: String,
}

/// 已解析的一行终端显示内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLine {
    pub spans: Vec<ColorSpan>,
    pub plain: String,
    pub is_blank: bool,
}

/// 一帧完整的终端快照（可包含上方历史回滚区 + 当前原生视口）。
#[derive(Debug, Clone)]
pub struct TerminalSnapshot {
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    /// 当前原生视口第 0 行在 `raw_cells` 中的绝对行号（其上 `0..viewport_top_row` 为历史行）。
    pub viewport_top_row: usize,
    /// 当前原生视口行数。
    pub viewport_rows: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub palette: [[f32; 3]; 16],
    pub raw_cells: Vec<RawCell>,
    pub content_hash: u64,
    pub alive: bool,
    /// 是否由控制台原生缓冲区（如 `conhost`）直接提供历史区。
    pub has_native_history: bool,
    /// 单调递增的历史行基准，供浮窗在回看历史时补偿新输出偏移、防止画面跳动。
    pub history_anchor: u64,
}

/// 解析后的可见网格区域与滚动范围信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleGrid {
    pub row_start: usize,
    pub row_end: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub scroll_offset: usize,
    pub max_scroll: usize,
    pub total_rows: usize,
}

/// 终端快照绝对坐标系内的字符级流式选区（列采用缝隙边界 `0..=cols`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor_row: usize,
    pub anchor_col: usize,
    pub active_row: usize,
    pub active_col: usize,
}

impl TerminalSelection {
    pub fn is_empty(self) -> bool {
        self.anchor_row == self.active_row && self.anchor_col == self.active_col
    }

    /// 规范化为 `(start_row, start_col, end_row, end_col)`，保证起点 <= 终点。
    pub fn normalized(self) -> (usize, usize, usize, usize) {
        if (self.anchor_row, self.anchor_col) <= (self.active_row, self.active_col) {
            (
                self.anchor_row,
                self.anchor_col,
                self.active_row,
                self.active_col,
            )
        } else {
            (
                self.active_row,
                self.active_col,
                self.anchor_row,
                self.anchor_col,
            )
        }
    }

    /// 返回给定绝对行号 `abs_row` 在整行宽度 `total_cols` 内被选中的半开列区间 `[c0, c1)`。
    pub fn col_range_for_row(self, abs_row: usize, total_cols: usize) -> Option<(usize, usize)> {
        if self.is_empty() || total_cols == 0 {
            return None;
        }
        let (sr, sc, er, ec) = self.normalized();
        if abs_row < sr || abs_row > er {
            return None;
        }
        let (c0, c1) = if sr == er {
            (sc.min(total_cols), ec.min(total_cols))
        } else if abs_row == sr {
            (sc.min(total_cols), total_cols)
        } else if abs_row == er {
            (0, ec.min(total_cols))
        } else {
            (0, total_cols)
        };
        (c1 > c0).then_some((c0, c1))
    }
}

/// Windows Terminal (ConPTY) 等无原生历史区终端的帧间增量滚动历史追踪器。
#[derive(Debug, Default)]
pub struct ScrollbackTracker {
    cols: usize,
    history: VecDeque<Vec<RawCell>>,
    prev_vp_hashes: Vec<u64>,
    prev_vp_blank: Vec<bool>,
    prev_vp_cells: Vec<Vec<RawCell>>,
    total_pushed: u64,
}

impl ScrollbackTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.prev_vp_hashes.clear();
        self.prev_vp_blank.clear();
        self.prev_vp_cells.clear();
    }

    /// 将最新抓取的一帧视口快照与内部增量历史融合，返回带完整可滚动缓冲的新快照。
    pub fn integrate(&mut self, mut snap: TerminalSnapshot) -> TerminalSnapshot {
        if snap.cols == 0 || snap.rows == 0 {
            return snap;
        }

        // 传统控制台（conhost）已由系统缓冲区自带原生历史区，避免重复叠加
        if snap.has_native_history {
            if !self.history.is_empty() {
                self.history.clear();
            }
            self.cols = snap.cols;
            self.prev_vp_hashes.clear();
            self.prev_vp_blank.clear();
            self.prev_vp_cells.clear();
            return snap;
        }

        if self.cols != snap.cols {
            self.clear();
            self.cols = snap.cols;
        }

        let vp_rows = snap.viewport_rows.min(snap.rows);
        let vp_start = snap.viewport_top_row.min(snap.rows.saturating_sub(vp_rows));
        let mut curr_cells = Vec::with_capacity(vp_rows);
        let mut curr_hashes = Vec::with_capacity(vp_rows);
        let mut curr_blank = Vec::with_capacity(vp_rows);

        for r in vp_start..(vp_start + vp_rows) {
            let base = r * snap.cols;
            let end = (base + snap.cols).min(snap.raw_cells.len());
            let slice = &snap.raw_cells[base..end];
            curr_blank.push(is_raw_row_blank(slice));
            curr_hashes.push(hash_raw_row(slice));
            let mut row_vec = Vec::with_capacity(snap.cols);
            row_vec.extend_from_slice(slice);
            if row_vec.len() < snap.cols {
                row_vec.resize(
                    snap.cols,
                    RawCell {
                        ch: b' ' as u16,
                        attr: 7,
                    },
                );
            }
            curr_cells.push(row_vec);
        }

        if !self.prev_vp_hashes.is_empty() && self.prev_vp_hashes.len() == curr_hashes.len() {
            let shift = detect_scroll_shift(
                &self.prev_vp_hashes,
                &self.prev_vp_blank,
                &curr_hashes,
                &curr_blank,
            );
            if shift > 0 {
                for row in self.prev_vp_cells.iter().take(shift) {
                    if self.history.len() >= MAX_SCROLLBACK_ROWS {
                        self.history.pop_front();
                    }
                    self.history.push_back(row.clone());
                }
                self.total_pushed = self.total_pushed.saturating_add(shift as u64);
            }
        }

        self.prev_vp_hashes = curr_hashes;
        self.prev_vp_blank = curr_blank;
        self.prev_vp_cells = curr_cells;

        let hist_len = self.history.len();
        snap.history_anchor = self.total_pushed;
        if hist_len == 0 {
            return snap;
        }

        let mut merged = Vec::with_capacity((hist_len + vp_rows) * snap.cols);
        for row in &self.history {
            merged.extend_from_slice(row);
        }
        let vp_cell_start = vp_start * snap.cols;
        let vp_cell_end = ((vp_start + vp_rows) * snap.cols).min(snap.raw_cells.len());
        merged.extend_from_slice(&snap.raw_cells[vp_cell_start..vp_cell_end]);

        snap.raw_cells = merged;
        snap.rows = hist_len + vp_rows;
        snap.viewport_top_row = hist_len;
        snap.viewport_rows = vp_rows;
        snap.cursor_row = (hist_len + snap.cursor_row.saturating_sub(vp_start))
            .min(snap.rows.saturating_sub(1));

        let mut h = std::collections::hash_map::DefaultHasher::new();
        snap.content_hash.hash(&mut h);
        hist_len.hash(&mut h);
        self.total_pushed.hash(&mut h);
        snap.content_hash = h.finish();
        snap
    }
}

/// 判断单行原始单元格是否全为空白（无可见字符且无非默认背景色）。
pub fn is_raw_row_blank(row: &[RawCell]) -> bool {
    !row.iter().any(|c| {
        let bg = (c.attr >> 4) & 0x0F;
        (c.ch != 0 && c.ch != b' ' as u16) || bg != 0
    })
}

/// 计算单行原始单元格的内容哈希。
pub fn hash_raw_row(row: &[RawCell]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for c in row {
        c.ch.hash(&mut h);
        c.attr.hash(&mut h);
    }
    h.finish()
}

/// 检测两帧等高终端视口之间的向上滚动行数（自动跳过固定底栏与未满屏增量输出，严防误判）。
pub fn detect_scroll_shift(
    prev_hashes: &[u64],
    prev_blank: &[bool],
    curr_hashes: &[u64],
    curr_blank: &[bool],
) -> usize {
    let n = prev_hashes.len();
    if n < 3 || curr_hashes.len() != n || prev_blank.len() != n || curr_blank.len() != n {
        return 0;
    }

    // 1. 从底部剥离完全一致的固定底栏（例如 TUI 输入框/状态栏或底部大段空行）
    let mut zone_end = n;
    while zone_end > 0
        && prev_hashes[zone_end - 1] == curr_hashes[zone_end - 1]
    {
        zone_end -= 1;
    }
    // 若整屏无任何变化，无需滚动
    if zone_end == 0 {
        return 0;
    }
    // 顶部未发生任何变动（例如终端还在逐行往下填满屏幕），不视为滚出顶部
    if prev_hashes[0] == curr_hashes[0] {
        let mut same_prefix = 0usize;
        let mut non_blank_prefix = 0usize;
        while same_prefix < zone_end && prev_hashes[same_prefix] == curr_hashes[same_prefix] {
            if !prev_blank[same_prefix] {
                non_blank_prefix += 1;
            }
            same_prefix += 1;
        }
        if non_blank_prefix >= 1 && (same_prefix >= 2 || same_prefix == zone_end) {
            return 0;
        }
    }

    // 至少要有 3 行可比较区域
    if zone_end < 3 {
        return 0;
    }

    // 2. 尝试寻找最小的向上滚动位移 shift ∈ 1..=(zone_end - 2)
    let mut best_shift = 0usize;
    for shift in 1..=(zone_end - 2) {
        let overlap = zone_end - shift;
        if overlap < 2 {
            break;
        }

        // 顶部前 min(overlap, 3) 行必须连续精确匹配，确保滚入顶部的对齐无误
        let head_req = overlap.min(3);
        let mut head_ok = true;
        for i in 0..head_req {
            if prev_hashes[shift + i] != curr_hashes[i] {
                head_ok = false;
                break;
            }
        }
        if !head_ok {
            continue;
        }

        let mut matches = 0usize;
        let mut non_blank_matches = 0usize;
        for i in 0..overlap {
            if prev_hashes[shift + i] == curr_hashes[i] {
                matches += 1;
                if !curr_blank[i] {
                    non_blank_matches += 1;
                }
            }
        }

        // 至少有 1 行非空内容精确对齐，且整体匹配率 >= 80%（小重叠区要求 100%）
        let ratio_ok = if overlap <= 3 {
            matches == overlap
        } else {
            matches * 5 >= overlap * 4
        };
        if non_blank_matches >= 1 && ratio_ok {
            // 进一步确认被滚出的顶部至少包含 1 行非空行，避免反复把空白顶行塞进历史
            if prev_blank[..shift].iter().any(|&b| !b) {
                best_shift = shift;
                break;
            }
        }
    }

    best_shift
}

/// 终端用户框选的行列裁剪区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCrop {
    pub col_start: usize,
    pub col_end: usize,
    /// 锚定模式：框到底部最新内容时自动“锚定底部最后 N 行”随输出滚动；否则锁定绝对行区间。
    pub anchor: CropRowAnchor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropRowAnchor {
    Absolute { row_start: usize, row_end: usize },
    FromBottom { row_count: usize, bottom_margin: usize },
}

/// 将 Win32 `COLORREF` (`0x00BBGGRR`) 转换为归一化 `[r, g, b]`。
pub fn colorref_to_rgb(colorref: u32) -> [f32; 3] {
    let r = (colorref & 0xFF) as f32 / 255.0;
    let g = ((colorref >> 8) & 0xFF) as f32 / 255.0;
    let b = ((colorref >> 16) & 0xFF) as f32 / 255.0;
    [r, g, b]
}

/// 计算快照内容哈希（用于跳过静止终端的无效重绘）。
pub fn hash_snapshot(
    title: &str,
    cols: usize,
    rows: usize,
    cursor_col: usize,
    cursor_row: usize,
    cells: &[RawCell],
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    title.hash(&mut h);
    cols.hash(&mut h);
    rows.hash(&mut h);
    cursor_col.hash(&mut h);
    cursor_row.hash(&mut h);
    for c in cells {
        c.ch.hash(&mut h);
        c.attr.hash(&mut h);
    }
    h.finish()
}

/// 返回有效内容的最后一行索引（包含光标行与最后非空行），去掉底部大片空行。
pub fn effective_last_row(snap: &TerminalSnapshot) -> usize {
    if snap.rows == 0 || snap.cols == 0 {
        return 0;
    }
    let mut last = snap.cursor_row.min(snap.rows - 1);
    for r in (0..snap.rows).rev() {
        let base = r * snap.cols;
        let end = (base + snap.cols).min(snap.raw_cells.len());
        let has_content = snap.raw_cells[base..end].iter().any(|c| {
            let bg = (c.attr >> 4) & 0x0F;
            (c.ch != 0 && c.ch != b' ' as u16) || bg != 0
        });
        if has_content {
            last = last.max(r);
            break;
        }
    }
    last
}

/// 根据当前视图模式（聚焦尾部 / 全景）、可选框选裁剪和滚动偏移，计算可见网格与可滚动范围。
pub fn resolve_visible_grid_scrolled(
    snap: &TerminalSnapshot,
    crop: Option<TerminalCrop>,
    focus_tail: bool,
    max_visible_rows: usize,
    scroll_offset: usize,
) -> VisibleGrid {
    if snap.rows == 0 || snap.cols == 0 {
        return VisibleGrid {
            row_start: 0,
            row_end: 0,
            col_start: 0,
            col_end: 0,
            scroll_offset: 0,
            max_scroll: 0,
            total_rows: 0,
        };
    }

    if let Some(c) = crop {
        let cs = c.col_start.min(snap.cols.saturating_sub(1));
        let ce = c.col_end.clamp(cs + 1, snap.cols);
        return match c.anchor {
            CropRowAnchor::Absolute { row_start, row_end } => {
                let s = row_start.min(snap.rows.saturating_sub(1));
                let e = row_end.clamp(s + 1, snap.rows);
                let win_rows = (e - s).max(1);
                let max_scroll = s;
                let clamped = scroll_offset.min(max_scroll);
                let re = e.saturating_sub(clamped).max(win_rows.min(snap.rows));
                let rs = re.saturating_sub(win_rows);
                VisibleGrid {
                    row_start: rs,
                    row_end: re,
                    col_start: cs,
                    col_end: ce,
                    scroll_offset: clamped,
                    max_scroll,
                    total_rows: e,
                }
            }
            CropRowAnchor::FromBottom {
                row_count,
                bottom_margin,
            } => {
                let eff_last = effective_last_row(snap);
                let base_re = (eff_last + 1).saturating_sub(bottom_margin).clamp(1, snap.rows);
                let win_rows = row_count.max(1);
                let max_scroll = base_re.saturating_sub(win_rows);
                let clamped = scroll_offset.min(max_scroll);
                let re = base_re.saturating_sub(clamped);
                let rs = re.saturating_sub(win_rows);
                VisibleGrid {
                    row_start: rs,
                    row_end: re,
                    col_start: cs,
                    col_end: ce,
                    scroll_offset: clamped,
                    max_scroll,
                    total_rows: base_re,
                }
            }
        };
    }

    let total_rows = if focus_tail {
        let eff_last = effective_last_row(snap);
        (eff_last + 1).clamp(1, snap.rows)
    } else {
        snap.rows
    };
    let vis_rows = max_visible_rows.max(1);
    let max_scroll = total_rows.saturating_sub(vis_rows);
    let clamped = scroll_offset.min(max_scroll);
    let re = total_rows.saturating_sub(clamped);
    let rs = re.saturating_sub(vis_rows);

    VisibleGrid {
        row_start: rs,
        row_end: re,
        col_start: 0,
        col_end: snap.cols,
        scroll_offset: clamped,
        max_scroll,
        total_rows,
    }
}

/// 从给定行/列切片提取合并颜色段（正确跳过 CJK 全角占位格 `COMMON_LVB_TRAILING_BYTE`）。
pub fn extract_lines(
    snap: &TerminalSnapshot,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
) -> Vec<TerminalLine> {
    let mut lines = Vec::with_capacity(row_end.saturating_sub(row_start));
    if snap.cols == 0 || snap.rows == 0 {
        return lines;
    }

    for r in row_start..row_end.min(snap.rows) {
        let base = r * snap.cols;
        let mut spans: Vec<ColorSpan> = Vec::new();
        let mut plain = String::new();
        let mut c = col_start.min(snap.cols);
        let c_lim = col_end.min(snap.cols);

        while c < c_lim {
            let idx = base + c;
            if idx >= snap.raw_cells.len() {
                break;
            }
            let cell = snap.raw_cells[idx];
            // 跳过中文全角字符的右半占位格，防止重复显示
            if (cell.attr & COMMON_LVB_TRAILING_BYTE) != 0 {
                c += 1;
                continue;
            }

            let is_wide = (cell.attr & COMMON_LVB_LEADING_BYTE) != 0;
            let step = if is_wide && c + 1 < c_lim { 2 } else { 1 };
            let ch = char::from_u32(cell.ch as u32)
                .filter(|&ch| ch != '\0' && !ch.is_control())
                .unwrap_or(' ');
            let fg_idx = (cell.attr & 0x0F) as u8;
            let bg_idx = ((cell.attr >> 4) & 0x0F) as u8;
            let rel_col = c - col_start;

            plain.push(ch);

            if let Some(last) = spans.last_mut() {
                if last.fg_idx == fg_idx
                    && last.bg_idx == bg_idx
                    && last.start_col + last.col_width == rel_col
                {
                    last.text.push(ch);
                    last.col_width += step;
                    c += step;
                    continue;
                }
            }

            let mut text = String::new();
            text.push(ch);
            spans.push(ColorSpan {
                start_col: rel_col,
                col_width: step,
                fg_idx,
                bg_idx,
                text,
            });
            c += step;
        }

        // 裁掉行尾默认背景色的纯空白段，减少多余绘制
        while let Some(last) = spans.last() {
            if last.bg_idx == 0 && last.text.chars().all(|ch| ch == ' ') {
                spans.pop();
            } else {
                break;
            }
        }
        let trimmed_plain = plain.trim_end().to_string();
        let is_blank = trimmed_plain.is_empty() && spans.is_empty();
        lines.push(TerminalLine {
            spans,
            plain: trimmed_plain,
            is_blank,
        });
    }

    lines
}

/// 提取当前视图区域内的无损纯文本（用于一键复制，与当前滚动位置保持所见即所得）。
pub fn extract_plain_text_scrolled(
    snap: &TerminalSnapshot,
    crop: Option<TerminalCrop>,
    focus_tail: bool,
    max_visible_rows: usize,
    scroll_offset: usize,
) -> String {
    let g = resolve_visible_grid_scrolled(snap, crop, focus_tail, max_visible_rows, scroll_offset);
    let lines = extract_lines(snap, g.row_start, g.row_end, g.col_start, g.col_end);
    let mut end = lines.len();
    while end > 0 && lines[end - 1].is_blank {
        end -= 1;
    }
    lines[..end]
        .iter()
        .map(|l| l.plain.as_str())
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// 提取字符级流式选区对应的纯文本（自动对齐全角边界并去除每行尾部空格）。
pub fn extract_selection_text(snap: &TerminalSnapshot, sel: TerminalSelection) -> String {
    if sel.is_empty() || snap.cols == 0 || snap.rows == 0 {
        return String::new();
    }
    let (sr, _, er, _) = sel.normalized();
    let max_r = er.min(snap.rows.saturating_sub(1));
    let mut out_lines = Vec::with_capacity(max_r.saturating_sub(sr) + 1);

    for r in sr..=max_r {
        let Some((mut c0, c1)) = sel.col_range_for_row(r, snap.cols) else {
            continue;
        };
        let base = r * snap.cols;
        // 若起点恰好落在全角字符的右半占位格，向左包含完整全角字符
        if c0 > 0 {
            if let Some(cell) = snap.raw_cells.get(base + c0) {
                if (cell.attr & COMMON_LVB_TRAILING_BYTE) != 0 {
                    c0 -= 1;
                }
            }
        }
        let mut line = String::new();
        let mut c = c0;
        let c_lim = c1.min(snap.cols);
        while c < c_lim {
            let Some(&cell) = snap.raw_cells.get(base + c) else {
                break;
            };
            if (cell.attr & COMMON_LVB_TRAILING_BYTE) != 0 {
                c += 1;
                continue;
            }
            let is_wide = (cell.attr & COMMON_LVB_LEADING_BYTE) != 0;
            let step = if is_wide && c + 1 < snap.cols { 2 } else { 1 };
            let ch = char::from_u32(cell.ch as u32)
                .filter(|&ch| ch != '\0' && !ch.is_control())
                .unwrap_or(' ');
            line.push(ch);
            c += step;
        }
        out_lines.push(line.trim_end().to_string());
    }

    // 去掉选区尾部全空的多余行（单行选区保留原样）
    while out_lines.len() > 1 && out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }
    out_lines.join("\r\n")
}

/// 将单行原始单元格解析为 `(字符, 起始列, 结束列)` 列表，供双击选词与 URL 检测复用。
fn row_char_spans(snap: &TerminalSnapshot, abs_row: usize) -> Vec<(char, usize, usize)> {
    let mut out = Vec::new();
    if abs_row >= snap.rows || snap.cols == 0 {
        return out;
    }
    let base = abs_row * snap.cols;
    let mut c = 0usize;
    while c < snap.cols {
        let Some(&cell) = snap.raw_cells.get(base + c) else {
            break;
        };
        if (cell.attr & COMMON_LVB_TRAILING_BYTE) != 0 {
            c += 1;
            continue;
        }
        let is_wide = (cell.attr & COMMON_LVB_LEADING_BYTE) != 0;
        let step = if is_wide && c + 1 < snap.cols { 2 } else { 1 };
        let ch = char::from_u32(cell.ch as u32)
            .filter(|&ch| ch != '\0' && !ch.is_control())
            .unwrap_or(' ');
        out.push((ch, c, (c + step).min(snap.cols)));
        c += step;
    }
    out
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '-' | '.' | '/' | '\\' | ':' | '@' | '~' | '%' | '+' | '#' | '=' | '?' | '&'
        )
}

/// 在给定行列位置查找完整单词/路径/标识符的半开列区间 `[c0, c1)`（用于交互态双击选词）。
pub fn find_word_col_bounds(
    snap: &TerminalSnapshot,
    abs_row: usize,
    abs_col: usize,
) -> Option<(usize, usize)> {
    let spans = row_char_spans(snap, abs_row);
    let idx = spans.iter().position(|&(_, c0, c1)| abs_col >= c0 && abs_col < c1)?;
    let ch = spans[idx].0;
    if ch.is_whitespace() {
        return None;
    }
    let target_word = is_word_char(ch);
    let mut left = idx;
    while left > 0 {
        let prev = spans[left - 1].0;
        if prev.is_whitespace() || is_word_char(prev) != target_word {
            break;
        }
        left -= 1;
    }
    let mut right = idx + 1;
    while right < spans.len() {
        let next = spans[right].0;
        if next.is_whitespace() || is_word_char(next) != target_word {
            break;
        }
        right += 1;
    }
    Some((spans[left].1, spans[right - 1].2))
}

/// 检测给定行列位置是否命中 `http://` 或 `https://` 链接，返回 `(url, start_col, end_col)`。
pub fn find_url_at(
    snap: &TerminalSnapshot,
    abs_row: usize,
    abs_col: usize,
) -> Option<(String, usize, usize)> {
    let spans = row_char_spans(snap, abs_row);
    if spans.is_empty() {
        return None;
    }
    let text: String = spans.iter().map(|&(ch, _, _)| ch).collect();
    let char_byte_offsets: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();

    let mut search_from = 0usize;
    while search_from < text.len() {
        let slice = &text[search_from..];
        let next_pos = match (slice.find("https://"), slice.find("http://")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(rel) = next_pos else {
            break;
        };
        let byte_start = search_from + rel;
        let Ok(char_start) = char_byte_offsets.binary_search(&byte_start) else {
            break;
        };

        let mut char_end = char_start;
        while char_end < spans.len() {
            let ch = spans[char_end].0;
            if ch.is_whitespace()
                || matches!(ch, '"' | '\'' | '<' | '>' | '`' | '|' | '（' | '）' | '，' | '。')
            {
                break;
            }
            char_end += 1;
        }
        // 剥离 URL 末尾常见的中文/英文标点与闭合括号
        while char_end > char_start {
            let tail = spans[char_end - 1].0;
            if matches!(tail, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}') {
                char_end -= 1;
            } else {
                break;
            }
        }

        if char_end > char_start {
            let c0 = spans[char_start].1;
            let c1 = spans[char_end - 1].2;
            if abs_col >= c0 && abs_col < c1 {
                let url: String = spans[char_start..char_end].iter().map(|&(ch, _, _)| ch).collect();
                if url.len() > "http://".len() {
                    return Some((url, c0, c1));
                }
            }
        }

        search_from = if char_end < char_byte_offsets.len() {
            char_byte_offsets[char_end]
        } else {
            text.len()
        };
    }
    None
}

/// 根据用户在当前显示网格中的框选子范围，计算新的 `TerminalCrop`。
/// 若框选底边贴近当前有效输出底部（距离 <= 2 行），自动切换为 `FromBottom` 滚动跟随裁剪！
pub fn build_crop_from_grid_selection(
    snap: &TerminalSnapshot,
    cur_rs: usize,
    cur_cs: usize,
    sel_rel_row_start: usize,
    sel_rel_row_end: usize,
    sel_rel_col_start: usize,
    sel_rel_col_end: usize,
) -> TerminalCrop {
    let abs_rs = (cur_rs + sel_rel_row_start).min(snap.rows.saturating_sub(1));
    let abs_re = (cur_rs + sel_rel_row_end).clamp(abs_rs + 1, snap.rows);
    let abs_cs = (cur_cs + sel_rel_col_start).min(snap.cols.saturating_sub(1));
    let abs_ce = (cur_cs + sel_rel_col_end).clamp(abs_cs + 1, snap.cols);

    let eff_last_excl = (effective_last_row(snap) + 1).min(snap.rows);
    let anchor = if abs_re + 2 >= eff_last_excl {
        let bottom_margin = eff_last_excl.saturating_sub(abs_re);
        CropRowAnchor::FromBottom {
            row_count: (abs_re - abs_rs).max(1),
            bottom_margin,
        }
    } else {
        CropRowAnchor::Absolute {
            row_start: abs_rs,
            row_end: abs_re,
        }
    };

    TerminalCrop {
        col_start: abs_cs,
        col_end: abs_ce,
        anchor,
    }
}

/// 将终端中的连续 `ColorSpan` 拆分为像素严格对齐的渲染片段：
/// - 连续 ASCII 子串合并为一段（在等宽字体下 100% 精确等于 `len * cell_w`）；
/// - 中文/全角及非 ASCII 符号按精确列号逐字定位，彻底消除字体回退导致的水平累计漂移。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionedRun {
    pub col: usize,
    pub col_width: usize,
    pub text: String,
    pub is_single_wide_or_non_ascii: bool,
}

pub fn split_positioned_runs(span: &ColorSpan) -> Vec<PositionedRun> {
    let mut runs = Vec::new();
    let mut cur_col = span.start_col;
    let mut ascii_start = cur_col;
    let mut ascii_buf = String::new();

    for ch in span.text.chars() {
        if ch.is_ascii() {
            if ascii_buf.is_empty() {
                ascii_start = cur_col;
            }
            ascii_buf.push(ch);
            cur_col += 1;
        } else {
            if !ascii_buf.is_empty() {
                let len = ascii_buf.len();
                runs.push(PositionedRun {
                    col: ascii_start,
                    col_width: len,
                    text: std::mem::take(&mut ascii_buf),
                    is_single_wide_or_non_ascii: false,
                });
            }
            let w = char_display_cols(ch);
            let mut single = String::new();
            single.push(ch);
            runs.push(PositionedRun {
                col: cur_col,
                col_width: w,
                text: single,
                is_single_wide_or_non_ascii: true,
            });
            cur_col += w;
        }
    }

    if !ascii_buf.is_empty() {
        let len = ascii_buf.len();
        runs.push(PositionedRun {
            col: ascii_start,
            col_width: len,
            text: ascii_buf,
            is_single_wide_or_non_ascii: false,
        });
    }
    runs
}

/// 估算非 ASCII 字符在终端网格中的列宽（CJK 全角为 2 列，其余符号为 1 列）。
pub fn char_display_cols(ch: char) -> usize {
    let cp = ch as u32;
    let is_wide = (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE19).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x20000..=0x2FFFD).contains(&cp)
        || (0x30000..=0x3FFFD).contains(&cp);
    if is_wide { 2 } else { 1 }
}

/// 在目标终端开启 `ENABLE_VIRTUAL_TERMINAL_INPUT`（如 Claude Code / Node.js TUI / Vim / WSL）时，
/// 将 Win32 特殊虚拟键码翻译为标准 ANSI VT 转义序列。
pub fn vt_sequence_for_vk(vk: u16, ctrl: bool, shift: bool) -> Option<&'static str> {
    match vk {
        0x26 => Some(if ctrl { "\x1b[1;5A" } else { "\x1b[A" }), // VK_UP
        0x28 => Some(if ctrl { "\x1b[1;5B" } else { "\x1b[B" }), // VK_DOWN
        0x27 => Some(if ctrl { "\x1b[1;5C" } else { "\x1b[C" }), // VK_RIGHT
        0x25 => Some(if ctrl { "\x1b[1;5D" } else { "\x1b[D" }), // VK_LEFT
        0x24 => Some("\x1b[H"),                                  // VK_HOME
        0x23 => Some("\x1b[F"),                                  // VK_END
        0x2D => Some("\x1b[2~"),                                 // VK_INSERT
        0x2E => Some("\x1b[3~"),                                 // VK_DELETE
        0x21 => Some("\x1b[5~"),                                 // VK_PRIOR (PgUp)
        0x22 => Some("\x1b[6~"),                                 // VK_NEXT (PgDn)
        0x09 if shift => Some("\x1b[Z"),                         // Shift+Tab (BackTab)
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_snap(cols: usize, rows: usize, lines: &[&str], cursor_row: usize) -> TerminalSnapshot {
        let mut raw = vec![
            RawCell {
                ch: b' ' as u16,
                attr: 7,
            };
            cols * rows
        ];
        for (r, &line) in lines.iter().enumerate().take(rows) {
            let mut c = 0usize;
            for ch in line.chars() {
                if c >= cols {
                    break;
                }
                let is_cjk = (ch as u32) >= 0x4E00 && (ch as u32) <= 0x9FFF;
                if is_cjk && c + 1 < cols {
                    raw[r * cols + c] = RawCell {
                        ch: ch as u16,
                        attr: 14 | COMMON_LVB_LEADING_BYTE,
                    };
                    raw[r * cols + c + 1] = RawCell {
                        ch: ch as u16,
                        attr: 14 | COMMON_LVB_TRAILING_BYTE,
                    };
                    c += 2;
                } else {
                    raw[r * cols + c] = RawCell {
                        ch: ch as u16,
                        attr: 10,
                    };
                    c += 1;
                }
            }
        }
        TerminalSnapshot {
            title: "test".to_string(),
            cols,
            rows,
            viewport_top_row: 0,
            viewport_rows: rows,
            cursor_col: 0,
            cursor_row,
            palette: DEFAULT_PALETTE_RGB,
            raw_cells: raw,
            content_hash: 0,
            alive: true,
            has_native_history: false,
            history_anchor: 0,
        }
    }

    #[test]
    fn cjk_trailing_bytes_are_not_duplicated() {
        let snap = make_snap(20, 4, &["你好abc", "世界"], 1);
        let lines = extract_lines(&snap, 0, 2, 0, 20);
        assert_eq!(lines[0].plain, "你好abc");
        assert_eq!(lines[1].plain, "世界");
        assert_eq!(lines[0].spans.len(), 2); // 黄色中文段 + 绿色英文段
        assert_eq!(lines[0].spans[0].col_width, 4); // 两个中文占 4 列
        assert_eq!(lines[0].spans[1].start_col, 4);
    }

    #[test]
    fn crop_near_bottom_anchors_to_tail_and_follows_new_output() {
        let snap1 = make_snap(20, 10, &["line0", "line1", "line2", "line3", "line4"], 4);
        // 用户框选第 3..5 行（贴近底部 line4）
        let crop = build_crop_from_grid_selection(&snap1, 0, 0, 3, 5, 0, 10);
        assert!(matches!(crop.anchor, CropRowAnchor::FromBottom { row_count: 2, bottom_margin: 0 }));

        // 当终端新输出两行后，FromBottom 自动滚到最新的 line5..line6
        let snap2 = make_snap(
            20,
            10,
            &["line0", "line1", "line2", "line3", "line4", "line5", "line6"],
            6,
        );
        let text = extract_plain_text_scrolled(&snap2, Some(crop), true, 10, 0);
        assert_eq!(text, "line5\r\nline6");
    }

    #[test]
    fn crop_top_region_locks_absolute_rows() {
        let snap = make_snap(20, 10, &["HEADER", "body1", "body2", "body3", "body4", "tail"], 5);
        let crop = build_crop_from_grid_selection(&snap, 0, 0, 0, 1, 0, 6);
        assert_eq!(
            crop.anchor,
            CropRowAnchor::Absolute {
                row_start: 0,
                row_end: 1
            }
        );
        assert_eq!(extract_plain_text_scrolled(&snap, Some(crop), true, 10, 0), "HEADER");
    }

    #[test]
    fn positioned_runs_align_mixed_cjk_and_ascii_columns_exactly() {
        let span = ColorSpan {
            start_col: 2,
            col_width: 9,
            fg_idx: 7,
            bg_idx: 0,
            text: "hi你好!a".to_string(),
        };
        let runs = split_positioned_runs(&span);
        assert_eq!(runs.len(), 4);
        assert_eq!((runs[0].col, runs[0].col_width, runs[0].text.as_str()), (2, 2, "hi"));
        assert_eq!((runs[1].col, runs[1].col_width, runs[1].text.as_str()), (4, 2, "你"));
        assert_eq!((runs[2].col, runs[2].col_width, runs[2].text.as_str()), (6, 2, "好"));
        assert_eq!((runs[3].col, runs[3].col_width, runs[3].text.as_str()), (8, 2, "!a"));
    }

    #[test]
    fn vt_sequence_maps_arrows_and_backtab() {
        assert_eq!(vt_sequence_for_vk(0x26, false, false), Some("\x1b[A"));
        assert_eq!(vt_sequence_for_vk(0x27, true, false), Some("\x1b[1;5C"));
        assert_eq!(vt_sequence_for_vk(0x2E, false, false), Some("\x1b[3~"));
        assert_eq!(vt_sequence_for_vk(0x09, false, true), Some("\x1b[Z"));
        assert_eq!(vt_sequence_for_vk(0x41, false, false), None);
    }

    #[test]
    fn scrollback_tracker_captures_conpty_scrolled_lines_with_fixed_footer() {
        let mut tracker = ScrollbackTracker::new();
        let f1 = make_snap(
            20,
            6,
            &["L0", "L1", "L2", "L3", "---", "> prompt"],
            5,
        );
        let s1 = tracker.integrate(f1);
        assert_eq!(s1.rows, 6);
        assert_eq!(s1.history_anchor, 0);

        // 内容区向上滚出 2 行（L0, L1），底部两行固定底栏不变
        let f2 = make_snap(
            20,
            6,
            &["L2", "L3", "L4", "L5", "---", "> prompt"],
            5,
        );
        let s2 = tracker.integrate(f2);
        assert_eq!(s2.rows, 8);
        assert_eq!(s2.viewport_top_row, 2);
        assert_eq!(s2.history_anchor, 2);
        let lines = extract_lines(&s2, 0, 8, 0, 20);
        assert_eq!(lines[0].plain, "L0");
        assert_eq!(lines[1].plain, "L1");
        assert_eq!(lines[2].plain, "L2");
        assert_eq!(lines[5].plain, "L5");

        // 顶部未移动的渐进输出不应误判为滚出历史
        let mut tracker2 = ScrollbackTracker::new();
        let g1 = make_snap(20, 6, &["A", "B", "", "", "", ""], 1);
        let _ = tracker2.integrate(g1);
        let g2 = make_snap(20, 6, &["A", "B", "C", "", "", ""], 2);
        let res = tracker2.integrate(g2);
        assert_eq!(res.rows, 6);
        assert_eq!(res.history_anchor, 0);
    }

    #[test]
    fn visible_grid_scroll_offset_moves_window_and_clamps() {
        let snap = make_snap(
            20,
            8,
            &["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7"],
            7,
        );
        let bottom = resolve_visible_grid_scrolled(&snap, None, true, 3, 0);
        assert_eq!((bottom.row_start, bottom.row_end, bottom.max_scroll), (5, 8, 5));

        let mid = resolve_visible_grid_scrolled(&snap, None, true, 3, 2);
        assert_eq!((mid.row_start, mid.row_end, mid.scroll_offset), (3, 6, 2));

        let top = resolve_visible_grid_scrolled(&snap, None, true, 3, 99);
        assert_eq!((top.row_start, top.row_end, top.scroll_offset), (0, 3, 5));
    }

    #[test]
    fn selection_extracts_cjk_and_multiline_and_finds_word_and_url() {
        let snap = make_snap(
            40,
            3,
            &[
                "open https://example.com/a?x=1. ok",
                "hi你好world",
                "tail_line_42",
            ],
            2,
        );
        // 跨行选区：第 1 行从第 2 列('你')到第 2 行第 4 列("tail")
        let sel = TerminalSelection {
            anchor_row: 1,
            anchor_col: 2,
            active_row: 2,
            active_col: 4,
        };
        assert_eq!(extract_selection_text(&snap, sel), "你好world\r\ntail");

        // 起点落在全角右半格(col=3)也应完整包含'你'
        let sel_half = TerminalSelection {
            anchor_row: 1,
            anchor_col: 3,
            active_row: 1,
            active_col: 6,
        };
        assert_eq!(extract_selection_text(&snap, sel_half), "你好");

        // 单词与 URL 定位
        let (url, uc0, uc1) = find_url_at(&snap, 0, 10).expect("should detect url");
        assert_eq!(url, "https://example.com/a?x=1");
        assert_eq!((uc0, uc1), (5, 30));

        let word = find_word_col_bounds(&snap, 2, 5).expect("should detect word");
        assert_eq!(word, (0, 12));
    }
}
