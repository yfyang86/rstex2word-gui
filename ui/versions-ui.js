// Versions tab (right panel) — the snapshot history UI (Sprints/S3): a
// git-log-style list of checkpoints with kind badges, per-file diffs against
// the previous version or the current working set, restore, and a manual
// Checkpoint button. Everything renders through the same snapshot API the
// conflict flow builds on.
"use strict";

const VersionUI = {
  list: [],
  selected: null,   // snapshot id
  detail: null,     // { snap, files: [{path, before, after}] }

  async render() {
    if (!state.project) return;
    const wrap = $("#vg-list");
    $("#vg-detail").hidden = true;
    wrap.innerHTML = `<div class="placeholder">Loading…</div>`;
    try {
      this.list = await api("GET", `/api/projects/${state.project.id}/snapshots?limit=200`);
    } catch (e) {
      wrap.innerHTML = `<div class="placeholder">${esc(e.message)}</div>`;
      return;
    }
    if (!this.list.length) {
      wrap.innerHTML = `<div class="placeholder">No versions yet. Save, compile or hit Checkpoint.</div>`;
      return;
    }
    wrap.innerHTML = "";
    const list = this.list;
    list.forEach((snap, i) => {
      const row = document.createElement("button");
      row.className = "vg-row" + (snap.parents && snap.parents.length > 1 ? " merge" : "");
      const parent = snap.parents && snap.parents[0];
      row.innerHTML = `
        <span class="vg-rail"><span class="vg-line${i === list.length - 1 ? " last" : ""}"></span><span class="vg-dot kind-${esc(snap.kind)}"></span></span>
        <span class="vg-main">
          <span class="vg-row-head">
            <span class="vg-kind kind-${esc(snap.kind)}">${esc(VG_KINDS[snap.kind] || snap.kind)}</span>
            <span class="vg-time" title="${esc(snap.created_at)}">${esc(vgRelTime(snap.created_at))}</span>
          </span>
          <span class="vg-note">${esc(vgNote(snap))}</span>
        </span>
        <span class="vg-changed" title="files changed vs previous">${snap.changed == null ? "" : snap.changed + "Δ"}</span>`;
      row.addEventListener("click", () => this.open(snap, parent));
      wrap.appendChild(row);
    });
    const head = list[0];
    $("#vg-hint").textContent =
      `${list.length} versions · latest ${vgRelTime(head.created_at)} (${VG_KINDS[head.kind] || head.kind})`;
  },

  async open(snap, parent) {
    this.selected = snap.id;
    this.detail = null;
    $("#vg-list").hidden = true;
    const d = $("#vg-detail");
    d.hidden = false;
    $("#vg-detail-title").textContent = `${VG_KINDS[snap.kind] || snap.kind}${snap.note ? " · " + snap.note : ""}`;
    $("#vg-detail-time").textContent = snap.created_at.replace("T", " ").replace("+00:00", " UTC");
    $("#vg-files").innerHTML = `<div class="placeholder">Diff…</div>`;
    $("#vg-diff").innerHTML = "";
    $("#vg-diff-parent").disabled = !parent;
    $("#vg-diff-head").disabled = true;
    await this.diff(parent || snap.id, snap.id);
  },

  async diff(from, to) {
    if (!state.project) return;
    const label = to === "head" ? "vs current" : from === to ? "(first version)" : "vs previous";
    $("#vg-files").innerHTML = `<div class="placeholder">Loading ${label}…</div>`;
    let data;
    try {
      data = await api("GET",
        `/api/projects/${state.project.id}/snapshots/diff?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`);
    } catch (e) {
      $("#vg-files").innerHTML = `<div class="placeholder">${esc(e.message)}</div>`;
      return;
    }
    this.detail = data;
    const files = $("#vg-files");
    files.innerHTML = "";
    if (!data.files.length) {
      files.innerHTML = `<div class="placeholder">No file changes in this step.</div>`;
      return;
    }
    for (const f of data.files) {
      const el = document.createElement("div");
      el.className = "vg-file";
      if (f.truncated) {
        el.innerHTML = `<span class="vg-file-path">${esc(f.path)}</span><span class="login-sub">…more changed files not shown</span>`;
        files.appendChild(el);
        continue;
      }
      const d = asDiffRows(f.before || "", f.after || "");
      el.innerHTML = `
        <div class="vg-file-head"><span class="vg-file-path">${esc(f.path)}</span>
        <span class="login-sub">+${d.add} −${d.del}</span></div>
        <div class="dl-wrap vg-file-diff">${d.html}</div>`;
      files.appendChild(el);
    }
  },

  async checkpoint() {
    if (!state.project) return;
    try {
      await api("POST", `/api/projects/${state.project.id}/snapshot`, { kind: "manual", note: "" });
      await this.render();
    } catch (e) {
      alert("Could not checkpoint: " + e.message);
    }
  },

  async restore(snapId) {
    if (!state.project || !snapId) return;
    if (!confirm("Restore this version? The current files are replaced (a restore checkpoint is recorded first).")) return;
    try {
      // an unresolved edit would be merged back over the restored text
      if (!(await flushSaves())) return;
      await api("POST", `/api/projects/${state.project.id}/snapshots/${snapId}/restore`, {});
      await openProject(state.project.id);   // reload contents + base hashes
      await this.render();
    } catch (e) {
      alert("Restore failed: " + e.message);
    }
  },
};

const VG_KINDS = {
  save: "Save", compile: "Compile", export: "Export", manual: "Checkpoint",
  merge: "Merge", restore: "Restore", auto: "Auto-save",
  "switch-file": "File switch", "switch-project": "Open",
};

function vgNote(snap) {
  if (snap.note) return snap.note;
  return { auto: "auto-save cycle", compile: "document compiled", restore: "restored a version",
    merge: "auto-merged concurrent edits", manual: "manual checkpoint",
    "switch-project": "project opened", "switch-file": snap.note || "switched file",
    save: "saved" }[snap.kind] || "";
}

// "3 min ago" / "14:02" today / the date otherwise
function vgRelTime(iso) {
  const t = Date.parse(iso || "");
  if (!isFinite(t)) return "";
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return iso.slice(0, 10);
}

document.addEventListener("DOMContentLoaded", () => {
  $("#vg-refresh")?.addEventListener("click", () => VersionUI.render());
  $("#vg-checkpoint")?.addEventListener("click", () => VersionUI.checkpoint());
  $("#vg-back")?.addEventListener("click", () => {
    $("#vg-detail").hidden = true;
    $("#vg-list").hidden = false;
  });
  $("#vg-diff-parent")?.addEventListener("click", () => {
    const snap = VersionUI.list.find((x) => x.id === VersionUI.selected);
    const parent = snap && snap.parents && snap.parents[0];
    if (parent) VersionUI.diff(parent, snap.id);
  });
  $("#vg-diff-head")?.addEventListener("click", () => {
    if (VersionUI.selected) VersionUI.diff(VersionUI.selected, "head");
  });
  $("#vg-restore")?.addEventListener("click", () => VersionUI.restore(VersionUI.selected));
});

// project switches reset the view
document.addEventListener("tw:project", () => {
  VersionUI.list = [];
  VersionUI.selected = null;
  if (state.rtab === "versions") VersionUI.render();
});
