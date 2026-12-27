// node --test tests/js/*.test.js
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const S = require("../../ui/symbols.js");
const T = require("../../ui/complete.js");

const SVG = fs.readFileSync(path.join(__dirname, "../../ui/symbols.svg"), "utf8");

test("symbol table is well formed", () => {
  assert.ok(S.LIST.length >= 450);
  const seen = new Set();
  for (const s of S.LIST) {
    assert.ok(s.cmd && s.glyph && s.group, JSON.stringify(s));
    assert.ok("mtb".includes(s.where), s.cmd);
    assert.ok(!seen.has(s.cmd), "duplicate " + s.cmd);
    seen.add(s.cmd);
    assert.ok(S.GROUPS.includes(s.group));
  }
});

test("the office-style groups cover the catalogue", () => {
  // the palette's tabs are these groups — one entry at least per group
  for (const g of S.GROUPS) assert.ok(S.LIST.some((s) => s.group === g), g);
  for (const g of ["Basic math", "Letter-like", "Negated", "Functions", "Geometry",
                   "Structures", "Spacing", "Sets & logic", "Scripts & fonts"])
    assert.ok(S.GROUPS.includes(g), g);
  // structures insert whole blocks, not single commands
  const pm = S.BY_CMD.get("begin{pmatrix}");
  assert.ok(pm && pm.snippet.includes("\\end{pmatrix}"));
  const frac = S.BY_CMD.get("frac");
  assert.ok(frac && frac.snippet === "{${1:a}}{${2:b}}");
  // negated relations are their own tab
  assert.ok(S.BY_CMD.get("nsubseteq").group === "Negated");
});

test("the matrix menu: delimiters, sizes and variants", () => {
  // every delimiter flavour of the office matrix menu exists as its own env
  for (const env of ["matrix", "pmatrix", "bmatrix", "Bmatrix", "vmatrix", "Vmatrix",
                    "smallmatrix", "cases", "dcases", "rcases", "aligned", "array"])
    assert.ok(S.BY_CMD.get("begin{" + env + "}"), env);
  // each closes itself in the snippet
  const bm = S.BY_CMD.get("begin{Bmatrix}");
  assert.ok(bm.snippet.includes("\\end{Bmatrix}"));
  // bigger / shaped matrices ride on array with the delimiter spelled out
  const aug = S.BY_CMD.get("left[\\begin{array}{cc|c}");
  assert.ok(aug && aug.snippet.includes("\\end{array}\\right]"));
  const m3 = S.BY_CMD.get("left(\\begin{array}{ccc}");
  assert.ok(m3 && m3.snippet.includes("${9:i}"));
  // single-sided bracket ends with the invisible \right.
  const leftOnly = S.BY_CMD.get("left[\\begin{array}{cc}");
  assert.ok(leftOnly && leftOnly.snippet.endsWith("\\right."));
});

test("every symbol has a sprite in symbols.svg (regenerate with scripts/build_symbols.py)", () => {
  const ids = new Set([...SVG.matchAll(/<symbol id="([^"]+)"/g)].map((m) => m[1]));
  const missing = S.LIST.map((s) => S.symbolId(s.cmd)).filter((id) => !ids.has(id));
  assert.deepEqual(missing, []);
  assert.match(SVG, /SIL Open Font License/);  // font attribution stays with the outlines
});

test("symbolId is unique and URL-fragment safe", () => {
  const ids = S.LIST.map((s) => S.symbolId(s.cmd));
  assert.equal(new Set(ids).size, ids.length);
  for (const id of ids) assert.match(id, /^s-[A-Za-z0-9_]+$/);
  assert.equal(S.symbolId("mathbb{R}"), "s-mathbb_7bR_7d");
});

test("symbols join the completion catalog with their sprite", () => {
  const ix = T.buildIndex({});
  const r = T.complete("$\\impl", 6, ix, {});
  const it = r.items.find((i) => i.label === "\\implies");
  assert.ok(it, "\\implies offered");
  assert.equal(it.sym, "s-implies");
  // math-only symbols rank low in text, text symbols are offered in text
  assert.ok(T.complete("Section \\textreg", 16, ix, {}).items.some((i) => i.label === "\\textregistered"));
  // symbols with arguments keep their snippet
  const sum = T.complete("$\\sum", 5, ix, {}).items.find((i) => i.label === "\\sum");
  assert.equal(sum.insert, "\\sum_{${1:i=1}}^{${2:n}}");
});
