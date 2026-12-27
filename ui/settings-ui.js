// App settings (top-right ⚙): the proxy every outbound request uses, the
// auto-save cadence and the working-set budget. Accounts and providers live
// in the sign-in flow and the assistant settings (S4).
"use strict";

const APPCFG = { loaded: null, testing: false };

function elById(id) { return document.getElementById(id); }

function appcfgEls() {
  return {
    modal: elById("appcfg-modal"),
    url: elById("appcfg-proxy-url"),
    on: elById("appcfg-proxy-on"),
    status: elById("appcfg-status"),
    statusText: elById("appcfg-status-text"),
    test: elById("appcfg-test"),
    note: elById("appcfg-note"),
    asOn: elById("appcfg-autosave-on"),
    asInterval: elById("appcfg-autosave-interval"),
    memory: elById("appcfg-memory-mb"),
  };
}

function appcfgSetStatus(el, kind, text, testing) {
  el.status.className = "appcfg-status" + (kind ? " " + kind : "");
  el.statusText.textContent = text;
  el.test.disabled = !!testing;
}

function appcfgReflect(el) {
  const on = el.on.checked;
  const url = el.url.value.trim();
  if (!on) {
    appcfgSetStatus(el, "", "Off — outbound requests go direct (HTTP(S)_PROXY env still applies)");
  } else if (!url) {
    appcfgSetStatus(el, "err", "On, but no proxy address given");
  } else {
    appcfgSetStatus(el, "", `On — requests leave through ${/^https?:\/\//i.test(url) ? url : "http://" + url}`);
  }
}

async function appcfgLoad() {
  try {
    APPCFG.loaded = await api("GET", "/api/app/settings");
  } catch {
    APPCFG.loaded = { proxy: { enabled: false, url: "" } };
  }
  return APPCFG.loaded;
}

async function appcfgOpen() {
  const el = appcfgEls();
  const cfg = await appcfgLoad();
  el.url.value = (cfg.proxy && cfg.proxy.url) || "";
  el.on.checked = !!(cfg.proxy && cfg.proxy.enabled);
  const as = cfg.autosave || {};
  el.asOn.checked = as.enabled !== false;
  el.asInterval.value = String(as.interval_sec || 300);
  if (![...el.asInterval.options].some(o => o.value === el.asInterval.value)) {
    // a custom interval from an older config: show the closest choice
    el.asInterval.value = "300";
  }
  el.memory.value = String((cfg.workspace && cfg.workspace.memory_mb) || 192);
  el.note.textContent = "";
  appcfgReflect(el);
  el.modal.hidden = false;
  el.url.focus();
}

async function appcfgSave() {
  const el = appcfgEls();
  const url = el.url.value.trim();
  try {
    APPCFG.loaded = await api("PUT", "/api/app/settings", {
      proxy: { enabled: el.on.checked, url },
      autosave: { enabled: el.asOn.checked, interval_sec: Number(el.asInterval.value) },
      workspace: { memory_mb: Number(el.memory.value) },
    });
    el.modal.hidden = true;
  } catch (e) {
    el.note.textContent = "Could not save: " + e.message;
  }
}

async function appcfgTest() {
  const el = appcfgEls();
  if (APPCFG.testing) return;
  // test what's on screen, before saving: PUT it, probe, then revert if the
  // dialog was showing unsaved values? Simpler and honest: save first.
  const url = el.url.value.trim();
  const enabled = el.on.checked;
  APPCFG.testing = true;
  appcfgSetStatus(el, "busy", "Testing…", true);
  try {
    await api("PUT", "/api/app/settings", { proxy: { enabled, url } });
    // probe through the app's own client stack, so the configured proxy applies
    const r = await api("GET", "/api/app/net-test");
    if (r.ok) {
      appcfgSetStatus(el, "on", `Connection OK — reached ${r.host} in ${r.ms} ms${enabled && url ? " through " + url : ""}`);
    } else {
      appcfgSetStatus(el, "err", "No connection: " + (r.error || "unknown error"));
    }
  } catch (e) {
    appcfgSetStatus(el, "err", "No connection: " + e.message);
  } finally {
    APPCFG.testing = false;
    el.test.disabled = false;
  }
}

document.addEventListener("DOMContentLoaded", () => {
  const el = appcfgEls();
  elById("btn-appcfg")?.addEventListener("click", appcfgOpen);
  elById("appcfg-cancel")?.addEventListener("click", () => { el.modal.hidden = true; });
  elById("appcfg-save")?.addEventListener("click", appcfgSave);
  elById("appcfg-test")?.addEventListener("click", appcfgTest);
  el.on?.addEventListener("change", () => appcfgReflect(el));
  el.url?.addEventListener("input", () => appcfgReflect(el));
  el.modal?.addEventListener("click", (e) => {
    if (e.target === el.modal) el.modal.hidden = true;
  });
  el.modal?.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && e.target === el.url) { e.preventDefault(); appcfgSave(); }
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !el.modal.hidden) el.modal.hidden = true;
  });
});
