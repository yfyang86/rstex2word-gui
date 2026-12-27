"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const WS = require("../../ui/wordstyle.js");

const APA = {
  page: { width_mm: 215.9, height_mm: 279.4, size: "Letter", margins_mm: { top: 25.4, right: 25.4, bottom: 25.4, left: 25.4 } },
  styles: {
    Normal: { font: "Times New Roman", size: 12, line: 2, after: 0, first_line: 36 },
    Heading1: { font: "Times New Roman", size: 12, bold: true, align: "center", before: 0, after: 0, line: 2, first_line: 0 },
    SourceCode: { font: "Consolas", size: 11, line: 1, shade: "F5F5F5" },
    Bibliography: { hanging: 18, indent_left: 18 },
    Hyperlink: { color: "0563C1", underline: true },
    Heading2: { size: 13, small_caps: true, line_pt: 14 },
  },
  headers: [{ kind: "header", type: "default", text: "{PAGE}", align: "right" }, { kind: "footer", type: "first", text: "x", align: "left" }],
};

test("font stacks: the font, stand-ins, a generic family", () => {
  assert.equal(WS.fontStack("Times New Roman"), '"Times New Roman", "Tinos", "Liberation Serif", "Times", serif');
  assert.equal(WS.fontStack("Calibri", "Yu Mincho"), '"Calibri", "Yu Mincho", "Carlito", "Liberation Sans", serif');
  assert.equal(WS.fontStack("Arial"), '"Arial", "Arimo", "Liberation Sans", "Helvetica", sans-serif');
  assert.match(WS.fontStack("Consolas"), /monospace$/);
  assert.match(WS.fontStack("Times New Roman", "SimSun"), /"宋体".*serif$/);
});

test("declarations: sizes in pt, Word line spacing, indents, hanging, shading", () => {
  const n = WS.decls(APA.styles.Normal);
  assert.match(n, /font-size: 12pt/);
  assert.match(n, /line-height: 2\.3\b/);              // double × 1.15
  assert.match(n, /text-indent: 36pt/);
  assert.match(n, /margin-bottom: 0pt/);
  assert.match(WS.decls(APA.styles.Heading1), /font-weight: 700.*text-align: center/);
  assert.match(WS.decls(APA.styles.Heading2), /font-variant: small-caps.*line-height: 14pt/);
  assert.match(WS.decls(APA.styles.Bibliography), /text-indent: -18pt; padding-left: 18pt/);
  assert.match(WS.decls(APA.styles.SourceCode, { mono: true }), /background: #F5F5F5/);
  assert.equal(WS.decls(APA.styles.Hyperlink, { character: true }), "text-decoration: underline; color: #0563C1");
});

test("css: scoped rules, page sheet, chrome neutralised", () => {
  const out = WS.css(APA, ".x", { page: true });
  assert.match(out, /^\.x \{ font-family: "Times New Roman".*font-size: 12pt; background: #fff; color: #000; text-indent: 0; width: 215\.9mm; .*padding: 25\.4mm 25\.4mm 25\.4mm 25\.4mm;/);
  assert.match(out, /\.x h1:not\(\.doc-title\) \{ [^}]*text-align: center/);
  assert.match(out, /\.x ol\.bibliography li \{/);
  assert.match(out, /\.x a\[href\^='http'\] \{ text-decoration: underline; color: #0563C1 \}/);
  assert.ok(!/\.x \.doc-title \{ font/.test(out), "no Title style → no Title rule");
  assert.ok(!/width: 215/.test(WS.css(APA, ".y")), "no page box unless asked");
});

test("page, header/footer, describe, sample", () => {
  assert.deepEqual(WS.page(APA), { width: 215.9, height: 279.4, margins: APA.page.margins_mm, textWidth: 165.1, size: "Letter" });
  assert.deepEqual(WS.headerFooter(APA, 3), { header: [{ text: "3", align: "right" }], footer: [] });
  assert.equal(WS.describe(APA.styles.Normal), "Times New Roman 12 pt · double · indent 1.27 cm");
  assert.equal(WS.describe(APA.styles.Heading1), "Times New Roman 12 pt · bold · centred · double");
  assert.match(WS.sampleHtml("zh"), /模板样式示例标题/);
  assert.match(WS.sampleHtml("en"), /<ol class="bibliography">/);
});
