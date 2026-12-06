// PinCrop MV3 Service Worker：协调 Popup、热键、Offscreen 视频捕获与目标标签页交互

const OFFSCREEN_URL = "offscreen.html";

let lastWsConnected = false;
/** tabId -> { title, url, mode, clip, showCursor } */
const activeTabs = new Map();
/** tabId -> 最近活跃时间戳（毫秒），与 chrome.tabs 的 lastAccessed 互补 */
const tabAccessTimes = new Map();
let syncTabsTimer = null;
let lastEnsureOffscreenAt = 0;

async function bootstrapOffscreenAndSync(force = false) {
  const now = Date.now();
  if (!force && now - lastEnsureOffscreenAt < 4000) {
    return;
  }
  lastEnsureOffscreenAt = now;
  try {
    const resp = await sendToOffscreen({ type: "ping_status" });
    if (resp) {
      lastWsConnected = Boolean(resp.connected);
      if (lastWsConnected) {
        await syncTabsToPinCropNow();
      }
    }
  } catch (_) {}
}

async function buildTabsPayload() {
  const allTabs = await chrome.tabs.query({});
  const focusedWin = await chrome.windows.getLastFocused().catch(() => null);
  const focusedWinId = focusedWin?.id;

  const list = allTabs
    .filter((t) => t.id != null)
    .map((t) => {
      const lastAcc = Math.max(
        Number(t.lastAccessed) || 0,
        tabAccessTimes.get(t.id) || 0
      );
      const isActive = Boolean(t.active && (focusedWinId == null || t.windowId === focusedWinId));
      return {
        tabId: t.id,
        title: String(t.title || t.url || "未命名标签页").slice(0, 180),
        url: String(t.url || "").slice(0, 320),
        active: isActive,
        capturing: activeTabs.has(t.id),
        lastAccessed: Math.floor(lastAcc),
      };
    });

  list.sort((a, b) => {
    if (a.capturing !== b.capturing) return a.capturing ? -1 : 1;
    if (a.active !== b.active) return a.active ? -1 : 1;
    if (b.lastAccessed !== a.lastAccessed) return b.lastAccessed - a.lastAccessed;
    return b.tabId - a.tabId;
  });

  return list.slice(0, 200);
}

async function readPickRegionShortcut() {
  try {
    if (typeof chrome.commands?.getAll === "function") {
      const cmds = await chrome.commands.getAll();
      const item = cmds.find((c) => c.name === "pick-region");
      if (item) {
        return String(item.shortcut || "");
      }
    }
  } catch (_) {}
  return "Alt+Shift+P";
}

async function syncTabsToPinCropNow() {
  clearTimeout(syncTabsTimer);
  syncTabsTimer = null;
  if (!lastWsConnected) return;
  try {
    const [tabs, pickShortcut] = await Promise.all([
      buildTabsPayload(),
      readPickRegionShortcut(),
    ]);
    await sendToOffscreen({ type: "send_tabs_list", tabs, pickShortcut });
  } catch (_) {}
}

function scheduleSyncTabsToPinCrop() {
  if (!lastWsConnected) {
    bootstrapOffscreenAndSync(false).catch(() => {});
    return;
  }
  clearTimeout(syncTabsTimer);
  syncTabsTimer = setTimeout(() => {
    syncTabsToPinCropNow().catch(() => {});
  }, 260);
}

async function syncCursorMaskOnTab(tabId) {
  const info = activeTabs.get(tabId);
  if (!info) return;
  try {
    await ensureContentScript(tabId);
    await chrome.tabs.sendMessage(tabId, {
      target: "content",
      type: "set_cursor_mask",
      enabled: !info.showCursor,
      clip: info.clip || { u0: 0, v0: 0, u1: 1, v1: 1 },
    });
  } catch (_) {}
}
/** tabId -> { streamId, title, url }（等待网页选区确认的预授权槽位） */
const pendingPickerTabs = new Map();

async function ensureOffscreen() {
  if (typeof chrome.runtime.getContexts === "function") {
    const contexts = await chrome.runtime.getContexts({
      contextTypes: ["OFFSCREEN_DOCUMENT"],
      documentUrls: [chrome.runtime.getURL(OFFSCREEN_URL)],
    });
    if (contexts.length > 0) return;
  }
  try {
    await chrome.offscreen.createDocument({
      url: OFFSCREEN_URL,
      reasons: ["USER_MEDIA"],
      justification: "捕获指定 Chrome 标签页实时画面并通过本地 WebSocket 推流至 PinCrop",
    });
  } catch (err) {
    if (!String(err).includes("Only a single offscreen document")) {
      throw err;
    }
  }
}

async function sendToOffscreen(msg) {
  await ensureOffscreen();
  return chrome.runtime.sendMessage({ target: "offscreen", ...msg });
}

async function ensureContentScript(tabId) {
  try {
    await chrome.scripting.executeScript({
      target: { tabId },
      files: ["selector.js"],
    });
    return true;
  } catch (_) {
    return false;
  }
}

function isRestrictedUrl(url) {
  if (!url) return true;
  return (
    url.startsWith("chrome://") ||
    url.startsWith("edge://") ||
    url.startsWith("chrome-extension://") ||
    url.startsWith("about:")
  );
}

async function acquireStreamId(tabId) {
  return new Promise((resolve, reject) => {
    chrome.tabCapture.getMediaStreamId({ targetTabId: tabId }, (streamId) => {
      if (chrome.runtime.lastError || !streamId) {
        reject(new Error(chrome.runtime.lastError?.message || "无法获取标签页捕获授权"));
      } else {
        resolve(streamId);
      }
    });
  });
}

async function captureFullTab(tab) {
  const tabId = tab.id;
  let streamId = null;
  if (!activeTabs.has(tabId)) {
    streamId = await acquireStreamId(tabId);
  }
  await ensureContentScript(tabId);
  const res = await sendToOffscreen({
    type: "start_capture",
    tabId,
    streamId,
    title: tab.title || "Chrome 网页",
    url: tab.url || "",
    clip: { u0: 0, v0: 0, u1: 1, v1: 1 },
  });
  if (res?.ok) {
    const prev = activeTabs.get(tabId);
    activeTabs.set(tabId, {
      title: tab.title || "Chrome 网页",
      url: tab.url || "",
      mode: "full",
      clip: { u0: 0, v0: 0, u1: 1, v1: 1 },
      showCursor: prev ? prev.showCursor : false,
    });
    await syncCursorMaskOnTab(tabId);
    scheduleSyncTabsToPinCrop();
  }
  return res || { ok: false, error: "Offscreen 无响应" };
}

async function startRegionPickOnTab(tab) {
  const tabId = tab.id;
  if (isRestrictedUrl(tab.url)) {
    return {
      ok: false,
      error: "浏览器内置页面不支持框选局部，请直接点击「投送完整标签页」或在普通网页上使用。",
    };
  }

  // 在用户点击手势当下立即预获取 tabCapture streamId（若该 Tab 尚未捕获），确保 100% 满足 MV3 授权要求
  let streamId = null;
  if (!activeTabs.has(tabId)) {
    streamId = await acquireStreamId(tabId);
  }

  const injected = await ensureContentScript(tabId);
  if (!injected) {
    return { ok: false, error: "无法在该页面注入选区脚本，可改用「投送完整标签页」并在浮窗内裁剪。" };
  }

  pendingPickerTabs.set(tabId, {
    streamId,
    title: tab.title || "Chrome 网页",
    url: tab.url || "",
  });

  await chrome.tabs.sendMessage(tabId, { target: "content", type: "start_picker" });
  return { ok: true };
}

async function handlePinCropCommand(cmd) {
  if (cmd.type === "list_tabs") {
    lastWsConnected = true;
    await syncTabsToPinCropNow();
    return;
  }

  const tabId = cmd.tabId;
  if (!Number.isFinite(tabId)) return;

  if (cmd.type === "focus_tab") {
    try {
      const tab = await chrome.tabs.get(tabId);
      await chrome.windows.update(tab.windowId, { focused: true });
      await chrome.tabs.update(tabId, { active: true });
      tabAccessTimes.set(tabId, Date.now());
      scheduleSyncTabsToPinCrop();
    } catch (_) {}
    return;
  }

  if (cmd.type === "focus_for_capture") {
    try {
      const tab = await chrome.tabs.get(tabId);
      await chrome.windows.update(tab.windowId, { focused: true });
      await chrome.tabs.update(tabId, { active: true });
      tabAccessTimes.set(tabId, Date.now());
      if (activeTabs.has(tabId)) {
        await startRegionPickOnTab(tab);
      } else if (!isRestrictedUrl(tab.url)) {
        const injected = await ensureContentScript(tabId);
        if (injected) {
          await chrome.tabs.sendMessage(tabId, {
            target: "content",
            type: "show_capture_hint",
          });
        }
      }
      scheduleSyncTabsToPinCrop();
    } catch (_) {}
    return;
  }

  if (cmd.type === "reselect_tab") {
    try {
      const tab = await chrome.tabs.get(tabId);
      await chrome.windows.update(tab.windowId, { focused: true });
      await chrome.tabs.update(tabId, { active: true });
      await startRegionPickOnTab(tab);
    } catch (_) {}
    return;
  }

  if (cmd.type === "set_cursor") {
    const info = activeTabs.get(tabId);
    if (info) {
      info.showCursor = Boolean(cmd.enabled);
      if (cmd.clip) info.clip = cmd.clip;
      await syncCursorMaskOnTab(tabId);
    } else {
      try {
        await ensureContentScript(tabId);
        await chrome.tabs.sendMessage(tabId, {
          target: "content",
          type: "set_cursor_mask",
          enabled: !Boolean(cmd.enabled),
          clip: cmd.clip || { u0: 0, v0: 0, u1: 1, v1: 1 },
        });
      } catch (_) {}
    }
    return;
  }

  // 其余交互命令（wheel / click / drag_select / copy / key / text）后台静默发给目标标签页
  try {
    await ensureContentScript(tabId);
    const resp = await chrome.tabs.sendMessage(tabId, {
      target: "content",
      type: "remote_command",
      command: cmd,
    });
    if (cmd.type === "copy" && resp?.text) {
      await sendToOffscreen({ type: "send_clipboard", text: resp.text });
    }
  } catch (_) {}
}

chrome.tabs.onActivated.addListener(({ tabId }) => {
  tabAccessTimes.set(tabId, Date.now());
  scheduleSyncTabsToPinCrop();
});

chrome.tabs.onCreated.addListener((tab) => {
  if (tab?.id != null) {
    tabAccessTimes.set(tab.id, Date.now());
  }
  scheduleSyncTabsToPinCrop();
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  if (changeInfo.title || changeInfo.url || changeInfo.status === "complete") {
    scheduleSyncTabsToPinCrop();
  }
  if (!activeTabs.has(tabId)) return;
  const info = activeTabs.get(tabId);
  if (changeInfo.title || changeInfo.url) {
    if (tab.title) info.title = tab.title;
    if (tab.url) info.url = tab.url;
    sendToOffscreen({
      type: "update_meta",
      tabId,
      title: info.title,
      url: info.url,
    }).catch(() => {});
  }
  if (changeInfo.status === "complete") {
    syncCursorMaskOnTab(tabId).catch(() => {});
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  pendingPickerTabs.delete(tabId);
  tabAccessTimes.delete(tabId);
  if (activeTabs.delete(tabId)) {
    sendToOffscreen({ type: "stop_capture", tabId, notifyPinCrop: true }).catch(() => {});
  }
  scheduleSyncTabsToPinCrop();
});

chrome.commands.onCommand.addListener(async (command) => {
  if (command !== "pick-region") return;
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab || !tab.id) return;
  try {
    await startRegionPickOnTab(tab);
  } catch (_) {}
});

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || msg.target !== "background") return;

  if (msg.type === "ws_status") {
    lastWsConnected = Boolean(msg.connected);
    const liveIds = new Set(msg.activeTabIds || []);
    for (const id of Array.from(activeTabs.keys())) {
      if (!liveIds.has(id)) activeTabs.delete(id);
    }
    if (lastWsConnected) {
      syncTabsToPinCropNow().catch(() => {});
    }
    return;
  }

  if (msg.type === "session_stopped") {
    const tabId = msg.tabId;
    activeTabs.delete(tabId);
    chrome.tabs.sendMessage(tabId, { target: "content", type: "stop_tracking" }).catch(() => {});
    scheduleSyncTabsToPinCrop();
    return;
  }

  if (msg.type === "pincrop_command") {
    handlePinCropCommand(msg.command).catch(() => {});
    return;
  }

  if (msg.type === "element_clip_moved") {
    const tabId = sender.tab?.id;
    const info = tabId ? activeTabs.get(tabId) : null;
    if (tabId && info && msg.clip) {
      info.clip = msg.clip;
      sendToOffscreen({ type: "update_clip", tabId, clip: msg.clip }).catch(() => {});
      syncCursorMaskOnTab(tabId).catch(() => {});
    }
    return;
  }

  if (msg.type === "picker_result") {
    const tabId = sender.tab?.id;
    if (!tabId) return;
    const pending = pendingPickerTabs.get(tabId);
    pendingPickerTabs.delete(tabId);
    if (msg.cancelled || !msg.clip) {
      return;
    }
    const title = pending?.title || sender.tab?.title || "Chrome 网页";
    const url = pending?.url || sender.tab?.url || "";
    const streamId = pending?.streamId || null;
    sendToOffscreen({
      type: "start_capture",
      tabId,
      streamId,
      title,
      url,
      clip: msg.clip,
    })
      .then((res) => {
        if (res?.ok) {
          const prev = activeTabs.get(tabId);
          activeTabs.set(tabId, {
            title,
            url,
            mode: msg.mode || "rect",
            clip: msg.clip,
            showCursor: prev ? prev.showCursor : false,
          });
          syncCursorMaskOnTab(tabId).catch(() => {});
          scheduleSyncTabsToPinCrop();
        }
      })
      .catch(() => {});
    return;
  }

  // Popup 请求
  if (msg.type === "popup_get_state") {
    (async () => {
      let status = { connected: lastWsConnected, activeTabIds: Array.from(activeTabs.keys()) };
      try {
        const resp = await sendToOffscreen({ type: "ping_status" });
        if (resp) {
          lastWsConnected = Boolean(resp.connected);
          status = resp;
        }
      } catch (_) {}

      const allTabs = await chrome.tabs.query({});
      const [currentTab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const activeSet = new Set(status.activeTabIds || []);
      const list = allTabs
        .filter((t) => t.id != null)
        .map((t) => ({
          id: t.id,
          windowId: t.windowId,
          title: t.title || t.url || "未命名标签页",
          url: t.url || "",
          active: Boolean(currentTab && t.id === currentTab.id),
          capturing: activeSet.has(t.id),
        }));
      sendResponse({
        connected: status.connected,
        currentTabId: currentTab?.id ?? null,
        tabs: list,
      });
    })();
    return true;
  }

  if (msg.type === "popup_pick_region") {
    (async () => {
      try {
        const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
        if (!tab || !tab.id) {
          sendResponse({ ok: false, error: "未找到当前标签页" });
          return;
        }
        const res = await startRegionPickOnTab(tab);
        sendResponse(res);
      } catch (err) {
        sendResponse({ ok: false, error: String(err?.message || err) });
      }
    })();
    return true;
  }

  if (msg.type === "popup_capture_full") {
    (async () => {
      try {
        const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
        if (!tab || !tab.id) {
          sendResponse({ ok: false, error: "未找到当前标签页" });
          return;
        }
        const res = await captureFullTab(tab);
        sendResponse(res);
      } catch (err) {
        sendResponse({ ok: false, error: String(err?.message || err) });
      }
    })();
    return true;
  }

  if (msg.type === "popup_stop_tab") {
    const tabId = msg.tabId;
    activeTabs.delete(tabId);
    chrome.tabs.sendMessage(tabId, { target: "content", type: "stop_tracking" }).catch(() => {});
    scheduleSyncTabsToPinCrop();
    sendToOffscreen({ type: "stop_capture", tabId, notifyPinCrop: true })
      .then(() => sendResponse({ ok: true }))
      .catch(() => sendResponse({ ok: false }));
    return true;
  }

  if (msg.type === "popup_focus_tab") {
    chrome.tabs
      .get(msg.tabId)
      .then(async (tab) => {
        await chrome.windows.update(tab.windowId, { focused: true });
        await chrome.tabs.update(tab.id, { active: true });
        sendResponse({ ok: true });
      })
      .catch(() => sendResponse({ ok: false }));
    return true;
  }
});

// 扩展安装/刷新/Chrome 启动/Service Worker 唤醒时自动拉起 Offscreen 建立本地 WS 连接并同步标签列表
chrome.runtime.onInstalled.addListener(() => {
  bootstrapOffscreenAndSync(true).catch(() => {});
});
chrome.runtime.onStartup.addListener(() => {
  bootstrapOffscreenAndSync(true).catch(() => {});
});
bootstrapOffscreenAndSync(true).catch(() => {});
