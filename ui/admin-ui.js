// Accounts in the UI: the user menu (who you are, change password, admin
// console, sign out), the change-password dialog and the admin console —
// Users (add, role, disable, reset password, sign out, delete; guest access),
// Projects (every project and its owner) and Security (how data is stored).
//
// Server: app/accounts_api.py. There is no sign-up: accounts come from an
// admin here or from manage.py. app.js owns sign-in and calls acctRenderMenu().
"use strict";

const ACCT = { tab: "users", users: null, projects: null, security: null, filter: "", editing: null };
const aq = (s) => String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const acctWhen = (iso) => (iso ? String(iso).replace("T", " ").replace(/:\d\d(\.\d+)?(\+00:00|Z)?$/, "") : "never");

// ── user menu ──────────────────────────────────────────────────────────
function acctRenderMenu() {
  const u = state.user || {};
  const guest = u.role === "guest";
  $("#um-head").innerHTML = guest
    ? "Signed in as the shared <b>guest</b> account"
    : `Signed in as <b>${aq(u.username)}</b> · ${aq(u.role)}`;
  $("#btn-change-pass").hidden = guest;
  $("#btn-admin").hidden = u.role !== "admin";
}

function acctMenu(open) {
  const menu = $("#user-menu"), b = $("#btn-user");
  menu.hidden = !open;
  b.setAttribute("aria-expanded", String(open));
  if (open) (menu.querySelector("button:not([hidden])") || b).focus();
}

function acctFlash(text) {
  let el = $("#acct-flash");
  if (!el) {
    el = document.createElement("div");
    el.id = "acct-flash";
    el.className = "banner";
    el.setAttribute("role", "status");
    el.style.cssText = "position:fixed;top:60px;right:16px;z-index:80;background:var(--success-bg);color:var(--success);box-shadow:var(--shadow-menu)";
    document.body.appendChild(el);
  }
  el.textContent = text;
  el.hidden = false;
  clearTimeout(acctFlash.t);
  acctFlash.t = setTimeout(() => { el.hidden = true; }, 3500);
}

// ── change password ────────────────────────────────────────────────────
function acctPassOpen() {
  acctMenu(false);
  $("#pass-modal").hidden = false;
  $("#pass-error").hidden = true;
  $("#pass-username").value = (state.user && state.user.username) || "";
  for (const id of ["#pass-current", "#pass-new", "#pass-new2"]) $(id).value = "";
  $("#pass-current").focus();
}

function acctPassClose() { $("#pass-modal").hidden = true; }

async function acctPassSave(e) {
  e.preventDefault();
  const err = $("#pass-error");
  err.hidden = true;
  const current = $("#pass-current").value, next = $("#pass-new").value;
  const fail = (m) => { err.textContent = m; err.hidden = false; };
  if (next.length < 8) return fail("The new password needs at least 8 characters.");
  if (next !== $("#pass-new2").value) return fail("The two new passwords don't match.");
  try {
    const res = await api("POST", "/api/auth/password", { current, new: next });
    state.token = res.token;
    localStorage.setItem("tw_token", res.token);
    acctPassClose();
    acctFlash("Password changed. Your other sessions have ended.");
  } catch (ex) { fail(ex.message); }
}

// ── admin console ──────────────────────────────────────────────────────
function acctError(msg) {
  const el = $("#admin-error");
  el.textContent = msg || "";
  el.hidden = !msg;
}

async function acctAdminOpen(tab) {
  acctMenu(false);
  $("#admin-modal").hidden = false;
  ACCT.editing = null;
  await acctTab(tab || ACCT.tab || "users");
}

function acctAdminClose() {
  $("#admin-modal").hidden = true;
  if (!$("#view-projects").hidden) showProjects();     // owners may have changed
}

async function acctTab(tab) {
  ACCT.tab = tab;
  document.querySelectorAll("[data-atab]").forEach((b) => {
    b.classList.toggle("active", b.dataset.atab === tab);
    b.setAttribute("aria-selected", String(b.dataset.atab === tab));
  });
  acctError("");
  try {
    if (tab === "users") ACCT.users = await api("GET", "/api/admin/users");
    if (tab === "projects") {
      [ACCT.projects, ACCT.users] = await Promise.all([api("GET", "/api/admin/projects"), api("GET", "/api/admin/users")]);
    }
    if (tab === "security") ACCT.security = await api("GET", "/api/admin/security");
  } catch (ex) { acctError(ex.message); return; }
  acctRender();
}

function acctRender() {
  const body = $("#admin-body");
  if (ACCT.tab === "users") body.innerHTML = acctUsersHtml();
  else if (ACCT.tab === "projects") body.innerHTML = acctProjectsHtml();
  else body.innerHTML = acctSecurityHtml();
  const f = body.querySelector("[data-focus]");
  if (f) f.focus();
}

// Users
function acctUsersHtml() {
  const d = ACCT.users || { users: [] };
  const people = d.users.filter((u) => u.role !== "guest");
  const guest = d.users.find((u) => u.role === "guest");
  const rows = people.map((u) => acctUserRow(u, d.me)).join("");
  const orphans = d.unowned_projects ? `<p class="adm-note">${d.unowned_projects} project${d.unowned_projects === 1 ? " has" : "s have"} no owner, so only admins see ${d.unowned_projects === 1 ? "it" : "them"}. Assign an owner under <a href="#" data-aact="tab-projects">Projects</a>.</p>` : "";
  return `
    <section class="adm-sec">
      <h4>Add an account</h4>
      <form class="adm-form" id="adm-add" autocomplete="off">
        <input name="username" placeholder="Username" aria-label="Username" autocapitalize="off" spellcheck="false" required>
        <input name="password" type="password" placeholder="Password (8+ characters)" aria-label="Password" autocomplete="new-password" required>
        <select name="role" aria-label="Role"><option value="user">User — their own projects</option><option value="admin">Admin — everything</option></select>
        <button class="btn-primary" type="submit">Add</button>
      </form>
      <p>There's no sign-up page: people get an account from an admin, here or with <code>manage.py create-user</code>.</p>
    </section>
    <section class="adm-sec">
      <h4>Accounts <span class="sp"></span><span class="tag-muted">${people.length}</span></h4>
      <div class="adm-scroll"><table class="adm-table" id="adm-users">
        <thead><tr><th>Username</th><th>Role</th><th>Status</th><th>Last sign-in</th><th class="num">Projects</th><th></th></tr></thead>
        <tbody>${rows || `<tr><td colspan="6">No accounts yet.</td></tr>`}</tbody>
      </table></div>
      ${orphans}
    </section>
    <section class="adm-sec" id="adm-guest">
      <h4>Guest access</h4>
      <label class="adm-switch"><input type="checkbox" id="adm-guest-on" ${d.guest_enabled ? "checked" : ""}> Let people sign in as the shared guest account (no password)</label>
      <p>Everyone who signs in as guest shares one account and sees the same projects. Guest data is encrypted like everyone else's. Turning guest access off ends the open guest sessions.</p>
      <div class="adm-form"><span class="tag-muted" id="adm-guest-count">${guest ? `${guest.projects} guest project${guest.projects === 1 ? "" : "s"}` : "no guest projects"}</span>
        <button class="adm-btn danger" data-aact="guest-clear" ${guest && guest.projects ? "" : "disabled"}>Delete guest projects</button></div>
    </section>`;
}

function acctUserRow(u, me) {
  const self = u.username === me;
  const ed = ACCT.editing && ACCT.editing.user === u.username ? ACCT.editing : null;
  let acts;
  if (ed && ed.kind === "password") {
    acts = `<form class="adm-form" data-aform="password" data-user="${aq(u.username)}">
      <input type="password" name="pw" placeholder="New password" aria-label="New password for ${aq(u.username)}" autocomplete="new-password" data-focus required>
      <button class="adm-btn" type="submit">Save</button><button class="adm-btn" type="button" data-aact="cancel">Cancel</button></form>`;
  } else if (ed && ed.kind === "delete") {
    acts = u.projects
      ? `<span>${u.projects} project${u.projects === 1 ? "" : "s"}:</span>
         <button class="adm-btn" data-aact="delete-transfer" data-user="${aq(u.username)}" data-focus>Move to me &amp; delete account</button>
         <button class="adm-btn danger" data-aact="delete-all" data-user="${aq(u.username)}">Delete account and projects</button>
         <button class="adm-btn" data-aact="cancel">Cancel</button>`
      : `<button class="adm-btn danger" data-aact="delete-transfer" data-user="${aq(u.username)}" data-focus>Delete ${aq(u.username)}</button>
         <button class="adm-btn" data-aact="cancel">Cancel</button>`;
  } else {
    acts = `<button class="adm-btn" data-aact="password" data-user="${aq(u.username)}">Reset password</button>
      <button class="adm-btn" data-aact="signout" data-user="${aq(u.username)}" title="End every session of this account">Sign out</button>
      ${self ? "" : `<button class="adm-btn" data-aact="${u.disabled ? "enable" : "disable"}" data-user="${aq(u.username)}">${u.disabled ? "Enable" : "Disable"}</button>
      <button class="adm-btn danger" data-aact="delete" data-user="${aq(u.username)}">Delete</button>`}`;
  }
  return `<tr class="${u.disabled ? "off" : ""}" data-user="${aq(u.username)}">
    <td class="name">${aq(u.username)}${self ? ` <span class="tag-muted">you</span>` : ""}</td>
    <td><select data-arole="${aq(u.username)}" aria-label="Role of ${aq(u.username)}" ${self ? "disabled title=\"You can't change your own role\"" : ""}>
      <option value="user" ${u.role === "user" ? "selected" : ""}>user</option><option value="admin" ${u.role === "admin" ? "selected" : ""}>admin</option></select></td>
    <td class="keep"><span class="adm-state ${u.disabled ? "bad" : "ok"}">${u.disabled ? "disabled" : "active"}</span></td>
    <td class="when" title="${aq(u.last_login || "")}">${aq(acctWhen(u.last_login))}</td>
    <td class="num">${u.projects}</td>
    <td class="keep"><div class="acts">${acts}</div></td></tr>`;
}

// Projects
function acctProjectsHtml() {
  const q = ACCT.filter.toLowerCase();
  const names = (ACCT.users ? ACCT.users.users : []).map((u) => u.username);
  const list = (ACCT.projects || []).filter((p) => !q || `${p.name} ${p.owner || "unowned"}`.toLowerCase().includes(q));
  const opts = (owner) => [`<option value="" ${owner ? "" : "selected"}>— unowned (admins only) —</option>`]
    .concat(names.map((n) => `<option value="${aq(n)}" ${n === owner ? "selected" : ""}>${aq(n)}</option>`)).join("");
  const rows = list.map((p) => `<tr data-pid="${aq(p.id)}">
      <td class="name">${aq(p.name)}${p.archived ? ` <span class="tag-muted">archived</span>` : ""}</td>
      <td><select data-aowner="${aq(p.id)}" aria-label="Owner of ${aq(p.name)}">${opts(p.owner)}</select></td>
      <td class="num">${p.file_count}</td>
      <td class="when" title="${aq(p.updated_at || "")}">${aq(acctWhen(p.updated_at))}</td>
      <td><div class="acts"><button class="adm-btn" data-aact="open" data-pid="${aq(p.id)}">Open</button></div></td></tr>`).join("");
  return `<section class="adm-sec">
      <h4>Every project <span class="sp"></span><input class="adm-filter" id="adm-pfilter" placeholder="Filter by name or owner" aria-label="Filter projects" value="${aq(ACCT.filter)}"></h4>
      <p>Users see only the projects they own. A project without an owner (made before accounts were on) is visible to admins only until you give it one.</p>
      <div class="adm-scroll"><table class="adm-table" id="adm-projects">
        <thead><tr><th>Project</th><th>Owner</th><th class="num">Files</th><th>Updated</th><th></th></tr></thead>
        <tbody>${rows || `<tr><td colspan="5">No projects.</td></tr>`}</tbody>
      </table></div></section>`;
}

// Security
function acctSecurityHtml() {
  const s = ACCT.security;
  if (!s) return "";
  const where = s.scratch || {};
  const plain = s.plaintext_cells;
  const tables = (s.tables || []).map((t) => `<tr><td class="name">${aq(t.table)}</td><td class="num">${t.rows}</td>
      <td>${aq(t.columns.join(", "))}</td><td class="keep"><span class="adm-state ${t.plaintext ? "bad" : "ok"}">${t.plaintext ? `${t.plaintext} plaintext` : "encrypted"}</span></td></tr>`).join("");
  return `<section class="adm-sec" id="adm-security">
      <h4>Stored data <span class="sp"></span><span class="adm-state ${plain ? "bad" : "ok"}" id="adm-plain">${plain ? `${plain} plaintext value${plain === 1 ? "" : "s"}` : "no plaintext stored"}</span></h4>
      <dl class="adm-kv">
        <dt>Encryption</dt><dd>${aq(s.algorithm)}</dd>
        <dt>Keys</dt><dd>${s.data_keys} data key${s.data_keys === 1 ? "" : "s"} (one per project, plus one shared), each wrapped by the master key — deleting a project destroys its key</dd>
        <dt>Master key</dt><dd>${aq(s.master_key)}</dd>
        <dt>Deleted data</dt><dd>${s.secure_delete ? "overwritten (SQLite secure_delete)" : "not overwritten"}</dd>
        <dt>Working copies</dt><dd>${where.in_memory ? "in memory" : "on disk"} — <code>${aq(where.path)}</code>. The converter and previews need real files: they get a private copy for one run, ${where.in_memory ? "never written to disk" : "overwritten and removed afterwards"}.</dd>
        <dt>Engine temp files</dt><dd>${where.engine_tmp_in_memory ? "in memory" : "on disk"} — <code>${aq(where.engine_tmp)}</code>${where.engine_tmp_in_memory ? "" : ". Set <code>[security] scratch_dir</code> to a RAM disk (tmpfs) to keep these off the disk too"}</dd>
        <dt>Accounts</dt><dd>${s.auth_enabled ? "sign-in required" : "sign-in is off (single-user mode)"}; guest access ${s.guest_enabled ? "on" : "off"}</dd>
      </dl>
      <p>Usernames, roles, dates and sizes stay readable so the app can find things; passwords are scrypt hashes and API keys are sealed separately. To move to a new master key run <code>manage.py rotate-key</code>.</p>
    </section>
    <section class="adm-sec"><h4>Tables</h4>
      <div class="adm-scroll"><table class="adm-table"><thead><tr><th>Table</th><th class="num">Rows</th><th>Encrypted columns</th><th></th></tr></thead><tbody>${tables}</tbody></table></div>
    </section>`;
}

// ── actions ────────────────────────────────────────────────────────────
// Run an action, reload the tab, and keep any error on screen.
async function acctDo(fn) {
  let msg = "";
  try { await fn(); } catch (ex) { msg = ex.message; }
  ACCT.editing = null;
  await acctTab(ACCT.tab);
  if (msg) acctError(msg);
}

async function acctClick(e) {
  const b = e.target.closest("[data-aact]");
  if (!b) return;
  e.preventDefault();
  const user = b.dataset.user, act = b.dataset.aact;
  const path = user ? `/api/admin/users/${encodeURIComponent(user)}` : "";
  if (act === "tab-projects") return acctTab("projects");
  if (act === "cancel") { ACCT.editing = null; return acctRender(); }
  if (act === "password" || act === "delete") { ACCT.editing = { user, kind: act }; return acctRender(); }
  if (act === "disable" || act === "enable") return acctDo(() => api("PATCH", path, { disabled: act === "disable" }));
  if (act === "signout") return acctDo(async () => { await api("POST", `${path}/sign-out`); acctFlash(`${user}'s sessions have ended.`); });
  if (act === "delete-transfer") return acctDo(() => api("DELETE", `${path}?projects=transfer`));
  if (act === "delete-all") {
    if (!confirm(`Delete ${user} and all of their projects? This can't be undone.`)) return;
    return acctDo(() => api("DELETE", `${path}?projects=delete`));
  }
  if (act === "guest-clear") {
    if (!confirm("Delete every project of the shared guest account? This can't be undone.")) return;
    return acctDo(() => api("DELETE", "/api/admin/guest/projects"));
  }
  if (act === "open") {
    $("#admin-modal").hidden = true;
    return openProject(b.dataset.pid);
  }
}

async function acctSubmit(e) {
  const form = e.target;
  if (form.id === "adm-add") {
    e.preventDefault();
    const f = new FormData(form);
    return acctDo(async () => {
      const u = await api("POST", "/api/admin/users", { username: f.get("username").trim(), password: f.get("password"), role: f.get("role") });
      acctFlash(`Added ${u.username}.`);
    });
  }
  if (form.dataset.aform === "password") {
    e.preventDefault();
    const user = form.dataset.user, pw = new FormData(form).get("pw");
    return acctDo(async () => {
      await api("PATCH", `/api/admin/users/${encodeURIComponent(user)}`, { password: pw });
      acctFlash(`New password set for ${user}; their sessions have ended.`);
    });
  }
}

async function acctChange(e) {
  const t = e.target;
  if (t.dataset.arole) return acctDo(() => api("PATCH", `/api/admin/users/${encodeURIComponent(t.dataset.arole)}`, { role: t.value }));
  if (t.dataset.aowner) return acctDo(() => api("PUT", `/api/admin/projects/${encodeURIComponent(t.dataset.aowner)}/owner`, { owner: t.value || null }));
  if (t.id === "adm-guest-on") {
    return acctDo(async () => {
      await api("PUT", "/api/admin/guest", { enabled: t.checked });
      state.guestAllowed = t.checked;
    });
  }
}

document.addEventListener("DOMContentLoaded", () => {
  $("#btn-user").addEventListener("click", () => acctMenu($("#user-menu").hidden));
  $("#user-menu").addEventListener("keydown", (e) => {
    const items = [...$("#user-menu").querySelectorAll("button:not([hidden])")];
    const i = items.indexOf(document.activeElement);
    if (e.key === "ArrowDown") { e.preventDefault(); items[(i + 1) % items.length].focus(); }
    if (e.key === "ArrowUp") { e.preventDefault(); items[(i - 1 + items.length) % items.length].focus(); }
    if (e.key === "Escape") { e.preventDefault(); acctMenu(false); $("#btn-user").focus(); }
    if (e.key === "Tab") acctMenu(false);
  });
  document.addEventListener("mousedown", (e) => {
    if (!$("#user-menu").hidden && !e.target.closest(".user-wrap")) acctMenu(false);
  });
  $("#btn-logout").addEventListener("click", () => acctMenu(false));
  $("#btn-change-pass").addEventListener("click", acctPassOpen);
  $("#pass-form").addEventListener("submit", acctPassSave);
  $("#pass-cancel").addEventListener("click", acctPassClose);
  $("#btn-admin").addEventListener("click", () => acctAdminOpen());
  $("#admin-close").addEventListener("click", acctAdminClose);
  document.querySelectorAll("[data-atab]").forEach((b) => b.addEventListener("click", () => acctTab(b.dataset.atab)));
  const body = $("#admin-body");
  body.addEventListener("click", acctClick);
  body.addEventListener("submit", acctSubmit);
  body.addEventListener("change", acctChange);
  body.addEventListener("input", (e) => {
    if (e.target.id !== "adm-pfilter") return;
    ACCT.filter = e.target.value;
    const pos = e.target.selectionStart;
    acctRender();
    const f = $("#adm-pfilter");
    f.focus();
    f.setSelectionRange(pos, pos);
  });
  $("#admin-modal").addEventListener("mousedown", (e) => { if (e.target.id === "admin-modal") acctAdminClose(); });
  $("#pass-modal").addEventListener("mousedown", (e) => { if (e.target.id === "pass-modal") acctPassClose(); });
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if (!$("#pass-modal").hidden) { e.preventDefault(); acctPassClose(); }
    else if (!$("#admin-modal").hidden) {
      if (ACCT.editing) { ACCT.editing = null; acctRender(); } else acctAdminClose();
      e.preventDefault();
    }
  });
});
