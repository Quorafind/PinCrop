// WinFloat Content Script：
// 1. 网页内可视化局部框选（自由拖拽矩形 / 按住 Shift 单击锁定单个 DOM 元素并追踪位置）；
// 2. 接收来自 WinFloat 浮窗双击交互态的后台静默滚轮、点击、划选复制与键盘输入指令。

(() => {
  if (window.__WINFLOAT_CONTENT_V1__) {
    return;
  }
  window.__WINFLOAT_CONTENT_V1__ = true;

  let overlayHost = null;
  let cleanupPicker = null;
  let trackedEl = null;
  let trackedTimer = null;
  let lastTrackedKey = "";

  // 区域感应隐藏光标：仅在关闭「采集鼠标光标」且鼠标进入被裁剪区域时隐藏光标，移出裁剪区立刻恢复
  const CURSOR_STYLE_ID = "__winfloat_hide_cursor_style__";
  const CURSOR_HIDE_CLASS = "__wf_hide_cursor__";
  let cursorMaskEnabled = false;
  let cursorMaskClip = { u0: 0, v0: 0, u1: 1, v1: 1 };
  let cursorMaskListening = false;
  let lastPointerPos = null;

  function ensureCursorHideStyle() {
    if (document.getElementById(CURSOR_STYLE_ID)) return;
    const style = document.createElement("style");
    style.id = CURSOR_STYLE_ID;
    style.textContent = `html.${CURSOR_HIDE_CLASS}, html.${CURSOR_HIDE_CLASS} * { cursor: none !important; }`;
    (document.head || document.documentElement).appendChild(style);
  }

  function applyCursorHidden(hidden) {
    const root = document.documentElement;
    if (!root) return;
    if (hidden) {
      ensureCursorHideStyle();
      root.classList.add(CURSOR_HIDE_CLASS);
    } else {
      root.classList.remove(CURSOR_HIDE_CLASS);
    }
  }

  function pointInsideClip(clientX, clientY, clip) {
    if (!clip) return false;
    const vw = Math.max(1, window.innerWidth);
    const vh = Math.max(1, window.innerHeight);
    // 带 12px 边缘外扩余量，防止鼠标刚探入裁剪框边沿时半个箭头被录进去
    const padPx = 12;
    const left = clamp01(clip.u0) * vw - padPx;
    const top = clamp01(clip.v0) * vh - padPx;
    const right = clamp01(clip.u1) * vw + padPx;
    const bottom = clamp01(clip.v1) * vh + padPx;
    return clientX >= left && clientX <= right && clientY >= top && clientY <= bottom;
  }

  function refreshCursorMaskState() {
    if (!cursorMaskEnabled || cleanupPicker) {
      applyCursorHidden(false);
      return;
    }
    const isFull =
      cursorMaskClip.u0 <= 0.005 &&
      cursorMaskClip.v0 <= 0.005 &&
      cursorMaskClip.u1 >= 0.995 &&
      cursorMaskClip.v1 >= 0.995;
    if (isFull) {
      applyCursorHidden(true);
      return;
    }
    if (lastPointerPos) {
      applyCursorHidden(pointInsideClip(lastPointerPos.x, lastPointerPos.y, cursorMaskClip));
    } else {
      applyCursorHidden(false);
    }
  }

  function onMaskMouseMove(e) {
    lastPointerPos = { x: e.clientX, y: e.clientY };
    refreshCursorMaskState();
  }

  function onMaskMouseLeave() {
    lastPointerPos = null;
    applyCursorHidden(false);
  }

  function setCursorMask(enabled, clip) {
    cursorMaskEnabled = Boolean(enabled);
    if (clip) {
      cursorMaskClip = {
        u0: clamp01(clip.u0),
        v0: clamp01(clip.v0),
        u1: clamp01(clip.u1),
        v1: clamp01(clip.v1),
      };
    }
    if (cursorMaskEnabled && !cursorMaskListening) {
      window.addEventListener("mousemove", onMaskMouseMove, { capture: true, passive: true });
      window.addEventListener("pointermove", onMaskMouseMove, { capture: true, passive: true });
      document.addEventListener("mouseleave", onMaskMouseLeave, { passive: true });
      window.addEventListener("blur", onMaskMouseLeave, { passive: true });
      cursorMaskListening = true;
    } else if (!cursorMaskEnabled && cursorMaskListening) {
      window.removeEventListener("mousemove", onMaskMouseMove, true);
      window.removeEventListener("pointermove", onMaskMouseMove, true);
      document.removeEventListener("mouseleave", onMaskMouseLeave);
      window.removeEventListener("blur", onMaskMouseLeave);
      cursorMaskListening = false;
      const st = document.getElementById(CURSOR_STYLE_ID);
      if (st) st.remove();
    }
    refreshCursorMaskState();
  }

  function clamp01(v) {
    return Math.max(0, Math.min(1, Number.isFinite(v) ? v : 0));
  }

  function stopElementTracking() {
    trackedEl = null;
    lastTrackedKey = "";
    if (trackedTimer) {
      clearInterval(trackedTimer);
      trackedTimer = null;
    }
  }

  function rectToClip(rect) {
    const vw = Math.max(1, window.innerWidth);
    const vh = Math.max(1, window.innerHeight);
    const left = Math.max(0, Math.min(vw, rect.left));
    const top = Math.max(0, Math.min(vh, rect.top));
    const right = Math.max(0, Math.min(vw, rect.right));
    const bottom = Math.max(0, Math.min(vh, rect.bottom));
    if (right - left < 16 || bottom - top < 16) {
      return null;
    }
    return {
      u0: clamp01(left / vw),
      v0: clamp01(top / vh),
      u1: clamp01(right / vw),
      v1: clamp01(bottom / vh),
    };
  }

  function startElementTracking(el) {
    stopElementTracking();
    if (!el || !el.isConnected) return;
    trackedEl = el;
    trackedTimer = setInterval(() => {
      if (!trackedEl || !trackedEl.isConnected) {
        stopElementTracking();
        return;
      }
      const clip = rectToClip(trackedEl.getBoundingClientRect());
      if (!clip) return;
      const key = `${clip.u0.toFixed(3)},${clip.v0.toFixed(3)},${clip.u1.toFixed(3)},${clip.v1.toFixed(3)}`;
      if (key !== lastTrackedKey) {
        lastTrackedKey = key;
        chrome.runtime
          .sendMessage({
            target: "background",
            type: "element_clip_moved",
            clip,
          })
          .catch?.(() => {});
      }
    }, 350);
  }

  function startVisualPicker() {
    if (cleanupPicker) {
      cleanupPicker();
    }

    const host = document.createElement("div");
    host.id = "__winfloat_picker_host__";
    host.style.cssText =
      "position:fixed;inset:0;z-index:2147483647;pointer-events:auto;user-select:none;";
    const shadow = host.attachShadow({ mode: "open" });

    shadow.innerHTML = `
      <style>
        .backdrop {
          position: fixed; inset: 0; cursor: crosshair;
          background: rgba(12, 15, 20, 0.34);
          font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif;
        }
        .hint {
          position: fixed; top: 14px; left: 50%; transform: translateX(-50%);
          background: #1B1E26; color: #F4F6FA;
          border: 1px solid #3A4357;
          border-radius: 8px; padding: 6px 14px; font-size: 12.5px;
          pointer-events: none; white-space: nowrap;
        }
        .hint b { color: #479EFF; font-weight: 600; }
        .box {
          position: fixed; display: none; pointer-events: none;
          border: 2px solid #2B8AF7;
          background: rgba(43, 138, 247, 0.12);
          box-shadow: 0 0 0 9999px rgba(12, 15, 20, 0.42);
          border-radius: 4px; box-sizing: border-box;
        }
        .box.elem-mode {
          border-color: #38D989;
          background: rgba(56, 217, 137, 0.14);
        }
        .badge {
          position: fixed; display: none; pointer-events: none;
          background: #1B1E26; color: #F4F6FA;
          border: 1px solid #3A4357;
          border-radius: 5px; padding: 2px 7px; font-size: 11px;
          font-family: Consolas, "Segoe UI", monospace;
          white-space: nowrap;
        }
      </style>
      <div class="backdrop"></div>
      <div class="box"></div>
      <div class="badge"></div>
      <div class="hint">拖拽框选网页局部 · 按住 <b>Shift</b> 单击锁定元素 · <b>Esc</b> 或右键取消</div>
    `;

    const backdrop = shadow.querySelector(".backdrop");
    const box = shadow.querySelector(".box");
    const badge = shadow.querySelector(".badge");

    let dragging = false;
    let startX = 0;
    let startY = 0;
    let hoverEl = null;

    function showBox(left, top, width, height, label, isElem) {
      backdrop.style.background = "transparent";
      box.style.display = "block";
      box.classList.toggle("elem-mode", Boolean(isElem));
      box.style.left = `${left}px`;
      box.style.top = `${top}px`;
      box.style.width = `${width}px`;
      box.style.height = `${height}px`;

      badge.style.display = "block";
      badge.textContent = label;
      const bx = Math.max(8, Math.min(window.innerWidth - 200, left));
      const by = top >= 30 ? top - 26 : Math.min(window.innerHeight - 28, top + height + 6);
      badge.style.left = `${bx}px`;
      badge.style.top = `${by}px`;
    }

    function hideBox() {
      backdrop.style.background = "rgba(8, 13, 22, 0.34)";
      box.style.display = "none";
      badge.style.display = "none";
    }

    function describeElement(el) {
      if (!el) return "";
      const tag = (el.tagName || "").toLowerCase();
      const id = el.id ? `#${el.id}` : "";
      const cls =
        typeof el.className === "string" && el.className.trim()
          ? "." + el.className.trim().split(/\s+/).slice(0, 2).join(".")
          : "";
      return `${tag}${id}${cls}`.slice(0, 32);
    }

    function pickElementAt(clientX, clientY) {
      host.style.pointerEvents = "none";
      const prevVis = host.style.visibility;
      host.style.visibility = "hidden";
      const el = document.elementFromPoint(clientX, clientY);
      host.style.visibility = prevVis;
      host.style.pointerEvents = "auto";
      return el && el !== host ? el : null;
    }

    function finish(result) {
      if (cleanupPicker) cleanupPicker();
      chrome.runtime
        .sendMessage({
          target: "background",
          type: "picker_result",
          ...result,
        })
        .catch?.(() => {});
    }

    const onMouseDown = (e) => {
      if (e.button === 2) {
        e.preventDefault();
        finish({ cancelled: true });
        return;
      }
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();

      if (e.shiftKey) {
        const el = pickElementAt(e.clientX, e.clientY);
        const clip = el ? rectToClip(el.getBoundingClientRect()) : null;
        if (clip) {
          startElementTracking(el);
          finish({ cancelled: false, clip, mode: "element" });
          return;
        }
      }

      dragging = true;
      hoverEl = null;
      startX = e.clientX;
      startY = e.clientY;
      showBox(startX, startY, 1, 1, "1 × 1", false);
    };

    const onMouseMove = (e) => {
      if (dragging) {
        const left = Math.min(startX, e.clientX);
        const top = Math.min(startY, e.clientY);
        const width = Math.max(1, Math.abs(e.clientX - startX));
        const height = Math.max(1, Math.abs(e.clientY - startY));
        showBox(left, top, width, height, `${Math.round(width)} × ${Math.round(height)}`, false);
        return;
      }
      if (e.shiftKey) {
        const el = pickElementAt(e.clientX, e.clientY);
        if (el) {
          hoverEl = el;
          const r = el.getBoundingClientRect();
          if (r.width >= 16 && r.height >= 16) {
            showBox(
              r.left,
              r.top,
              r.width,
              r.height,
              `${describeElement(el)} (${Math.round(r.width)}×${Math.round(r.height)})`,
              true
            );
            return;
          }
        }
      }
      if (hoverEl) {
        hoverEl = null;
        hideBox();
      }
    };

    const onMouseUp = (e) => {
      if (!dragging || e.button !== 0) return;
      dragging = false;
      const left = Math.min(startX, e.clientX);
      const top = Math.min(startY, e.clientY);
      const right = Math.max(startX, e.clientX);
      const bottom = Math.max(startY, e.clientY);
      if (right - left < 20 || bottom - top < 20) {
        hideBox();
        return;
      }
      stopElementTracking();
      const clip = rectToClip({ left, top, right, bottom });
      if (clip) {
        finish({ cancelled: false, clip, mode: "rect" });
      } else {
        hideBox();
      }
    };

    const onContextMenu = (e) => {
      e.preventDefault();
      finish({ cancelled: true });
    };

    const onKeyDown = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        finish({ cancelled: true });
      }
    };

    const onKeyUp = (e) => {
      if (e.key === "Shift" && !dragging && hoverEl) {
        hoverEl = null;
        hideBox();
      }
    };

    backdrop.addEventListener("mousedown", onMouseDown);
    window.addEventListener("mousemove", onMouseMove, true);
    window.addEventListener("mouseup", onMouseUp, true);
    window.addEventListener("contextmenu", onContextMenu, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);

    cleanupPicker = () => {
      backdrop.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("mousemove", onMouseMove, true);
      window.removeEventListener("mouseup", onMouseUp, true);
      window.removeEventListener("contextmenu", onContextMenu, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
      host.remove();
      overlayHost = null;
      cleanupPicker = null;
      refreshCursorMaskState();
    };

    overlayHost = host;
    (document.documentElement || document.body).appendChild(host);
    // 视觉框选期间暂停隐藏光标，确保十字准星可见
    applyCursorHidden(false);
  }

  // =========================================================================
  // 后台静默交互执行器（滚轮 / 点击 / 双击选词 / 拖选高亮 / 复制 / 输入）
  // =========================================================================

  function findScrollableAncestor(startEl, dy, dx) {
    let el = startEl;
    while (el && el !== document.body && el !== document.documentElement) {
      const st = window.getComputedStyle(el);
      const oy = st.overflowY;
      const ox = st.overflowX;
      const canScrollY =
        (oy === "auto" || oy === "scroll" || oy === "overlay") &&
        el.scrollHeight > el.clientHeight + 2;
      const canScrollX =
        (ox === "auto" || ox === "scroll" || ox === "overlay") &&
        el.scrollWidth > el.clientWidth + 2;

      if (Math.abs(dy) >= Math.abs(dx) && canScrollY) {
        const atTop = el.scrollTop <= 0 && dy < 0;
        const atBottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 1 && dy > 0;
        if (!atTop && !atBottom) return el;
      } else if (Math.abs(dx) > Math.abs(dy) && canScrollX) {
        return el;
      }
      el = el.parentElement;
    }
    return null;
  }

  function handleRemoteWheel(cmd) {
    const x = clamp01(cmd.nx) * window.innerWidth;
    const y = clamp01(cmd.ny) * window.innerHeight;
    const dy = Number(cmd.dy) || 0;
    const dx = Number(cmd.dx) || 0;
    const target = document.elementFromPoint(x, y) || document.documentElement;

    // 先派发 WheelEvent 兼容 Canvas / 图表 / 自定义虚拟列表组件
    let prevented = false;
    try {
      const we = new WheelEvent("wheel", {
        bubbles: true,
        cancelable: true,
        clientX: x,
        clientY: y,
        deltaX: dx,
        deltaY: dy,
        deltaMode: 0,
      });
      prevented = !target.dispatchEvent(we);
    } catch (_) {}

    if (!prevented) {
      const scroller = findScrollableAncestor(target, dy, dx);
      if (scroller) {
        scroller.scrollBy({ left: dx, top: dy, behavior: "auto" });
      } else {
        window.scrollBy({ left: dx, top: dy, behavior: "auto" });
      }
    }
  }

  function caretPointAt(x, y) {
    if (typeof document.caretRangeFromPoint === "function") {
      const r = document.caretRangeFromPoint(x, y);
      if (r) return { node: r.startContainer, offset: r.startOffset };
    }
    if (typeof document.caretPositionFromPoint === "function") {
      const p = document.caretPositionFromPoint(x, y);
      if (p) return { node: p.offsetNode, offset: p.offset };
    }
    return null;
  }

  function handleRemoteClick(cmd) {
    const x = clamp01(cmd.nx) * window.innerWidth;
    const y = clamp01(cmd.ny) * window.innerHeight;
    const button = Number(cmd.button) || 0;
    const detail = Number(cmd.detail) || 1;
    const el = document.elementFromPoint(x, y);
    if (!el) return;

    const common = {
      bubbles: true,
      cancelable: true,
      view: window,
      clientX: x,
      clientY: y,
      button,
      buttons: button === 2 ? 2 : 1,
      detail,
    };

    try {
      el.dispatchEvent(new PointerEvent("pointerdown", { ...common, pointerId: 1, pointerType: "mouse" }));
      el.dispatchEvent(new MouseEvent("mousedown", common));
      el.dispatchEvent(new PointerEvent("pointerup", { ...common, buttons: 0, pointerId: 1, pointerType: "mouse" }));
      el.dispatchEvent(new MouseEvent("mouseup", { ...common, buttons: 0 }));
    } catch (_) {}

    if (button === 2) {
      el.dispatchEvent(new MouseEvent("contextmenu", { ...common, buttons: 0 }));
      return;
    }

    if (typeof el.focus === "function") {
      try {
        el.focus({ preventScroll: true });
      } catch (_) {}
    }

    if (detail === 1) {
      // 点击文字区域时清除旧选区，并触发真实 DOM click() 激活链接/按钮/复选框
      const sel = window.getSelection?.();
      if (sel && !sel.isCollapsed) {
        sel.removeAllRanges();
      }
      if (typeof el.click === "function") {
        el.click();
      } else {
        el.dispatchEvent(new MouseEvent("click", { ...common, buttons: 0 }));
      }
    } else if (detail >= 2) {
      el.dispatchEvent(new MouseEvent("dblclick", { ...common, buttons: 0 }));
      // 双击普通文本时自动选中光标所在词，方便直接 Ctrl+C 复制
      const tag = (el.tagName || "").toLowerCase();
      if (tag !== "button" && tag !== "a") {
        const pt = caretPointAt(x, y);
        const sel = window.getSelection?.();
        if (pt && sel) {
          try {
            const range = document.createRange();
            range.setStart(pt.node, pt.offset);
            range.collapse(true);
            sel.removeAllRanges();
            sel.addRange(range);
            if (typeof sel.modify === "function") {
              sel.modify("move", "backward", "word");
              sel.modify("extend", "forward", "word");
            }
          } catch (_) {}
        }
      }
    }
  }

  function handleRemoteDragSelect(cmd) {
    const x0 = clamp01(cmd.x0) * window.innerWidth;
    const y0 = clamp01(cmd.y0) * window.innerHeight;
    const x1 = clamp01(cmd.x1) * window.innerWidth;
    const y1 = clamp01(cmd.y1) * window.innerHeight;
    const p0 = caretPointAt(x0, y0);
    const p1 = caretPointAt(x1, y1);
    const sel = window.getSelection?.();
    if (!p0 || !p1 || !sel) return;

    try {
      const r0 = document.createRange();
      r0.setStart(p0.node, p0.offset);
      r0.collapse(true);
      const r1 = document.createRange();
      r1.setStart(p1.node, p1.offset);
      r1.collapse(true);

      const cmp = r0.compareBoundaryPoints(Range.START_TO_START, r1);
      const finalRange = document.createRange();
      if (cmp <= 0) {
        finalRange.setStart(p0.node, p0.offset);
        finalRange.setEnd(p1.node, p1.offset);
      } else {
        finalRange.setStart(p1.node, p1.offset);
        finalRange.setEnd(p0.node, p0.offset);
      }
      sel.removeAllRanges();
      sel.addRange(finalRange);
    } catch (_) {}
  }

  function readSelectedPageText() {
    const selText = window.getSelection?.()?.toString() || "";
    if (selText) return selText;
    const active = document.activeElement;
    if (active && (active.tagName === "INPUT" || active.tagName === "TEXTAREA")) {
      const s = active.selectionStart ?? 0;
      const e = active.selectionEnd ?? 0;
      if (e > s) return String(active.value || "").slice(s, e);
    }
    return "";
  }

  function setNativeInputValue(el, value) {
    const proto =
      el.tagName === "TEXTAREA"
        ? window.HTMLTextAreaElement.prototype
        : window.HTMLInputElement.prototype;
    const desc = Object.getOwnPropertyDescriptor(proto, "value");
    if (desc && typeof desc.set === "function") {
      desc.set.call(el, value);
    } else {
      el.value = value;
    }
  }

  function insertTextToActive(text) {
    if (!text) return;
    const el = document.activeElement;
    if (!el) return;
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
      const val = String(el.value || "");
      const start = el.selectionStart ?? val.length;
      const end = el.selectionEnd ?? val.length;
      const next = val.slice(0, start) + text + val.slice(end);
      setNativeInputValue(el, next);
      const pos = start + text.length;
      try {
        el.setSelectionRange(pos, pos);
      } catch (_) {}
      el.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
    } else if (el.isContentEditable) {
      document.execCommand("insertText", false, text);
      el.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
    }
  }

  function vkToKeyName(vk) {
    switch (vk) {
      case 0x08: return "Backspace";
      case 0x09: return "Tab";
      case 0x0D: return "Enter";
      case 0x1B: return "Escape";
      case 0x21: return "PageUp";
      case 0x22: return "PageDown";
      case 0x23: return "End";
      case 0x24: return "Home";
      case 0x25: return "ArrowLeft";
      case 0x26: return "ArrowUp";
      case 0x27: return "ArrowRight";
      case 0x28: return "ArrowDown";
      case 0x2E: return "Delete";
      default: return vk >= 0x41 && vk <= 0x5A ? String.fromCharCode(vk).toLowerCase() : "";
    }
  }

  function handleRemoteKey(cmd) {
    const vk = Number(cmd.vk) || 0;
    const ctrl = Boolean(cmd.ctrl);
    const alt = Boolean(cmd.alt);
    const shift = Boolean(cmd.shift);
    const key = vkToKeyName(vk);
    const el = document.activeElement || document.body;

    if (ctrl && !alt && vk === 0x41) {
      // Ctrl+A：全选输入框或正文
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA")) {
        el.select?.();
      } else {
        document.execCommand?.("selectAll");
      }
      return;
    }

    const evInit = {
      key,
      keyCode: vk,
      which: vk,
      ctrlKey: ctrl,
      altKey: alt,
      shiftKey: shift,
      bubbles: true,
      cancelable: true,
    };
    const notPrevented = el.dispatchEvent(new KeyboardEvent("keydown", evInit));

    if (notPrevented && el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA")) {
      const val = String(el.value || "");
      const start = el.selectionStart ?? val.length;
      const end = el.selectionEnd ?? val.length;
      if (vk === 0x08) {
        if (end > start) {
          setNativeInputValue(el, val.slice(0, start) + val.slice(end));
          el.setSelectionRange?.(start, start);
          el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteContentBackward" }));
        } else if (start > 0) {
          setNativeInputValue(el, val.slice(0, start - 1) + val.slice(end));
          el.setSelectionRange?.(start - 1, start - 1);
          el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteContentBackward" }));
        }
      } else if (vk === 0x2E) {
        if (end > start) {
          setNativeInputValue(el, val.slice(0, start) + val.slice(end));
          el.setSelectionRange?.(start, start);
          el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteContentForward" }));
        } else if (start < val.length) {
          setNativeInputValue(el, val.slice(0, start) + val.slice(start + 1));
          el.setSelectionRange?.(start, start);
          el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteContentForward" }));
        }
      } else if (vk === 0x0D) {
        if (el.tagName === "TEXTAREA" && !ctrl) {
          insertTextToActive("\n");
        } else if (el.form) {
          el.form.requestSubmit ? el.form.requestSubmit() : el.form.submit();
        }
      }
    } else if (notPrevented && el && el.isContentEditable) {
      if (vk === 0x08) document.execCommand("delete");
      else if (vk === 0x2E) document.execCommand("forwardDelete");
      else if (vk === 0x0D) document.execCommand("insertLineBreak");
    }

    el.dispatchEvent(new KeyboardEvent("keyup", evInit));
  }

  let captureHintEl = null;
  let captureHintTimer = null;

  function clearCaptureHint() {
    clearTimeout(captureHintTimer);
    captureHintTimer = null;
    if (captureHintEl) {
      captureHintEl.remove();
      captureHintEl = null;
    }
  }

  function showCaptureHint() {
    clearCaptureHint();
    const host = document.documentElement || document.body;
    if (!host) return;
    const el = document.createElement("div");
    el.setAttribute("data-winfloat-hint", "1");
    el.style.cssText = [
      "position:fixed",
      "top:14px",
      "left:50%",
      "transform:translateX(-50%)",
      "z-index:2147483647",
      "pointer-events:none",
      "padding:8px 14px",
      "border-radius:8px",
      "background:#12151B",
      "border:1px solid #313847",
      "color:#F4F6FA",
      "font:13px/1.4 'Segoe UI','Microsoft YaHei UI',sans-serif",
      "box-shadow:0 8px 24px rgba(0,0,0,0.45)",
      "white-space:nowrap",
    ].join(";");
    el.innerHTML =
      'WinFloat 已定位此页 · 按 <strong style="color:#479EFF">Alt+Shift+P</strong> 框选局部，或点工具栏扩展图标投送整页';
    host.appendChild(el);
    captureHintEl = el;
    captureHintTimer = setTimeout(clearCaptureHint, 4200);
  }

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (!msg || msg.target !== "content") return;

    if (msg.type === "show_capture_hint") {
      showCaptureHint();
      sendResponse({ ok: true });
      return;
    }

    if (msg.type === "start_picker") {
      clearCaptureHint();
      startVisualPicker();
      sendResponse({ ok: true });
      return;
    }

    if (msg.type === "set_cursor_mask") {
      setCursorMask(Boolean(msg.enabled), msg.clip);
      sendResponse({ ok: true });
      return;
    }

    if (msg.type === "stop_tracking") {
      stopElementTracking();
      setCursorMask(false, null);
      if (cleanupPicker) cleanupPicker();
      sendResponse({ ok: true });
      return;
    }

    if (msg.type === "remote_command") {
      const cmd = msg.command || {};
      switch (cmd.type) {
        case "wheel":
          handleRemoteWheel(cmd);
          break;
        case "click":
          handleRemoteClick(cmd);
          break;
        case "drag_select":
          handleRemoteDragSelect(cmd);
          break;
        case "copy": {
          const text = readSelectedPageText();
          sendResponse({ ok: true, text });
          return;
        }
        case "text":
          insertTextToActive(cmd.text || "");
          break;
        case "key":
          handleRemoteKey(cmd);
          break;
        default:
          break;
      }
      sendResponse({ ok: true });
    }
  });
})();
