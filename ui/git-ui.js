// Git version control — a docked right-panel tab ("Git") plus a GitLens-ish
// editor layer: gutter change indicators vs HEAD and a current-line blame
// in the status bar.
//
// The backend owns one real git repository per project
// (<app-data>/git/<pid>/) and shells out to the git CLI; this module only
// talks to /api/projects/{id}/git/* and paints.
"use strict";

const GitUI = (() => {
  const $ = (s) => document.querySelector(s);
  let status = null;            // last status payload
  let blameCache = null;        // {path, head, lines} for the status-bar lens
  let gutterMarks = { added: new Set(), modified: new Set(), path: null };
  let branchData = null;   // {branches, provider, remote} from /git/branches
  let gutterTimer = 0;

  const pid = () => (typeof state !== "undefined" && state.project ? state.project.id : null);
  const active = () => (typeof state !== "undefined" ? state.activeFile : null);
  const configured = () => !!(status && status.configured);

  async function api2(method, path, body) {
    return api(method, `/api/projects/${pid()}/git${path}`, body);
  }

  // Pull and checkout rewrite the project on the server: save first (it would
  // be left out, then re-saved stale), reload after.
  async function rewrite(path, body) {
    const id = pid();
    if (!(await flushSaves())) throw new Error("save or resolve your unsaved changes first");
    return holdSaves(async () => {
      if (pid() !== id) return {};
      const r = await api2("POST", path, body);
      if (pid() === id && ((r.changed || []).length || (r.deleted || []).length)) await reloadProjectFiles();
      return r;
    });
  }

  // ── tab plumbing ───────────────────────────────────────────────────────
  async function refresh() {
    if (!pid() || state.rtab !== "git") return;
    try {
      status = await api2("GET", "");
    } catch (e) {
      status = { configured: false, error: e.message };
    }
    if (status && status.configured) {
      try { branchData = await api2("GET", "/branches"); }
      catch { branchData = null; }
    } else {
      branchData = null;
    }
    render();
    refreshLens();
  }

  function render() {
    const body = $("#git-body");
    if (!body) return;
    if (!status || !status.configured) {
      body.innerHTML = `
        <div class="git-empty">
          <p>Track this project with a real <b>git</b> repository — local, or
          with a remote on GitHub, any git server, or an arbitrary URL/path.
          History survives restarts, machines and teammates; the built-in
          Versions panel stays independent.</p>
          <div class="git-provs" role="tablist">
            <button class="git-prov on" data-p="local">Local</button>
            <button class="git-prov" data-p="github">GitHub</button>
            <button class="git-prov" data-p="server">Git server</button>
            <button class="git-prov" data-p="url">URL / path</button>
          </div>
          <div id="git-prov-body"></div>
          <div class="git-row">
            <button class="btn-small btn-primary" id="git-init">Initialise repository</button>
            <span class="git-note" id="git-note"></span>
          </div>
          ${status && status.error ? `<div class="git-err">${esc(status.error)}</div>` : ""}
        </div>`;
      let prov = "local";
      const schemes = `
        <label class="git-lab">Scheme</label>
        <select id="git-scheme" class="git-sel">
          <option value="https">HTTPS</option>
          <option value="ssh">SSH</option>
        </select>`;
      const bodies = {
        local: `<div class="git-hint">A repository on this machine only — no remote, no credentials. You can add one later by clicking the remote line.</div>`,
        github: `
          <div class="git-grid">
            <label class="git-lab">Owner</label><input id="git-owner" placeholder="your-username" spellcheck="false">
            <label class="git-lab">Repository</label><input id="git-repo" placeholder="paper-repo" spellcheck="false">
            ${schemes}
          </div>
          <div class="git-hint">HTTPS needs a personal access token in your git credential helper; SSH needs your key on GitHub. Push happens from the Sync row after the first commit.</div>`,
        server: `
          <div class="git-grid">
            <label class="git-lab">Host</label><input id="git-host" placeholder="gitlab.com" spellcheck="false">
            <label class="git-lab">Path</label><input id="git-path" placeholder="owner/repo.git" spellcheck="false">
            ${schemes}
          </div>
          <div class="git-hint">GitLab, Gitee, a self-hosted server — any host that speaks git over HTTPS or SSH.</div>`,
        url: `
          <div class="git-grid">
            <label class="git-lab">Remote</label><input id="git-url" placeholder="https://…/repo.git or /path/to/repo.git" spellcheck="false" style="grid-column: 2 / 3;">
          </div>
          <div class="git-hint">Any remote URL git understands, or a path to a repository on this machine.</div>`,
      };
      const paintProv = () => {
        $("#git-prov-body").innerHTML = bodies[prov];
      };
      body.querySelectorAll(".git-prov").forEach((b) =>
        b.addEventListener("click", () => {
          prov = b.dataset.p;
          body.querySelectorAll(".git-prov").forEach((x) => x.classList.toggle("on", x === b));
          paintProv();
        }));
      paintProv();
      const buildUrl = () => {
        const v = (id) => ($("#" + id) ? $("#" + id).value.trim() : "");
        const scheme = v("git-scheme") || "https";
        if (prov === "local") return "";
        if (prov === "github") {
          const o = v("git-owner"), r = v("git-repo").replace(/\.git$/, "");
          if (!o || !r) return null;
          return scheme === "ssh" ? `git@github.com:${o}/${r}.git` : `https://github.com/${o}/${r}.git`;
        }
        if (prov === "server") {
          const h = v("git-host").replace(/^https?:\/\//, "").replace(/\/$/, "");
          const pth = v("git-path").replace(/^\//, "");
          if (!h || !pth) return null;
          return scheme === "ssh" ? `git@${h}:${pth}` : `https://${h}/${pth}`;
        }
        return v("git-url") || null;
      };
      $("#git-init").addEventListener("click", async () => {
        const url = buildUrl();
        if (url === null) { flash("fill in the fields for this provider", true); return; }
        try {
          const r = await api2("POST", "/init", { remote_url: url || "" });
          flash(url ? `repository ready — origin ${url}` : "repository ready", false);
          await refresh();
        } catch (e) { flash(e.message, true); }
      });
      return;
    }
    const head = status.head;
    const ab = [];
    if (status.ahead) ab.push(`<span class="git-ab">↑${status.ahead}</span>`);
    if (status.behind) ab.push(`<span class="git-ab">↓${status.behind}</span>`);
    const prov = branchData ? branchData.provider : (status.remote ? "" : "Local");
    const branches = (branchData && branchData.branches) || [];
    const otherBranches = branches.filter((b) => !b.current);
    body.innerHTML = `
      <div class="git-head">
        ${prov ? `<span class="git-provider" title="${esc(branchData ? branchData.remote : "")}">${esc(prov)}</span>` : ""}
        <span class="git-branch" title="${esc(status.remote || "no remote — local repository")}">⎇ ${esc(status.branch)}</span>
        ${ab.join("")}
        <span class="git-dirty" title="${status.dirty} changed file(s) vs HEAD">${status.dirty} changed</span>
        <span class="spacer"></span>
        <button class="btn-small btn-secondary" id="git-refresh" title="Refresh">↻</button>
      </div>
      ${otherBranches.length ? `
        <div class="git-branches">
          ${otherBranches.map((b) => `<button class="git-branch-pill" data-branch="${esc(b.name)}" title="Switch to ${esc(b.name)}">${esc(b.name)}</button>`).join("")}
          <button class="git-branch-pill git-branch-new" id="git-branch-new" title="Create a new branch">+ branch</button>
        </div>` : `
        <div class="git-branches">
          <button class="git-branch-pill git-branch-new" id="git-branch-new" title="Create a new branch">+ branch</button>
        </div>`}
      <div class="git-remote-row" title="click to change the remote">
        ${status.remote ? esc(status.remote) : "<i>local only — click to add a remote</i>"}
      </div>
      <div class="git-commit-row">
        <input id="git-msg" placeholder="Commit message" spellcheck="false">
        <button class="btn-small btn-primary" id="git-commit">Commit</button>
      </div>
      <div class="git-sync-row">
        <button class="btn-small btn-secondary" id="git-push">Push</button>
        <button class="btn-small btn-secondary" id="git-pull">Pull</button>
        <button class="btn-small btn-secondary" id="git-blame" title="Blame the open file, line by line">Blame</button>
        <span class="git-note" id="git-note"></span>
      </div>
      ${status.dirty ? `
        <div class="git-sec">Changed vs HEAD</div>
        <div class="git-files">${status.files.map((f) => `
          <div class="git-file"><span class="git-st">${esc(f.status)}</span><span>${esc(f.path)}</span></div>`).join("")}
        </div>` : ""}
      <div class="git-sec">History</div>
      <div class="git-log" id="git-log">${head ? "" : `<div class="git-empty-sm">No commits yet.</div>`}</div>
      <div class="git-blameview" id="git-blameview" hidden></div>`;
    $("#git-refresh").addEventListener("click", async () => {
      try { await api2("POST", "/fetch"); } catch { /* offline is fine */ }
      refresh();
    });
    $("#git-commit").addEventListener("click", commit);
    $("#git-msg").addEventListener("keydown", (e) => { if (e.key === "Enter") commit(); });
    $("#git-push").addEventListener("click", () => sync("push"));
    $("#git-pull").addEventListener("click", () => sync("pull"));
    $("#git-blame").addEventListener("click", blameTable);
    body.querySelectorAll(".git-branch-pill[data-branch]").forEach((b) =>
      b.addEventListener("click", async () => {
        try {
          await rewrite("/checkout", { branch: b.dataset.branch });
          flash(`switched to ${b.dataset.branch}`);
          await refresh();
        } catch (e) { flash(e.message, true); }
      }));
    const newBtn = $("#git-branch-new");
    if (newBtn) newBtn.addEventListener("click", () => showBranchForm(branches));
    $(".git-remote-row").addEventListener("click", editRemote);
    if (head) loadLog();
  }

  function esc(s) {
    return String(s ?? "").replace(/[&<>"']/g, (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }

  function flash(text, isErr) {
    const n = $("#git-note");
    if (!n) return;
    n.textContent = text;
    n.classList.toggle("git-err", !!isErr);
    setTimeout(() => { if (n.textContent === text) n.textContent = ""; }, 4000);
  }

  async function loadLog() {
    try {
      const r = await api2("GET", "/log?limit=30");
      const el = $("#git-log");
      if (!el) return;
      el.innerHTML = (r.commits || []).map((c) => `
        <div class="git-commit">
          <span class="git-rev">${esc(c.rev)}</span>
          <span class="git-msg">${esc(c.message)}</span>
          <span class="git-meta">${esc(c.author)} · ${esc(String(c.date || "").slice(0, 10))}</span>
        </div>`).join("");
    } catch (e) { flash(e.message, true); }
  }

  async function commit() {
    if (!configured()) return;
    try {
      if (!(await flushSaves())) throw new Error("save or resolve your unsaved changes first");
      const r = await api2("POST", "/commit", { message: $("#git-msg").value });
      flash(r.committed ? `committed ${r.rev}` : (r.note || "nothing to commit"), !r.committed);
      $("#git-msg").value = "";
      await refresh();
    } catch (e) { flash(e.message, true); }
  }

  async function sync(what) {
    try {
      const r = what === "pull" ? await rewrite("/pull") : await api2("POST", "/" + what);
      flash(`${what} ok`, false);
      await refresh();
    } catch (e) { flash(e.message, true); }
  }

  async function editRemote() {
    const url = prompt("Remote URL or local path (empty = local only):", status.remote || "");
    if (url === null) return;
    try {
      await api2("PUT", "/remote", { url: url.trim() });
      await refresh();
    } catch (e) { flash(e.message, true); }
  }

  /// GitLens-style annotations for the open file, as a table in the tab.
  async function blameTable() {
    const view = $("#git-blameview");
    if (!view || !active()) { flash("open a text file first", true); return; }
    view.hidden = false;
    view.innerHTML = `<div class="git-empty-sm">blaming ${esc(active())}…</div>`;
    try {
      const r = await api2("GET", `/blame?path=${encodeURIComponent(active())}`);
      const lines = r.lines || [];
      if (!lines.length) { view.innerHTML = `<div class="git-empty-sm">No history for this file yet — commit first.</div>`; return; }
      const srcLines = ($("#source").value || "").split("\n");
      view.innerHTML = `<div class="git-blame-h">Blame · ${esc(active())}</div>` +
        lines.map((l) => `
          <div class="git-bl">
            <span class="git-bln">${l.line}</span>
            <span class="git-bauthor">${esc(l.author)}</span>
            <span class="git-bdate">${esc(String(l.date || "").slice(0, 10))}</span>
            <span class="git-bcode">${esc(srcLines[l.line - 1] || "")}</span>
            <span class="git-bsum" title="${esc(l.rev)}">${esc(l.summary)}</span>
          </div>`).join("");
    } catch (e) { view.innerHTML = `<div class="git-empty-sm git-err">${esc(e.message)}</div>`; }
  }

  // ── editor layer: gutter indicators + status-bar lens ──────────────────
  /// Debounced refresh of the editor layer (file switch, edits, commits).
  function lensTick() {
    clearTimeout(gutterTimer);
    gutterTimer = setTimeout(refreshLens, 400);
  }

  async function refreshLens() {
    if (!pid() || !active() || (state.rtab === "git" && !configured())) { /* still paint if configured elsewhere */ }
    if (!pid() || !active()) return;
    try {
      const g = await api2("GET", `/gutter?path=${encodeURIComponent(active())}`);
      gutterMarks = {
        added: new Set((g.added || []).map(Number)),
        modified: new Set((g.modified || []).map(Number)),
        path: active(),
      };
      paintGutter();
      // blame for the current line (cached per file while HEAD stands)
      if (!blameCache || blameCache.path !== active() || (status && status.head && blameCache.head !== status.head.rev)) {
        const b = await api2("GET", `/blame?path=${encodeURIComponent(active())}`);
        blameCache = { path: active(), head: status && status.head ? status.head.rev : null, lines: b.lines || [] };
      }
      lensCaret();
    } catch { /* unconfigured project: nothing to paint */ }
  }

  /// the gutter re-renders on scroll — repaint marks after each render by
  /// wrapping UX.uxRenderGutter once
  function paintGutter() {
    const inner = document.getElementById("ed-gutter-in");
    if (!inner) return;
    inner.querySelectorAll(".ln-add, .ln-mod").forEach((n) => n.classList.remove("ln-add", "ln-mod"));
    if (!configured() || gutterMarks.path !== active()) return;
    inner.querySelectorAll(".ln").forEach((n) => {
      const line = Number(n.dataset.line) + 1;
      if (gutterMarks.added.has(line)) n.classList.add("ln-add");
      else if (gutterMarks.modified.has(line)) n.classList.add("ln-mod");
    });
  }

  /// current-line blame into the status bar
  function lensCaret() {
    const el = document.getElementById("git-lens");
    if (!el) return;
    if (!configured() || !blameCache || blameCache.path !== active()) { el.textContent = ""; return; }
    const ta = document.getElementById("source");
    const line = (ta.value.slice(0, ta.selectionStart || 0).split("\n")).length;
    const b = (blameCache.lines || [])[line - 1];
    el.textContent = b ? `· ${b.author}, ${String(b.date || "").slice(0, 10)} — ${b.summary}` : "";
    el.title = b ? `${b.rev}` : "";
  }


  /// inline "create branch" form: name + from-branch dropdown
  function showBranchForm(branches) {
    const body = $("#git-body");
    if (!body) return;
    const existing = (branches || []).map((b) => b.name);
    const current = (branches || []).find((b) => b.current);
    const form = document.createElement("div");
    form.className = "git-branch-form";
    form.innerHTML = `
      <div class="git-grid">
        <label class="git-lab">Name</label>
        <input id="git-nb-name" placeholder="e.g. revision-2" spellcheck="false" autocomplete="off">
        <label class="git-lab">From</label>
        <select id="git-nb-from" class="git-sel">
          <option value="">HEAD (current position)</option>
          ${existing.map((n) => `<option value="${esc(n)}"${n === (current && current.name) ? " selected" : ""}>${esc(n)}</option>`).join("")}
        </select>
      </div>
      <div class="git-row">
        <button class="btn-small btn-primary" id="git-nb-create">Create</button>
        <button class="btn-small btn-secondary" id="git-nb-cancel">Cancel</button>
        <span class="git-note" id="git-note"></span>
      </div>`;
    // insert after the branch pills
    const pillRow = body.querySelector(".git-branches");
    if (pillRow) pillRow.after(form);
    else body.prepend(form);
    const nameEl = form.querySelector("#git-nb-name");
    nameEl.focus();
    const close = () => form.remove();
    form.querySelector("#git-nb-cancel").addEventListener("click", close);
    form.querySelector("#git-nb-create").addEventListener("click", async () => {
      const name = nameEl.value.trim();
      const from = form.querySelector("#git-nb-from").value;
      if (!name) return;
      try {
        await api2("POST", "/branch", { branch: name, from });
        flash(`created ${name}${from ? " from " + from : ""}`);
        close();
        await refresh();
      } catch (e) { flash(e.message, true); }
    });
    nameEl.addEventListener("keydown", (e) => {
      if (e.key === "Enter") form.querySelector("#git-nb-create").click();
      if (e.key === "Escape") close();
    });
  }

  function tabShown() { refresh(); }
  function tabHidden() {
    gutterMarks = { added: new Set(), modified: new Set(), path: null };
    paintGutter();
    const el = document.getElementById("git-lens");
    if (el) el.textContent = "";
  }

  function init() {
    document.querySelectorAll("[data-tool=git]").forEach((b) =>
      b.addEventListener("click", () => setReportTab("git")));
    // status-bar lens slot next to Ln/Col
    const st = document.getElementById("st-pos");
    if (st && !document.getElementById("git-lens")) {
      const span = document.createElement("span");
      span.id = "git-lens";
      span.className = "git-lens";
      st.after(span);
    }
    // repaint gutter marks whenever the gutter re-renders (scroll/caret)
    if (typeof UX !== "undefined" && UX.uxRenderGutter && !UX.__gitWrapped) {
      const orig = UX.uxRenderGutter.bind(UX);
      UX.uxRenderGutter = (force) => { orig(force); paintGutter(); };
      UX.__gitWrapped = true;
    }
    document.addEventListener("tw:source", lensTick);
    const ta = document.getElementById("source");
    if (ta) ta.addEventListener("keyup", lensCaret);
  }

  const exports = { init, tabShown, tabHidden, refresh, lensTick };
  if (typeof window !== "undefined") window.GitUI = exports;
  return exports;
})();
