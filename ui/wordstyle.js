// Word styles → CSS (pure, no DOM). A template's style summary (GET
// /api/templates/{id}/styles: fonts, sizes, spacing, alignment, colours, page)
// becomes CSS for the gallery thumbnails, the style-preview sample page and
// the live preview's "Word styles" mode. Sizes stay in pt and mm, so 100 %
// zoom is the printed size. tests/js/wordstyle.test.js covers it.
"use strict";
(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.WordStyle = api;
})(typeof self !== "undefined" ? self : this, function () {
  // Which preview elements each Word style paints (the preview renders tex2word's IR).
  const SELECTORS = {
    Normal: ["p", "li", "td", "th", ".theorem", ".algorithm"],
    Title: [".doc-title"],
    Subtitle: [".doc-authors"],
    Abstract: [".abstract", ".abstract p"],
    Heading1: ["h1:not(.doc-title)"],
    Heading2: ["h2"],
    Heading3: ["h3"],
    Heading4: ["h4"],
    Heading5: ["h5", "h6"],
    Caption: ["figcaption", "caption"],
    Quote: ["blockquote", "blockquote p"],
    SourceCode: ["pre", "pre code"],
    Bibliography: ["ol.bibliography li"],
    Hyperlink: ["a[href^='http']"],
  };
  const SERIF = /times|cambria|georgia|garamond|palatino|book antiqua|minion|baskerville|song|sun|ming|mincho|kai|fang|宋|仿|楷|明/i;
  const MONO = /consolas|courier|mono|menlo|code/i;

  const q = (name) => `"${String(name).replace(/["\\]/g, "")}"`;

  function fontStack(font, eastAsia, mono) {
    const names = [font, eastAsia].filter(Boolean);
    const generic = mono || MONO.test(font || "") ? "monospace" : SERIF.test(names.join(" ")) ? "serif" : "sans-serif";
    // common stand-ins so the preview looks right without the Office fonts
    const alt = { "times new roman": ["Tinos", "Liberation Serif", "Times"], calibri: ["Carlito", "Liberation Sans"],
      "calibri light": ["Carlito", "Calibri"], cambria: ["Caladea", "Georgia"], arial: ["Arimo", "Liberation Sans", "Helvetica"],
      consolas: ["Cousine", "Liberation Mono", "Menlo"], simsun: ["宋体", "Songti SC", "Noto Serif CJK SC", "serif"],
      simhei: ["黑体", "Heiti SC", "Noto Sans CJK SC"], kaiti: ["楷体", "Kaiti SC", "STKaiti"] };
    const extra = [];
    for (const n of names) for (const a of alt[String(n).toLowerCase()] || []) extra.push(a);
    return [...names, ...extra].filter((v, i, a) => a.indexOf(v) === i).map(q).join(", ") + ", " + generic;
  }

  const hex = (c) => (/^[0-9A-Fa-f]{6}$/.test(c || "") ? `#${c}` : null);

  // One style → CSS declarations.
  function decls(s, opts = {}) {
    if (!s) return "";
    const d = [];
    if (s.font || s.east_asia) d.push(`font-family: ${fontStack(s.font, s.east_asia, opts.mono)}`);
    if (s.size) d.push(`font-size: ${s.size}pt`);
    if (s.bold !== undefined) d.push(`font-weight: ${s.bold ? 700 : 400}`);
    if (s.italic !== undefined) d.push(`font-style: ${s.italic ? "italic" : "normal"}`);
    if (s.small_caps) d.push("font-variant: small-caps");
    if (s.caps) d.push("text-transform: uppercase");
    if (s.underline) d.push("text-decoration: underline");
    if (opts.character) { const c = hex(s.color); if (c) d.push(`color: ${c}`); return d.join("; "); }
    d.push(`color: ${hex(s.color) || "#000"}`);
    if (s.align) d.push(`text-align: ${s.align === "both" ? "justify" : s.align}`);
    if (s.before !== undefined) d.push(`margin-top: ${s.before}pt`);
    if (s.after !== undefined) d.push(`margin-bottom: ${s.after}pt`);
    // Word's "single" is about 1.15× the font size for most fonts
    if (s.line_pt) d.push(`line-height: ${s.line_pt}pt`);
    else if (s.line) d.push(`line-height: ${+(s.line * 1.15).toFixed(3)}`);
    if (s.hanging) d.push(`text-indent: -${s.hanging}pt`, `padding-left: ${(s.indent_left || 0)}pt`);
    else d.push(`text-indent: ${s.first_line || 0}pt`);
    if (!s.hanging && s.indent_left) d.push(`padding-left: ${s.indent_left}pt`);
    if (s.indent_right) d.push(`padding-right: ${s.indent_right}pt`);
    if (s.shade) d.push(`background: #${s.shade}`);
    return d.join("; ");
  }

  function page(summary) {
    const p = (summary && summary.page) || {};
    const m = p.margins_mm || { top: 25.4, right: 25.4, bottom: 25.4, left: 25.4 };
    const width = p.width_mm || 210, height = p.height_mm || 297;
    return { width, height, margins: m, textWidth: Math.max(40, Math.round((width - m.left - m.right) * 10) / 10), size: p.size || "" };
  }

  // CSS for every style under `scope` (a selector). opts.page: lay the scope out
  // as a sheet of paper (fixed width, margins as padding).
  function css(summary, scope, opts = {}) {
    const st = (summary && summary.styles) || {};
    const out = [];
    const pg = page(summary);
    const normal = st.Normal || {};
    const base = [normal.font || normal.east_asia ? `font-family: ${fontStack(normal.font, normal.east_asia)}` : "",
      normal.size ? `font-size: ${normal.size}pt` : ""].filter(Boolean).join("; ");
    // only the font on the sheet itself: paragraph properties (indents) would inherit into every block
    out.push(`${scope} { ${base}${base ? "; " : ""}background: #fff; color: #000; text-indent: 0; ` +
      (opts.page ? `width: ${pg.width}mm; min-height: ${pg.height}mm; box-sizing: border-box; ` +
        `padding: ${pg.margins.top}mm ${pg.margins.right}mm ${pg.margins.bottom}mm ${pg.margins.left}mm; ` : "") + "}");
    for (const [id, sels] of Object.entries(SELECTORS)) {
      const s = st[id];
      if (!s) continue;
      const list = sels.map((x) => `${scope} ${x}`).join(", ");
      out.push(`${list} { ${decls(s, { mono: id === "SourceCode", character: id === "Hyperlink" })} }`);
    }
    // the preview's own chrome, neutralised: Word has no boxes around these
    out.push(`${scope} .abstract { border: none; border-radius: 0; background: none; max-width: none; padding-top: 0; padding-bottom: 0; }`);
    out.push(`${scope} .abstract > b { font-weight: 700; }`);
    out.push(`${scope} pre { border: none; border-radius: 0; white-space: pre-wrap; margin-left: 0; margin-right: 0; }`);
    out.push(`${scope} figcaption b { font-weight: inherit; }`);
    out.push(`${scope} .cite, ${scope} .ref { color: inherit; }`);
    out.push(`${scope} th, ${scope} td { text-indent: 0; text-align: left; margin: 0; border-color: #000; background: none; color: #000; }`);
    out.push(`${scope} li { text-indent: 0; margin-top: 0; margin-bottom: 0; }`);
    out.push(`${scope} ul, ${scope} ol { color: #000; font-size: inherit; }`);
    out.push(`${scope} h1, ${scope} h2, ${scope} h3, ${scope} h4, ${scope} h5, ${scope} h6, ${scope} .doc-title { letter-spacing: normal; }`);
    return out.join("\n");
  }

  // Header / footer lines with {PAGE} filled in.
  function headerFooter(summary, pageNo) {
    const out = { header: [], footer: [] };
    for (const h of (summary && summary.headers) || []) {
      if (h.type && h.type !== "default") continue;
      (out[h.kind] || []).push({ text: h.text.replace(/\{PAGE\}/g, String(pageNo || 1)), align: h.align === "both" ? "left" : h.align || "left" });
    }
    return out;
  }

  // "Times New Roman 12 pt · bold · centred · double · 0 / 12 pt"
  function describe(s) {
    if (!s) return "";
    const bits = [];
    const font = [s.font, s.east_asia && s.east_asia !== s.font ? s.east_asia : null].filter(Boolean).join(" / ");
    bits.push(`${font || "default font"}${s.size ? ` ${s.size} pt` : ""}`);
    const look = [s.bold && "bold", s.italic && "italic", s.small_caps && "small caps", s.caps && "all caps", s.underline && "underlined"].filter(Boolean);
    if (look.length) bits.push(look.join(", "));
    if (s.color && s.color !== "000000") bits.push(`#${s.color}`);
    if (s.align && s.align !== "left") bits.push({ center: "centred", right: "right-aligned", justify: "justified", both: "justified" }[s.align] || s.align);
    if (s.line_pt) bits.push(`exactly ${s.line_pt} pt`);
    else if (s.line && Math.abs(s.line - 1) > 0.01) bits.push(Math.abs(s.line - 2) < 0.01 ? "double" : Math.abs(s.line - 1.5) < 0.01 ? "1.5 lines" : `${+s.line.toFixed(2)} lines`);
    if (s.before || s.after) bits.push(`${s.before || 0} / ${s.after || 0} pt`);
    if (s.first_line) bits.push(`indent ${+(s.first_line / 28.35).toFixed(2)} cm`);
    if (s.indent_left) bits.push(`left ${+(s.indent_left / 28.35).toFixed(2)} cm`);
    return bits.join(" · ");
  }

  const SAMPLE = {
    en: { title: "A Sample Title in the Template’s Style", authors: "Ada Lovelace · Charles Babbage",
      abstract: "This page shows each style the converted document uses.", h1: "1  Introduction",
      p1: "Body text is set in the Normal style. Paragraph spacing, indents and line spacing come from it.",
      h2: "1.1  Method", p2: "A second paragraph shows the spacing between paragraphs and the first-line indent.",
      quote: "A displayed quotation uses the Quote style.", caption: "Figure 1. Captions use the Caption style.",
      h3: "1.1.1  Details", code: "def hello():  # code", refs: "References",
      bib: "[1] A. Author, “A paper,” Journal, vol. 1, pp. 1–10, 2024." },
    zh: { title: "模板样式示例标题", authors: "张三 · 李四", abstract: "本页展示转换后文档使用的各种样式。", h1: "1  引言",
      p1: "正文使用“正文”样式。段落间距、缩进和行距都来自这里。", h2: "1.1  方法",
      p2: "第二段用来显示段落之间的间距和首行缩进。Body text mixes 中文 and English.",
      quote: "独立引文使用“引用”样式。", caption: "图 1  图题使用“题注”样式。", h3: "1.1.1  细节",
      code: "def hello():  # 代码", refs: "参考文献", bib: "[1] 作者. 论文题目[J]. 期刊, 2024, 1(1): 1–10." },
  };

  // The sample page's body (escaped constants only).
  function sampleHtml(lang) {
    const t = SAMPLE[lang === "zh" ? "zh" : "en"];
    return `<h1 class="doc-title">${t.title}</h1><p class="doc-authors">${t.authors}</p>` +
      `<div class="abstract"><b>${lang === "zh" ? "摘要" : "Abstract."}</b> ${t.abstract}</div>` +
      `<h1>${t.h1}</h1><p>${t.p1}</p><h2>${t.h2}</h2><p>${t.p2}</p><blockquote>${t.quote}</blockquote>` +
      `<figure><div class="ws-fig"></div><figcaption>${t.caption}</figcaption></figure><h3>${t.h3}</h3>` +
      `<pre><code>${t.code}</code></pre><h1>${t.refs}</h1><ol class="bibliography"><li>${t.bib}</li></ol>`;
  }

  return { SELECTORS, fontStack, decls, page, css, headerFooter, describe, sampleHtml };
});
