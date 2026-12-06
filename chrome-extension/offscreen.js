// PinCrop Offscreen Document：持久化托管 Chrome tabCapture 视频流与本地 WebSocket 推帧

const WS_URL = "ws://127.0.0.1:43827";
const FRAME_INTERVAL_MS = 66; // ~15fps，兼顾流畅度与低占用
const MAX_OUTPUT_EDGE = 1280;
const MAX_WS_BUFFERED_BYTES = 4 * 1024 * 1024;
const MAGIC_BYTES = [0x50, 0x43, 0x46, 0x52]; // "PCFR"

let ws = null;
let wsConnected = false;
let reconnectTimer = null;
let heartbeatTimer = null;

/**
 * tabId -> {
 *   tabId, title, url, clip: {u0,v0,u1,v1},
 *   stream, video, canvas, ctx,
 *   timer, lastW, lastH, lastHash, announced, frameCount
 * }
 */
const sessions = new Map();

function clamp01(v) {
  return Math.max(0, Math.min(1, Number.isFinite(v) ? v : 0));
}

function normalizeClip(clip) {
  if (!clip) return { u0: 0, v0: 0, u1: 1, v1: 1 };
  let u0 = clamp01(clip.u0);
  let v0 = clamp01(clip.v0);
  let u1 = clamp01(clip.u1);
  let v1 = clamp01(clip.v1);
  if (u1 - u0 < 0.01) {
    u0 = 0;
    u1 = 1;
  }
  if (v1 - v0 < 0.01) {
    v0 = 0;
    v1 = 1;
  }
  return { u0, v0, u1, v1 };
}

function notifyBgStatus() {
  try {
    chrome.runtime.sendMessage({
      target: "background",
      type: "ws_status",
      connected: wsConnected,
      activeTabIds: Array.from(sessions.keys()),
    });
  } catch (_) {}
}

function sendJson(obj) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(obj));
    return true;
  }
  return false;
}

function ensureWebSocket() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  clearTimeout(reconnectTimer);
  try {
    ws = new WebSocket(WS_URL);
    ws.binaryType = "arraybuffer";
  } catch (_) {
    scheduleReconnect();
    return;
  }

  ws.onopen = () => {
    wsConnected = true;
    sendJson({ type: "hello", version: 1 });
    clearInterval(heartbeatTimer);
    heartbeatTimer = setInterval(() => {
      if (wsConnected) {
        sendJson({ type: "ping" });
      }
    }, 20000);
    notifyBgStatus();
  };

  ws.onclose = () => {
    const wasConnected = wsConnected;
    wsConnected = false;
    ws = null;
    clearInterval(heartbeatTimer);
    heartbeatTimer = null;
    // PinCrop 断开或退出时立即停止所有本地残留采集流并还原网页状态，避免下次启动 PinCrop 自动弹出旧采集
    if (wasConnected || sessions.size > 0) {
      stopAllSessionsLocally();
    }
    notifyBgStatus();
    scheduleReconnect();
  };

  ws.onerror = () => {
    try {
      ws?.close();
    } catch (_) {}
  };

  ws.onmessage = (ev) => {
    if (typeof ev.data !== "string") return;
    let msg;
    try {
      msg = JSON.parse(ev.data);
    } catch (_) {
      return;
    }
    handlePinCropCommand(msg);
  };
}

function scheduleReconnect() {
  clearTimeout(reconnectTimer);
  reconnectTimer = setTimeout(() => {
    ensureWebSocket();
  }, 2500);
}

function mapClipPointToPage(session, nx, ny) {
  const c = session ? session.clip : { u0: 0, v0: 0, u1: 1, v1: 1 };
  return {
    nx: clamp01(c.u0 + clamp01(nx) * (c.u1 - c.u0)),
    ny: clamp01(c.v0 + clamp01(ny) * (c.v1 - c.v0)),
  };
}

function handlePinCropCommand(msg) {
  if (msg.type === "list_tabs") {
    chrome.runtime
      .sendMessage({
        target: "background",
        type: "pincrop_command",
        command: { type: "list_tabs" },
      })
      .catch?.(() => {});
    return;
  }

  const tabId = Number(msg.tabId);
  if (!Number.isFinite(tabId)) return;

  if (msg.type === "stop_tab") {
    stopSession(tabId, false);
    chrome.runtime.sendMessage({ target: "background", type: "session_stopped", tabId }).catch?.(() => {});
    return;
  }

  const session = sessions.get(tabId);
  const forwarded = { ...msg, tabId };

  // 将裁剪帧内的相对坐标还原为完整网页视口归一化坐标 [0, 1]
  if (msg.type === "set_cursor") {
    forwarded.enabled = Boolean(msg.enabled);
    forwarded.clip = session ? session.clip : { u0: 0, v0: 0, u1: 1, v1: 1 };
  } else if (msg.type === "wheel" || msg.type === "click") {
    const p = mapClipPointToPage(session, msg.nx, msg.ny);
    forwarded.nx = p.nx;
    forwarded.ny = p.ny;
  } else if (msg.type === "drag_select") {
    const p0 = mapClipPointToPage(session, msg.x0, msg.y0);
    const p1 = mapClipPointToPage(session, msg.x1, msg.y1);
    forwarded.x0 = p0.nx;
    forwarded.y0 = p0.ny;
    forwarded.x1 = p1.nx;
    forwarded.y1 = p1.ny;
  }

  chrome.runtime
    .sendMessage({
      target: "background",
      type: "pincrop_command",
      command: forwarded,
    })
    .catch?.(() => {});
}

function announceSession(session) {
  if (!wsConnected) return;
  const vw = session.video.videoWidth || 1280;
  const vh = session.video.videoHeight || 720;
  const { outW, outH } = computeOutputRect(vw, vh, session.clip);
  const ok = sendJson({
    type: "start_tab",
    tabId: session.tabId,
    title: session.title || "Chrome 网页",
    url: session.url || "",
    width: outW,
    height: outH,
  });
  if (ok) {
    session.announced = true;
  }
}

function computeOutputRect(vw, vh, clip) {
  const sx = Math.max(0, Math.min(vw - 1, Math.round(clip.u0 * vw)));
  const sy = Math.max(0, Math.min(vh - 1, Math.round(clip.v0 * vh)));
  const sw = Math.max(16, Math.min(vw - sx, Math.round((clip.u1 - clip.u0) * vw)));
  const sh = Math.max(16, Math.min(vh - sy, Math.round((clip.v1 - clip.v0) * vh)));
  const scale = Math.min(1, MAX_OUTPUT_EDGE / Math.max(sw, sh));
  const outW = Math.max(16, Math.round(sw * scale));
  const outH = Math.max(16, Math.round(sh * scale));
  return { sx, sy, sw, sh, outW, outH };
}

// 抽样快速 FNV-1a 哈希：避免静止网页重复发送大帧
function sampleRgbaHash(data, width, height) {
  const totalBytes = data.length;
  if (totalBytes === 0) return 0;
  let hash = 2166136261 >>> 0;
  hash = Math.imul(hash ^ width, 16777619) >>> 0;
  hash = Math.imul(hash ^ height, 16777619) >>> 0;
  const pixels = width * height;
  const stridePx = Math.max(1, Math.floor(pixels / 1024));
  for (let p = 0; p < pixels; p += stridePx) {
    const off = p * 4;
    hash = Math.imul(hash ^ data[off], 16777619) >>> 0;
    hash = Math.imul(hash ^ data[off + 1], 16777619) >>> 0;
    hash = Math.imul(hash ^ data[off + 2], 16777619) >>> 0;
  }
  return hash;
}

function pumpFrame(session) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  if (ws.bufferedAmount > MAX_WS_BUFFERED_BYTES) return;
  const video = session.video;
  if (!video || video.readyState < 2 || video.videoWidth === 0 || video.videoHeight === 0) {
    return;
  }

  if (!session.announced) {
    announceSession(session);
  }

  const { sx, sy, sw, sh, outW, outH } = computeOutputRect(
    video.videoWidth,
    video.videoHeight,
    session.clip
  );

  if (session.canvas.width !== outW || session.canvas.height !== outH) {
    session.canvas.width = outW;
    session.canvas.height = outH;
  }

  try {
    session.ctx.drawImage(video, sx, sy, sw, sh, 0, 0, outW, outH);
    const imgData = session.ctx.getImageData(0, 0, outW, outH);
    const rgba = imgData.data;
    const h = sampleRgbaHash(rgba, outW, outH);

    session.frameCount += 1;
    // 静止画面跳过重复传输（每 45 帧约 3 秒保底同步一次，确保首帧/重绘无缺失）
    if (
      h === session.lastHash &&
      outW === session.lastW &&
      outH === session.lastH &&
      session.frameCount % 45 !== 0
    ) {
      return;
    }
    session.lastHash = h;
    session.lastW = outW;
    session.lastH = outH;

    const packet = new Uint8Array(16 + rgba.byteLength);
    packet[0] = MAGIC_BYTES[0];
    packet[1] = MAGIC_BYTES[1];
    packet[2] = MAGIC_BYTES[2];
    packet[3] = MAGIC_BYTES[3];
    const view = new DataView(packet.buffer);
    view.setUint32(4, session.tabId >>> 0, true);
    view.setUint32(8, outW >>> 0, true);
    view.setUint32(12, outH >>> 0, true);
    packet.set(rgba, 16);
    ws.send(packet.buffer);
  } catch (_) {}
}

async function startSession({ tabId, streamId, title, url, clip }) {
  ensureWebSocket();
  if (!wsConnected) {
    return { ok: false, error: "PinCrop 未运行或未连接，请先启动 PinCrop 后再发起投送。" };
  }
  const normClip = normalizeClip(clip);

  // 若该标签页已在捕获中且未传新 streamId，直接热更新裁剪区与标题即可，视频流不断
  const existing = sessions.get(tabId);
  if (existing && !streamId) {
    existing.clip = normClip;
    if (title) existing.title = title;
    if (url) existing.url = url;
    existing.lastHash = -1;
    announceSession(existing);
    pumpFrame(existing);
    return { ok: true, reused: true };
  }

  if (existing) {
    stopSession(tabId, false);
  }

  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({
      audio: false,
      video: {
        mandatory: {
          chromeMediaSource: "tab",
          chromeMediaSourceId: streamId,
          minWidth: 160,
          maxWidth: 2560,
          minHeight: 120,
          maxHeight: 1600,
          maxFrameRate: 20,
        },
      },
    });
  } catch (err) {
    return { ok: false, error: String(err) };
  }

  const video = document.createElement("video");
  video.muted = true;
  video.playsInline = true;
  video.autoplay = true;
  video.srcObject = stream;

  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d", { willReadFrequently: true });

  const session = {
    tabId,
    title: title || "Chrome 网页",
    url: url || "",
    clip: normClip,
    stream,
    video,
    canvas,
    ctx,
    timer: null,
    lastW: 0,
    lastH: 0,
    lastHash: -1,
    announced: false,
    frameCount: 0,
  };

  // 当用户通过 Chrome 浏览器内置控件终止共享或关闭标签页时自动清理
  for (const track of stream.getTracks()) {
    track.addEventListener("ended", () => {
      if (sessions.get(tabId) === session) {
        stopSession(tabId, true);
        chrome.runtime
          .sendMessage({ target: "background", type: "session_stopped", tabId })
          .catch?.(() => {});
      }
    });
  }

  try {
    await video.play();
  } catch (_) {}

  sessions.set(tabId, session);
  announceSession(session);
  session.timer = setInterval(() => pumpFrame(session), FRAME_INTERVAL_MS);
  // 首帧到达后尽快推出，减少等待感
  setTimeout(() => pumpFrame(session), 90);
  notifyBgStatus();
  return { ok: true };
}

function stopAllSessionsLocally() {
  for (const tabId of Array.from(sessions.keys())) {
    stopSession(tabId, false);
    chrome.runtime
      .sendMessage({ target: "background", type: "session_stopped", tabId })
      .catch?.(() => {});
  }
}

function stopSession(tabId, notifyPinCrop) {
  const session = sessions.get(tabId);
  if (!session) return;
  sessions.delete(tabId);
  if (session.timer) clearInterval(session.timer);
  try {
    for (const t of session.stream.getTracks()) {
      t.stop();
    }
  } catch (_) {}
  try {
    session.video.pause();
    session.video.srcObject = null;
  } catch (_) {}
  if (notifyPinCrop) {
    sendJson({ type: "stop_tab", tabId });
  }
  notifyBgStatus();
}

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || msg.target !== "offscreen") return;

  if (msg.type === "ping_status") {
    ensureWebSocket();
    if (ws && ws.readyState === WebSocket.CONNECTING) {
      setTimeout(() => {
        sendResponse({
          connected: wsConnected,
          activeTabIds: Array.from(sessions.keys()),
        });
      }, 150);
      return true;
    }
    sendResponse({
      connected: wsConnected,
      activeTabIds: Array.from(sessions.keys()),
    });
    return;
  }

  if (msg.type === "start_capture") {
    startSession(msg).then((res) => sendResponse(res));
    return true;
  }

  if (msg.type === "update_clip") {
    const s = sessions.get(msg.tabId);
    if (s) {
      s.clip = normalizeClip(msg.clip);
      s.lastHash = -1;
      pumpFrame(s);
    }
    sendResponse({ ok: Boolean(s) });
    return;
  }

  if (msg.type === "update_meta") {
    const s = sessions.get(msg.tabId);
    if (s) {
      if (msg.title) s.title = msg.title;
      if (msg.url) s.url = msg.url;
      sendJson({ type: "update_tab", tabId: s.tabId, title: s.title });
    }
    sendResponse({ ok: Boolean(s) });
    return;
  }

  if (msg.type === "stop_capture") {
    stopSession(msg.tabId, msg.notifyPinCrop !== false);
    sendResponse({ ok: true });
    return;
  }

  if (msg.type === "send_clipboard") {
    const ok = sendJson({ type: "clipboard", text: String(msg.text || "") });
    sendResponse({ ok });
    return;
  }

  if (msg.type === "send_tabs_list") {
    const payload = {
      type: "tabs_list",
      tabs: Array.isArray(msg.tabs) ? msg.tabs : [],
    };
    if (typeof msg.pickShortcut === "string") {
      payload.pickShortcut = msg.pickShortcut;
    }
    const ok = sendJson(payload);
    sendResponse({ ok });
    return;
  }
});

ensureWebSocket();
