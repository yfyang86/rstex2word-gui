// Word templates in the right panel (Convert tab): the gallery of built-in and
// project templates with page thumbnails, the style-preview dialog (sample
// page + every style's fonts and spacing, or the page rendered by
// LibreOffice), "Word styles" for the live preview, and "Render pages" for
// the converted document.
//
// Server: app/templates_api.py over app/wordtemplates.py. WordStyle
// (wordstyle.js) turns a template's style summary into CSS. app.js reads the
// choice through tplOptions() and saves it with the project's settings.
"use strict";

const TPL = {
  list: [], render: false, styles: [], project: [], summaries: {}, sel: "", pending: null,
  loaded: false, wordPreview: false, modal: null, renders: {}, projectFor: null,
};
const TPL_PREVIEW_KEY = "tw_word_styles";
const tq = (s) => String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const tplPx = (mm) => mm * 96 / 25.4;

// ── the choice, as conversion options ───────────────────────────────────
// "" = tex2word default, "builtin:<id>" = a built-in, otherwise a project .docx path
function tplOptions() {
  const v = TPL.sel || "";
  if (v.startsWith("builtin:")) return { template: v.slice(8), reference_doc: null };
  if (v) return { template: null, reference_doc: v };
  return { template: null, reference_doc: null };
}

function tplApplySettings(s) {
  s = s || {};
  const v = s.reference_doc ? s.reference_doc : (s.template && s.template !== "default" ? `builtin:${s.template}` : "");
  TPL.pending = v;
  TPL.projectFor = null;          // a (new) project's own templates load next; check the choice then
  if (TPL.loaded) tplSetSelection(v, true);
}

function tplInfo(v) {
  if (v.startsWith("builtin:")) return TPL.list.find((t) => t.id === v.slice(8)) || null;
  if (!v) return TPL.list.find((t) => t.id === "default") || { id: "default", name: "tex2word default" };
  const p = TPL.project.find((t) => t.path === v);
  return p ? { id: v, name: p.name, description: `Your template: ${v}`, project: true, path: v, error: p.error } : null;
}

function tplSummaryText() {
  if (!TPL.sel) return "";
  const t = tplInfo(TPL.sel);
  return t ? `template ${t.name}` : "";
}

function tplFilesChanged() {
  if (!state.project) return;
  const docx = (state.files || []).filter((f) => f.is_binary && /\.docx$/i.test(f.path)).map((f) => f.path).sort().join("|");
  if (TPL.projectFor === state.project.id + "|" + docx) return;
  tplLoadProject();
}

// ── data ────────────────────────────────────────────────────────────────
async function tplLoad() {
  try {
    const r = await api("GET", "/api/templates?summaries=true");
    TPL.list = r.templates;
    TPL.render = !!r.render;
    TPL.styles = r.styles;
    for (const t of r.templates) TPL.summaries[t.id === "default" ? "" : `builtin:${t.id}`] = t.summary;
  } catch { TPL.list = []; }
  TPL.loaded = true;
  $("#btn-render-pages").hidden = !TPL.render;
  $("#tpl-tab-render").hidden = !TPL.render;
  tplCss();
  if (TPL.pending != null) tplSetSelection(TPL.pending, true);
  else tplRender();
}

async function tplLoadProject() {
  if (!state.project) { TPL.project = []; return tplRender(); }
  const pid = state.project.id;
  const docx = (state.files || []).filter((f) => f.is_binary && /\.docx$/i.test(f.path)).map((f) => f.path).sort().join("|");
  TPL.projectFor = pid + "|" + docx;
  try { TPL.project = await api("GET", `/api/projects/${pid}/templates`); } catch { TPL.project = []; }
  await Promise.all(TPL.project.filter((t) => !t.error && !TPL.summaries[t.path]).map(async (t) => {
    try { TPL.summaries[t.path] = await api("GET", `/api/projects/${pid}/templates/styles?path=${encodeURIComponent(t.path)}`); } catch { /* shown as unreadable */ }
  }));
  if (TPL.sel && !TPL.sel.startsWith("builtin:") && !TPL.project.some((t) => t.path === TPL.sel)) TPL.sel = "";
  tplCss();
  tplRender();
  tplApplyPreview();
}

function tplSetSelection(v, quiet) {
  TPL.sel = v || "";
  TPL.pending = null;
  if (TPL.sel && !TPL.sel.startsWith("builtin:") && TPL.loaded && TPL.projectFor && !TPL.project.some((t) => t.path === TPL.sel)) TPL.sel = "";
  tplMarkSelection();
  tplApplyPreview();
  if (!quiet) updateSettingsSummary();
}

// Move the highlight without rebuilding the tiles (a double-click must land on the same one).
function tplMarkSelection() {
  const box = $("#tpl-gallery");
  if (!box || !box.querySelector("[data-tpl]")) return tplRender();
  box.querySelectorAll("[data-tpl]").forEach((t) => {
    const on = t.dataset.tpl === TPL.sel;
    t.classList.toggle("on", on);
    t.setAttribute("aria-selected", String(on));
  });
  const cur = TPL.loaded ? tplInfo(TPL.sel) : null;
  $("#tpl-current").textContent = cur ? cur.name : "";
  tplRenderInfo();
}

// ── CSS for every known template (thumbnails, sample pages) ─────────────
function tplKeyClass(key) {
  const keys = Object.keys(TPL.summaries);
  return `ws-k${Math.max(0, keys.indexOf(key))}`;
}

function tplCss() {
  let el = document.getElementById("tpl-css");
  if (!el) { el = document.createElement("style"); el.id = "tpl-css"; document.head.appendChild(el); }
  el.textContent = Object.entries(TPL.summaries).filter(([, s]) => s)
    .map(([k, s]) => WordStyle.css(s, `.ws-page.${tplKeyClass(k)}`, { page: true })).join("\n");
}

function tplPage(key, opts = {}) {
  const s = TPL.summaries[key];
  if (!s) return `<div class="tpl-thumb-missing">?</div>`;
  const pg = WordStyle.page(s);
  const hf = WordStyle.headerFooter(s, 1);
  const lang = (s.styles.Normal && s.styles.Normal.east_asia && /sim|song|hei|kai|ming|宋|黑/i.test(s.styles.Normal.east_asia)) ? "zh" : "en";
  const strip = (lines, where) => lines.map((l) => `<div class="ws-hf ws-${where}" style="text-align:${tq(l.align)};top:${where === "header" ? Math.max(4, pg.margins.top / 2.4) : ""}mm;bottom:${where === "footer" ? Math.max(4, pg.margins.bottom / 2.4) : ""}mm;left:${pg.margins.left}mm;right:${pg.margins.right}mm">${tq(l.text)}</div>`).join("");
  const scale = opts.width ? opts.width / tplPx(pg.width) : 1;
  return `<div class="ws-frame" style="width:${opts.width ? opts.width : tplPx(pg.width)}px;height:${tplPx(pg.height) * scale}px">
    <div class="ws-page ${tplKeyClass(key)}" style="transform:scale(${scale});height:${pg.height}mm">${strip(hf.header, "header")}${WordStyle.sampleHtml(lang)}${strip(hf.footer, "footer")}</div></div>`;
}

// ── gallery ─────────────────────────────────────────────────────────────
function tplTiles() {
  const tiles = [];
  for (const t of TPL.list) tiles.push({ key: t.id === "default" ? "" : `builtin:${t.id}`, name: t.name, sub: t.page, accent: t.accent });
  for (const t of TPL.project) tiles.push({ key: t.path, name: t.name, sub: t.error ? "unreadable" : `yours · ${t.page || ""}`, project: true, error: t.error });
  return tiles;
}

function tplRender() {
  const box = $("#tpl-gallery");
  if (!box) return;
  const tiles = tplTiles().map((t) => `<button class="tpl-tile${t.key === TPL.sel ? " on" : ""}${t.project ? " mine" : ""}" data-tpl="${tq(t.key)}" role="option"
      aria-selected="${t.key === TPL.sel}" title="${tq(t.name)}"${t.error ? " disabled" : ""}>
      <span class="tpl-thumb">${t.error ? '<span class="tpl-thumb-missing">!</span>' : tplPage(t.key, { width: 56 })}</span>
      <span class="tpl-name">${tq(t.name)}</span><span class="tpl-sub">${tq(t.sub)}</span>
      ${t.error ? "" : `<span class="tpl-peek" data-tpl-peek="${tq(t.key)}" title="Preview its styles without choosing it" aria-hidden="true"><svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg></span>`}</button>`).join("");
  box.innerHTML = tiles + `<button class="tpl-tile tpl-upload" data-tpl-upload title="Use your own Word template: a .docx whose styles (Normal, Heading 1…, Caption) and page set the look">
      <span class="tpl-thumb tpl-plus">+</span><span class="tpl-name">Upload .docx</span><span class="tpl-sub">your template</span></button>`;
  const cur = TPL.loaded ? tplInfo(TPL.sel) : null;
  $("#tpl-current").textContent = cur ? cur.name : "";
  tplRenderInfo();
}

function tplRecommended(t) {
  if (!t || !t.recommended) return [];
  const o = readOptions();
  const out = [];
  for (const [k, v] of Object.entries(t.recommended)) {
    const cur = { columns: o.columns, number_by_section: o.number_by_section, language: o.language }[k];
    if (cur === v || (k === "language" && (cur || "") === (v || ""))) continue;
    const label = k === "columns" ? `${v} columns` : k === "number_by_section" ? (v ? "numbering by section" : "plain numbering") :
      k === "language" ? `language ${v}` : `${k} = ${v}`;
    out.push({ k, v, label });
  }
  return out;
}

function tplRenderInfo() {
  const box = $("#tpl-info");
  if (!box || !TPL.loaded) return;
  const t = tplInfo(TPL.sel);
  const s = TPL.summaries[TPL.sel];
  if (!t) { box.innerHTML = ""; return; }
  const n = s && s.styles.Normal;
  const pg = s ? WordStyle.page(s) : null;
  const facts = s ? [pg.size + (s.page.landscape ? " landscape" : ""), `margins ${tplCm(pg.margins)}`,
    n ? `${n.font || "default font"}${n.east_asia && n.east_asia !== n.font ? " / " + n.east_asia : ""} ${n.size || ""} pt` : ""].filter(Boolean).join(" · ") : "";
  const rec = tplRecommended(t);
  const warn = s && s.warnings.length ? `<div class="tpl-warn" title="${tq(s.warnings.join("\n"))}">${s.warnings.length} style${s.warnings.length === 1 ? "" : "s"} won't apply — <button class="tg-link" data-tpl-act="preview">see why</button></div>` : "";
  const dl = t.project ? `<a class="tg-link" href="${tq(withToken(`/api/projects/${state.project.id}/files/${t.path.split("/").map(encodeURIComponent).join("/")}/raw`))}" download>Download</a>`
    : `<a class="tg-link" href="${tq(withToken(`/api/templates/${t.id}/docx`))}" download title="Open it in Word, change the styles, and upload it back as your own template">Download .docx</a>`;
  box.innerHTML = `<p class="tpl-desc">${tq(t.description || "")}</p>
    ${facts ? `<div class="tpl-facts">${tq(facts)}</div>` : ""}
    ${rec.length ? `<div class="tpl-rec">Suggests ${rec.map((r) => `<b>${tq(r.label)}</b>`).join(", ")} <button class="btn-small btn-secondary" data-tpl-act="apply-rec">Apply</button></div>` : ""}
    ${warn}
    <div class="tpl-links">${dl}${t.project ? ` · <button class="tg-link" data-tpl-act="remove" title="Delete ${tq(t.path)} from the project">Delete</button>` : ""}</div>`;
}

function tplCm(m) {
  const cm = (x) => +(x / 10).toFixed(2);
  const all = [m.top, m.right, m.bottom, m.left];
  return all.every((x) => x === all[0]) ? `${cm(all[0])} cm` : all.map(cm).join(" / ") + " cm";
}

function tplApplyRecommended() {
  const t = tplInfo(TPL.sel);
  for (const r of tplRecommended(t)) {
    if (r.k === "columns") $("#opt-columns").value = r.v;
    if (r.k === "number_by_section") $("#opt-section").checked = !!r.v;
    if (r.k === "language") $("#opt-lang").value = r.v || "";
  }
  updateSettingsSummary();
  tplRenderInfo();
  if (typeof markPreviewStale === "function") markPreviewStale();
}

async function tplUpload(file) {
  if (!file || !state.project) return;
  if (!/\.docx$/i.test(file.name)) { alert("A Word template is a .docx file."); return; }
  const path = `templates/${file.name.replace(/[^\w.\- ]+/g, "_")}`;
  try {
    const fd = new FormData();
    fd.append("file", file);
    const meta = await api2("POST", `/api/projects/${state.project.id}/assets/${path.split("/").map(encodeURIComponent).join("/")}`, fd);
    state.files = state.files.filter((f) => f.path !== path);
    state.files.push(meta);
    delete TPL.summaries[path];
    renderFiles();
    await tplLoadProject();
    tplSetSelection(path);
  } catch (e) { alert("Upload failed: " + e.message); }
}

// ── live preview in Word styles ─────────────────────────────────────────
function tplApplyPreview() {
  const doc = $("#preview-doc");
  const btn = $("#btn-word-styles");
  if (!doc || !btn) return;
  btn.setAttribute("aria-pressed", String(TPL.wordPreview));
  btn.classList.toggle("on", TPL.wordPreview);
  let el = document.getElementById("tpl-preview-css");
  const s = TPL.summaries[TPL.sel];
  doc.classList.toggle("word-styles", TPL.wordPreview && !!s);
  if (!TPL.wordPreview || !s) { if (el) el.textContent = ""; doc.removeAttribute("data-ws-header"); doc.removeAttribute("data-ws-footer"); return; }
  if (!el) { el = document.createElement("style"); el.id = "tpl-preview-css"; document.head.appendChild(el); }
  const pg = WordStyle.page(s);
  const hf = WordStyle.headerFooter(s, 1);
  const scope = "#preview-doc.word-styles";
  el.textContent = WordStyle.css(s, scope) + `
${scope} { --ws-page: ${pg.width}mm; --ws-text: ${pg.textWidth}mm;
  background: linear-gradient(to right, var(--ws-desk) calc(50% - var(--ws-page) / 2), #fff calc(50% - var(--ws-page) / 2),
    #fff calc(50% + var(--ws-page) / 2), var(--ws-desk) calc(50% + var(--ws-page) / 2)); padding-top: ${Math.min(pg.margins.top, 30)}mm; }
${scope} > * { max-width: min(var(--ws-text), calc(100% - 32px)); }
${scope}::before { content: attr(data-ws-header); display: block; max-width: min(var(--ws-text), calc(100% - 32px)); margin: -${Math.min(pg.margins.top, 30) * 0.6}mm auto ${Math.min(pg.margins.top, 30) * 0.35}mm; font-size: 9pt; color: #666; text-align: ${hf.header[0] ? hf.header[0].align : "center"}; min-height: 1em; }
${scope}::after { content: attr(data-ws-footer); display: block; max-width: min(var(--ws-text), calc(100% - 32px)); margin: 18mm auto 0; font-size: 9pt; color: #666; text-align: ${hf.footer[0] ? hf.footer[0].align : "center"}; }`;
  doc.setAttribute("data-ws-header", hf.header.map((l) => l.text).join("  "));
  doc.setAttribute("data-ws-footer", hf.footer.map((l) => l.text).join("  "));
}

// ── the style-preview dialog ────────────────────────────────────────────
function tplOpen(key, view) {
  TPL.modal = { key: key == null ? TPL.sel : key, view: view || "sheet", pages: null };
  $("#tpl-modal").hidden = false;
  tplRenderModal();
  if (TPL.modal.view === "render") tplRenderPages();
}

function tplClose() {
  $("#tpl-modal").hidden = true;
  TPL.modal = null;
}

function tplRenderModal() {
  const m = TPL.modal;
  if (!m) return;
  const doc = m.key === "@document";
  const t = doc ? { name: "the converted document" } : tplInfo(m.key);
  const s = doc ? TPL.summaries[TPL.sel] : TPL.summaries[m.key];
  $("#tpl-modal-title").textContent = doc ? "Rendered pages" : `Style preview — ${t ? t.name : ""}`;
  document.querySelectorAll("#tpl-tabs [data-tview]").forEach((b) => b.classList.toggle("active", b.dataset.tview === m.view));
  $("#tpl-tabs").hidden = doc;
  const wrap = $("#tpl-pagewrap");
  if (m.view === "render") {
    wrap.innerHTML = m.pages === null ? `<div class="tpl-rendering"><span class="spin"></span> Rendering with LibreOffice…</div>`
      : m.pages.error ? `<div class="tpl-rendering bad">${tq(m.pages.error)}</div>`
      : m.pages.pages.map((src, i) => `<figure class="tpl-rpage"><img src="${tq(src)}" alt="Page ${i + 1}"><figcaption>Page ${i + 1}${m.pages.page_count ? ` of ${m.pages.page_count}` : ""}</figcaption></figure>`).join("") +
        `<p class="muted tpl-note">Rendered by LibreOffice in ${(m.pages.ms / 1000).toFixed(1)} s${m.pages.page_count > m.pages.pages.length ? ` — the first ${m.pages.pages.length} pages` : ""}. Word may differ slightly (fonts it has that this server lacks).</p>`;
  } else {
    const width = Math.min(560, Math.max(320, wrap.clientWidth - 40 || 520));
    wrap.innerHTML = `<div class="tpl-big">${tplPage(m.key, { width })}</div>`;
  }
  const side = $("#tpl-side");
  if (!s) { side.innerHTML = doc ? "" : `<p class="muted">No style information.</p>`; }
  else {
    const pg = WordStyle.page(s);
    const rows = (TPL.styles.length ? TPL.styles : Object.keys(s.styles).map((id) => ({ id, label: s.styles[id].label }))).map((st) => {
      const x = s.styles[st.id];
      if (!x) return "";
      return `<tr><th>${tq(st.label)}</th><td>${tq(WordStyle.describe(x))}</td><td>${x.defined ? '<span class="tpl-badge">template</span>' : '<span class="tpl-badge fb" title="The template doesn\'t define this style, so tex2word\'s own is used (on top of the template\'s Normal)">tex2word</span>'}</td></tr>`;
    }).join("");
    const hf = (s.headers || []).map((h) => `<li>${h.kind === "header" ? "Header" : "Footer"}${h.type !== "default" ? ` (${tq(h.type)} page)` : ""}: “${tq(h.text.replace(/\{PAGE\}/g, "#"))}”, ${tq(h.align || "left")}</li>`).join("");
    side.innerHTML = `${doc ? `<p class="muted">Converted with ${tq((tplInfo(TPL.sel) || {}).name || "tex2word default")} and the current settings.</p>` : ""}
      <h4>Page</h4><p>${tq(pg.size)}${s.page.landscape ? " landscape" : ""} (${pg.width} × ${pg.height} mm) · margins ${tq(tplCm(pg.margins))}</p>
      ${hf ? `<h4>Header &amp; footer</h4><ul class="tpl-hf">${hf}</ul>` : ""}
      ${s.warnings.length ? `<h4>Won't apply</h4><ul class="tpl-warns">${s.warnings.map((w) => `<li>${tq(w)}</li>`).join("")}</ul>` : ""}
      ${doc ? "" : `<h4>Styles</h4><table class="tpl-styles"><tbody>${rows}</tbody></table>`}`;
  }
  const foot = $("#tpl-foot");
  if (doc) { foot.innerHTML = `<span class="spacer"></span><button class="btn-small btn-primary" data-tpl-act="close">Close</button>`; return; }
  const using = m.key === TPL.sel;
  const dl = t && t.project ? "" : `<a class="btn-small btn-secondary" href="${tq(withToken(`/api/templates/${t ? t.id : "default"}/docx`))}" download>Download .docx</a>`;
  foot.innerHTML = `${dl}<span class="spacer"></span>${using ? `<span class="muted">This is the project's template.</span>` :
    `<button class="btn-small btn-primary" data-tpl-act="use">Use this template</button>`}`;
}

async function tplRenderPages() {
  const m = TPL.modal;
  if (!m) return;
  m.pages = null;
  tplRenderModal();
  try {
    let r;
    if (m.key === "@document") {
      if (state.dirty) await saveActive(false);
      r = await api("POST", `/api/projects/${state.project.id}/render`, { options: readOptions(), main_path: effectiveMain(), max_pages: 3 });
    } else if (m.key.startsWith("builtin:") || m.key === "") {
      const id = m.key ? m.key.slice(8) : "default";
      r = TPL.renders[id] || await api("POST", `/api/templates/${id}/render`, { max_pages: 1 });
      TPL.renders[id] = r;
    } else {
      r = await api("POST", `/api/projects/${state.project.id}/templates/render?path=${encodeURIComponent(m.key)}`, { max_pages: 2 });
    }
    if (TPL.modal === m) m.pages = r;
  } catch (e) { if (TPL.modal === m) m.pages = { error: e.message }; }
  if (TPL.modal === m) tplRenderModal();
}

async function tplRemove(path) {
  if (!confirm(`Delete ${path} from the project? Conversions go back to ${tplInfo("").name}.`)) return;
  try { await api("DELETE", fileUrl(path)); } catch (e) { alert(e.message); return; }
  delete state.contents[path];
  state.unsaved.delete(path);
  state.files = state.files.filter((f) => f.path !== path);
  renderFiles();
  if (TPL.sel === path) tplSetSelection("");
  await tplLoadProject();
}

// ── wiring ──────────────────────────────────────────────────────────────
document.addEventListener("DOMContentLoaded", () => {
  try { TPL.wordPreview = localStorage.getItem(TPL_PREVIEW_KEY) === "1"; } catch { /* private mode */ }
  // the gallery loads in startApp() (app.js), once signed in
  $("#tpl-gallery").addEventListener("click", (e) => {
    if (e.target.closest("[data-tpl-upload]")) return $("#tpl-upload-input").click();
    const peek = e.target.closest("[data-tpl-peek]");
    if (peek) { e.preventDefault(); return tplOpen(peek.dataset.tplPeek); }
    const t = e.target.closest("[data-tpl]");
    if (t && !t.disabled) tplSetSelection(t.dataset.tpl);
  });
  $("#tpl-gallery").addEventListener("dblclick", (e) => {
    const t = e.target.closest("[data-tpl]");
    if (t && !t.disabled) tplOpen(t.dataset.tpl);
  });
  $("#tpl-gallery").addEventListener("keydown", (e) => {
    if (!["ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp"].includes(e.key)) return;
    const tiles = [...$("#tpl-gallery").querySelectorAll("[data-tpl]:not([disabled])")];
    const i = tiles.findIndex((x) => x.dataset.tpl === TPL.sel);
    const next = tiles[Math.max(0, Math.min(tiles.length - 1, i + (e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : -1)))];
    if (next) { e.preventDefault(); tplSetSelection(next.dataset.tpl); $(`#tpl-gallery [data-tpl="${CSS.escape(next.dataset.tpl)}"]`)?.focus(); }
  });
  $("#tpl-upload-input").addEventListener("change", (e) => { const f = e.target.files[0]; e.target.value = ""; tplUpload(f); });
  $("#tpl-info").addEventListener("click", (e) => {
    const a = e.target.closest("[data-tpl-act]");
    if (!a) return;
    if (a.dataset.tplAct === "apply-rec") tplApplyRecommended();
    if (a.dataset.tplAct === "preview") tplOpen(TPL.sel);
    if (a.dataset.tplAct === "remove") tplRemove(TPL.sel);
  });
  $("#tpl-preview-btn").addEventListener("click", () => tplOpen(TPL.sel));
  $("#btn-render-pages").addEventListener("click", () => tplOpen("@document", "render"));
  $("#btn-word-styles").addEventListener("click", () => {
    TPL.wordPreview = !TPL.wordPreview;
    try { localStorage.setItem(TPL_PREVIEW_KEY, TPL.wordPreview ? "1" : "0"); } catch { /* private mode */ }
    tplApplyPreview();
  });
  for (const id of ["#opt-columns", "#opt-section", "#opt-lang"]) $(id).addEventListener("input", tplRenderInfo);
  $("#opt-section").addEventListener("change", tplRenderInfo);
  // dialog
  $("#tpl-close").addEventListener("click", tplClose);
  $("#tpl-modal").addEventListener("mousedown", (e) => { if (e.target.id === "tpl-modal") tplClose(); });
  $("#tpl-tabs").addEventListener("click", (e) => {
    const b = e.target.closest("[data-tview]");
    if (!b || !TPL.modal) return;
    TPL.modal.view = b.dataset.tview;
    if (b.dataset.tview === "render" && TPL.modal.pages == null) return tplRenderPages();
    tplRenderModal();
  });
  $("#tpl-foot").addEventListener("click", (e) => {
    const a = e.target.closest("[data-tpl-act]");
    if (!a || !TPL.modal) return;
    if (a.dataset.tplAct === "use") { tplSetSelection(TPL.modal.key); tplRenderModal(); }
    if (a.dataset.tplAct === "close") tplClose();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && TPL.modal && !$("#tpl-modal").hidden) { e.preventDefault(); tplClose(); }
  });
  document.addEventListener("tw:project", () => { TPL.projectFor = null; TPL.project = []; tplLoadProject(); });
});
