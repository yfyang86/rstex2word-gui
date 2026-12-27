// LLM KG — knowledge graphs of the project: the document's concepts, the
// BibTeX references, and both combined. Left panel → LLM KG, or /llm-kg in
// chat. Server: app/kg.py (pi-style builder loops run as background jobs) +
// app/kg_api.py.
//
// Building is async: the panel polls GET /api/projects/{id}/kg, so it can be
// closed (or the page left) while a build runs, shows its live progress when
// reopened, and can cancel it.
//
// The view is a hand-rolled SVG graph — no dependencies. Four layouts
// (Force with cluster hulls, a dir-style Tree, a radial Mind map, and
// stratified Layers), group fold/unfold (click a cloud or a legend chip),
// zoom-scaled labels (short name → full name → name + keywords) that keep
// their on-screen size, curved or straight links with optional direction
// arrows, and style settings remembered per browser.
"use strict";

const KG = {
  open: false, scope: "doc", llm: null, graphs: {},
  jobId: null, job: null, pollTimer: 0, pollBusy: false,
  notice: null,               // {kind, text} — a finished build's outcome
  graphChanged: false,        // a tw:kg arrived while the panel was closed
  raw: null,                  // the current scope's graph {nodes, links, groups…}
  nodes: [], links: [], groups: [], byId: new Map(), rep: new Map(),
  edges: [],                  // hierarchy connectors (tree / mind map)
  collapsed: new Set(),       // folded group ids
  sel: null, q: "", renderedKey: "",
  view: { x: 0, y: 0, k: 1 }, alpha: 0, frame: 0, moved: false,
  full: false, pop: false,
  size: { w: 800, h: 600 }, els: {},
};

const KG_TITLES = { doc: "Document", bib: "BibTeX", overall: "Overall" };
const KG_LAYOUTS = { force: "Force", tree: "Tree", mind: "Mind map", layers: "Layers" };
const KG_KIND_HINTS = {
  concept: "concept", method: "method", dataset: "dataset", metric: "metric",
  theory: "theory", section: "section", paper: "paper", author: "author", topic: "topic", other: "note",
};
const KG_SVG = "http://www.w3.org/2000/svg";
const KG_ACTIVE = (j) => j && (j.status === "queued" || j.status === "running");
const KG_FONTS = { s: 9, m: 10.5, l: 12.5 };
const KG_DEFAULT_STYLE = { layout: "force", labels: "auto", curve: true, arrows: false, nodeSize: "degree", font: "m" };

function kgStyle() {
  try { return { ...KG_DEFAULT_STYLE, ...JSON.parse(localStorage.getItem("tw_kg_style") || "{}") }; }
  catch { return { ...KG_DEFAULT_STYLE }; }
}
function kgSaveStyle(s) { try { localStorage.setItem("tw_kg_style", JSON.stringify(s)); } catch { /* private mode */ } }

// ── label scales: short name / full name / short keywords ────────────────
function kgShortOf(label) {
  const text = String(label || "").trim();
  const words = text.split(/[\s-]+/).filter(Boolean);
  if (!words.length) return "?";
  if (words.length === 1) return words[0].length > 12 ? words[0].slice(0, 10) + "…" : words[0];
  if (text.length <= 10) return text;                       // already short enough
  return words.map((w) => w[0].toUpperCase()).join("");     // initials: TA · MHA · GLUE
}
function kgSubOf(n) {
  const note = String(n.note || "").split(/[.,;:—–]|\s{2,}/)[0] || "";
  return [n.kind === "other" ? "" : n.kind, note.trim()].filter(Boolean).join(" — ").slice(0, 56);
}
function kgHash(s) { let h = 0; for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; return Math.abs(h); }

// ── open / close / state (async builds) ──────────────────────────────────
async function kgOpen() {
  if (!state.project) return;
  if (state.dirty && state.activeFile) { try { await saveActive(false); } catch { /* shown elsewhere */ } }
  KG.open = true;
  KG.graphChanged = false;
  $("#kg-modal").hidden = false;
  $("#kg-dot").hidden = true;
  await kgPoll();
  kgPollStart();
}

function kgClose() {
  KG.open = false;
  KG.pop = false;
  $("#kg-pop").hidden = true;
  $("#kg-modal").hidden = true;
  $("#source")?.focus();
}

async function kgPoll() {
  if (!state.project || KG.pollBusy) return;
  KG.pollBusy = true;
  try {
    const data = await api("GET", `/api/projects/${state.project.id}/kg`);
    kgApplyState(data);
  } catch { /* transient — the next tick retries */ } finally {
    KG.pollBusy = false;
  }
}

function kgPollStart() {
  clearInterval(KG.pollTimer);
  KG.pollTimer = setInterval(kgPoll, 2000);
}

// called when a build finishes (and whenever the panel stops needing the
// poll loop) — was missing, so the finishing poll crashed in kgApplyState
// and the freshly built graph never rendered
function kgPollStop() {
  clearInterval(KG.pollTimer);
  KG.pollTimer = 0;
}

function kgApplyState(data) {
  KG.llm = data.configured;
  KG.graphs = data.graphs || {};
  const jobs = data.jobs || [];
  const active = jobs.find((j) => KG_ACTIVE(j));
  const mine = jobs.find((j) => j.id === KG.jobId);
  if (active && !KG_ACTIVE(mine)) {
    KG.jobId = active.id;      // a build started elsewhere (another tab, /llm-kg): follow it
  }
  const shown = (mine || active) || null;
  KG.job = shown;
  if (KG_ACTIVE(shown)) {
    kgRender();
  } else if (KG.jobId) {
    const fin = mine || null;
    kgPollStop();
    KG.jobId = null;
    if (fin && fin.status === "error")
      KG.notice = { kind: "error", text: `Build failed: ${fin.error || "unknown error"}` };
    else if (fin && fin.status === "cancelled")
      KG.notice = { kind: "warn", text: "The build was cancelled; the graph is unchanged." };
    kgRender();
    window.dispatchEvent(new CustomEvent("tw:kg", {
      detail: { scopes: fin && fin.counts ? Object.keys(fin.counts) : [] } }));
    return;
  }
  kgRender();
}

function kgEntry() { return KG.graphs[KG.scope] || null; }

function kgGraphKey(graph) {
  return `${KG.scope}:${graph.built_at || ""}:${graph.nodes.length}:${graph.links.length}:${KG.styleKey || ""}`;
}

function kgRender() {
  const entry = kgEntry();
  const job = KG.job;
  const busy = KG_ACTIVE(job);
  document.querySelectorAll("#kg-scopes [data-scope]").forEach((b) =>
    b.classList.toggle("active", b.dataset.scope === KG.scope));
  if (busy) kgBanner(null);
  else if (KG.notice) kgBanner(KG.notice.kind, KG.notice.text);
  else if (KG.llm && !KG.llm.configured)
    kgBanner("warn", `${KG.llm.reason || "no LLM provider is configured"} — knowledge graphs are built with the assistant's LLM.`,
      "Open Assistant settings", () => asOpenSettings("providers"));
  else kgBanner(null);
  $("#kg-build").disabled = !(KG.llm && KG.llm.configured) || !!(busy && job.scope !== KG.scope);
  $("#kg-build").textContent = busy ? "Stop" : entry ? "Rebuild" : "Build";
  $("#kg-stale").hidden = !(entry && entry.stale);
  $("#kg-model").textContent = entry && entry.graph && entry.graph.model ? `built with ${entry.graph.model}` : "";
  $("#kg-clear").hidden = !entry || busy;
  kgRenderProgress();
  const dot = $("#kg-dot");
  dot.hidden = KG.open || !(busy || KG.graphChanged);
  dot.classList.toggle("building", !!busy);
  if (KG.open || busy || KG.jobId) {
    if (!KG.pollTimer) kgPollStart();
  } else if (KG.pollTimer) {
    kgPollStop();
  }
  if (!entry || !entry.graph || !(entry.graph.nodes || []).length) {
    KG.renderedKey = "";
    KG.raw = null;
    kgEmptyState(entry);
    return;
  }
  $("#kg-empty").hidden = true;
  const graph = entry.graph;
  const key = kgGraphKey(graph);
  if (key !== KG.renderedKey) {
    KG.renderedKey = key;
    kgSetGraph(graph);
  } else {
    kgDraw();
  }
  const c = entry.counts || {};
  $("#kg-status").textContent =
    `${KG_TITLES[KG.scope]} graph · ${c.nodes ?? graph.nodes.length} nodes · ` +
    `${c.links ?? graph.links.length} links · ${c.groups ?? graph.groups.length} groups` +
    (graph.summary ? ` — ${graph.summary}` : "");
}

function kgEmptyState(entry) {
  $("#kg-svg").innerHTML = "";
  KG.nodes = []; KG.links = []; KG.alpha = 0;
  $("#kg-legend").innerHTML = "";
  const box = $("#kg-empty");
  box.hidden = false;
  const text = {
    doc: "No document graph yet. Build one and the LLM reads the project — its concepts, methods, datasets and how they relate.",
    bib: "No BibTeX graph yet. Build one and the LLM organises the references into papers, authors and topics.",
    overall: "No overall graph yet. It merges the document and BibTeX graphs and links concepts with the papers they cite.",
  }[KG.scope];
  box.innerHTML = `
    <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" style="opacity:.45">
      <circle cx="5.5" cy="6" r="2.4"/><circle cx="18.5" cy="5" r="2.4"/><circle cx="12" cy="19" r="2.4"/>
      <path d="M7.9 6.6l7.2-1.2M6.4 8.2l4.3 8.6M17.4 7.2l-4.2 9.5"/></svg>
    <h3>${KG_TITLES[KG.scope]} knowledge graph</h3>
    <p>${text}</p>
    ${KG.llm && KG.llm.configured ? '<button class="btn-primary" id="kg-empty-build">Build with the LLM</button>' : ""}`;
  const b = box.querySelector("#kg-empty-build");
  if (b) b.addEventListener("click", kgBuild);
  $("#kg-status").textContent = entry && entry.stale ? "the previous graph is gone; build a new one" : "";
}

function kgBanner(kind, text, actionLabel, action) {
  const el = $("#kg-banner");
  if (!kind) { el.hidden = true; el.innerHTML = ""; return; }
  el.hidden = false;
  el.className = `kg-banner ${kind}`;
  el.innerHTML = `<span></span>${actionLabel ? '<button class="btn-small btn-secondary"></button>' : ""}`;
  el.firstChild.textContent = text;
  if (actionLabel) {
    const b = el.querySelector("button");
    b.textContent = actionLabel;
    b.onclick = action;
  }
}

function kgRenderProgress() {
  const prog = $("#kg-progress");
  const job = KG.job;
  if (!job || !KG_ACTIVE(job) || !KG.open) { prog.hidden = true; return; }
  const title = KG_TITLES[job.scope] || "knowledge graph";
  const rows = (job.events || []).map((e) => {
    const [k, text, ok] = e;
    if (k === "step") return `<div class="kg-step ${ok ? "kg-step-ok" : "kg-step-err"}">${ok ? "✓" : "✗"} ${esc(text)}</div>`;
    if (k === "note") return `<div class="kg-step kg-step-note">${esc(text)}</div>`;
    if (k === "ok") return `<div class="kg-step kg-step-ok">✓ ${esc(text)}</div>`;
    return `<div class="kg-step">${esc(text)}</div>`;
  });
  prog.hidden = false;
  prog.innerHTML =
    `<div class="kg-step kg-step-live">Building the ${title.toLowerCase()} graph — ${esc(job.phase || "queued")}…</div>` +
    rows.slice(-8).join("");
  prog.scrollTop = prog.scrollHeight;
}

// ── view set: real nodes + group nodes, collapsed groups folded ──────────
function kgSetGraph(graph) {
  KG.raw = graph;
  KG.groups = graph.groups || [];
  KG.groupColor = new Map(KG.groups.map((g) => [g.id, g.color || "#71767f"]));
  KG.groupTitle = new Map(KG.groups.map((g) => [g.id, g.title || g.id]));
  KG.real = (graph.nodes || []).map((n) => ({
    ...n,
    short: kgShortOf(n.label),
    sub: kgSubOf(n),
    x: null, y: null, vx: 0, vy: 0,
  }));
  KG.realById = new Map(KG.real.map((n) => [n.id, n]));
  // drop collapses for groups that no longer exist
  [...KG.collapsed].forEach((g) => { if (!KG.groupColor.has(g)) KG.collapsed.delete(g); });
  KG.sel = KG.byId.has(KG.sel) ? KG.sel : null;
  kgSize();
  kgRebuild(false);
  kgApplyLayout();
  kgRenderLegend();
  kgRenderSide();
}

function kgGroupNode(gid, members) {
  const collapsed = KG.collapsed.has(gid);
  return {
    id: "group:" + gid, gid, _group: true,
    label: KG.groupTitle.get(gid) || gid,
    sub: collapsed ? `${members.length} node${members.length > 1 ? "s" : ""} — folded` : "",
    kind: "group", group: gid, color: KG.groupColor.get(gid),
    collapsed, count: members.length, x: null, y: null, vx: 0, vy: 0,
  };
}

function kgRebuild(keepPos = true) {
  // group nodes exist for every group in tree/mind, only for collapsed in force/layers
  const hierarchical = KG.style.layout === "tree" || KG.style.layout === "mind";
  const members = new Map(KG.groups.map((g) => [g.id, []]));
  for (const n of KG.real) if (members.has(n.group)) members.get(n.group).push(n);
  const view = [];
  const rep = new Map();
  for (const n of KG.real) {
    if (KG.collapsed.has(n.group)) continue;      // folded into its group node
    view.push(n);
    rep.set(n.id, n.id);
  }
  for (const g of KG.groups) {
    const kids = members.get(g.id) || [];
    if (!kids.length) continue;
    if (KG.collapsed.has(g.id) || hierarchical) {
      const gn = kgGroupNode(g.id, kids);
      view.push(gn);
      if (KG.collapsed.has(g.id)) for (const k of kids) rep.set(k.id, gn.id);
    }
  }
  if (hierarchical) {
    view.push({ id: "__root", _root: true, label: KG_TITLES[KG.scope] + " graph",
                kind: "root", group: null, color: "#71767f", x: null, y: null, vx: 0, vy: 0 });
  }
  const old = KG.byId;
  if (keepPos) for (const n of view) { const o = old.get(n.id); if (o) { n.x = o.x; n.y = o.y; } }
  // links between view nodes; folded members redirect to their group node
  const seen = new Map();
  const links = [];
  for (const l of (KG.raw && KG.raw.links) || []) {
    const s = rep.get(l.source) || l.source, t = rep.get(l.target) || l.target;
    if (s === t) continue;
    const k = s < t ? `${s}|${t}` : `${t}|${s}`;
    if (seen.has(k)) { seen.get(k)._count++; continue; }
    const vl = { ...l, source: s, target: t, _count: 1 };
    seen.set(k, vl);
    links.push(vl);
  }
  const byId = new Map(view.map((n) => [n.id, n]));
  for (const n of view) n.degree = 0;
  for (const l of links) {
    if (byId.has(l.source)) byId.get(l.source).degree++;
    if (byId.has(l.target)) byId.get(l.target).degree++;
  }
  KG.nodes = view;
  KG.links = links.filter((l) => byId.has(l.source) && byId.has(l.target));
  KG.byId = byId;
  KG.members = members;
  KG.maxDeg = Math.max(1, ...view.map((n) => n.degree || 0));
  kgBuildSvg();
  kgDraw();
  kgRenderLegend();
}

function kgToggleGroup(gid) {
  if (KG.collapsed.has(gid)) KG.collapsed.delete(gid);
  else KG.collapsed.add(gid);
  KG.sel = null;
  kgRebuild();
  kgApplyLayout();
  kgRenderSide();
}

// ── layouts ───────────────────────────────────────────────────────────────
function kgBuildEdges() {
  // (re)create the hierarchy connectors (tree / mind map) after a layout pass
  const g = KG.els.edges;
  if (!g) return;
  g.innerHTML = "";
  for (const e of KG.edges || []) {
    const p = document.createElementNS(KG_SVG, "path");
    p.setAttribute("class", "kg-branch");
    g.appendChild(p);
    e.el = p;
  }
}

function kgApplyLayout() {
  const layout = KG.style.layout;
  cancelAnimationFrame(KG.frame);
  KG.edges = [];
  KG.bands = null;
  if (layout === "force") {
    for (const n of KG.nodes) { delete n.fx; delete n.fy; }
    kgSeedForce();
    KG.alpha = 1;
    kgAnimate();
    kgFit(false);
    return;
  }
  KG.alpha = 0;
  if (layout === "tree") kgLayoutTree();
  else if (layout === "mind") kgLayoutMind();
  else kgLayoutLayers();
  kgBuildEdges();
  kgTween();
}

function kgSeedForce() {
  // seed unpositioned nodes near their group's anchor on a circle
  const groups = KG.groups.filter((g) => KG.members && (KG.members.get(g.id) || []).length);
  const R = Math.min(KG.size.w, KG.size.h) / 3.1;
  KG.anchors = new Map();
  groups.forEach((g, i) => {
    const a = (2 * Math.PI * i) / Math.max(groups.length, 1) - Math.PI / 2;
    KG.anchors.set(g.id, { x: KG.size.w / 2 + R * Math.cos(a), y: KG.size.h / 2 + R * Math.sin(a) });
  });
  for (const n of KG.nodes) {
    if (n.x != null && n.y != null) continue;
    const g = n._group ? KG.anchors.get(n.gid) : KG.anchors.get(n.group);
    const base = g || { x: KG.size.w / 2, y: KG.size.h / 2 };
    n.x = base.x + (Math.random() - 0.5) * 60;
    n.y = base.y + (Math.random() - 0.5) * 60;
  }
}

function kgLayoutTree() {
  // a tidy left→right tree: root → groups → members (degree-ordered rows)
  const groups = KG.groups.filter((g) => (KG.members.get(g.id) || []).length);
  const rows = [];
  for (const g of groups) {
    const kids = KG.collapsed.has(g.id)
      ? []
      : [...KG.members.get(g.id)].sort((a, b) => (b.degree || 0) - (a.degree || 0));
    rows.push({ g, kids, gn: KG.byId.get("group:" + g.id) });
  }
  const rowH = 26, colW = Math.min(320, Math.max(210, KG.size.w / 3.2));
  let total = 0;
  for (const r of rows) total += Math.max(1, r.kids.length);
  let y = -((total - 1) * rowH) / 2;
  const root = KG.byId.get("__root");
  if (root) { root.tx = -colW; root.ty = 0; root._side = true; }
  for (const r of rows) {
    const n = Math.max(1, r.kids.length);
    const y0 = y + (n - 1) * rowH / 2;
    if (r.gn) { r.gn.tx = 0; r.gn.ty = y0; r.gn._side = true; }
    r.kids.forEach((k, i) => { k.tx = colW; k.ty = y + i * rowH; k._side = true; });
    y += n * rowH;
  }
  // hierarchy connectors: root → group → member
  const edges = [];
  for (const r of rows) {
    if (r.gn) edges.push({ from: "__root", to: r.gn.id });
    if (!KG.collapsed.has(r.g.id)) for (const k of r.kids) edges.push({ from: r.gn.id, to: k.id });
  }
  KG.edges = edges;
}

function kgLayoutMind() {
  // root in the middle, one branch per group, members fanned along the branch
  const groups = KG.groups.filter((g) => (KG.members.get(g.id) || []).length);
  const n = Math.max(1, groups.length);
  const R1 = Math.min(KG.size.w, KG.size.h) * 0.22 + 60;
  const root = KG.byId.get("__root");
  if (root) { root.tx = 0; root.ty = 0; root._side = false; }
  const edges = [];
  groups.forEach((g, i) => {
    const mid = (2 * Math.PI * i) / n - Math.PI / 2;
    const gn = KG.byId.get("group:" + g.id);
    if (gn) { gn.tx = R1 * Math.cos(mid); gn.ty = R1 * Math.sin(mid); gn._side = false; }
    edges.push({ from: "__root", to: "group:" + g.id });
    if (KG.collapsed.has(g.id)) return;
    const kids = [...KG.members.get(g.id)].sort((a, b) => (b.degree || 0) - (a.degree || 0));
    const sector = ((2 * Math.PI) / n) * 0.82;
    const spread = Math.min(sector, kids.length > 1 ? Math.min(1.5, 0.32 + kids.length * 0.09) : 0.4);
    const R2 = R1 + 130 + Math.min(140, kids.length * 12);
    kids.forEach((k, j) => {
      const a = kids.length === 1 ? mid : mid - spread / 2 + (spread * j) / (kids.length - 1);
      k.tx = R2 * Math.cos(a);
      k.ty = R2 * Math.sin(a);
      k._side = false;
      edges.push({ from: "group:" + g.id, to: k.id });
    });
  });
  KG.edges = edges;
}

function kgLayoutLayers() {
  // stratified: one horizontal band per group, fold/unfold collapses a band
  const groups = KG.groups.filter((g) => (KG.members.get(g.id) || []).length);
  const x0 = 190, xw = 128, rowH = 46, gap = 40;
  let y = 0;
  const bands = [];
  for (const g of groups) {
    const meta = KG.byId.get("group:" + g.id);
    if (KG.collapsed.has(g.id)) {
      if (meta) { meta.tx = x0 + 40; meta.ty = y + 24; meta._side = true; }
      bands.push({ gid: g.id, y, h: 52, folded: true });
      y += 52 + gap;
      continue;
    }
    const kids = [...KG.members.get(g.id)].sort((a, b) => (b.degree || 0) - (a.degree || 0));
    const perRow = Math.max(4, Math.min(10, Math.ceil(Math.sqrt(kids.length) * 1.7)));
    const rows = Math.max(1, Math.ceil(kids.length / perRow));
    const h = rows * rowH + 16;
    kids.forEach((k, i) => {
      k.tx = x0 + (i % perRow) * xw;
      k.ty = y + 26 + Math.floor(i / perRow) * rowH;
      k._side = false;
    });
    bands.push({ gid: g.id, y, h, folded: false });
    y += h + gap;
  }
  const mid = y / 2;
  for (const nd of KG.nodes) { if (nd.ty != null) nd.ty -= mid; }
  for (const b of bands) b.y -= mid;
  KG.bands = bands;
  KG.edges = [];
}

// ── the force simulation (repulsion + springs + anchors + collision) ─────
function kgTick() {
  const a = KG.alpha;
  if (a < 0.015) return false;
  KG.alpha = a * 0.985;
  const nodes = KG.nodes;
  const rr = (n) => kgRadius(n) + 9;                 // collision radius
  for (let i = 0; i < nodes.length; i++) {
    const ni = nodes[i];
    for (let j = i + 1; j < nodes.length; j++) {
      const nj = nodes[j];
      let dx = ni.x - nj.x, dy = ni.y - nj.y;
      let d2 = dx * dx + dy * dy;
      if (d2 > 360000) continue;
      if (d2 < 1) { dx = Math.random() - 0.5; dy = Math.random() - 0.5; d2 = 1; }
      const d = Math.sqrt(d2), f = (2400 * a) / d2;
      const fx = (dx / d) * f, fy = (dy / d) * f;
      ni.vx += fx; ni.vy += fy; nj.vx -= fx; nj.vy -= fy;
    }
  }
  for (const l of KG.links) {
    const s = KG.byId.get(l.source), t = KG.byId.get(l.target);
    if (!s || !t) continue;
    const dx = t.x - s.x, dy = t.y - s.y;
    const d = Math.sqrt(dx * dx + dy * dy) || 1;
    const f = (d - 95) * 0.055 * a;
    const fx = (dx / d) * f, fy = (dy / d) * f;
    s.vx += fx; s.vy += fy; t.vx -= fx; t.vy -= fy;
  }
  for (const n of nodes) {
    const g = KG.anchors && KG.anchors.get(n.group);
    if (g) { n.vx += (g.x - n.x) * 0.02 * a; n.vy += (g.y - n.y) * 0.02 * a; }
    if (!n._group && !n._root) {
      n.vx += (KG.size.w / 2 - n.x) * 0.003 * a;
      n.vy += (KG.size.h / 2 - n.y) * 0.003 * a;
    }
  }
  for (const n of nodes) {
    if (n.fx != null) { n.x = n.fx; n.y = n.fy; n.vx = n.vy = 0; continue; }
    n.vx *= 0.55; n.vy *= 0.55;
    n.x += Math.max(-30, Math.min(30, n.vx));
    n.y += Math.max(-30, Math.min(30, n.vy));
  }
  // collision: push overlapping circles apart (labels need the room)
  for (let i = 0; i < nodes.length; i++) {
    const ni = nodes[i];
    for (let j = i + 1; j < nodes.length; j++) {
      const nj = nodes[j];
      let dx = nj.x - ni.x, dy = nj.y - ni.y;
      const min = rr(ni) + rr(nj) + 14;
      let d2 = dx * dx + dy * dy;
      if (d2 >= min * min || d2 === 0) { if (d2 === 0) { dx = 0.5; dy = 0.5; d2 = 0.5; } else continue; }
      const d = Math.sqrt(d2), push = (min - d) / 2;
      const ux = dx / d, uy = dy / d;
      if (ni.fx == null) { ni.x -= ux * push; ni.y -= uy * push; }
      if (nj.fx == null) { nj.x += ux * push; nj.y += uy * push; }
    }
  }
  return true;
}

function kgAnimate() {
  cancelAnimationFrame(KG.frame);
  const step = () => {
    let live = false;
    for (let i = 0; i < 2; i++) live = kgTick() || live;
    kgDraw();
    if (live) KG.frame = requestAnimationFrame(step);
  };
  KG.frame = requestAnimationFrame(step);
}

function kgTween() {
  // deterministic layouts: glide from the current positions to their targets
  const t0 = performance.now();
  const from = new Map(KG.nodes.map((n) => [n.id, { x: n.x ?? n.tx ?? 0, y: n.y ?? n.ty ?? 0 }]));
  cancelAnimationFrame(KG.frame);
  const step = (t) => {
    const p = Math.min(1, (t - t0) / 340), e = 1 - Math.pow(1 - p, 3);
    for (const n of KG.nodes) {
      const f = from.get(n.id);
      n.x = f.x + ((n.tx ?? f.x) - f.x) * e;
      n.y = f.y + ((n.ty ?? f.y) - f.y) * e;
    }
    kgDraw();
    if (p < 1) KG.frame = requestAnimationFrame(step);
  };
  KG.frame = requestAnimationFrame(step);
  kgFit(true);
}

// ── SVG plumbing ──────────────────────────────────────────────────────────
function kgSize() {
  const el = $("#kg-canvas");
  KG.size = { w: Math.max(320, el.clientWidth), h: Math.max(240, el.clientHeight) };
  const svg = $("#kg-svg");
  svg.setAttribute("viewBox", `0 0 ${KG.size.w} ${KG.size.h}`);
  svg.setAttribute("width", KG.size.w);
  svg.setAttribute("height", KG.size.h);
}

function kgRadius(n) {
  if (n._root) return 17;
  if (n._group) return 9 + Math.min(6, Math.log2(1 + n.count)) * 1.6;
  if (KG.style.nodeSize === "uniform" || n._meta) return 7;
  return 5.5 + ((n.degree || 0) / KG.maxDeg) * 9;
}

function kgBuildSvg() {
  const svg = $("#kg-svg");
  svg.innerHTML = "";
  const NS = KG_SVG;
  const defs = document.createElementNS(NS, "defs");
  defs.innerHTML = `<marker id="kg-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7"
      orient="auto" markerUnits="userSpaceOnUse"><path d="M0,1 L9,5 L0,9 z" fill="var(--text-4)" opacity="0.7"/></marker>`;
  svg.appendChild(defs);
  const view = document.createElementNS(NS, "g");
  view.setAttribute("id", "kg-view");
  svg.appendChild(view);
  const mk = (cls) => {
    const g = document.createElementNS(NS, "g");
    if (cls) g.setAttribute("class", cls);
    view.appendChild(g);
    return g;
  };
  KG.els = { view, hulls: mk("kg-hulls"), edges: mk("kg-edges"), links: mk("kg-links"), nodes: mk("kg-nodes") };
  for (const l of KG.links) {
    const p = document.createElementNS(NS, "path");
    p.setAttribute("class", "kg-edge");
    KG.els.links.appendChild(p);
    l.el = p;
  }
  for (const n of KG.nodes) {
    const g = document.createElementNS(NS, "g");
    g.setAttribute("class", "kg-node" + (n._group ? " kg-gnode" : "") + (n._root ? " kg-root" : ""));
    g.dataset.id = n.id;
    if (!n._root) g.style.cursor = "pointer";
    const circle = document.createElementNS(NS, "circle");
    circle.setAttribute("r", kgRadius(n));
    if (n._group && n.collapsed) {
      circle.setAttribute("fill", "var(--bg-elevated)");
      circle.setAttribute("stroke", n.color);
      circle.setAttribute("stroke-dasharray", "4 3");
      circle.setAttribute("stroke-width", "2");
    } else {
      circle.setAttribute("fill", n._root ? "var(--bg-elevated)" : n.color);
      circle.setAttribute("stroke", "var(--bg-content)");
      circle.setAttribute("stroke-width", "1.5");
    }
    const main = document.createElementNS(NS, "text");
    main.setAttribute("class", "kg-label");
    const sub = document.createElementNS(NS, "text");
    sub.setAttribute("class", "kg-label kg-sublabel");
    const title = document.createElementNS(NS, "title");
    title.textContent = `${n.label}${n.degree ? ` (${n.degree} links)` : ""}${n.note ? `\n${n.note}` : ""}`;
    g.append(circle, main, sub, title);
    n.el = g; n.circleEl = circle; n.mainEl = main; n.subEl = sub;
    KG.els.nodes.appendChild(g);
    if (!n._root) {
      g.addEventListener("pointerdown", (e) => kgNodeDown(e, n));
      g.addEventListener("pointerenter", () => { n._hover = true; kgDraw(); });
      g.addEventListener("pointerleave", () => { n._hover = false; kgDraw(); });
    }
  }
  svg.onpointerdown = kgPanDown;
  svg.onwheel = kgWheel;
}

function kgRenderLegend() {
  const counts = new Map();
  for (const n of KG.real) counts.set(n.group, (counts.get(n.group) || 0) + 1);
  $("#kg-legend").innerHTML = KG.groups
    .filter((g) => counts.get(g.id))
    .map((g) => `<button class="kg-chip${KG.collapsed.has(g.id) ? " folded" : ""}" data-group="${esc(g.id)}" title="Click to fold / unfold this group">
      <i style="background:${esc(g.color)}"></i>${esc(KG.groupTitle.get(g.id) || g.id)} · ${counts.get(g.id)}</button>`)
    .join("");
  $("#kg-legend").querySelectorAll("[data-group]").forEach((b) =>
    b.addEventListener("click", () => kgToggleGroup(b.dataset.group)));
}

// ── cluster clouds: hulls (force), wedges (mind), bands (layers) ─────────
function kgHullPath(points, pad) {
  // Andrew's monotone chain convex hull, then inflate from the centroid
  if (points.length < 3) return "";
  const pts = [...points].sort((a, b) => a.x - b.x || a.y - b.y);
  const cross = (o, a, b) => (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
  const lower = [], upper = [];
  for (const p of pts) {
    while (lower.length > 1 && cross(lower[lower.length - 2], lower[lower.length - 1], p) <= 0) lower.pop();
    lower.push(p);
  }
  for (let i = pts.length - 1; i >= 0; i--) {
    const p = pts[i];
    while (upper.length > 1 && cross(upper[upper.length - 2], upper[upper.length - 1], p) <= 0) upper.pop();
    upper.push(p);
  }
  const hull = lower.slice(0, -1).concat(upper.slice(0, -1));
  if (hull.length < 3) return "";
  const cx = hull.reduce((s, p) => s + p.x, 0) / hull.length;
  const cy = hull.reduce((s, p) => s + p.y, 0) / hull.length;
  const out = hull.map((p) => {
    const dx = p.x - cx, dy = p.y - cy;
    const d = Math.hypot(dx, dy) || 1;
    return { x: cx + (dx / d) * (d + pad), y: cy + (dy / d) * (d + pad) };
  });
  return `M${out.map((p) => `${p.x.toFixed(1)} ${p.y.toFixed(1)}`).join("L")}Z`;
}

function kgRenderClouds() {
  const layer = KG.els.hulls;
  layer.innerHTML = "";
  const layout = KG.style.layout;
  if (!KG.raw) return;
  const add = (d, label, gid, at) => {
    const path = document.createElementNS(KG_SVG, "path");
    path.setAttribute("d", d);
    path.setAttribute("fill", KG.groupColor.get(gid) || "#71767f");
    path.setAttribute("class", "kg-cloud");
    layer.appendChild(path);
    if (label) {
      const t = document.createElementNS(KG_SVG, "text");
      t.setAttribute("class", "kg-cloud-label");
      t.setAttribute("x", at.x); t.setAttribute("y", at.y);
      t.dataset.group = gid;
      t.textContent = label;
      layer.appendChild(t);
    }
  };
  if (layout === "force") {
    for (const g of KG.groups) {
      if (KG.collapsed.has(g.id)) continue;
      const pts = (KG.members.get(g.id) || []).filter((n) => n.x != null).map((n) => ({ x: n.x, y: n.y }));
      if (pts.length < 3) continue;
      const d = kgHullPath(pts, 30);
      if (!d) continue;
      const cx = pts.reduce((s, p) => s + p.x, 0) / pts.length;
      const top = pts.reduce((m, p) => (p.y < m.y ? p : m), pts[0]);
      add(d, `${(KG.groupTitle.get(g.id) || g.id).toUpperCase()} · ${pts.length}`, g.id,
          { x: cx, y: top.y - 34 });
    }
  } else if (layout === "mind") {
    // sector wedges: computed once per layout from node targets
    const groups = KG.groups.filter((g) => (KG.members.get(g.id) || []).length);
    const n = Math.max(1, groups.length);
    groups.forEach((g, i) => {
      if (KG.collapsed.has(g.id)) return;
      const mid = (2 * Math.PI * i) / n - Math.PI / 2;
      const sector = ((2 * Math.PI) / n) * 0.9;
      const a0 = mid - sector / 2, a1 = mid + sector / 2;
      const R1 = 150, R2 = Math.min(KG.size.w, KG.size.h) * 0.22 + 300;
      const p = (r, a) => `${(r * Math.cos(a)).toFixed(1)} ${(r * Math.sin(a)).toFixed(1)}`;
      const d = `M${p(R1, a0)}L${p(R2, a0)}A${R2} ${R2} 0 0 1 ${p(R2, a1)}L${p(R1, a1)}A${R1} ${R1} 0 0 0 ${p(R1, a0)}Z`;
      add(d, (KG.groupTitle.get(g.id) || g.id).toUpperCase(), g.id,
          { x: (R1 + 40) * Math.cos(mid), y: (R1 + 40) * Math.sin(mid) + 4 });
    });
  } else if (layout === "layers" && KG.bands) {
    for (const b of KG.bands) {
      const xs = KG.nodes.filter((n) => !n._root && (KG.collapsed.has(b.gid) ? n.id === "group:" + b.gid : n.group === b.gid && !n._group))
        .map((n) => n.x).filter((x) => x != null);
      if (!xs.length) continue;
      const minX = Math.min(...xs) - 70, maxX = Math.max(...xs) + 80;
      const d = `M${minX} ${b.y}H${maxX}V${b.y + b.h}H${minX}Z`;
      add(d, (KG.groupTitle.get(b.gid) || b.gid).toUpperCase(), b.gid,
          { x: minX + 10, y: b.y + 18 });
    }
  }
  layer.querySelectorAll(".kg-cloud-label").forEach((t) => {
    t.style.cursor = "pointer";
    t.addEventListener("click", () => kgToggleGroup(t.dataset.group));
  });
}

// ── draw: zoom-scaled labels that keep their on-screen size ───────────────
function kgLabelTier() {
  const k = KG.view.k, mode = KG.style.labels;
  if (mode === "off") return -1;
  if (mode === "short") return 0;
  if (mode === "full") return 1;
  return k < 0.55 ? 0 : k < 1.3 ? 1 : 2;
}

function kgLinkPath(s, t, bend) {
  const dx = t.x - s.x, dy = t.y - s.y;
  const d = Math.hypot(dx, dy) || 1;
  if (!bend || d < 40) return `M${s.x.toFixed(1)} ${s.y.toFixed(1)}L${t.x.toFixed(1)} ${t.y.toFixed(1)}`;
  const off = bend * d * 0.16;
  const mx = (s.x + t.x) / 2 + (-dy / d) * off;
  const my = (s.y + t.y) / 2 + (dx / d) * off;
  return `M${s.x.toFixed(1)} ${s.y.toFixed(1)}Q${mx.toFixed(1)} ${my.toFixed(1)} ${t.x.toFixed(1)} ${t.y.toFixed(1)}`;
}

function kgDraw() {
  if (!KG.els.view) return;
  const { x, y, k } = KG.view;
  KG.els.view.setAttribute("transform", `translate(${x} ${y}) scale(${k})`);
  kgRenderClouds();
  const sel = KG.sel, q = KG.q.trim().toLowerCase();
  const match = q
    ? new Set(KG.nodes.filter((n) => `${n.label} ${n.note || ""} ${(n.refs || []).join(" ")}`.toLowerCase().includes(q)).map((n) => n.id))
    : null;
  const near = sel ? new Set([sel, ...KG.links.filter((l) => l.source === sel || l.target === sel)
    .flatMap((l) => [l.source, l.target])]) : null;
  const tier = kgLabelTier();
  const font = KG_FONTS[KG.style.font] || 10.5;
  const curved = KG.style.curve;
  // hierarchy connectors (tree / mind)
  for (const e of KG.edges || []) {
    const s = KG.byId.get(e.from), t = KG.byId.get(e.to);
    if (!s || !t || !e.el || s.x == null || t.x == null) continue;
    const horizontal = KG.style.layout === "tree";
    e.el.setAttribute("d", horizontal
      ? `M${s.x + kgRadius(s)} ${s.y}C${s.x + 40} ${s.y} ${t.x - 40} ${t.y} ${t.x - kgRadius(t)} ${t.y}`
      : `M${s.x} ${s.y}Q${(s.x + t.x) / 2 + (t.y - s.y) * 0.08} ${(s.y + t.y) / 2 + (s.x - t.x) * 0.08} ${t.x} ${t.y}`);
    e.el.setAttribute("stroke", t.color || s.color);
  }
  for (const l of KG.links) {
    const s = KG.byId.get(l.source), t = KG.byId.get(l.target);
    if (!s || !t || s.x == null || t.x == null) continue;
    const bend = curved ? ((kgHash(l.source + ">" + l.target) % 7) - 3) / 3 : 0;
    l.el.setAttribute("d", kgLinkPath(s, t, bend));
    const on = sel && (l.source === sel || l.target === sel);
    const w = 1.2 + Math.min((l._count || 1) - 1, 3) * 0.7;
    l.el.setAttribute("stroke-width", on ? 2.2 : w);
    if (KG.style.arrows) l.el.setAttribute("marker-end", "url(#kg-arrow)");
    else l.el.removeAttribute("marker-end");
    l.el.setAttribute("class", `kg-edge${on ? " on" : ""}`);
    l.el.style.opacity = match && !(match.has(l.source) && match.has(l.target)) ? 0.06 : "";
  }
  const fewMatches = match && match.size <= 12;
  for (const n of KG.nodes) {
    if (n.x == null) continue;
    n.el.setAttribute("transform", `translate(${n.x.toFixed(1)} ${n.y.toFixed(1)})`);
    let dim = false;
    if (match) dim = !match.has(n.id);
    if (!dim && near) dim = !near.has(n.id);
    n.el.style.opacity = dim ? 0.13 : 1;
    const isSel = n.id === sel;
    n.circleEl.setAttribute("stroke-width", isSel ? 3 : n._group && n.collapsed ? 2 : 1.5);
    n.circleEl.setAttribute("stroke", isSel ? "var(--brand)"
      : n._group && n.collapsed ? n.color : "var(--bg-content)");
    if (n._hover && !dim) n.circleEl.setAttribute("r", kgRadius(n) + 2);
    else n.circleEl.setAttribute("r", kgRadius(n));
    // label scale: 0 short name · 1 full name · 2 full name + keywords.
    // Selected / hovered / matched nodes and group nodes always show their
    // full name; font size is counter-scaled so text keeps its screen size.
    const forced = isSel || n._hover || (fewMatches && match.has(n.id)) || n._group || n._root;
    const t = Math.max(tier, forced ? 1 : -1);
    const fs = Math.max(7.5, Math.min(15, font / k * (n._group || n._root ? 1.12 : 1)));
    const main = t >= 1 ? n.label : (n.short || n.label);
    if (n.mainEl.textContent !== main) n.mainEl.textContent = main;
    n.mainEl.style.display = t >= 0 ? "" : "none";
    n.subEl.style.display = t >= 2 ? "" : "none";
    if (t >= 2 && n.subEl.textContent !== n.sub) n.subEl.textContent = n.sub || "";
    const side = n._side && KG.style.layout === "tree";
    const r = kgRadius(n);
    n.mainEl.setAttribute("font-size", fs.toFixed(1));
    n.subEl.setAttribute("font-size", (fs * 0.82).toFixed(1));
    if (side) {
      n.mainEl.setAttribute("x", r + 7); n.mainEl.setAttribute("y", -2);
      n.mainEl.setAttribute("text-anchor", "start");
      n.subEl.setAttribute("x", r + 7); n.subEl.setAttribute("y", 9.5);
      n.subEl.setAttribute("text-anchor", "start");
    } else {
      n.mainEl.setAttribute("x", 0); n.mainEl.setAttribute("y", -r - 6);
      n.mainEl.setAttribute("text-anchor", "middle");
      n.subEl.setAttribute("x", 0); n.subEl.setAttribute("y", -r - 6 + fs * 0.95);
      n.subEl.setAttribute("text-anchor", "middle");
    }
  }
}

// ── interactions ─────────────────────────────────────────────────────────
function kgNodeDown(e, n) {
  e.preventDefault(); e.stopPropagation();
  const svg = $("#kg-svg");
  svg.setPointerCapture(e.pointerId);   // the capture retargets `click` — select here instead
  KG.moved = false;
  const sim = KG.style.layout === "force";
  const move = (ev) => {
    KG.moved = true;
    const p = kgToSvg(ev.clientX, ev.clientY);
    if (sim) { n.fx = p.x; n.fy = p.y; if (KG.alpha < 0.25) KG.alpha = 0.25; kgAnimate(); }
    else { n.x = p.x; n.y = p.y; kgDraw(); }
  };
  const up = () => {
    svg.removeEventListener("pointermove", move);
    svg.removeEventListener("pointerup", up);
    if (sim) { delete n.fx; delete n.fy; }
    if (!KG.moved) {
      if (n._group) kgToggleGroup(n.gid);      // a group node folds / unfolds
      else kgSelect(n.id);
    }
  };
  svg.addEventListener("pointermove", move);
  svg.addEventListener("pointerup", up);
}

function kgPanDown(e) {
  if (e.target.closest(".kg-node")) return;
  const svg = $("#kg-svg");
  svg.setPointerCapture(e.pointerId);
  KG.moved = false;
  let last = { x: e.clientX, y: e.clientY };
  const move = (ev) => {
    if (Math.abs(ev.clientX - last.x) + Math.abs(ev.clientY - last.y) > 2) KG.moved = true;
    KG.view.x += ev.clientX - last.x;
    KG.view.y += ev.clientY - last.y;
    last = { x: ev.clientX, y: ev.clientY };
    kgDraw();
  };
  const up = () => {
    svg.removeEventListener("pointermove", move);
    svg.removeEventListener("pointerup", up);
  };
  svg.addEventListener("pointermove", move);
  svg.addEventListener("pointerup", up);
}

function kgToSvg(cx, cy) {
  const rect = $("#kg-svg").getBoundingClientRect();
  return { x: (cx - rect.left - KG.view.x) / KG.view.k, y: (cy - rect.top - KG.view.y) / KG.view.k };
}

function kgWheel(e) {
  e.preventDefault();
  const rect = $("#kg-svg").getBoundingClientRect();
  const mx = e.clientX - rect.left, my = e.clientY - rect.top;
  const k2 = Math.max(0.15, Math.min(4, KG.view.k * Math.exp(-e.deltaY * 0.0012)));
  KG.view.x = mx - ((mx - KG.view.x) * k2) / KG.view.k;
  KG.view.y = my - ((my - KG.view.y) * k2) / KG.view.k;
  KG.view.k = k2;
  kgDraw();
}

function kgZoomBy(f) {
  kgZoomAt(KG.size.w / 2, KG.size.h / 2, KG.view.k * f);
}

function kgZoomAt(mx, my, k2) {
  k2 = Math.max(0.15, Math.min(4, k2));
  KG.view.x = mx - ((mx - KG.view.x) * k2) / KG.view.k;
  KG.view.y = my - ((my - KG.view.y) * k2) / KG.view.k;
  KG.view.k = k2;
  kgDraw();
}

function kgFit(animate = true) {
  if (!KG.nodes.length || KG.nodes.some((n) => n.x == null)) return;
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const n of KG.nodes) {
    x0 = Math.min(x0, n.x - kgRadius(n)); y0 = Math.min(y0, n.y - kgRadius(n) - 24);
    x1 = Math.max(x1, n.x + kgRadius(n)); y1 = Math.max(y1, n.y + kgRadius(n) + 14);
  }
  const w = Math.max(60, x1 - x0), h = Math.max(60, y1 - y0);
  const k = Math.max(0.15, Math.min(2.4, Math.min((KG.size.w - 90) / w, (KG.size.h - 70) / h)));
  const target = { k, x: KG.size.w / 2 - ((x0 + x1) / 2) * k, y: KG.size.h / 2 - ((y0 + y1) / 2) * k };
  if (!animate) { KG.view = target; kgDraw(); return; }
  const from = { ...KG.view }, t0 = performance.now();
  const step = (t) => {
    const p = Math.min(1, (t - t0) / 260), e = 1 - Math.pow(1 - p, 3);
    KG.view = { k: from.k + (target.k - from.k) * e, x: from.x + (target.x - from.x) * e, y: from.y + (target.y - from.y) * e };
    kgDraw();
    if (p < 1) requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}

function kgSelect(id) {
  KG.sel = KG.sel === id ? null : id;
  kgDraw();
  kgRenderSide();
}

function kgSearch(v) {
  KG.q = v;
  if (KG.nodes.length) { kgDraw(); }
  const q = v.trim().toLowerCase();
  if (!q) { kgRenderSide(); return; }
  const hits = KG.nodes.filter((n) => !n._root && `${n.label} ${n.note || ""}`.toLowerCase().includes(q));
  kgRenderSide(hits);
}

// ── the details panel ────────────────────────────────────────────────────
function kgRenderSide(hits) {
  const side = $("#kg-side");
  if (!KG.nodes.length) {
    side.innerHTML = `<p class="kg-side-hint">Build a graph, then click a node to see its note, citation keys and links.</p>`;
    return;
  }
  if (hits !== undefined) {
    side.innerHTML = hits.length
      ? `<div class="kg-side-head">${hits.length} match${hits.length > 1 ? "es" : ""}</div>` +
        hits.slice(0, 30).map((n) =>
          `<button class="kg-hit" data-id="${esc(n.id)}"><i style="background:${esc(n.color)}"></i><span>${esc(n.label)}</span><small>${esc(n.kind || "")}</small></button>`).join("")
      : `<div class="kg-side-head">no matches</div>`;
    side.querySelectorAll("[data-id]").forEach((b) =>
      b.addEventListener("click", () => kgSelect(b.dataset.id)));
    return;
  }
  const n = KG.byId.get(KG.sel);
  if (!n) {
    const top = [...KG.nodes].filter((x) => !x._root).sort((a, b) => (b.degree || 0) - (a.degree || 0)).slice(0, 8);
    side.innerHTML = `<div class="kg-side-head">${KG_TITLES[KG.scope]} graph</div>
      <p class="kg-side-hint">Click a node for its details. Click a cluster cloud (or a legend chip) to fold it. Drag to move, scroll to zoom.</p>
      <div class="kg-side-head">Most connected</div>` +
      top.map((x) => `<button class="kg-hit" data-id="${esc(x.id)}"><i style="background:${esc(x.color)}"></i><span>${esc(x.label)}</span><small>${x.degree || 0}</small></button>`).join("");
    side.querySelectorAll("[data-id]").forEach((b) =>
      b.addEventListener("click", () => kgSelect(b.dataset.id)));
    return;
  }
  if (n._group) {
    side.innerHTML = `<div class="kg-side-head kg-side-label">${esc(n.label)}</div>
      <div class="kg-chips"><span class="kg-chip"><i style="background:${esc(n.color)}"></i>group</span>
      <span class="kg-chip">${n.count} node${n.count > 1 ? "s" : ""}</span></div>
      <p class="kg-side-hint">${n.collapsed ? "Folded — its links are bundled onto this node." : "Click the node to fold this group into one node."}</p>
      <button class="btn-small btn-secondary" id="kg-fold">${n.collapsed ? "Unfold" : "Fold"}</button>`;
    side.querySelector("#kg-fold").addEventListener("click", () => kgToggleGroup(n.gid));
    return;
  }
  const groups = new Map(KG.groups.map((g) => [g.id, g]));
  const g = groups.get(n.group);
  const out = [], inn = [];
  for (const l of KG.links) {
    const other = l.source === n.id ? KG.byId.get(l.target) : l.target === n.id ? KG.byId.get(l.source) : null;
    if (!other) continue;
    (l.source === n.id ? out : inn).push({ l, other });
  }
  const rel = (x) => `<button class="kg-rel" data-id="${esc(x.other.id)}">
      <span class="kg-rel-dir">${x.l.source === n.id ? "→" : "←"}</span>
      <span class="kg-rel-kind">${esc(x.l.label || x.l.relation)}${(x.l._count || 1) > 1 ? ` ×${x.l._count}` : ""}</span>
      <span class="kg-rel-node" style="color:${esc(x.other.color)}">${esc(x.other.label)}</span></button>`;
  const chips = [];
  if (n.kind) chips.push(`<span class="kg-chip">${esc(KG_KIND_HINTS[n.kind] || n.kind)}</span>`);
  if (g) chips.push(`<span class="kg-chip"><i style="background:${esc(g.color)}"></i>${esc(g.title || g.id)}</span>`);
  if (n.year) chips.push(`<span class="kg-chip">${esc(n.year)}</span>`);
  if (n.cited) chips.push(`<span class="kg-chip" title="times cited in the document">cited ×${esc(n.cited)}</span>`);
  side.innerHTML = `
    <div class="kg-side-head kg-side-label">${esc(n.label)}</div>
    <div class="kg-chips">${chips.join("")}</div>
    ${n.note ? `<p class="kg-note">${esc(n.note)}</p>` : ""}
    ${n.venue ? `<p class="kg-side-hint">${esc(n.venue)}</p>` : ""}
    ${(n.refs || []).length ? `<div class="kg-side-head">Cites</div>
      <div class="kg-chips">${n.refs.map((r) => `<code class="kg-ref">${esc(r)}</code>`).join("")}</div>` : ""}
    ${out.length ? `<div class="kg-side-head">Links out</div>${out.map(rel).join("")}` : ""}
    ${inn.length ? `<div class="kg-side-head">Links in</div>${inn.map(rel).join("")}` : ""}
    ${!out.length && !inn.length ? `<p class="kg-side-hint">no links yet</p>` : ""}`;
  side.querySelectorAll("[data-id]").forEach((b) =>
    b.addEventListener("click", () => kgSelect(b.dataset.id)));
}

// ── build / cancel / clear ───────────────────────────────────────────────
async function kgBuild() {
  if (KG.job && KG_ACTIVE(KG.job)) return kgCancel();
  if (!(KG.llm && KG.llm.configured)) {
    KG.notice = null;
    kgBanner("warn", "No LLM provider is configured — add one in Assistant settings first.",
      "Open Assistant settings", () => asOpenSettings("providers"));
    return;
  }
  KG.notice = null;
  try {
    const res = await api("POST", `/api/projects/${state.project.id}/kg/${KG.scope}/build`, {});
    KG.jobId = res.job_id;
  } catch (e) {
    kgBanner("error", e.message);
    return;
  }
  kgRender();
  kgPoll();
  kgPollStart();
}

async function kgCancel() {
  if (!KG.jobId) return;
  try { await api("POST", `/api/projects/${state.project.id}/kg/jobs/${KG.jobId}/cancel`, {}); }
  catch (e) { kgBanner("error", e.message); }
  kgPoll();
}

async function kgClear() {
  if (!confirm(`Delete the ${KG_TITLES[KG.scope].toLowerCase()} graph?`)) return;
  try {
    await api("DELETE", `/api/projects/${state.project.id}/kg/${KG.scope}`);
  } catch (e) {
    kgBanner("error", e.message);
    return;
  }
  KG.sel = null;
  await kgPoll();
}

// ── layout & style controls ──────────────────────────────────────────────
function kgSetStyle(patch) {
  const structural = "layout" in patch;
  KG.style = { ...KG.style, ...patch };
  kgSaveStyle(KG.style);
  KG.styleKey = JSON.stringify(KG.style);
  document.querySelectorAll("#kg-layouts [data-layout]").forEach((b) =>
    b.classList.toggle("active", b.dataset.layout === KG.style.layout));
  document.querySelectorAll("#kg-pop [data-opt]").forEach((b) => {
    const { opt, val } = b.dataset;
    if (opt === "arrows") b.classList.toggle("active", !!KG.style.arrows);
    else b.classList.toggle("active", String(KG.style[opt]) === val);
  });
  if (KG.nodes.length) {
    kgRebuild();
    if (structural) kgApplyLayout();     // a style tweak must not re-jiggle the graph
    else kgDraw();
  }
  if (KG.raw) KG.renderedKey = kgGraphKey(KG.raw);
}

function kgTogglePop(open) {
  KG.pop = open !== undefined ? open : !KG.pop;
  $("#kg-pop").hidden = !KG.pop;
}

// ── full page ────────────────────────────────────────────────────────────
function kgToggleFull(force) {
  KG.full = force !== undefined ? force : !KG.full;
  $("#kg-modal").classList.toggle("full", KG.full);
  $("#kg-full").setAttribute("aria-pressed", KG.full);
  requestAnimationFrame(() => {
    if (KG.nodes.length) { kgSize(); kgFit(false); }
  });
}

// ── wiring ───────────────────────────────────────────────────────────────
document.addEventListener("DOMContentLoaded", () => {
  KG.style = kgStyle();
  KG.styleKey = JSON.stringify(KG.style);
  document.querySelectorAll("[data-tool=kg]").forEach((b) => b.addEventListener("click", kgOpen));
  $("#kg-close").addEventListener("click", kgClose);
  $("#kg-build").addEventListener("click", kgBuild);
  $("#kg-clear").addEventListener("click", kgClear);
  $("#kg-full").addEventListener("click", () => kgToggleFull());
  $("#kg-zoom-in").addEventListener("click", () => kgZoomBy(1.25));
  $("#kg-zoom-out").addEventListener("click", () => kgZoomBy(0.8));
  $("#kg-fit").addEventListener("click", () => kgFit());
  $("#kg-q").addEventListener("input", (e) => kgSearch(e.target.value));
  $("#kg-style-btn").addEventListener("click", () => kgTogglePop());
  document.querySelectorAll("#kg-layouts [data-layout]").forEach((b) =>
    b.addEventListener("click", () => kgSetStyle({ layout: b.dataset.layout })));
  document.querySelectorAll("#kg-pop [data-opt]").forEach((b) =>
    b.addEventListener("click", () => {
      const { opt, val } = b.dataset;
      if (opt === "arrows") kgSetStyle({ arrows: !KG.style.arrows });
      else if (opt === "curve") kgSetStyle({ curve: val === "curved" });
      else kgSetStyle({ [opt]: val });
    }));
  document.addEventListener("click", (e) => {
    if (KG.pop && !e.target.closest("#kg-pop") && !e.target.closest("#kg-style-btn")) kgTogglePop(false);
  });
  document.querySelectorAll("#kg-scopes [data-scope]").forEach((b) =>
    b.addEventListener("click", () => {
      if (b.dataset.scope === KG.scope) return;
      KG.scope = b.dataset.scope;
      KG.sel = null;
      KG.notice = null;
      KG.q = "";
      $("#kg-q").value = "";
      kgRender();
    }));
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if (KG.pop) { kgTogglePop(false); return; }
    if (KG.open && !$("#kg-modal").hidden) {
      if (KG.full) kgToggleFull(false);
      else kgClose();
      e.preventDefault();
    }
  });
  window.addEventListener("resize", () => {
    if (!KG.open || !KG.nodes.length) return;
    kgSize(); kgFit(false);
  });
  // the /llm-kg chat skill reports which graphs it changed
  window.addEventListener("tw:kg", async () => {
    KG.graphChanged = true;
    if (KG.open) { await kgPoll(); KG.graphChanged = false; kgRender(); }
    else if (!(KG.job && KG_ACTIVE(KG.job))) $("#kg-dot").hidden = false;
  });
});
