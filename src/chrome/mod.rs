//! Chrome Manifest V3 扩展本地 WebSocket 桥接（纯 std 实现 RFC 6455，零第三方依赖）。
//!
//! 负责：
//! 1. 监听本机回环 `127.0.0.1:43827`（严格校验 `Origin: chrome-extension://` 防跨站连接）；
//! 2. 接收扩展通过 `tabCapture` 推送的高清无损 RGBA 局部/整页帧并通知对应浮窗刷新；
//! 3. 将浮窗双击交互态下的滚轮、点击、划选复制与键盘/中文输入回传给后台目标标签页。

use std::{
    collections::{HashMap, VecDeque},
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

use crate::capture::wgc::{WM_APP_CAPTURE_CLOSED, WM_APP_FRAME_READY};

/// 默认本地 WebSocket 监听端口（仅绑定 `127.0.0.1`）。
pub const CHROME_WS_PORT: u16 = 43827;

/// Chrome 扩展控制事件通知（发往 host_hwnd，由主线程拉取 `ChromeBridge::drain_events()`）。
pub const WM_APP_CHROME_EVENT: u32 = WM_APP + 241;

/// 二进制 RGBA 帧魔数。
const FRAME_MAGIC: &[u8; 4] = b"PCFR";
const MAX_FRAME_DIM: u32 = 4096;
const MAX_WS_PAYLOAD: usize = 64 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// 从 Chrome 扩展接收的一帧原始 RGBA 图像。
#[derive(Debug, Clone)]
pub struct ChromeRawFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Chrome 扩展同步过来的单个标签页元数据（按活跃度排序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeTabInfo {
    pub tab_id: u32,
    pub title: String,
    pub url: String,
    pub active: bool,
    pub capturing: bool,
    pub last_accessed: u64,
}

/// 扩展向 PinCrop 主线程投递的控制事件。
#[derive(Debug, Clone)]
pub enum ChromeBridgeEvent {
    StartTab {
        tab_id: u32,
        title: String,
        url: String,
        width: u32,
        height: u32,
    },
    UpdateTab {
        tab_id: u32,
        title: String,
    },
    StopTab {
        tab_id: u32,
    },
    ClipboardText {
        text: String,
    },
    TabsUpdated {
        tabs: Vec<ChromeTabInfo>,
        /// 扩展上报的 `pick-region` 当前实际快捷键（`None` 表示旧版扩展未上报；`Some("")` 表示用户已清空）。
        pick_shortcut: Option<String>,
    },
    ConnectionChanged(bool),
}

/// 浮窗与管理面板向 Chrome 扩展下发的后台交互/控制命令。
#[derive(Debug, Clone)]
pub enum ChromeTabCommand {
    ListTabs,
    StopTab {
        tab_id: u32,
    },
    FocusTab {
        tab_id: u32,
    },
    FocusForCapture {
        tab_id: u32,
    },
    ReselectTab {
        tab_id: u32,
    },
    SetCursorCapture {
        tab_id: u32,
        enabled: bool,
    },
    Wheel {
        tab_id: u32,
        nx: f32,
        ny: f32,
        dx: f32,
        dy: f32,
    },
    Click {
        tab_id: u32,
        nx: f32,
        ny: f32,
        button: u8,
        detail: u8,
    },
    DragSelect {
        tab_id: u32,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    },
    Copy {
        tab_id: u32,
    },
    Key {
        tab_id: u32,
        vk: u16,
        ctrl: bool,
        alt: bool,
        shift: bool,
    },
    Text {
        tab_id: u32,
        text: String,
    },
}

struct TabTarget {
    notify_hwnd_raw: usize,
    paused: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<ChromeRawFrame>>>,
}

struct ActiveWriter {
    conn_id: u64,
    stream: TcpStream,
}

struct SharedBridge {
    host_hwnd_raw: usize,
    connected: AtomicBool,
    active_conn_id: AtomicU64,
    frame_seq: AtomicU64,
    writer: Mutex<Option<ActiveWriter>>,
    events: Mutex<VecDeque<ChromeBridgeEvent>>,
    tabs: Mutex<HashMap<u32, TabTarget>>,
    /// 尚未创建窗口前提前到达的首帧暂存区（避免首帧在建窗瞬间丢失）。
    early_frames: Mutex<HashMap<u32, ChromeRawFrame>>,
}

impl SharedBridge {
    fn push_event(&self, ev: ChromeBridgeEvent) {
        if let Ok(mut q) = self.events.lock() {
            q.push_back(ev);
        }
        if self.host_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.host_hwnd_raw as *mut _)),
                    WM_APP_CHROME_EVENT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    fn deliver_frame(&self, tab_id: u32, width: u32, height: u32, rgba: Vec<u8>) {
        let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = ChromeRawFrame {
            seq,
            width,
            height,
            rgba,
        };

        let target = self.tabs.lock().ok().and_then(|map| {
            map.get(&tab_id)
                .map(|t| (t.notify_hwnd_raw, Arc::clone(&t.paused), Arc::clone(&t.slot)))
        });

        if let Some((hwnd_raw, paused, slot)) = target {
            if paused.load(Ordering::Acquire) {
                return;
            }
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(frame);
            }
            if hwnd_raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_FRAME_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        } else if let Ok(mut early) = self.early_frames.lock() {
            if early.len() > 16 {
                early.clear();
            }
            early.insert(tab_id, frame);
        }
    }

    fn notify_tab_closed(&self, tab_id: u32) {
        let hwnd_raw = self
            .tabs
            .lock()
            .ok()
            .and_then(|map| map.get(&tab_id).map(|t| t.notify_hwnd_raw));
        if let Ok(mut early) = self.early_frames.lock() {
            early.remove(&tab_id);
        }
        if let Some(raw) = hwnd_raw {
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut _)),
                        WM_APP_CAPTURE_CLOSED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    fn send_ws_text(&self, json: &str) -> bool {
        let mut guard = match self.writer.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let Some(active) = guard.as_mut() else {
            return false;
        };
        let frame = encode_ws_server_frame(0x1, json.as_bytes());
        if active.stream.write_all(&frame).is_ok() {
            let _ = active.stream.flush();
            true
        } else {
            *guard = None;
            self.connected.store(false, Ordering::Release);
            false
        }
    }

    fn send_ws_pong(&self, conn_id: u64, payload: &[u8]) {
        if let Ok(mut guard) = self.writer.lock() {
            if let Some(active) = guard.as_mut() {
                if active.conn_id == conn_id {
                    let frame = encode_ws_server_frame(0xA, payload);
                    let _ = active.stream.write_all(&frame);
                }
            }
        }
    }
}

/// PinCrop 与 Chrome 扩展通信的本地 WebSocket 桥接服务。
pub struct ChromeBridge {
    shared: Arc<SharedBridge>,
    stop: Arc<AtomicBool>,
    listen_port: u16,
    thread: Option<thread::JoinHandle<()>>,
}

impl ChromeBridge {
    /// 启动本地 WebSocket 监听（端口被占用时返回空闲实例，不阻塞主程序启动）。
    pub fn start(host_hwnd: HWND, port: u16) -> Self {
        let shared = Arc::new(SharedBridge {
            host_hwnd_raw: host_hwnd.0 as usize,
            connected: AtomicBool::new(false),
            active_conn_id: AtomicU64::new(0),
            frame_seq: AtomicU64::new(0),
            writer: Mutex::new(None),
            events: Mutex::new(VecDeque::new()),
            tabs: Mutex::new(HashMap::new()),
            early_frames: Mutex::new(HashMap::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let listener = match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[PinCrop ChromeBridge] 绑定 127.0.0.1:{port} 失败: {e}");
                return Self {
                    shared,
                    stop,
                    listen_port: 0,
                    thread: None,
                };
            }
        };
        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        let _ = listener.set_nonblocking(true);

        let t_shared = Arc::clone(&shared);
        let t_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("pincrop-chrome-ws".to_string())
            .spawn(move || {
                while !t_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            let s_shared = Arc::clone(&t_shared);
                            let s_stop = Arc::clone(&t_stop);
                            let _ = thread::Builder::new()
                                .name("pincrop-chrome-conn".to_string())
                                .spawn(move || handle_client(stream, s_shared, s_stop));
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(40));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .ok();

        Self {
            shared,
            stop,
            listen_port: actual_port,
            thread: handle,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }

    pub fn port(&self) -> u16 {
        self.listen_port
    }

    /// 取出全部待处理的扩展控制事件（由主线程在收到 `WM_APP_CHROME_EVENT` 时调用）。
    pub fn drain_events(&self) -> Vec<ChromeBridgeEvent> {
        let Ok(mut q) = self.shared.events.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }

    /// 注册某个 Chrome 标签页浮窗的帧接收槽，并立即带出可能已先到达的首帧。
    pub fn register_tab(
        &self,
        tab_id: u32,
        notify_hwnd: HWND,
        paused: Arc<AtomicBool>,
    ) -> Arc<Mutex<Option<ChromeRawFrame>>> {
        let early = self
            .shared
            .early_frames
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&tab_id));
        let slot = Arc::new(Mutex::new(early));
        if let Ok(mut map) = self.shared.tabs.lock() {
            map.insert(
                tab_id,
                TabTarget {
                    notify_hwnd_raw: notify_hwnd.0 as usize,
                    paused,
                    slot: Arc::clone(&slot),
                },
            );
        }
        slot
    }

    /// 注销标签页订阅，并可选通知扩展停止捕获。
    pub fn unregister_tab(&self, tab_id: u32, notify_extension_stop: bool) {
        if let Ok(mut map) = self.shared.tabs.lock() {
            map.remove(&tab_id);
        }
        if let Ok(mut early) = self.shared.early_frames.lock() {
            early.remove(&tab_id);
        }
        if notify_extension_stop {
            let _ = self.send_command(ChromeTabCommand::StopTab { tab_id });
        }
    }

    /// 向已连接的 Chrome 扩展下发交互/控制命令。
    pub fn send_command(&self, cmd: ChromeTabCommand) -> bool {
        let json = serialize_command_json(&cmd);
        self.shared.send_ws_text(&json)
    }

    /// 主动向已连接的 Chrome 扩展拉取一次最新标签页列表。
    pub fn request_tabs_list(&self) -> bool {
        self.send_command(ChromeTabCommand::ListTabs)
    }
}

impl Drop for ChromeBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.shared.writer.lock() {
            *guard = None;
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn handle_client(mut stream: TcpStream, shared: Arc<SharedBridge>, stop: Arc<AtomicBool>) {
    // Windows Winsock 下 accept() 会继承 listener 的非阻塞标志，必须恢复阻塞模式才能使 read_timeout 生效、杜绝空转吃满 CPU
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    if !perform_ws_handshake(&mut stream) {
        return;
    }

    let Ok(writer_clone) = stream.try_clone() else {
        return;
    };
    let conn_id = shared.active_conn_id.fetch_add(1, Ordering::AcqRel) + 1;
    if let Ok(mut w) = shared.writer.lock() {
        *w = Some(ActiveWriter {
            conn_id,
            stream: writer_clone,
        });
    }
    shared.connected.store(true, Ordering::Release);
    shared.push_event(ChromeBridgeEvent::ConnectionChanged(true));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));

    let mut frag_opcode: Option<u8> = None;
    let mut frag_buf: Vec<u8> = Vec::new();

    while !stop.load(Ordering::Acquire) {
        match read_ws_client_frame(&mut stream) {
            WsReadResult::Timeout => continue,
            WsReadResult::Closed => break,
            WsReadResult::Frame {
                fin,
                opcode,
                payload,
            } => match opcode {
                0x8 => break, // Close
                0x9 => shared.send_ws_pong(conn_id, &payload),
                0xA => {} // Pong
                0x1 | 0x2 => {
                    if fin {
                        frag_opcode = None;
                        frag_buf.clear();
                        dispatch_ws_message(&shared, opcode, payload);
                    } else {
                        frag_opcode = Some(opcode);
                        frag_buf = payload;
                    }
                }
                0x0 => {
                    if let Some(op) = frag_opcode {
                        if frag_buf.len().saturating_add(payload.len()) > MAX_WS_PAYLOAD {
                            break;
                        }
                        frag_buf.extend_from_slice(&payload);
                        if fin {
                            let full = std::mem::take(&mut frag_buf);
                            frag_opcode = None;
                            dispatch_ws_message(&shared, op, full);
                        }
                    }
                }
                _ => {}
            },
        }
    }

    // 仅当本连接仍是最新活跃连接时才重置连接标志
    if shared.active_conn_id.load(Ordering::Acquire) == conn_id {
        shared.connected.store(false, Ordering::Release);
        if let Ok(mut w) = shared.writer.lock() {
            if w.as_ref().is_some_and(|a| a.conn_id == conn_id) {
                *w = None;
            }
        }
        shared.push_event(ChromeBridgeEvent::ConnectionChanged(false));
    }
}

fn dispatch_ws_message(shared: &SharedBridge, opcode: u8, payload: Vec<u8>) {
    if opcode == 0x2 {
        if let Some((tab_id, w, h, rgba)) = parse_binary_rgba_frame(payload) {
            shared.deliver_frame(tab_id, w, h, rgba);
        }
    } else if opcode == 0x1 {
        if let Ok(text) = String::from_utf8(payload) {
            if let Some(ev) = parse_client_event_json(&text) {
                match &ev {
                    ChromeBridgeEvent::StopTab { tab_id } => {
                        shared.notify_tab_closed(*tab_id);
                    }
                    _ => shared.push_event(ev),
                }
            }
        }
    }
}

/// 解析紧凑二进制 RGBA 视频帧：`[b"PCFR"][tab_id u32 LE][w u32 LE][h u32 LE][rgba...]`。
pub fn parse_binary_rgba_frame(mut payload: Vec<u8>) -> Option<(u32, u32, u32, Vec<u8>)> {
    if payload.len() < 16 || &payload[0..4] != FRAME_MAGIC {
        return None;
    }
    let tab_id = u32::from_le_bytes(payload[4..8].try_into().ok()?);
    let width = u32::from_le_bytes(payload[8..12].try_into().ok()?);
    let height = u32::from_le_bytes(payload[12..16].try_into().ok()?);
    if width == 0 || height == 0 || width > MAX_FRAME_DIM || height > MAX_FRAME_DIM {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if payload.len() != 16 + expected {
        return None;
    }
    let rgba = payload.split_off(16);
    Some((tab_id, width, height, rgba))
}

fn is_allowed_extension_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    lower.starts_with("chrome-extension://")
        || lower.starts_with("edge-extension://")
        || lower.starts_with("extension://")
}

fn perform_ws_handshake(stream: &mut TcpStream) -> bool {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    while buf.len() < 8192 {
        match stream.read(&mut chunk) {
            Ok(0) => return false,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    let Ok(req) = std::str::from_utf8(&buf) else {
        return false;
    };

    let mut ws_key: Option<String> = None;
    let mut origin: Option<String> = None;
    for line in req.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(val.trim().to_string());
            } else if name.eq_ignore_ascii_case("origin") {
                origin = Some(val.trim().to_string());
            }
        }
    }

    let Some(key) = ws_key.filter(|k| !k.is_empty()) else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        return false;
    };
    let origin_ok = origin
        .as_deref()
        .is_some_and(is_allowed_extension_origin);
    if !origin_ok {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n");
        return false;
    }

    let accept = compute_ws_accept_key(&key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).is_ok()
}

enum WsReadResult {
    Timeout,
    Closed,
    Frame {
        fin: bool,
        opcode: u8,
        payload: Vec<u8>,
    },
}

fn read_exact_or_timeout(stream: &mut TcpStream, buf: &mut [u8], allow_first_timeout: bool) -> Result<(), bool> {
    let mut pos = 0usize;
    while pos < buf.len() {
        match stream.read(&mut buf[pos..]) {
            Ok(0) => return Err(false),
            Ok(n) => pos += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if pos == 0 && allow_first_timeout {
                    return Err(true);
                }
                continue;
            }
            Err(_) => return Err(false),
        }
    }
    Ok(())
}

fn read_ws_client_frame(stream: &mut TcpStream) -> WsReadResult {
    let mut hdr = [0u8; 2];
    match read_exact_or_timeout(stream, &mut hdr, true) {
        Ok(()) => {}
        Err(true) => return WsReadResult::Timeout,
        Err(false) => return WsReadResult::Closed,
    }
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let len_code = hdr[1] & 0x7F;

    let payload_len: usize = if len_code <= 125 {
        len_code as usize
    } else if len_code == 126 {
        let mut ext = [0u8; 2];
        if read_exact_or_timeout(stream, &mut ext, false).is_err() {
            return WsReadResult::Closed;
        }
        u16::from_be_bytes(ext) as usize
    } else {
        let mut ext = [0u8; 8];
        if read_exact_or_timeout(stream, &mut ext, false).is_err() {
            return WsReadResult::Closed;
        }
        u64::from_be_bytes(ext) as usize
    };

    if payload_len > MAX_WS_PAYLOAD {
        return WsReadResult::Closed;
    }

    let mut mask = [0u8; 4];
    if masked && read_exact_or_timeout(stream, &mut mask, false).is_err() {
        return WsReadResult::Closed;
    }

    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 && read_exact_or_timeout(stream, &mut payload, false).is_err() {
        return WsReadResult::Closed;
    }

    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
    }

    WsReadResult::Frame {
        fin,
        opcode,
        payload,
    }
}

/// 编码服务端发往客户端的 RFC 6455 帧（服务端帧不加掩码）。
pub fn encode_ws_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(len + 10);
    out.push(0x80 | (opcode & 0x0F));
    if len <= 125 {
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// RFC 6455 `Sec-WebSocket-Accept` 计算（标准 SHA-1 + Base64）。
pub fn compute_ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&input);
    base64_encode(&digest)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ============================================================================
// 轻量 JSON 序列化与解析（零外部依赖，完整支持中文与转义）
// ============================================================================

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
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
    out
}

pub fn serialize_command_json(cmd: &ChromeTabCommand) -> String {
    match cmd {
        ChromeTabCommand::ListTabs => r#"{"type":"list_tabs"}"#.to_string(),
        ChromeTabCommand::StopTab { tab_id } => {
            format!(r#"{{"type":"stop_tab","tabId":{tab_id}}}"#)
        }
        ChromeTabCommand::FocusTab { tab_id } => {
            format!(r#"{{"type":"focus_tab","tabId":{tab_id}}}"#)
        }
        ChromeTabCommand::FocusForCapture { tab_id } => {
            format!(r#"{{"type":"focus_for_capture","tabId":{tab_id}}}"#)
        }
        ChromeTabCommand::ReselectTab { tab_id } => {
            format!(r#"{{"type":"reselect_tab","tabId":{tab_id}}}"#)
        }
        ChromeTabCommand::SetCursorCapture { tab_id, enabled } => {
            format!(r#"{{"type":"set_cursor","tabId":{tab_id},"enabled":{enabled}}}"#)
        }
        ChromeTabCommand::Wheel {
            tab_id,
            nx,
            ny,
            dx,
            dy,
        } => {
            format!(
                r#"{{"type":"wheel","tabId":{tab_id},"nx":{nx:.5},"ny":{ny:.5},"dx":{dx:.2},"dy":{dy:.2}}}"#
            )
        }
        ChromeTabCommand::Click {
            tab_id,
            nx,
            ny,
            button,
            detail,
        } => {
            format!(
                r#"{{"type":"click","tabId":{tab_id},"nx":{nx:.5},"ny":{ny:.5},"button":{button},"detail":{detail}}}"#
            )
        }
        ChromeTabCommand::DragSelect {
            tab_id,
            x0,
            y0,
            x1,
            y1,
        } => {
            format!(
                r#"{{"type":"drag_select","tabId":{tab_id},"x0":{x0:.5},"y0":{y0:.5},"x1":{x1:.5},"y1":{y1:.5}}}"#
            )
        }
        ChromeTabCommand::Copy { tab_id } => {
            format!(r#"{{"type":"copy","tabId":{tab_id}}}"#)
        }
        ChromeTabCommand::Key {
            tab_id,
            vk,
            ctrl,
            alt,
            shift,
        } => {
            format!(
                r#"{{"type":"key","tabId":{tab_id},"vk":{vk},"ctrl":{ctrl},"alt":{alt},"shift":{shift}}}"#
            )
        }
        ChromeTabCommand::Text { tab_id, text } => {
            format!(
                r#"{{"type":"text","tabId":{tab_id},"text":{}}}"#,
                escape_json_str(text)
            )
        }
    }
}

pub fn parse_client_event_json(raw: &str) -> Option<ChromeBridgeEvent> {
    let fields = parse_flat_json_object(raw)?;
    let kind = fields.get("type")?.as_str()?;
    match kind {
        "start_tab" => {
            let tab_id = fields.get("tabId")?.as_u32()?;
            let title = fields
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Chrome 网页")
                .to_string();
            let url = fields
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let width = fields
                .get("width")
                .and_then(|v| v.as_u32())
                .unwrap_or(640)
                .clamp(120, MAX_FRAME_DIM);
            let height = fields
                .get("height")
                .and_then(|v| v.as_u32())
                .unwrap_or(420)
                .clamp(90, MAX_FRAME_DIM);
            Some(ChromeBridgeEvent::StartTab {
                tab_id,
                title,
                url,
                width,
                height,
            })
        }
        "update_tab" => {
            let tab_id = fields.get("tabId")?.as_u32()?;
            let title = fields
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(ChromeBridgeEvent::UpdateTab { tab_id, title })
        }
        "stop_tab" => {
            let tab_id = fields.get("tabId")?.as_u32()?;
            Some(ChromeBridgeEvent::StopTab { tab_id })
        }
        "clipboard" => {
            let text = fields.get("text")?.as_str()?.to_string();
            Some(ChromeBridgeEvent::ClipboardText { text })
        }
        "tabs_list" => {
            let arr = fields.get("tabs")?.as_array()?;
            let mut tabs = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(tab_id) = obj.get("tabId").and_then(|v| v.as_u32()) else {
                    continue;
                };
                let title = obj
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未命名标签页")
                    .to_string();
                let url = obj
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let active = obj.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
                let capturing = obj
                    .get("capturing")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let last_accessed = obj
                    .get("lastAccessed")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                tabs.push(ChromeTabInfo {
                    tab_id,
                    title,
                    url,
                    active,
                    capturing,
                    last_accessed,
                });
            }
            let pick_shortcut = fields
                .get("pickShortcut")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            Some(ChromeBridgeEvent::TabsUpdated {
                tabs,
                pick_shortcut,
            })
        }
        _ => None,
    }
}

enum SimpleJsonVal {
    Str(String),
    Num(f64),
    Bool(bool),
    Array(Vec<SimpleJsonVal>),
    Object(HashMap<String, SimpleJsonVal>),
    Other,
}

impl SimpleJsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Num(n) if *n >= 0.0 && *n <= u32::MAX as f64 => Some(n.round() as u32),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) if *n >= 0.0 && n.is_finite() => Some(n.round() as u64),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[SimpleJsonVal]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&HashMap<String, SimpleJsonVal>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.peek()? != b'"' {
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
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let u2 = self.parse_hex4()?;
                            let s = String::from_utf16_lossy(&[u1, u2]);
                            out.push_str(&s);
                        } else if let Some(ch) = char::from_u32(u1 as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let s = std::str::from_utf8(slice).ok()?;
        let val = u16::from_str_radix(s, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn parse_value(&mut self, depth: u8) -> Option<SimpleJsonVal> {
        if depth > 8 {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_string().map(SimpleJsonVal::Str),
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && matches!(
                        self.bytes[self.pos],
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                    )
                {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                let num = s.parse::<f64>().ok()?;
                Some(SimpleJsonVal::Num(num))
            }
            b'{' => self.parse_object(depth + 1).map(SimpleJsonVal::Object),
            b'[' => self.parse_array(depth + 1).map(SimpleJsonVal::Array),
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && !matches!(
                        self.bytes[self.pos],
                        b',' | b'}' | b']' | b' ' | b'\r' | b'\n' | b'\t'
                    )
                {
                    self.pos += 1;
                }
                match &self.bytes[start..self.pos] {
                    b"true" => Some(SimpleJsonVal::Bool(true)),
                    b"false" => Some(SimpleJsonVal::Bool(false)),
                    _ => Some(SimpleJsonVal::Other),
                }
            }
        }
    }

    fn parse_array(&mut self, depth: u8) -> Option<Vec<SimpleJsonVal>> {
        self.skip_ws();
        if self.peek()? != b'[' {
            return None;
        }
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek()? == b']' {
                self.pos += 1;
                return Some(items);
            }
            let val = self.parse_value(depth)?;
            items.push(val);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(items);
                }
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self, depth: u8) -> Option<HashMap<String, SimpleJsonVal>> {
        self.skip_ws();
        if self.peek()? != b'{' {
            return None;
        }
        self.pos += 1;
        let mut map = HashMap::new();
        loop {
            self.skip_ws();
            if self.peek()? == b'}' {
                self.pos += 1;
                return Some(map);
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek()? != b':' {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(map);
                }
                _ => return None,
            }
        }
    }
}

fn parse_flat_json_object(raw: &str) -> Option<HashMap<String, SimpleJsonVal>> {
    let mut cur = JsonCursor {
        bytes: raw.as_bytes(),
        pos: 0,
    };
    cur.parse_object(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_key_matches_standard_vector() {
        // RFC 6455 Section 1.3 官方测试向量
        assert_eq!(
            compute_ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn origin_check_allows_only_extension_schemes() {
        assert!(is_allowed_extension_origin(
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop"
        ));
        assert!(is_allowed_extension_origin("edge-extension://test-id"));
        assert!(!is_allowed_extension_origin("https://evil.example.com"));
        assert!(!is_allowed_extension_origin("http://localhost:8080"));
        assert!(!is_allowed_extension_origin(""));
    }

    #[test]
    fn binary_rgba_frame_parses_header_and_validates_length() {
        let mut raw = Vec::new();
        raw.extend_from_slice(FRAME_MAGIC);
        raw.extend_from_slice(&42u32.to_le_bytes());
        raw.extend_from_slice(&2u32.to_le_bytes());
        raw.extend_from_slice(&3u32.to_le_bytes());
        raw.extend_from_slice(&vec![0xAAu8; 2 * 3 * 4]);

        let (tab_id, w, h, pixels) = parse_binary_rgba_frame(raw).expect("valid frame");
        assert_eq!((tab_id, w, h, pixels.len()), (42, 2, 3, 24));

        // 截断或非法魔数应安全拒绝
        assert!(parse_binary_rgba_frame(b"BAD!123456789012".to_vec()).is_none());
    }

    #[test]
    fn json_event_parser_handles_chinese_escapes_and_commands() {
        let raw = r#"{"type":"start_tab","tabId":77,"title":"看板 \"实时\" \u4e2d\u6587","url":"https://a.example/x","width":800,"height":480}"#;
        let ev = parse_client_event_json(raw).expect("parse start_tab");
        match ev {
            ChromeBridgeEvent::StartTab {
                tab_id,
                title,
                url,
                width,
                height,
            } => {
                assert_eq!(tab_id, 77);
                assert_eq!(title, "看板 \"实时\" 中文");
                assert_eq!(url, "https://a.example/x");
                assert_eq!((width, height), (800, 480));
            }
            _ => panic!("unexpected event variant"),
        }

        let cmd_json = serialize_command_json(&ChromeTabCommand::Text {
            tab_id: 77,
            text: "你好\n\"世界\"".to_string(),
        });
        assert_eq!(
            cmd_json,
            r#"{"type":"text","tabId":77,"text":"你好\n\"世界\""}"#
        );
        assert_eq!(
            serialize_command_json(&ChromeTabCommand::ListTabs),
            r#"{"type":"list_tabs"}"#
        );
        assert_eq!(
            serialize_command_json(&ChromeTabCommand::FocusForCapture { tab_id: 18 }),
            r#"{"type":"focus_for_capture","tabId":18}"#
        );
    }

    #[test]
    fn json_event_parser_parses_tabs_list_with_unicode_and_booleans() {
        let raw = r#"{"type":"tabs_list","pickShortcut":"Ctrl+Shift+U","tabs":[{"tabId":101,"title":"GitHub - \"PinCrop\" 中文","url":"https://github.com/org/repo?a=1&b=2","active":true,"capturing":false,"lastAccessed":1733450000123},{"tabId":202,"title":"Bilibili","url":"https://www.bilibili.com/video/BV1","active":false,"capturing":true,"lastAccessed":1733449999000}]}"#;
        let ev = parse_client_event_json(raw).expect("parse tabs_list");
        match ev {
            ChromeBridgeEvent::TabsUpdated {
                tabs,
                pick_shortcut,
            } => {
                assert_eq!(pick_shortcut.as_deref(), Some("Ctrl+Shift+U"));
                assert_eq!(tabs.len(), 2);
                assert_eq!(tabs[0].tab_id, 101);
                assert_eq!(tabs[0].title, "GitHub - \"PinCrop\" 中文");
                assert!(tabs[0].active);
                assert!(!tabs[0].capturing);
                assert_eq!(tabs[0].last_accessed, 1_733_450_000_123);
                assert_eq!(tabs[1].tab_id, 202);
                assert!(!tabs[1].active);
                assert!(tabs[1].capturing);
            }
            _ => panic!("expected TabsUpdated"),
        }
    }

    #[test]
    fn ws_server_frame_encodes_short_and_medium_payloads() {
        let short = encode_ws_server_frame(0x1, b"hi");
        assert_eq!(short, vec![0x81, 2, b'h', b'i']);

        let med_data = vec![b'x'; 200];
        let med = encode_ws_server_frame(0x1, &med_data);
        assert_eq!(med[0], 0x81);
        assert_eq!(med[1], 126);
        assert_eq!(u16::from_be_bytes([med[2], med[3]]), 200);
        assert_eq!(med.len(), 4 + 200);
    }

    fn encode_masked_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.push(0x80 | (opcode & 0x0F));
        let len = payload.len();
        if len <= 125 {
            out.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            out.push(0x80 | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ mask[i & 3]);
        }
        out
    }

    #[test]
    fn loopback_ws_bridge_rejects_web_origin_and_exchanges_frames_with_extension() {
        let bridge = ChromeBridge::start(HWND::default(), 0);
        let port = bridge.port();
        assert!(port > 0);

        // 1. 普通网页 Origin 必须被 403 拒绝
        {
            let mut bad = TcpStream::connect(("127.0.0.1", port)).expect("connect bad");
            let req = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nOrigin: https://evil.example\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
            bad.write_all(req.as_bytes()).unwrap();
            let mut buf = [0u8; 64];
            let n = bad.read(&mut buf).unwrap();
            let resp = String::from_utf8_lossy(&buf[..n]);
            assert!(resp.starts_with("HTTP/1.1 403"));
        }

        // 2. 合法 Chrome 扩展 Origin 握手 + 双向事件与二进制 RGBA 帧验证
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect ext");
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nOrigin: chrome-extension://testpincropid\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
        client.write_all(req.as_bytes()).unwrap();
        let mut hbuf = [0u8; 256];
        let hn = client.read(&mut hbuf).unwrap();
        let hresp = String::from_utf8_lossy(&hbuf[..hn]);
        assert!(hresp.contains("101 Switching Protocols"));
        assert!(hresp.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));

        // 发送 start_tab 文本帧
        let start_json = r#"{"type":"start_tab","tabId":9,"title":"行情看板","url":"https://t.example","width":320,"height":240}"#;
        client
            .write_all(&encode_masked_client_frame(0x1, start_json.as_bytes()))
            .unwrap();

        // 注册 tab 接收槽并发送 2x2 二进制 RGBA 帧
        let slot = bridge.register_tab(9, HWND::default(), Arc::new(AtomicBool::new(false)));
        let mut frame = Vec::new();
        frame.extend_from_slice(FRAME_MAGIC);
        frame.extend_from_slice(&9u32.to_le_bytes());
        frame.extend_from_slice(&2u32.to_le_bytes());
        frame.extend_from_slice(&2u32.to_le_bytes());
        frame.extend_from_slice(&[255u8; 16]);
        client
            .write_all(&encode_masked_client_frame(0x2, &frame))
            .unwrap();

        // 等待服务端线程处理完两个入站帧
        let mut got_start = false;
        let mut got_frame = false;
        for _ in 0..40 {
            for ev in bridge.drain_events() {
                if matches!(ev, ChromeBridgeEvent::StartTab { tab_id: 9, .. }) {
                    got_start = true;
                }
            }
            if slot.lock().unwrap().as_ref().is_some_and(|f| f.width == 2 && f.height == 2) {
                got_frame = true;
            }
            if got_start && got_frame {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(got_start, "expected StartTab event");
        assert!(got_frame, "expected binary RGBA frame");
        assert!(bridge.is_connected());

        // 服务端下发滚轮命令到扩展客户端
        assert!(bridge.send_command(ChromeTabCommand::Wheel {
            tab_id: 9,
            nx: 0.5,
            ny: 0.5,
            dx: 0.0,
            dy: 120.0,
        }));
        let mut sbuf = [0u8; 256];
        let sn = client.read(&mut sbuf).unwrap();
        assert!(sn > 2);
        assert_eq!(sbuf[0], 0x81);
        let payload_len = (sbuf[1] & 0x7F) as usize;
        let payload = std::str::from_utf8(&sbuf[2..2 + payload_len]).unwrap();
        assert!(payload.contains(r#""type":"wheel""#));
        assert!(payload.contains(r#""tabId":9"#));
    }
}
