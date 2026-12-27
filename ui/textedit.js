// Text edit — the full-feature find & replace (Word's Advanced Find),
// opened from the left panel's Tools ("Text edit") or the compact bar's ⋯
// button. The compact bar (find.js) stays the fast path; this dialog adds:
//
// - scope: current file or every text file of the project
// - a results list (file · line · context) — click to jump
// - highlights everywhere at once: the editor overlay + minimap (via the
//   compact bar's machinery, bar hidden), the PREVIEW pane (matches marked
//   in the rendered HTML), and match-count badges on the left panel's files
// - Replace All across the whole project (through the same save channel as
//   the editor: PUT per file with base_hash conflict checks)
"use strict";

(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.TextEdit = api;
})(typeof self !== "undefined" ? self : this, () => {
  const $ = (s) => document.querySelector(s);
  const MAX_ROWS = 300;         // results list cap
  const MAX_PREVIEW_MARKS = 400;
  const RUN_MS = 200;

  const opts = { caseSensitive: false, wholeWord: false, regex: false };
  let open = false;
  let scope = "file";           // "file" | "all"
  let results = [];             // {file, line, start, end, text}
  let perFile = new Map();      // path -> count
  let lastRe = null;            // for re-marking when the preview re-renders
  let runTimer = 0;

  const isTextFile = (p) => /\.(tex|bib|sty|cls|md|txt)$/i.test(p);

  function ta() { return document.getElementById("source"); }

  // ── file contents (loaded editor copies win; fetch the rest once) ───────
  function fileText(path) {
    if (typeof state === "undefined") return null;
    if (path in state.contents) return state.contents[path];
    const meta = (state.files || []).find((f) => f.path === path);
    return meta && typeof meta.content === "string" ? meta.content : null;
  }

  async function ensureAllText() {
    const missing = (state.files || [])
      .filter((f) => !f.is_binary && isTextFile(f.path) && !(f.path in state.contents) &&
        typeof f.content !== "string");
    if (!missing.length) return;
    // the project detail payload carries every text file's content
    const d = await api("GET", `/api/projects/${state.project.id}`);
    for (const f of d.files || []) {
      if (typeof f.content === "string" && !(f.path in state.contents)) {
        state.contents[f.path] = f.content;
      }
    }
  }

  // ── matching (find.js's tested helpers) ────────────────────────────────
  function buildRe(query) {
    return window.FindBar ? FindBar._pure.buildRe(query, opts)
      : { re: null, error: "find.js missing" };
  }

  function matchesIn(text, re) {
    return window.FindBar ? FindBar._pure.computeMatches(text, re) : [];
  }

  function lineOf(text, off) {
    let line = 1;
    for (let i = 0; i < off; i++) if (text.charCodeAt(i) === 10) line++;
    return line;
  }

  function contextOf(text, start, end) {
    let a = start, b = end;
    while (a > 0 && text[a - 1] !== "\n" && start - a < 36) a--;
    while (b < text.length && text[b] !== "\n" && b - end < 36) b++;
    return (a > 0 ? "…" : "") + text.slice(a, b).trim() + (b < text.length ? "…" : "");
  }

  // ── the run: search, list, highlight everywhere ─────────────────────────
  async function run() {
    if (!open) return;
    const query = $("#te-what").value;
    await ensureAllText().catch(() => {});
    const { re, error } = buildRe(query);
    const count = $("#te-count");
    results = [];
    perFile = new Map();
    if (error) {
      count.textContent = error;
      count.classList.add("te-err");
    } else {
      count.classList.remove("te-err");
      const files = scope === "file"
        ? (state.activeFile ? [state.activeFile] : [])
        : (state.files || []).filter((f) => !f.is_binary && isTextFile(f.path)).map((f) => f.path);
      let total = 0;
      for (const path of files) {
        const text = fileText(path);
        if (text == null) continue;
        const ms = matchesIn(text, re);
        if (!ms.length) continue;
        perFile.set(path, ms.length);
        for (const [s, e] of ms) {
          if (results.length < MAX_ROWS) {
            results.push({ file: path, line: lineOf(text, s), start: s, end: e, text: contextOf(text, s, e) });
          }
          total++;
        }
      }
      count.textContent = total > MAX_ROWS ? `${MAX_ROWS}+ matches in ${perFile.size} file(s)` : `${total} match${total === 1 ? "" : "es"} in ${perFile.size} file${perFile.size === 1 ? "" : "s"}`;
    }
    renderResults();
    highlight(query, re);
  }

  function renderResults() {
    const list = $("#te-results");
    if (!results.length) {
      list.innerHTML = `<div class="te-empty">No matches.</div>`;
      return;
    }
    list.innerHTML = results.map((r, i) => `
      <div class="te-row" data-i="${i}" role="button" tabindex="0">
        <span class="te-file">${esc(r.file)}</span>
        <span class="te-line">:${r.line}</span>
        <span class="te-ctx">${esc(r.text)}</span>
      </div>`).join("");
  }

  function esc(s) {
    return String(s ?? "").replace(/[&<>"']/g, (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }

  // highlights: editor + minimap through the compact machinery (bar hidden),
  // the preview pane, and the left file badges
  function highlight(query, re) {
    lastRe = query && re ? re : null;
    if (window.FindBar) {
      if (lastRe) FindBar.setSearch(query, opts);
      else FindBar.clearSearch();
    }
    markPreview(lastRe);
    decorateFiles();
  }

  /// the preview re-renders asynchronously (segments) — re-apply its marks
  function remarkPreview() {
    if (open && lastRe) markPreview(lastRe);
  }

  /// Mark plain-text matches inside the preview's rendered HTML (MathML
  /// included — the walk covers every text node). Capped.
  function markPreview(re) {
    const doc = document.getElementById("preview-doc");
    if (!doc) return;
    doc.querySelectorAll("mark.te-hit").forEach((m) => {
      const p = m.parentNode;
      while (m.firstChild) p.insertBefore(m.firstChild, m);
      m.remove();
    });
    doc.normalize();
    if (!re) return;
    const walker = document.createTreeWalker(doc, NodeFilter.SHOW_TEXT);
    const jobs = [];
    let node, marks = 0;
    const skip = new Set(["SCRIPT", "STYLE"]);
    while ((node = walker.nextNode()) && marks < MAX_PREVIEW_MARKS) {
      if (skip.has(node.parentNode.nodeName)) continue;
      const value = node.nodeValue;
      const len = value.length;
      re.lastIndex = 0;
      let m;
      while ((m = re.exec(value)) && marks < MAX_PREVIEW_MARKS) {
        if (!m[0]) { re.lastIndex++; continue; }
        jobs.push({ node, a: m.index, b: m.index + m[0].length });
        marks++;
      }
    }
    for (let i = jobs.length - 1; i >= 0; i--) {
      const j = jobs[i];
      try {
        j.node.splitText(j.b);
        const mid = j.node.splitText(j.a);
        const mark = document.createElement("mark");
        mark.className = "te-hit";
        mid.replaceWith(mark);
        mark.appendChild(mid);
      } catch { /* geometry changed — skip */ }
    }
  }

  /// Match-count badges on the left panel's file rows (renderFiles decorates
  /// through us, and we refresh it after each run).
  function decorateFiles() {
    const list = document.getElementById("file-list");
    if (!list) return;
    list.querySelectorAll(".te-count").forEach((n) => n.remove());
    if (!open || !perFile.size) return;
    list.querySelectorAll(".file-row").forEach((row) => {
      const n = perFile.get(row.dataset.path);
      if (n) {
        const chip = document.createElement("span");
        chip.className = "te-count";
        chip.textContent = n;
        chip.title = `${n} match${n === 1 ? "" : "es"} (Text edit)`;
        row.appendChild(chip);
      }
    });
  }

  // ── jump / replace ──────────────────────────────────────────────────────
  async function jump(i) {
    const r = results[i];
    if (!r || typeof openFile === "undefined") return;
    const wasActive = r.file === state.activeFile;
    await openFile(r.file, { line: r.line });
    await new Promise((res) => setTimeout(res, wasActive ? 0 : 120));
    const src = ta();
    if (src && state.activeFile === r.file) {
      src.focus();
      src.setSelectionRange(r.start, r.end);
      const line = src.value.slice(0, r.start).split("\n").length;
      _scrollEditorToLine && _scrollEditorToLine(line - 1, true);
      if (window.FindBar) FindBar.refresh();
    }
  }

  async function replaceAll() {
    const query = $("#te-what").value;
    const with_ = $("#te-with").value;
    if (!query || !results.length && !perFile.size) return;
    await ensureAllText().catch(() => {});
    const { re, error } = buildRe(query);
    if (error || !re) return;
    let touched = 0, replaced = 0;
    const failed = [];
    for (const path of [...perFile.keys()]) {
      const text = fileText(path);
      if (text == null) continue;
      const next = FindBar._pure.replaceMatches(text, re, with_, opts.regex);
      if (next === text) continue;
      const n = (text.match(re) || []).length;
      state.contents[path] = next;
      state.unsaved.add(path);
      if (path === state.activeFile) { replaceEditorText(next); setDirty(true); markPreviewStale(); }
      // a conflict or failure leaves the file marked unsaved
      let saved = false;
      try { saved = await queueSave(path, { background: true }); }
      catch (e) { console.warn("textedit replace-all", path, e); }
      if (saved) { replaced += n; touched++; } else failed.push(path);
    }
    renderFiles();
    if (failed.length) {
      scheduleAutosave();   // a passing error clears itself
      alert(`Not saved: ${failed.join(", ")}. The replacements there are kept as unsaved changes — open the file and press Save.`);
    }
    const count = $("#te-count");
    count.textContent = `Replaced ${replaced} in ${touched} file${touched === 1 ? "" : "s"}`;
    if (state.previewVisible) requestPreview("full");
    setTimeout(() => { if (open) run(); }, 800);
  }

  // ── open/close ──────────────────────────────────────────────────────────
  function applyToggles() {
    $("#te-case").classList.toggle("on", opts.caseSensitive);
    $("#te-word").classList.toggle("on", opts.wholeWord);
    $("#te-re").classList.toggle("on", opts.regex);
    $("#te-scope-file").classList.toggle("on", scope === "file");
    $("#te-scope-all").classList.toggle("on", scope === "all");
  }

  function openDialog() {
    // docked in the right panel: activate the tab
    if (typeof setReportTab === "function") setReportTab("textedit");
    tabShown();
  }

  /// the tab became visible (setReportTab calls us)
  function tabShown() {
    open = true;
    // seed from the compact bar's current search, like Word remembering
    if (window.FindBar) {
      const s = FindBar.getSearch();
      if (s && s.query && !$("#te-what").value) {
        $("#te-what").value = s.query;
        Object.assign(opts, s.opts);
      }
    }
    applyToggles();
    scheduleRun();
  }

  /// leaving the tab (or Done): clear every highlight
  function tabHidden() {
    open = false;
    lastRe = null;
    results = [];
    perFile = new Map();
    if (window.FindBar) FindBar.clearSearch();
    markPreview(null);
    decorateFiles();
    if ($("#te-results")) $("#te-results").innerHTML = "";
    const count = $("#te-count");
    if (count) count.textContent = "";
  }

  function closeDialog() { tabHidden(); }

  function scheduleRun() {
    clearTimeout(runTimer);
    runTimer = setTimeout(run, RUN_MS);
  }

  function init() {
    document.querySelectorAll("[data-tool=textedit]").forEach((b) =>
      b.addEventListener("click", openDialog));
    // the compact bar's ⋯ button opens the full dialog with its query
    const full = document.getElementById("fb-full");
    if (full) full.addEventListener("click", () => {
      const s = window.FindBar && FindBar.getSearch();
      if (s) $("#te-what").value = s.query;
      if (window.FindBar) FindBar.closeBar();
      openDialog();
    });
    $("#te-what").addEventListener("input", scheduleRun);
    $("#te-what").addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); scheduleRun(); }
      if (e.key === "Escape") closeDialog();
    });
    for (const [id, key] of [["te-case", "caseSensitive"], ["te-word", "wholeWord"], ["te-re", "regex"]]) {
      $("#" + id).addEventListener("click", () => {
        opts[key] = !opts[key];
        applyToggles();
        scheduleRun();
      });
    }
    $("#te-scope-file").addEventListener("click", () => { scope = "file"; applyToggles(); scheduleRun(); });
    $("#te-scope-all").addEventListener("click", () => { scope = "all"; applyToggles(); scheduleRun(); });
    $("#te-results").addEventListener("click", (e) => {
      const row = e.target.closest(".te-row");
      if (row) jump(+row.dataset.i);
    });
    $("#te-replace-all").addEventListener("click", replaceAll);
    $("#te-done").addEventListener("click", () => {
      tabHidden();
      if (typeof setReportTab === "function") setReportTab(state.rtab === "textedit" ? "report" : state.rtab);
    });
  }

  return { init, openDialog, closeDialog, tabShown, tabHidden, decorateFiles, scheduleRun, remarkPreview,
           isOpen: () => open,
           _pure: { contextOf, lineOf } };
});
