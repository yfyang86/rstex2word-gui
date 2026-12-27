// node --test tests/js/*.test.js
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const I18N = require("../../ui/i18n.js");

test("the zh dictionary is well formed", () => {
  assert.ok(Object.keys(I18N.ZH).length >= 200);
  for (const [en, zh] of Object.entries(I18N.ZH)) {
    assert.ok(typeof en === "string" && en.trim().length > 0, JSON.stringify(en));
    assert.ok(typeof zh === "string" && zh.trim().length > 0, en);
    assert.notEqual(en, zh, "no-op entry: " + en);
  }
});

test("switching back is unambiguous (zh → en is injective)", () => {
  const seen = new Map();
  for (const [en, zh] of Object.entries(I18N.ZH)) {
    assert.ok(!seen.has(zh), `two keys map to "${zh}": ${seen.get(zh)} and ${en}`);
    seen.set(zh, en);
  }
  for (const [en, zh] of Object.entries(I18N.ZH)) assert.equal(I18N.EN.get(zh), en);
});

test("no translation can be re-translated (values are not keys)", () => {
  const keys = new Set(Object.keys(I18N.ZH));
  for (const zh of Object.values(I18N.ZH))
    assert.ok(!keys.has(zh), `"${zh}" is both a value and a key`);
});

test("palette groups and common chrome are covered", () => {
  for (const g of ["Basic math", "Greek", "Letter-like", "Operators", "Big operators", "Relations",
                   "Negated", "Arrows", "Sets & logic", "Functions", "Geometry", "Scripts & fonts",
                   "Delimiters", "Accents", "Structures", "Spacing", "Text"])
    assert.ok(I18N.ZH[g], g);
  for (const s of ["Save", "Cancel", "Close", "Send", "New project", "Convert project",
                   "Word template", "References", "Outline", "Files", "Preview", "Assistant"])
    assert.ok(I18N.ZH[s], s);
});

test("t() translates known strings and passes unknown ones through (en mode: zh→en)", () => {
  assert.equal(I18N.t("保存"), "Save");
  assert.equal(I18N.t("保存文件"), "Save the file");
  assert.equal(I18N.t(" 保存 "), " Save ");  // surrounding whitespace survives
  assert.equal(I18N.t("Something untranslated"), "Something untranslated");
  assert.equal(I18N.t(""), "");
});
