/* bridge.js — transport adapter for the Tex Word Studio SPA.
 *
 * The SPA was written against an HTTP backend (fetch). In the Tauri desktop
 * build the backend lives behind a single IPC command (`api`); in the browser
 * test harness (twserver) plain fetch still works. Every network access in
 * the SPA funnels through here so the app code stays transport-agnostic:
 *
 *   twCall(method, path, bodyJson)   -> JSON or null (204)      [api/api2]
 *   twStream(path, payload, signal)  -> async iterable of SSE-ish events
 *   twDownload(url, filename)        -> save a `download_url` / raw-file URL
 *
 * Detected once at load: window.__TAURI_INTERNALS__ is present only inside
 * the Tauri webview.
 */
(function () {
  "use strict";
  const TAURI = typeof window !== "undefined" && !!window.__TAURI_INTERNALS__;

  async function invoke(cmd, payload) {
    return window.__TAURI_INTERNALS__.invoke(cmd, payload);
  }

  class ApiError extends Error {
    constructor(message, status, detail) {
      super(message);
      this.status = status;
      this.detail = detail;
    }
  }

  /* JSON API call. `body` may be undefined (GET/DELETE) or a JSON value. */
  async function twCall(method, path, body) {
    if (TAURI) {
      const r = await invoke("api", { method, path, body: body === undefined ? null : body });
      // Rust side: { ok: true, data } | { ok: false, status, detail }
      if (r && r.ok) return r.data === null ? null : r.data;
      throw new ApiError((r && r.detail) || `${method} ${path} failed`, r && r.status, r && r.detail);
    }
    const opts = { method, headers: {} };
    if (body !== undefined) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(body);
    }
    // accounts (S4): the stored session token rides the header in HTTP mode;
    // the desktop IPC has no header channel and relies on the app session.
    const tok = localStorage.getItem("tw_token");
    if (tok) opts.headers["Authorization"] = "Bearer " + tok;
    const res = await fetch(path, opts);
    if (res.status === 204) return null;
    let j = null;
    try { j = await res.json(); } catch { j = null; }
    if (!res.ok) throw new ApiError((j && j.detail) || `${method} ${path} failed (${res.status})`, res.status, j && j.detail);
    return j;
  }

  /* Multipart upload: in Tauri the file is read in the UI and posted as
   * base64 through the generic command; the harness keeps FormData fetch. */
  async function twUpload(path, filename, bytes, extra) {
    if (TAURI) {
      let b64 = null;
      if (bytes) {
        const buf = bytes instanceof ArrayBuffer ? new Uint8Array(bytes) : new Uint8Array(await bytes.arrayBuffer());
        let s = "";
        for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
        b64 = btoa(s);
      }
      const r = await invoke("api", { method: "POST", path, body: { __multipart: { filename, data_b64: b64, extra: extra || null } } });
      if (r && r.ok) return r.data;
      throw new ApiError((r && r.detail) || `upload ${path} failed`, r && r.status, r && r.detail);
    }
    const fd = new FormData();
    if (bytes) fd.append("file", bytes, filename);
    const tok = localStorage.getItem("tw_token");
    const res = await fetch(path, { method: "POST", body: fd, headers: tok ? { Authorization: "Bearer " + tok } : {} });
    const j = await res.json().catch(() => ({}));
    if (!res.ok) throw new ApiError(j.detail || `upload ${path} failed (${res.status})`, res.status, j.detail);
    return j;
  }

  /* Streaming (assistant SSE). Returns { events: AsyncIterable, abort() }.
   * Browser mode: real SSE-framed fetch. Tauri mode: the invoke returns a
   * stream id; events arrive as `tw-stream:<id>` window events carrying
   * {data} payloads, terminated by a {__done:true} event. */
  async function twStream(path, payload, signal) {
    if (!TAURI) {
      const res = await fetch(path, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
        signal,
      });
      if (!res.ok || !res.body) {
        const j = await res.json().catch(() => ({}));
        throw new ApiError(j.detail || `stream ${path} failed (${res.status})`, res.status, j.detail);
      }
      return { events: sseEvents(res.body) };
    }
    const start = await invoke("api_stream", { path, body: payload });
    if (!start.ok) throw new ApiError(start.detail || `stream ${path} failed`, start.status, start.detail);
    const id = start.stream_id;
    const queue = [];
    let wake = null;
    let done = false;
    const onEvt = (e) => {
      if (!e || e.id !== id) return;
      queue.push(e.payload);
      if (wake) { const w = wake; wake = null; w(); }
      if (e.payload && e.payload.__done) done = true;
    };
    window.addEventListener("tw-stream", onEvt);
    const abort = () => invoke("api_stream_abort", { streamId: id }).catch(() => {});
    if (signal) signal.addEventListener("abort", abort, { once: true });
    async function* gen() {
      try {
        while (true) {
          if (queue.length) { const it = queue.shift(); if (it && it.__done) return; yield it; continue; }
          if (done) return;
          await new Promise((r) => { wake = r; });
        }
      } finally {
        window.removeEventListener("tw-stream", onEvt);
      }
    }
    return { events: gen(), abort };
  }

  async function* sseEvents(body) {
    const reader = body.getReader();
    const dec = new TextDecoder();
    let buf = "";
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      let idx;
      while ((idx = buf.indexOf("\n\n")) >= 0) {
        const frame = buf.slice(0, idx);
        buf = buf.slice(idx + 2);
        for (const line of frame.split("\n")) {
          if (line.startsWith("data:")) yield JSON.parse(line.slice(5).trim());
        }
      }
    }
  }

  /* Save a server URL (download_url or a raw project file) to disk. In the
   * browser this falls back to an <a download> navigation. */
  async function twDownload(url, filename) {
    if (!TAURI) {
      const a = document.createElement("a");
      a.href = url;
      a.download = filename || "";
      document.body.appendChild(a);
      a.click();
      a.remove();
      return null;
    }
    if (url.startsWith("data:")) {
      await invoke("save_data_url", { dataUrl: url, filename: filename || "download" });
      return null;
    }
    const r = await invoke("api", { method: "GET", path: url, body: null });
    if (r && r.ok && r.data && typeof r.data.data_b64 === "string") {
      await invoke("save_data_b64", { dataB64: r.data.data_b64, filename: filename || r.data.filename || "download" });
      return null;
    }
    throw new ApiError("download failed: " + url, 0, null);
  }

  /* In the Tauri webview, clicking <a href="/api/..." download> would try to
   * navigate to a non-existent URL — intercept and route through the file
   * save dialog instead (the browser harness keeps native navigation). */
  if (TAURI && typeof document !== "undefined") {
    document.addEventListener("click", (e) => {
      const a = e.target && e.target.closest ? e.target.closest("a[download]") : null;
      if (!a) return;
      const href = a.getAttribute("href") || "";
      if (!href || href.startsWith("#")) return;
      e.preventDefault();
      twDownload(href, a.getAttribute("download") || "").catch((err) => alert("Download failed: " + err.message));
    }, true);
  }

  window.TW = { tauri: TAURI, call: twCall, upload: twUpload, stream: twStream, download: twDownload, ApiError };
})();
