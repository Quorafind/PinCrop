// WinFloat Chrome 扩展 Popup 逻辑

const statusBadge = document.getElementById("statusBadge");
const statusText = document.getElementById("statusText");
const curTitle = document.getElementById("curTitle");
const btnRegion = document.getElementById("btnRegion");
const btnFull = document.getElementById("btnFull");
const errorMsg = document.getElementById("errorMsg");
const tabList = document.getElementById("tabList");
const liveCount = document.getElementById("liveCount");

function showError(text) {
  if (!text) {
    errorMsg.textContent = "";
    errorMsg.classList.remove("show");
    return;
  }
  errorMsg.textContent = text;
  errorMsg.classList.add("show");
}

function renderState(state) {
  const connected = Boolean(state?.connected);
  statusBadge.classList.toggle("online", connected);
  statusText.textContent = connected ? "已连接 WinFloat" : "未连接（请先启动 WinFloat）";

  const tabs = state?.tabs || [];
  const cur = tabs.find((t) => t.active);
  curTitle.textContent = cur ? cur.title : "无可用标签页";
  btnRegion.disabled = !cur;
  btnFull.disabled = !cur;

  const capturingTabs = tabs.filter((t) => t.capturing);
  liveCount.textContent = capturingTabs.length > 0 ? `正在投送 ${capturingTabs.length}` : "";

  tabList.innerHTML = "";
  const sorted = [...tabs].sort((a, b) => {
    if (a.capturing !== b.capturing) return a.capturing ? -1 : 1;
    if (a.active !== b.active) return a.active ? -1 : 1;
    return 0;
  });

  if (sorted.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = "暂无已打开的网页标签";
    tabList.appendChild(empty);
    return;
  }

  for (const tab of sorted.slice(0, 30)) {
    const row = document.createElement("div");
    row.className = "tab-item" + (tab.capturing ? " live" : "");

    const name = document.createElement("div");
    name.className = "tab-name";
    name.title = `${tab.title}\n${tab.url}`;
    name.textContent = tab.title;
    row.appendChild(name);

    if (tab.capturing) {
      const tag = document.createElement("span");
      tag.className = "tab-tag";
      tag.textContent = "投送中";
      row.appendChild(tag);

      const stopBtn = document.createElement("button");
      stopBtn.className = "mini-btn danger";
      stopBtn.textContent = "停止";
      stopBtn.addEventListener("click", async () => {
        await chrome.runtime.sendMessage({
          target: "background",
          type: "popup_stop_tab",
          tabId: tab.id,
        });
        await refresh();
      });
      row.appendChild(stopBtn);
    } else if (!tab.active) {
      const goBtn = document.createElement("button");
      goBtn.className = "mini-btn";
      goBtn.textContent = "切到此页";
      goBtn.addEventListener("click", async () => {
        await chrome.runtime.sendMessage({
          target: "background",
          type: "popup_focus_tab",
          tabId: tab.id,
        });
        await refresh();
      });
      row.appendChild(goBtn);
    }

    tabList.appendChild(row);
  }
}

async function refresh() {
  try {
    const state = await chrome.runtime.sendMessage({
      target: "background",
      type: "popup_get_state",
    });
    renderState(state);
    return state;
  } catch (err) {
    showError(String(err));
    return null;
  }
}

btnRegion.addEventListener("click", async () => {
  showError("");
  const res = await chrome.runtime.sendMessage({
    target: "background",
    type: "popup_pick_region",
  });
  if (res?.ok) {
    window.close();
  } else {
    showError(res?.error || "进入框选模式失败");
  }
});

btnFull.addEventListener("click", async () => {
  showError("");
  const res = await chrome.runtime.sendMessage({
    target: "background",
    type: "popup_capture_full",
  });
  if (res?.ok) {
    await refresh();
    setTimeout(() => window.close(), 220);
  } else {
    showError(res?.error || "投送失败，请重试");
  }
});

refresh().then((st) => {
  if (!st?.connected) {
    setTimeout(refresh, 350);
  }
});
