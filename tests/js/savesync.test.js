// savesync.js — path encoding, base64 decoding, rebasing in-flight typing
const test = require("node:test");
const assert = require("node:assert");
const { encodePath, decodeBase64Utf8, span, rebase } = require("../../ui/savesync.js");

test("encodePath keeps folders and escapes URL metacharacters", () => {
  assert.equal(encodePath("sections/notes#2 50%?.tex"), "sections/notes%232%2050%25%3F.tex");
});

test("decodeBase64Utf8 returns UTF-8 text, not Latin-1", () => {
  const text = "\uFEFFlibrary é — ü 漢";
  assert.equal(decodeBase64Utf8(Buffer.from(text, "utf8").toString("base64")), text);
});

test("span finds the replaced region", () => {
  assert.deepEqual(span("abcdef", "abXYef"), { from: 2, to: 4, text: "XY" });
  assert.deepEqual(span("aaa", "aaaa"), { from: 3, to: 3, text: "a" });
});

test("rebase: nothing typed adopts the merge", () => {
  assert.equal(rebase("a b", "a b", "A b"), "A b");
});

test("rebase keeps typing on either side of the merged change", () => {
  const sent = "one\ntwo\nthree\n";
  assert.equal(rebase(sent, "one\ntwo\nthree\nfour\n", "ONE!\ntwo\nthree\n"), "ONE!\ntwo\nthree\nfour\n");
  assert.equal(rebase(sent, "0 one\ntwo\nthree\n", "one\ntwo\nthree\nlib\n"), "0 one\ntwo\nthree\nlib\n");
});

test("rebase gives up when the typing overlaps the merge", () => {
  assert.equal(rebase("one two", "one TWO", "one 2"), null);
  assert.equal(rebase("ab", "aXb", "aYb"), null);
});
