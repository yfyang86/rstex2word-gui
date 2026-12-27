// Pure helpers for reading and writing project files (no DOM), used by app.js
// and covered by tests/js/savesync.test.js.
"use strict";
(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.SaveSync = api;
})(typeof self !== "undefined" ? self : this, function () {
  // A project path as URL segments: "#", "?" and "%" are legal in file names.
  function encodePath(path) {
    return String(path).split("/").map(encodeURIComponent).join("/");
  }

  // The desktop IPC returns file bytes as base64; atob alone yields Latin-1.
  function decodeBase64Utf8(b64) {
    const bin = atob(String(b64).replace(/\s/g, ""));
    const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
    return new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes);
  }

  // The one region that turns `a` into `b`: a[from, to) becomes `text`.
  function span(a, b) {
    let p = 0;
    while (p < a.length && p < b.length && a[p] === b[p]) p++;
    let s = 0;
    while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
    return { from: p, to: a.length - s, text: b.slice(p, b.length - s) };
  }

  // `merged` is the server's merge of `sent`; `current` is `sent` plus what was
  // typed while the request was in flight. Re-apply that typing onto `merged`,
  // or return null when it touches what the merge changed.
  function rebase(sent, current, merged) {
    if (current === sent) return merged;
    if (merged === sent) return current;
    const typed = span(sent, current), lib = span(sent, merged);
    let shift;
    if (typed.to < lib.from) shift = 0;
    else if (typed.from > lib.to) shift = merged.length - sent.length;
    else return null;
    return merged.slice(0, typed.from + shift) + typed.text + merged.slice(typed.to + shift);
  }

  return { encodePath, decodeBase64Utf8, span, rebase };
});
