// Find & Replace for the source editor — a Word-style bar (Find what /
// Replace with, More >> to unfold replace, Match case / Whole word / Regex).
//
// The editor renders no text of its own: #source is a transparent textarea
// over the #highlight overlay (same metrics, synced scroll). Matches are
// therefore marked INTO the overlay — they flow with soft-wrapped lines for
// free and cost nothing until the next highlight pass rebuilds the overlay
// (tw:source re-injects, debounced). Match computation is capped, and only
// the first MAX_RENDER matches are decorated; the count and the minimap
// ticks still reflect the whole file.
"use strict";

(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.FindBar = api;
})(typeof self !== "undefined" ? self : this, () => {
  const MAX_MATCHES = 5000;   // compute cap (count clamps beyond)
  const MAX_RENDER = 400;     // decoration cap in the overlay
  const REFRESH_MS = 120;     // debounce while typing

  const opts = { caseSensitive: false, wholeWord: false, regex: false };
  let open = false, showReplace = false;
  let searchActive = false;   // marks without the bar (driven by TextEdit)
  let matches = [];           // sorted [start, end) pairs
  let cur = -1;               // index into matches
  let refreshTimer = 0;

  // ── pure helpers (unit-tested) ──────────────────────────────────────────
  function escapeRe(s) {
    return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  }

  /// {re, error}: the query as a RegExp under the current options, or a
  /// readable error for bad patterns.
  function buildRe(query, o) {
    if (!query) return { re: null, error: null };
    let src = o.regex ? query : escapeRe(query);
    if (o.wholeWord) src = `\\b(?:${src})\\b`;
    let re;
    try {
      re = new RegExp(src, o.caseSensitive ? "g" : "gi");
    } catch (e) {
      return { re: null, error: `bad regex: ${e.message}` };
    }
    return { re, error: null };
  }

  /// All matches as [start, end) pairs, capped.
  function computeMatches(text, re) {
    if (!re) return [];
    const out = [];
    re.lastIndex = 0;
    let m, guard = 0;
    while ((m = re.exec(text)) && out.length < MAX_MATCHES) {
      out.push([m.index, m.index + (m[0].length || 1)]);  // empty match advances
      if (m.index === re.lastIndex) re.lastIndex++;
      if (++guard > 100000) break;
    }
    return out;
  }

  /// The replacement text for one match — regex modes substitute $1…,
  /// plain text replaces literally ($ has no meaning, like Word).
  function expandReplacement(matchText, re1, replacement, isRegex) {
    if (!isRegex) return replacement;
    return matchText.replace(re1, replacement);
  }

  /// Replace exactly what computeMatches highlights (case, whole word);
  /// plain text inserts the replacement as typed.
  function replaceMatches(text, re, replacement, isRegex) {
    if (!re) return text;
    re.lastIndex = 0;
    return text.replace(re, isRegex ? replacement : () => replacement);
  }

  // ── dom ────────────────────────────────────────────────────────────────
  const $ = (sel) => document.querySelector(sel);

  function ta() { return document.getElementById("source"); }
  function hl() { return document.getElementById("highlight"); }

  function loadOpts() {
    try { Object.assign(opts, JSON.parse(localStorage.getItem("tw_find_opts") || "{}")); } catch { /* private mode */ }
  }
  function saveOpts() {
    try { localStorage.setItem("tw_find_opts", JSON.stringify(opts)); } catch { /* private mode */ }
  }

  function applyOptButtons() {
    $("#fb-case").classList.toggle("on", opts.caseSensitive);
    $("#fb-word").classList.toggle("on", opts.wholeWord);
    $("#fb-re").classList.toggle("on", opts.regex);
  }

  // ── matching + decoration ──────────────────────────────────────────────
  function refresh(injectOnly) {
    const bar = $("#find-bar");
    if ((!open && !searchActive) || !bar) return;
    if (open && bar.hidden) return;
    const text = ta() ? ta().value : "";
    if (!injectOnly) {
      const { re, error } = buildRe($("#fb-what").value, opts);
      const count = $("#fb-count");
      if (error) {
        count.textContent = error;
        count.classList.add("fb-err");
        matches = []; cur = -1;
      } else {
        count.classList.remove("fb-err");
        matches = computeMatches(text, re);
        cur = matches.length ? nearestToCaret() : -1;
        count.textContent = matches.length >= MAX_MATCHES
          ? `${MAX_MATCHES}+ results`
          : cur >= 0 ? `${cur + 1}/${matches.length}` : `${matches.length} results`;
      }
      $("#fb-what").classList.toggle("fb-none", !error && !matches.length);
      if (window.Minimap) Minimap.setFind(linesOf(matches));
    }
    injectMarks();
    scrollToCurrent();
  }

  function nearestToCaret() {
    const caret = ta().selectionStart || 0;
    for (let i = 0; i < matches.length; i++) {
      if (matches[i][0] >= caret) return i;
    }
    return 0;   // wrap to the top
  }

  function linesOf(ms) {
    const text = ta().value;
    const starts = [];         // line start offsets (built lazily once)
    let pos = 0;
    for (const line of text.split("\n")) { starts.push(pos); pos += line.length + 1; }
    const out = new Map();
    for (const [s] of ms.slice(0, MAX_RENDER)) {
      let lo = 0, hi = starts.length - 1;
      while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (starts[mid] <= s) lo = mid; else hi = mid - 1; }
      out.set(lo + 1, 2);      // 1-based line, kind 2 (find)
    }
    return out;
  }

  /// Wrap the match ranges into the #highlight overlay's text nodes. The
  /// overlay's plain text equals the editor's (markup wraps tokens), so a
  /// TreeWalker with a running offset maps source offsets onto nodes.
  function injectMarks() {
    const el = hl();
    if (!el) return;
    // clear previous marks (unwrap, then normalize to rejoin text nodes)
    el.querySelectorAll("mark.find-hit, mark.find-cur").forEach((m) => {
      const p = m.parentNode;
      while (m.firstChild) p.insertBefore(m.firstChild, m);
      m.remove();
    });
    el.normalize();
    if (!matches.length) return;
    const limit = Math.min(matches.length, MAX_RENDER);
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const jobs = [];           // {node, a, b, hit}
    let node, base = 0, mi = 0;
    while ((node = walker.nextNode()) && mi < limit) {
      const len = node.nodeValue.length;
      while (mi < limit && matches[mi][0] < base + len) {
        const [s, e] = matches[mi];
        if (s >= base + len) break;
        jobs.push({ node, a: Math.max(0, s - base), b: Math.min(len, e - base), hit: mi === cur });
        if (e <= base + len) mi++; else break;   // spans nodes: mark each part
      }
      base += len;
    }
    // reverse order: several matches can share one text node, and a
    // splitText at a higher offset never invalidates the lower ones
    for (let i = jobs.length - 1; i >= 0; i--) {
      const j = jobs[i];
      const t = j.node;
      try {
        if (j.a === 0 && j.b === t.nodeValue.length) {
          wrap(t, j.hit);
        } else {
          t.splitText(j.b);
          const mid = t.splitText(j.a);
          wrap(mid, j.hit);
        }
      } catch { /* node geometry changed under us — skip this mark */ }
    }
    function wrap(textNode, isCur) {
      const m = document.createElement("mark");
      m.className = isCur ? "find-cur" : "find-hit";
      textNode.replaceWith(m);
      m.appendChild(textNode);
    }
  }

  function scrollToCurrent() {
    const el = hl();
    const src = ta();
    if (!el || !src || cur < 0) return;
    const mark = el.querySelector("mark.find-cur");
    if (mark) {
      const y = mark.offsetTop;
      if (y < src.scrollTop + 8 || y > src.scrollTop + src.clientHeight - 30) {
        src.scrollTop = Math.max(0, y - src.clientHeight / 2);
      }
    }
    const [s, e] = matches[cur];
    if (document.activeElement !== $("#fb-what")) {
      src.setSelectionRange(s, e);
    }
  }

  // ── actions ────────────────────────────────────────────────────────────
  function goTo(delta) {
    if (!matches.length) { refresh(); return; }
    cur = (cur + delta + matches.length) % matches.length;
    const count = $("#fb-count");
    count.textContent = `${cur + 1}/${matches.length}`;
    injectMarks();
    scrollToCurrent();
  }

  function replaceCurrent() {
    const src = ta();
    if (!src || cur < 0 || !matches.length) return;
    const [s, e] = matches[cur];
    const text = src.value;
    const matchText = text.slice(s, e);
    const isRe = opts.regex;
    const { re } = buildRe($("#fb-what").value, opts);
    const re1 = re && new RegExp(re.source, opts.caseSensitive ? "" : "i");
    const ins = expandReplacement(matchText, re1, $("#fb-with").value, isRe);
    src.value = text.slice(0, s) + ins + text.slice(e);
    src.dispatchEvent(new Event("input", { bubbles: true }));
    refresh();
  }

  function replaceAll() {
    const src = ta();
    if (!src) return;
    const what = $("#fb-what").value;
    if (!what || !matches.length) return;
    const { re, error } = buildRe(what, opts);
    if (error || !re) return;
    const n = (src.value.match(re) || []).length;
    src.value = replaceMatches(src.value, re, $("#fb-with").value, opts.regex);
    src.dispatchEvent(new Event("input", { bubbles: true }));
    flash(`Replaced ${n}`);
    refresh();
  }

  function flash(text) {
    const count = $("#fb-count");
    count.textContent = text;
    setTimeout(() => { if (open) refresh(); }, 900);
  }

  // ── open/close ─────────────────────────────────────────────────────────
  function openBar(withReplace) {
    open = true;
    const bar = $("#find-bar");
    bar.hidden = false;
    if (withReplace) showReplace = true;
    $("#fb-replace-row").hidden = !showReplace;
    const what = $("#fb-what");
    const src = ta();
    if (src && src.selectionStart !== src.selectionEnd) {
      // seed the query with the selection, like Word
      const sel = src.value.slice(src.selectionStart, src.selectionEnd);
      if (sel.length <= 200 && !sel.includes("\n")) what.value = sel;
    }
    what.focus();
    what.select();
    refresh();
  }

  function closeBar() {
    open = false;
    const bar = $("#find-bar");
    if (bar) bar.hidden = true;
    matches = []; cur = -1;
    const el = hl();
    if (el) {
      el.querySelectorAll("mark.find-hit, mark.find-cur").forEach((m) => {
        const p = m.parentNode;
        while (m.firstChild) p.insertBefore(m.firstChild, m);
        m.remove();
      });
      el.normalize();
    }
    if (window.Minimap) Minimap.setFind(new Map());
    const src = ta();
    if (src) src.focus();
  }

  function isOpen() { return open; }

  /// Highlight a search without showing the bar (the Text edit dialog drives
  /// this): same marks, same minimap ticks.
  function setSearch(query, o) {
    const what = $("#fb-what");
    if (what && query != null) what.value = query;
    if (o) Object.assign(opts, o);
    searchActive = true;
    refresh();
  }

  function clearSearch() {
    searchActive = false;
    matches = []; cur = -1;
    const el = hl();
    if (el) {
      el.querySelectorAll("mark.find-hit, mark.find-cur").forEach((m) => {
        const p = m.parentNode;
        while (m.firstChild) p.insertBefore(m.firstChild, m);
        m.remove();
      });
      el.normalize();
    }
    if (window.Minimap) Minimap.setFind(new Map());
  }

  function getSearch() {
    const what = $("#fb-what");
    return { query: what ? what.value : "", opts: { ...opts } };
  }

  /// tw:source fires after every highlight pass (typing, file switches) —
  /// recompute debounced so bursts cost one pass.
  function onSourceChanged() {
    if (!open && !searchActive) return;
    clearTimeout(refreshTimer);
    refreshTimer = setTimeout(() => refresh(), REFRESH_MS);
  }

  function init() {
    loadOpts();
    applyOptButtons();
    const what = $("#fb-what");
    what.addEventListener("input", () => { cur = -1; refresh(); });
    what.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); goTo(e.shiftKey ? -1 : 1); }
      if (e.key === "Escape") { e.preventDefault(); closeBar(); }
    });
    $("#fb-with").addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); replaceCurrent(); }
      if (e.key === "Escape") { e.preventDefault(); closeBar(); }
    });
    $("#fb-prev").addEventListener("click", () => goTo(-1));
    $("#fb-next").addEventListener("click", () => goTo(1));
    $("#fb-replace").addEventListener("click", replaceCurrent);
    $("#fb-all").addEventListener("click", replaceAll);
    $("#fb-close").addEventListener("click", closeBar);
    $("#fb-more").addEventListener("click", () => {
      showReplace = !showReplace;
      $("#fb-replace-row").hidden = !showReplace;
      $("#fb-more").classList.toggle("on", showReplace);
      if (showReplace) $("#fb-with").focus();
    });
    for (const [id, key] of [["fb-case", "caseSensitive"], ["fb-word", "wholeWord"], ["fb-re", "regex"]]) {
      $("#" + id).addEventListener("click", () => {
        opts[key] = !opts[key];
        applyOptButtons();
        saveOpts();
        refresh();
      });
    }
    // Esc in the editor closes the bar; Cmd/Ctrl+F opens it (Word muscle
    // memory), seeded with the selection
    const src = ta();
    if (src) {
      src.addEventListener("keydown", (e) => {
        if (e.key === "Escape" && open) { e.preventDefault(); closeBar(); }
      });
    }
    document.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && (e.key === "f" || e.key === "F")) {
        e.preventDefault();
        openBar(e.shiftKey);
      }
    }, true);
  }

  return { init, openBar, closeBar, isOpen, onSourceChanged, refresh, setSearch, clearSearch, getSearch,
           _pure: { escapeRe, buildRe, computeMatches, expandReplacement, replaceMatches } };
});
