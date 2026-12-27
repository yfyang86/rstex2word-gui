// Minimap for the source editor — a VS Code-style code overview strip.
//
// Design notes (performance & memory for large files):
// - "pretext" buffer: one pass over the text builds a compact summary —
//   Int32Array pairs (indent, length) per line plus a Uint8Array of line
//   kinds (0 none, 1 warn) — instead of keeping DOM or string copies.
// - two-layer rendering: an offscreen canvas holds the text layer and is
//   redrawn only when the buffer changes (edits/warnings, debounced);
//   scrolling just composites drawImage + viewport/caret marks, so per-
//   frame cost is one blit regardless of file size.
// - hard caps keep the canvas bounded: rows are grouped when a file
//   exceeds MAX_PX of height, and every geometry value derives from the
//   buffer, never from measuring rendered text.
"use strict";

const Minimap = (() => {
  const W = 78;            // css px wide
  const MAX_PX = 4096;     // offscreen canvas height cap (device-independent)
  const REBUILD_MS = 150;  // debounce for structure rebuilds after edits

  let canvas, ctx, off, offCtx;
  let buf = null;          // pretext: { lines, ind: Int32Array, len: Int32Array, kind: Uint8Array }
  let geom = null;         // { lineH, linesPerRow, rows }  (css px)
  let warnLines = new Map();  // activeFile line (1-based) -> kind 1 (parse error)
  let findLines = new Map();  // activeFile line (1-based) -> kind 2 (find match)
  let rebuildTimer = 0, drawQueued = false;
  let enabled = true;

  // ── theme colours, read once per rebuild so theme flips apply ──────────
  function colors() {
    const cs = getComputedStyle(document.body);
    return {
      text: cs.getPropertyValue("--text-2").trim() || "#8a8f98",
      strong: cs.getPropertyValue("--text-1").trim() || "#c8ccd4",
      warn: cs.getPropertyValue("--accent-content").trim() || "#c4524a",
      view: cs.getPropertyValue("--border").trim() || "#666",
      caret: cs.getPropertyValue("--accent-service").trim() || "#3b7dd8",
    };
  }

  // ── pretext buffer ─────────────────────────────────────────────────────
  function buildBuffer(text) {
    const lines = text.length ? text.split("\n") : [""];
    const n = lines.length;
    const ind = new Int32Array(n), len = new Int32Array(n), kind = new Uint8Array(n);
    for (let i = 0; i < n; i++) {
      const l = lines[i];
      len[i] = l.length;
      let w = 0;
      while (w < l.length && (l[w] === " " || l[w] === "\t")) w++;
      ind[i] = Math.min(w, 24);
    }
    buf = { lines: n, ind, len, kind };
    geom = null; // recompute on next draw
  }

  function geometry() {
    if (geom || !buf) return geom;
    const rows = buf.lines;
    let lineH = rows <= MAX_PX / 3 ? 3 : Math.max(1, Math.floor(MAX_PX / rows));
    let linesPerRow = 1;
    if (rows * lineH > MAX_PX) {
      linesPerRow = Math.ceil(rows / Math.floor(MAX_PX / lineH));
    }
    geom = { lineH, linesPerRow, rows: Math.ceil(rows / linesPerRow) };
    return geom;
  }

  // ── offscreen text layer ───────────────────────────────────────────────
  function renderOff() {
    if (!buf || !geometry()) return;
    const { lineH, linesPerRow, rows } = geom;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const h = rows * lineH;
    if (!off) { off = document.createElement("canvas"); offCtx = off.getContext("2d"); }
    if (off.width !== Math.round(W * dpr) || off.height !== Math.round(h * dpr)) {
      off.width = Math.round(W * dpr);
      off.height = Math.round(h * dpr);
    }
    const c = offCtx;
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.clearRect(0, 0, W, h);
    const col = colors();
    const pxPerChar = (W - 10) / 100;      // 100 chars span the strip
    c.fillStyle = col.text;
    for (let r = 0; r < rows; r++) {
      const from = r * linesPerRow, to = Math.min(from + linesPerRow, buf.lines);
      let maxLen = 0, minInd = 99, warn = 0, found = 0;
      for (let i = from; i < to; i++) {
        if (buf.len[i] > maxLen) maxLen = buf.len[i];
        if (buf.ind[i] < minInd) minInd = buf.ind[i];
        if (buf.kind[i] === 1) warn = 1;
        if (buf.kind[i] === 2) found = 2;
      }
      const y = r * lineH;
      if (warn) {
        c.fillStyle = col.warn;
        c.fillRect(0, y, 2.5, Math.max(lineH - 0.5, 1));
      }
      if (found) {
        c.fillStyle = col.caret;
        c.fillRect(W - 2.5, y, 2.5, Math.max(lineH - 0.5, 1));
      }
      c.fillStyle = col.text;
      if (maxLen > 0) {
        // long lines read as "stronger" — one extra pass for emphasis
        c.globalAlpha = maxLen > 60 ? 0.9 : 0.55;
        c.fillRect(4 + minInd * 1.1, y + 0.5, Math.min(maxLen, 100) * pxPerChar, Math.max(lineH - 1, 1));
        c.globalAlpha = 1;
      }
    }
  }

  // ── composite: text layer + viewport + caret ────────────────────────────
  function ta() { return document.getElementById("source"); }

  function taLineH() {
    const t = ta();
    if (!t) return 20;
    const cs = getComputedStyle(t);
    return parseFloat(cs.lineHeight) || 20;
  }

  function draw() {
    if (!enabled || !canvas || !buf || !geometry()) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const h = geom.rows * geom.lineH;
    if (canvas.width !== Math.round(W * dpr) || canvas.height !== Math.round(h * dpr)) {
      canvas.width = Math.round(W * dpr);
      canvas.height = Math.round(h * dpr);
      canvas.style.height = h + "px";
    }
    const c = ctx;
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.clearRect(0, 0, W, h);
    if (off) c.drawImage(off, 0, 0, W, h);
    // viewport rectangle
    const t = ta();
    if (t) {
      const lh = taLineH();
      const g = geom;
      const top = (t.scrollTop / lh / g.linesPerRow) * g.lineH;
      const vh = (t.clientHeight / lh / g.linesPerRow) * g.lineH;
      const col = colors();
      c.fillStyle = col.view;
      c.globalAlpha = 0.18;
      c.fillRect(0, top, W, vh);
      c.globalAlpha = 1;
      c.strokeStyle = col.view;
      c.lineWidth = 1;
      c.strokeRect(0.5, top + 0.5, W - 1, Math.max(vh - 1, 2));
      // caret line
      const pos = t.selectionStart || 0;
      const line = t.value.slice(0, pos).split("\n").length;  // 1-based
      const cy = ((line - 1) / g.linesPerRow) * g.lineH;
      c.fillStyle = col.caret;
      c.globalAlpha = 0.7;
      c.fillRect(0, cy, W, 1);
      c.globalAlpha = 1;
    }
  }

  function scheduleDraw() {
    if (drawQueued) return;
    drawQueued = true;
    requestAnimationFrame(() => { drawQueued = false; draw(); });
  }

  // ── public surface ─────────────────────────────────────────────────────
  function scheduleRebuild() {
    clearTimeout(rebuildTimer);
    rebuildTimer = setTimeout(() => {
      const t = ta();
      if (!t) return;
      buildBuffer(t.value);
      applyMarks();
      renderOff();
      scheduleDraw();
    }, REBUILD_MS);
  }

  // fold the marks into the buffer's kind array (cheap; the off layer
  // picks them up on the next render)
  function applyMarks() {
    if (!buf) return;
    buf.kind.fill(0);
    for (const [line] of warnLines) {
      if (line >= 1 && line <= buf.lines) buf.kind[line - 1] = 1;
    }
    for (const [line] of findLines) {
      if (line >= 1 && line <= buf.lines) buf.kind[line - 1] = 2;
    }
  }

  function setWarnings(map) {
    warnLines = map || new Map();
    applyMarks();
    renderOff();
    scheduleDraw();
  }

  function setFind(map) {
    findLines = map || new Map();
    applyMarks();
    renderOff();
    scheduleDraw();
  }

  // Map the preview's parse-error markers to active-file lines via the
  // sourcemap anchors (data-src="<fileIndex>:<line>", 1-based).
  function collectPreviewWarnings() {
    const doc = document.getElementById("preview-doc");
    const out = new Map();
    if (!doc || typeof state === "undefined" || !state.files) return out;
    const active = state.activeFile;
    const anchors = [...doc.querySelectorAll("[data-src]")];
    const warned = [...doc.querySelectorAll("mtext[data-warn]")];
    if (!warned.length || !anchors.length) return out;
    // both lists are in document order — walk anchors up to each marker
    let ai = 0;
    for (const m of warned) {
      while (ai < anchors.length && anchors[ai].compareDocumentPosition(m) & Node.DOCUMENT_POSITION_FOLLOWING) ai++;
      const a = anchors[Math.max(0, ai - 1)];
      if (!a) continue;
      const [fi, line] = a.getAttribute("data-src").split(":");
      const f = state.files[+fi];
      if (f && f.path === active) out.set(+line, 1);
    }
    return out;
  }

  function on() { return enabled; }

  function toggle(force) {
    enabled = force === undefined ? !enabled : !!force;
    const pane = document.getElementById("source-pane");
    if (pane) pane.classList.toggle("has-minimap", enabled);
    if (enabled) { scheduleRebuild(); }
    else scheduleDraw();
    return enabled;
  }

  // ── interactions: click / drag to scroll ───────────────────────────────
  let dragging = false;
  function scrollToY(y) {
    const t = ta();
    if (!t || !geometry()) return;
    const row = Math.max(0, Math.min(geom.rows - 1, y / geom.lineH));
    const line = row * geom.linesPerRow;
    t.scrollTop = line * taLineH();
  }

  function init() {
    canvas = document.getElementById("minimap");
    if (!canvas) return;
    ctx = canvas.getContext("2d");
    const t = ta();
    if (t) {
      t.addEventListener("scroll", scheduleDraw, { passive: true });
      t.addEventListener("click", scheduleDraw);
      t.addEventListener("keyup", scheduleDraw);
      t.addEventListener("input", scheduleRebuild);
    }
    canvas.addEventListener("mousedown", (e) => {
      dragging = true;
      const r = canvas.getBoundingClientRect();
      scrollToY(e.clientY - r.top);
      e.preventDefault();
    });
    document.addEventListener("mousemove", (e) => {
      if (!dragging) return;
      const r = canvas.getBoundingClientRect();
      scrollToY(e.clientY - r.top);
    });
    document.addEventListener("mouseup", () => { dragging = false; });
    // edits funnel through tw:source (the highlight pass) — one hook for
    // file switches, loads and typing
    document.addEventListener("tw:source", scheduleRebuild);
    window.addEventListener("resize", scheduleRebuild);
  }

  return { init, toggle, on, setWarnings, setFind, collectPreviewWarnings, scheduleRebuild, scheduleDraw };
})();
