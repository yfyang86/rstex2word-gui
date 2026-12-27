//! Render the tex2word IR into a browser preview — a port of `app/preview.py`.
//!
//! tex2word stays the source of truth: we walk the same IR the engine compiles
//! to OOXML, only supplying the display numbers Word would compute via fields.
//! Math is LaTeX in the IR; a browser needs presentation MathML, so we render
//! it with `latex2mathml` (falling back to an escaped span, like upstream).

use std::collections::HashMap;
use std::sync::Mutex;

use tex2word_ir as ir;
use tex2word_ir::*;

use crate::sourcemap::strip_markers;

pub type SrcFn<'a> = &'a dyn Fn(u32, u32) -> Option<String>;
pub type AssetUrlFn<'a> = &'a dyn Fn(&str) -> String;
/// Renders a figure the browser can't show directly (TikZ / PDF / EPS) or
/// `None` for a placeholder.
pub type FigHtmlFn<'a> = &'a dyn Fn(&Figure) -> Option<String>;

const IMG_EXT: [&str; 7] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp"];

/// HTML-escape like Python's `html.escape` (quote=True).
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// MathML cache (`functools.lru_cache(8192)` upstream). Keyed by (latex, block).
fn math_cache() -> &'static Mutex<HashMap<(String, bool), String>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<(String, bool), String>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Plain-TeX/amsmath aliases `latex2mathml` (the quick-preview renderer only —
/// the converter itself knows all of these) doesn't list, mapped to the
/// canonical names it does. `\le` etc. are real undefined-command errors
/// otherwise: the crate renders unknown commands as `[PARSE ERROR: …]`.
const MATH_ALIASES: &[(&str, &str)] = &[
    ("le", "\\leq"),
    ("ge", "\\geq"),
    ("owns", "\\ni"),
    ("dots", "\\ldots"),
    ("lbrack", "["),
    ("rbrack", "]"),
    ("lbrace", "\\{"),
    ("rbrace", "\\}"),
    ("Vert", "\\|"),
    ("lVert", "\\|"),
    ("rVert", "\\|"),
    ("lvert", "|"),
    ("rvert", "|"),
    ("backslash", "\\setminus"),
];

/// Rewrite `MATH_ALIASES` before preview rendering. Command names are maximal
/// letter runs, so rewriting `\le` can never touch the `le` inside `\left`.
fn expand_math_aliases(latex: &str) -> String {
    if !latex.contains('\\') {
        return latex.to_string();
    }
    let mut out = String::with_capacity(latex.len());
    let mut chars = latex.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut name = String::new();
        while let Some(&n) = chars.peek() {
            if n.is_alphabetic() {
                name.push(n);
                chars.next();
            } else {
                break;
            }
        }
        if name.is_empty() {
            out.push('\\');
            continue;
        }
        match MATH_ALIASES.iter().find(|(from, _)| *from == name) {
            Some((_, to)) => out.push_str(to),
            None => {
                out.push('\\');
                out.push_str(&name);
            }
        }
    }
    out
}

pub fn math_html(latex: &str, block: bool) -> String {
    let key = (latex.to_string(), block);
    if let Some(hit) = math_cache().lock().unwrap().get(&key) {
        return hit.clone();
    }
    let expanded = expand_math_aliases(latex);
    let out = match latex2mathml::latex_to_mathml(&expanded, latex2mathml::DisplayStyle::Inline) {
        Ok(mut mml) => {
            if block {
                if let Some(pos) = mml.find("display=\"inline\"") {
                    mml.replace_range(pos..pos + 16, "display=\"block\"");
                }
            }
            mml
        }
        Err(_) => {
            let cls = if block {
                "math-fallback block"
            } else {
                "math-fallback"
            };
            format!("<span class=\"{cls}\">{}</span>", escape(latex))
        }
    };
    let mut cache = math_cache().lock().unwrap();
    if cache.len() < 8192 {
        cache.insert(key, out.clone());
    }
    out
}

fn sanitize_anchor(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn anchor(label: Option<&str>, labels: &Dict<LabelInfo>, fallback: &str) -> String {
    if let Some(label) = label {
        if let Some(info) = labels.get(label) {
            if !info.bookmark.is_empty() {
                return sanitize_anchor(&info.bookmark);
            }
        }
    }
    fallback.to_string()
}

/// Assigns display numbers the way tex2word would for Word's counters.
#[derive(Default)]
struct Numberer {
    by_section: bool,
    sec: [i64; 7],
    counters: HashMap<&'static str, i64>,
    cur_section: i64,
}

impl Numberer {
    fn new(by_section: bool) -> Self {
        Numberer {
            by_section,
            ..Default::default()
        }
    }

    fn heading(&mut self, level: i64, numbered: bool) -> String {
        if !numbered {
            return String::new();
        }
        let level = level.clamp(1, 6) as usize;
        self.sec[level - 1] += 1;
        for s in self.sec.iter_mut().skip(level) {
            *s = 0;
        }
        if level == 1 {
            self.cur_section = self.sec[0];
            if self.by_section {
                self.counters.clear();
            }
        }
        self.sec[..level]
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(".")
    }

    fn item(&mut self, kind: &'static str) -> String {
        let n = self.counters.entry(kind).or_insert(0);
        *n += 1;
        let n = *n;
        if self.by_section && self.cur_section > 0 {
            format!("{}.{n}", self.cur_section)
        } else {
            n.to_string()
        }
    }
}

/// Pass 1 — record number-by-label so forward `\ref`s resolve.
fn assign_numbers(blocks: &[Block], num: &mut Numberer, out: &mut HashMap<String, String>) {
    for b in blocks {
        match b {
            Block::Heading(h) => {
                let n = num.heading(h.level, h.numbered);
                if let Some(label) = &h.label {
                    out.insert(label.clone(), n);
                }
            }
            Block::MathBlock(m) if m.numbered => {
                let n = num.item("equation");
                if let Some(label) = &m.label {
                    out.insert(label.clone(), n);
                }
            }
            Block::Figure(f) => {
                let n = num.item("figure");
                if let Some(label) = &f.label {
                    out.insert(label.clone(), n);
                }
            }
            Block::Table(t) => {
                let n = num.item("table");
                if let Some(label) = &t.label {
                    out.insert(label.clone(), n);
                }
            }
            Block::ItemList(l) => {
                for it in &l.items {
                    assign_numbers(&it.blocks, num, out);
                }
            }
            Block::Quote(q) => assign_numbers(&q.blocks, num, out),
            Block::Theorem(t) => assign_numbers(&t.blocks, num, out),
            _ => {}
        }
    }
}

struct Renderer<'a> {
    labels: &'a Dict<LabelInfo>,
    numbers: &'a HashMap<String, String>,
    asset_url: Option<AssetUrlFn<'a>>,
    fig_html: Option<FigHtmlFn<'a>>,
    src: Option<SrcFn<'a>>,
    num: Numberer,
    outline: Vec<serde_json::Value>,
    words: i64,
    headings: i64,
    equations: i64,
    figures: i64,
    tables: i64,
    auto: i64,
}

impl<'a> Renderer<'a> {
    fn new(
        labels: &'a Dict<LabelInfo>,
        numbers: &'a HashMap<String, String>,
        by_section: bool,
        asset_url: Option<AssetUrlFn<'a>>,
        fig_html: Option<FigHtmlFn<'a>>,
        src: Option<SrcFn<'a>>,
    ) -> Self {
        Renderer {
            labels,
            numbers,
            asset_url,
            fig_html,
            src,
            num: Numberer::new(by_section),
            outline: Vec::new(),
            words: 0,
            headings: 0,
            equations: 0,
            figures: 0,
            tables: 0,
            auto: 0,
        }
    }

    fn auto_anchor(&mut self) -> String {
        self.auto += 1;
        format!("n{}", self.auto)
    }

    // -- inline ---------------------------------------------------------------

    fn inlines(&mut self, nodes: &[Inline]) -> String {
        nodes.iter().map(|n| self.inline(n)).collect()
    }

    fn inline(&mut self, n: &Inline) -> String {
        match n {
            Inline::Text(t) => {
                if !t.value.contains('\u{e000}') {
                    self.words += t.value.split_whitespace().count() as i64;
                    return escape(&t.value);
                }
                self.marked_text(&t.value)
            }
            Inline::Math(m) => math_html(&strip_markers(&m.latex), false),
            Inline::Emphasis(e) => {
                let kind = e.kind.to_lowercase();
                let tag = if kind.contains("bold") {
                    "strong"
                } else {
                    "em"
                };
                let inner = self.inlines(&e.inlines);
                format!("<{tag}>{inner}</{tag}>")
            }
            Inline::Link(l) => {
                let inner = self.inlines(&l.inlines);
                format!(
                    "<a href=\"{}\" rel=\"noopener\">{inner}</a>",
                    escape(&l.url)
                )
            }
            Inline::LineBreak(_) => "<br>".to_string(),
            Inline::Colored(c) => {
                let inner = self.inlines(&c.inlines);
                format!("<span>{inner}</span>")
            }
            Inline::FontSize(f) => {
                let inner = self.inlines(&f.inlines);
                format!("<span>{inner}</span>")
            }
            Inline::Cite(c) => {
                let text = c
                    .rendered
                    .clone()
                    .unwrap_or_else(|| format!("[{}]", c.keys.join(", ")));
                format!("<span class=\"cite\">{}</span>", escape(&text))
            }
            Inline::Ref(r) => self.render_ref(r),
            Inline::Footnote(f) => {
                let inner = self.inlines(&f.inlines);
                format!("<sup class=\"fn\">{inner}</sup>")
            }
            Inline::Endnote(e) => {
                let inner = self.inlines(&e.inlines);
                format!("<sup class=\"fn\">{inner}</sup>")
            }
            Inline::RawInline(r) => format!("<code class=\"raw\">{}</code>", escape(&r.latex)),
            Inline::Image(_) => String::new(),
            Inline::Comment(_) => String::new(),
            Inline::IndexEntry(_) => String::new(),
        }
    }

    fn marked_text(&mut self, value: &str) -> String {
        let mut out = String::new();
        let mut last = 0usize;
        for (start, end, serial, k) in crate::sourcemap::find_markers(value) {
            out.push_str(&escape(&strip_markers(&value[last..start])));
            let loc = self.src.and_then(|src| src(serial, k));
            if let Some(loc) = loc {
                out.push_str(&format!("<span class=\"sl\" data-src=\"{loc}\"></span>"));
            }
            last = end;
        }
        out.push_str(&escape(&strip_markers(&value[last..])));
        self.words += strip_markers(value).split_whitespace().count() as i64;
        out
    }

    fn render_ref(&mut self, n: &Ref) -> String {
        let number = self.numbers.get(&n.key).cloned();
        let info = self.labels.get(&n.key);
        let anch = anchor(Some(&n.key), self.labels, "");
        let label = number
            .or_else(|| info.and_then(|i| i.name.clone()))
            .unwrap_or_else(|| n.key.clone());
        let href = if anch.is_empty() {
            String::new()
        } else {
            format!(" href=\"#{anch}\"")
        };
        format!(
            "<a class=\"ref\"{href}>{}</a>",
            escape(&strip_markers(&label))
        )
    }

    fn text_only(&mut self, nodes: &[Inline]) -> String {
        let mut parts: Vec<String> = Vec::new();
        for n in nodes {
            match n {
                Inline::Text(t) => parts.push(t.value.clone()),
                Inline::Math(m) => parts.push(m.latex.clone()),
                Inline::Emphasis(e) => parts.push(self.text_only(&e.inlines)),
                Inline::Link(l) => parts.push(self.text_only(&l.inlines)),
                Inline::Colored(c) => parts.push(self.text_only(&c.inlines)),
                Inline::FontSize(f) => parts.push(self.text_only(&f.inlines)),
                Inline::Footnote(f) => parts.push(self.text_only(&f.inlines)),
                Inline::Endnote(e) => parts.push(self.text_only(&e.inlines)),
                _ => {}
            }
        }
        strip_markers(&parts.join("")).trim().to_string()
    }

    // -- blocks ---------------------------------------------------------------

    fn blocks(&mut self, nodes: &[Block]) -> String {
        let mut out = String::new();
        for b in nodes {
            out.push_str(&self.block(b));
        }
        out
    }

    fn block(&mut self, b: &Block) -> String {
        match b {
            Block::Heading(h) => self.heading(h),
            Block::Paragraph(p) => {
                if marker_only(&p.inlines) {
                    // a marker placed before a display block: zero-height anchor
                    format!("<p class=\"srcmark\">{}</p>", self.inlines(&p.inlines))
                } else {
                    let align = p
                        .align
                        .as_ref()
                        .map(|a| format!(" style=\"text-align:{a}\""))
                        .unwrap_or_default();
                    format!("<p{align}>{}</p>", self.inlines(&p.inlines))
                }
            }
            Block::MathBlock(m) => self.math_block(m),
            Block::Figure(f) => self.figure(f),
            Block::Table(t) => self.table(t),
            Block::ItemList(l) => self.list(l),
            Block::CodeBlock(c) => {
                format!(
                    "<pre><code>{}</code></pre>",
                    escape(&strip_markers(&c.text))
                )
            }
            Block::Quote(q) => format!("<blockquote>{}</blockquote>", self.blocks(&q.blocks)),
            Block::Theorem(t) => {
                let kind = escape(&t.kind);
                let title = t
                    .title
                    .as_ref()
                    .map(|ti| format!(" ({})", self.inlines(ti)))
                    .unwrap_or_default();
                let body = self.blocks(&t.blocks);
                format!("<div class=\"theorem\"><b>{kind}{title}.</b> {body}</div>")
            }
            Block::Algorithm(a) => {
                let cap = a
                    .caption
                    .as_ref()
                    .map(|c| self.inlines(c))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Algorithm".to_string());
                let lines: String = a
                    .lines
                    .iter()
                    .map(|l| format!("<div>{}</div>", self.inlines(&l.inlines)))
                    .collect();
                format!("<div class=\"algorithm\"><b>{cap}</b>{lines}</div>")
            }
            Block::Bibliography(b) => self.bibliography(b),
            Block::TableOfContents(_) | Block::Index(_) => String::new(),
            Block::RawPassthrough(_) => String::new(),
        }
    }

    fn heading(&mut self, h: &Heading) -> String {
        let level = h.level.clamp(1, 6);
        self.headings += 1;
        let number = self.num.heading(h.level, h.numbered);
        let prefix = if number.is_empty() {
            String::new()
        } else {
            format!("{number} ")
        };
        let anch = if h.label.is_some() {
            anchor(h.label.as_deref(), self.labels, "")
        } else {
            String::new()
        };
        let anch = if anch.is_empty() {
            self.auto_anchor()
        } else {
            anch
        };
        let text = self.text_only(&h.inlines);
        self.outline.push(serde_json::json!({
            "type": "heading", "level": level, "number": number, "text": text, "anchor": anch
        }));
        let inner = self.inlines(&h.inlines);
        format!(
            "<h{level} id=\"{anch}\">{}</h{level}>",
            escape(&prefix) + &inner
        )
    }

    fn math_block(&mut self, m: &MathBlock) -> String {
        let latex = strip_markers(&m.latex);
        if !m.numbered {
            return format!("<div class=\"matheq\">{}</div>", math_html(&latex, true));
        }
        let number = self.num.item("equation");
        self.equations += 1;
        let anch = if m.label.is_some() {
            anchor(m.label.as_deref(), self.labels, "")
        } else {
            String::new()
        };
        let anch = if anch.is_empty() {
            self.auto_anchor()
        } else {
            anch
        };
        self.outline.push(serde_json::json!({
            "type": "equation", "number": number, "text": format!("Equation ({number})"),
            "anchor": anch, "level": 0
        }));
        format!(
            "<div class=\"matheq\" id=\"{anch}\">{}<span class=\"eqno\">({number})</span></div>",
            math_html(&latex, true)
        )
    }

    fn figure(&mut self, f: &Figure) -> String {
        let number = self.num.item("figure");
        self.figures += 1;
        let anch = if f.label.is_some() {
            anchor(f.label.as_deref(), self.labels, "")
        } else {
            String::new()
        };
        let anch = if anch.is_empty() {
            self.auto_anchor()
        } else {
            anch
        };
        let cap = f
            .caption
            .as_ref()
            .map(|c| self.inlines(c))
            .unwrap_or_default();
        let label = format!("Figure {number}");
        self.outline.push(serde_json::json!({
            "type": "figure", "number": number, "text": label, "anchor": anch, "level": 0
        }));
        let img = self.figure_image(f);
        format!(
            "<figure id=\"{anch}\">{img}<figcaption><b>{label}.</b> {cap}</figcaption></figure>"
        )
    }

    fn figure_image(&mut self, f: &Figure) -> String {
        let path = f.image.as_ref().map(|i| i.path.clone()).unwrap_or_default();
        let lower = path.to_lowercase();
        if !path.is_empty() {
            if let Some(url) = self.asset_url {
                if IMG_EXT.iter().any(|e| lower.ends_with(e)) {
                    let u = url(&path);
                    return format!(
                        "<img class=\"fig-img\" src=\"{}\" alt=\"{}\">",
                        escape(&u),
                        escape(&path)
                    );
                }
            }
        }
        if let Some(fig_html) = self.fig_html {
            if let Some(html) = fig_html(f) {
                return html;
            }
        }
        // informative fallback: what the figure is, why it isn't rendered,
        // and a way to open the original
        let (kind, hint) = if path.is_empty() {
            let src = crate::sourcemap::strip_markers(&f.source);
            if !crate::figures::has_drawing_env(&src) {
                ("Figure", "this figure is hand-built LaTeX (boxes/minipages), not a diagram — its caption is kept; edit the source to see the content".to_string())
            } else if crate::figures::tikz_tools_present() {
                (
                    "TikZ figure",
                    "the compile failed — open the TikZ editor to fix it".to_string(),
                )
            } else {
                (
                    "TikZ figure",
                    "no TeX engine on PATH — install one (e.g. xelatex) to render it".to_string(),
                )
            }
        } else if lower.ends_with(".pdf") {
            (
                "PDF figure",
                if crate::figures::raster_tools_present() {
                    "rasterisation failed — the PDF may be broken".to_string()
                } else {
                    "needs a rasteriser (install poppler: pdftoppm)".to_string()
                },
            )
        } else if lower.ends_with(".eps") || lower.ends_with(".ps") {
            ("EPS figure", "needs Ghostscript (gs) to render".to_string())
        } else {
            ("Figure", "unsupported format".to_string())
        };
        let vector = lower.ends_with(".pdf") || lower.ends_with(".eps") || lower.ends_with(".ps");
        let link = match (vector, self.asset_url, path.is_empty()) {
            (true, Some(url), _) => format!(
                "<a class=\"fig-open\" href=\"{}\" target=\"_blank\" rel=\"noopener\">open {}</a>",
                escape(&url(&path)),
                escape(&path.rsplit('/').next().unwrap_or(&path))
            ),
            (false, _, true) => String::new(),
            _ => String::new(),
        };
        format!(
            "<div class=\"fig-placeholder\" title=\"{hint}\"><span class=\"fig-ph-kind\">{kind}</span><span class=\"fig-ph-hint\">{hint}</span>{link}</div>"
        )
    }

    fn table(&mut self, t: &Table) -> String {
        let number = self.num.item("table");
        self.tables += 1;
        let anch = if t.label.is_some() {
            anchor(t.label.as_deref(), self.labels, "")
        } else {
            String::new()
        };
        let anch = if anch.is_empty() {
            self.auto_anchor()
        } else {
            anch
        };
        let label = format!("Table {number}");
        self.outline.push(serde_json::json!({
            "type": "table", "number": number, "text": label, "anchor": anch, "level": 0
        }));
        // Grid simulation: a cell under a \multirow anchor still appears in
        // its TeX row, but in HTML the rowspan already occupies that slot —
        // emitting it shifts the rest of the row into phantom columns.
        // Walk each row left-to-right, skipping slots covered by earlier
        // rowspans (counted down one row late, like the browser does).
        let mut rows_html = String::new();
        let mut covered: HashMap<usize, i64> = HashMap::new();
        for row in &t.rows {
            for v in covered.values_mut() {
                *v = v.saturating_sub(1);
            }
            covered.retain(|_, v| *v > 0);
            let tag = if row.is_header { "th" } else { "td" };
            let mut cells = String::new();
            let mut col = 0usize;
            for c in &row.cells {
                if covered.get(&col).copied().unwrap_or(0) > 0 {
                    // this is the continuation cell under a \multirow
                    // anchor: its slot is taken, and in LaTeX it is the
                    // covered column's own (usually empty) cell — drop it
                    col += 1;
                    continue;
                }
                let cs = c.colspan.max(1) as usize;
                let rs = c.rowspan.max(1);
                let mut attrs = String::new();
                if c.colspan > 1 {
                    attrs.push_str(&format!(" colspan=\"{}\"", c.colspan));
                }
                if c.rowspan > 1 {
                    attrs.push_str(&format!(" rowspan=\"{}\"", c.rowspan));
                    for k in 0..cs {
                        covered.insert(col + k, rs);
                    }
                }
                let inner = self.blocks(&c.blocks);
                cells.push_str(&format!("<{tag}{attrs}>{inner}</{tag}>"));
                col += cs;
            }
            rows_html.push_str(&format!("<tr>{cells}</tr>"));
        }
        let caption = match &t.caption {
            Some(cap) => format!("<caption><b>{label}.</b> {}</caption>", self.inlines(cap)),
            None => format!("<caption><b>{label}.</b></caption>"),
        };
        format!("<table id=\"{anch}\">{caption}{rows_html}</table>")
    }

    fn list(&mut self, l: &ItemList) -> String {
        let tag = if l.ordered { "ol" } else { "ul" };
        let items: String = l
            .items
            .iter()
            .map(|it| format!("<li>{}</li>", self.blocks(&it.blocks)))
            .collect();
        format!("<{tag}>{items}</{tag}>")
    }

    fn bibliography(&mut self, b: &Bibliography) -> String {
        if b.entries.is_empty() {
            return String::new();
        }
        let items: String = b
            .entries
            .iter()
            .map(|e| {
                let text = tex2word_bib::render::format_reference(e);
                format!("<li>{}</li>", escape(&text))
            })
            .collect();
        format!("<h2 class=\"bib-head\">References</h2><ol class=\"bibliography\">{items}</ol>")
    }
}

fn marker_only(inlines: &[Inline]) -> bool {
    let all_text = inlines.iter().all(|n| matches!(n, Inline::Text(_)));
    if !all_text {
        return false;
    }
    let joined: String = inlines
        .iter()
        .map(|n| match n {
            Inline::Text(t) => t.value.clone(),
            _ => String::new(),
        })
        .collect();
    joined.contains('\u{e000}') && strip_markers(&joined).trim().is_empty()
}

/// One top-level block's HTML as a single keyed element (port of `_segment`).
pub fn segment(html: &str) -> String {
    let stripped: String = strip_pua(html);
    // drop empty <p>…</p>
    let stripped = strip_empty_p(&stripped);
    let html = stripped.trim();
    if html.is_empty() {
        return String::new();
    }
    let first = first_tag_name(html);
    let mut single = false;
    if let Some(name) = first {
        // balanced scan of that tag name; single element iff its close ends the html
        let mut depth = 0i64;
        let mut idx = 0usize;
        while let Some((pos, len, closing)) = next_tag(html, idx, &name) {
            depth += if closing { -1 } else { 1 };
            if depth == 0 {
                single = pos + len == html.len();
                break;
            }
            idx = pos + len;
        }
    }
    if single {
        html.to_string()
    } else {
        format!("<div class=\"blk\">{html}</div>")
    }
}

fn strip_pua(s: &str) -> String {
    s.chars()
        .filter(|c| !('\u{e000}'..='\u{e01f}').contains(c))
        .collect()
}

fn strip_empty_p(s: &str) -> String {
    // <p>\s*</p> → ""  (upstream `_EMPTY_P` regex)
    let mut out = String::with_capacity(s.len());
    let b: Vec<char> = s.chars().collect();
    let chars_to_string = |v: &[char]| v.iter().collect::<String>();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == '<' {
            let rest: String = chars_to_string(&b[i..(i + 4).min(b.len())]);
            if rest.starts_with("<p>") {
                // scan forward for `</p>` with only whitespace between
                let mut j = i + 3;
                while j < b.len() && b[j].is_whitespace() {
                    j += 1;
                }
                if j + 4 <= b.len() && chars_to_string(&b[j..j + 4]) == "</p>" {
                    i = j + 4;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn first_tag_name(html: &str) -> Option<String> {
    let rest = html.trim_start();
    let mut it = rest.strip_prefix('<')?;
    if it.starts_with('/') || it.starts_with('!') || it.starts_with('?') {
        return None;
    }
    let name: String = it
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// Next opening/closing tag of `name` from `from`; returns (pos, total len, is_closing).
fn next_tag(html: &str, from: usize, name: &str) -> Option<(usize, usize, bool)> {
    let lower = html.to_lowercase();
    let open = format!("<{name}");
    let close = format!("</{name}");
    let bytes = lower.as_bytes();
    let n = bytes.len();
    let mut i = from;
    while i < n {
        if bytes[i] == b'<' {
            let is_close = i + 1 < n && bytes[i + 1] == b'/';
            let pat = if is_close { &close } else { &open };
            if lower[i..].starts_with(pat) {
                let after = i + pat.len();
                // must be followed by whitespace, '>' or '/'
                let c = bytes.get(after).copied();
                if c.is_none()
                    || c == Some(b'>')
                    || c == Some(b'/')
                    || c == Some(b' ')
                    || c == Some(b'\t')
                    || c == Some(b'\n')
                    || c == Some(b'\r')
                {
                    let gt = html[after..].find('>').map(|p| after + p + 1)?;
                    return Some((i, gt - i, is_close));
                }
            }
        }
        i += 1;
    }
    None
}

pub fn segment_key(html: &str) -> String {
    blake3::hash(html.as_bytes()).to_hex()[..16].to_string()
}

/// Insert `data-k` into the first tag (port of `_keyed`).
fn keyed(html: &str, key: &str) -> String {
    if let Some(name) = first_tag_name(html) {
        let pat = format!("<{name}");
        if let Some(pos) = html.find(&pat) {
            let mut out = String::with_capacity(html.len() + 24);
            out.push_str(&html[..pos + pat.len()]);
            out.push_str(&format!(" data-k=\"{key}\""));
            out.push_str(&html[pos + pat.len()..]);
            return out;
        }
    }
    html.to_string()
}

/// `render_document` — `{html, segments, outline, statistics, title}`.
pub fn render_document(
    doc: &ir::Document,
    number_by_section: bool,
    asset_url: Option<AssetUrlFn>,
    fig_html: Option<FigHtmlFn>,
    src: Option<SrcFn>,
    title_src: Option<&str>,
) -> serde_json::Value {
    let mut numbers = HashMap::new();
    assign_numbers(
        &doc.blocks,
        &mut Numberer::new(number_by_section),
        &mut numbers,
    );

    let mut r = Renderer::new(
        &doc.labels,
        &numbers,
        number_by_section,
        asset_url,
        fig_html,
        src,
    );
    let meta = &doc.meta;
    let mut title_text: Option<String> = None;
    let mut raw: Vec<String> = Vec::new();
    if let Some(title) = &meta.title {
        title_text = Some(r.text_only(title));
        let ts = title_src
            .map(|t| format!(" data-src=\"{t}\""))
            .unwrap_or_default();
        let inner = r.inlines(title);
        raw.push(format!("<h1 class='doc-title'{ts}>{inner}</h1>"));
    }
    if !meta.authors.is_empty() {
        let rendered: Vec<String> = meta.authors.iter().map(|a| r.inlines(a)).collect();
        raw.push(format!(
            "<p class='doc-authors'>{}</p>",
            rendered.join(" · ")
        ));
    }
    if let Some(abstract_) = &meta.abstract_ {
        let body = r.blocks(abstract_);
        raw.push(format!(
            "<div class='abstract'><b>Abstract.</b> {body}</div>"
        ));
    }
    for b in &doc.blocks {
        raw.push(r.blocks(std::slice::from_ref(b)));
    }

    let mut segments: Vec<serde_json::Value> = Vec::new();
    for piece in &raw {
        let html = segment(piece);
        if !html.is_empty() {
            let key = segment_key(&html);
            segments.push(serde_json::json!([key, keyed(&html, &key)]));
        }
    }

    serde_json::json!({
        "html": segments.iter().map(|s| s[1].as_str().unwrap_or("")).collect::<String>(),
        "segments": segments,
        "outline": r.outline,
        "statistics": {
            "words": r.words, "headings": r.headings, "equations": r.equations,
            "figures": r.figures, "tables": r.tables,
        },
        "title": title_text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> ir::Document {
        let (mut doc, mut report) =
            tex2word_frontend::parser::parse_document(src, ".", None).unwrap();
        ir::crossref::resolve_crossrefs(&mut doc, &mut report);
        doc
    }

    const DOC: &str = "\\documentclass{article}\n\\title{Sample \\textbf{Doc}}\n\\author{A. Author}\n\\begin{document}\n\\maketitle\n\\begin{abstract}Short abstract text here.\\end{abstract}\n\\section{Intro}\nHello \\emph{world} and \\textbf{bold} with $E=mc^2$ inline.\n\\begin{equation}\\label{eq:x}a^2+b^2=c^2\\end{equation}\nSee \\eqref{eq:x} and \\ref{eq:x}.\n\\subsection{Sub}\nMore text words here.\n\\section{Data}\n\\begin{itemize}\\item one\\item two\\end{itemize}\n\\begin{table}\\begin{tabular}{ll}\\hline a & b \\\\\\hline\\end{tabular}\\caption{My table}\\end{table}\n\\end{document}\n";

    #[test]
    fn merged_table_rowspan_covers_its_slots() {
        // reported: the HTML illustration shifted cells into a phantom 5th
        // column because covered slots were emitted as real <td>s
        let tex = "\\documentclass{article}\\usepackage{multirow}\\begin{document}\\begin{tabular}{lcll}\\textbf{q} & \\multicolumn{1}{l}{\\textbf{o}} & \\textbf{p} & \\textbf{v} \\\\           & w                              &            &  \\\\           & \\multirow{2}{*}{v}             & e          &  \\\\           &                                &            & s\\end{tabular}\\end{document}\n";
        let doc = parse(tex);
        let data = render_document(&doc, false, None, None, None, None);
        let html = data["html"].as_str().unwrap();
        let table = html.split("<table").nth(1).unwrap_or("");
        let table = &table[..table.find("</table>").unwrap_or(table.len())];
        let rows: Vec<&str> = table.split("<tr>").skip(1).collect();
        assert_eq!(rows.len(), 4, "{table}");
        // the multirow anchor keeps its rowspan
        assert!(rows[2].contains("rowspan=\"2\""), "{table}");
        assert!(
            rows[2].contains(">v<") || rows[2].contains("<p>v</p>"),
            "{table}"
        );
        // the covered row below it emits ONE cell fewer — the slot is taken
        let cells_below = rows[3].matches("<td").count();
        assert_eq!(cells_below, 3, "covered slot must be skipped: {table}");
        assert!(
            rows[3].contains("<p>s</p>") || rows[3].contains(">s<"),
            "{table}"
        );
        // plain rows are untouched: 4 cells each
        assert_eq!(rows[0].matches("<td").count(), 4, "{table}");
        assert_eq!(rows[1].matches("<td").count(), 4, "{table}");
    }

    #[test]
    fn renders_full_document() {
        let doc = parse(DOC);
        let data = render_document(&doc, false, None, None, None, None);
        let html = data["html"].as_str().unwrap();

        assert!(html.contains("doc-title"), "title missing: {html}");
        assert!(html.contains("<strong>Doc</strong>"), "bold in title");
        assert!(html.contains("doc-authors"));
        assert!(html.contains("abstract"));
        assert!(html.contains("<h1"), "section heading");
        assert!(html.contains("<h2"), "subsection");
        assert!(html.contains("<math"), "MathML inline");
        assert!(html.contains("display=\"block\""), "block math");
        assert!(
            html.contains("id=\"eq-x\"") || html.contains("matheq"),
            "equation anchor"
        );
        assert!(html.contains("<em>world</em>"));
        assert!(html.contains("<ol") || html.contains("<ul"), "list");
        assert!(html.contains("<table"), "table");
        assert!(html.contains("<caption>"), "table caption");

        // numbering: section 1, 1.1, 2; equation (1); table 1
        assert!(
            html.contains(">1 Intro<") || html.contains(">1 Intro"),
            "section number"
        );
        assert!(html.contains("(1)"), "equation number");
        assert!(html.contains("Table 1."), "table number");
        // refs resolved to (1)
        assert!(html.matches("class=\"ref\"").count() >= 2);

        let stats = &data["statistics"];
        assert_eq!(stats["headings"], 3);
        assert_eq!(stats["equations"], 1);
        assert_eq!(stats["tables"], 1);
        assert!(stats["words"].as_i64().unwrap() > 10);

        let outline = data["outline"].as_array().unwrap();
        assert!(outline
            .iter()
            .any(|o| o["type"] == "heading" && o["text"] == "Intro"));
        assert!(outline.iter().any(|o| o["type"] == "equation"));
        assert_eq!(data["title"].as_str().unwrap(), "Sample Doc");

        // segments: each entry [key, html] with data-k on first tag
        let segs = data["segments"].as_array().unwrap();
        assert!(segs.len() >= 8);
        for s in segs {
            let k = s[0].as_str().unwrap();
            assert_eq!(k.len(), 16);
            assert!(s[1].as_str().unwrap().contains(&format!("data-k=\"{k}\"")));
        }
    }

    #[test]
    fn number_by_section() {
        let doc = parse(DOC);
        let data = render_document(&doc, true, None, None, None, None);
        let html = data["html"].as_str().unwrap();
        // the equation sits in section 1 → (1.1); the table in section 2 → Table 2.1
        assert!(html.contains("(1.1)"), "eq by section: {html}");
        assert!(html.contains("Table 2.1."), "table by section");
    }

    #[test]
    fn segment_wrapping() {
        // single element stays bare
        assert_eq!(segment("<p>hi</p>"), "<p>hi</p>");
        // siblings get wrapped
        assert_eq!(
            segment("<h2>x</h2><ol><li>1</li></ol>"),
            "<div class=\"blk\"><h2>x</h2><ol><li>1</li></ol></div>"
        );
        // nested same-name tags stay bare
        assert_eq!(
            segment("<div>a<div>b</div>c</div>"),
            "<div>a<div>b</div>c</div>"
        );
        // markers dropped, empty paragraphs removed
        assert_eq!(segment("<p>\u{e000}</p>"), "");
        assert_eq!(segment("  "), "");
    }

    #[test]
    fn math_fallbacks() {
        assert!(math_html("E=mc^2", false).starts_with("<math"));
        assert!(math_html("E=mc^2", true).contains("display=\"block\""));
        let bad = math_html(r"\begin{unknownenv}x\end{unknownenv}", false);
        assert!(bad.contains("math-fallback"), "{bad}");
    }

    #[test]
    fn math_preview_expands_plain_tex_aliases() {
        // reported in the wild: \le rendered as
        // [PARSE ERROR: Undefined("Command(\"le\")")]
        let html = math_html(r"|u\cdot v| \le \|u\|\|v\| = \sqrt{(1-a^2)(1-b^2)}", true);
        assert!(!html.contains("PARSE ERROR"), "{html}");
        assert!(html.contains('≤'), "{html}");
        // delimiter aliases, including inside \left…\right
        let html = math_html(
            r"\left\lVert u \right\rVert \ge \left\|v\right\| \dots",
            false,
        );
        assert!(!html.contains("PARSE ERROR"), "{html}");
        assert!(html.contains('≥'), "{html}");
        // the alias run must not eat longer names: \left, \leqslant, \ldots stay
        assert_eq!(expand_math_aliases(r"\left x"), r"\left x");
        assert_eq!(expand_math_aliases(r"\leqslant x"), r"\leqslant x");
        assert_eq!(expand_math_aliases(r"\ldots"), r"\ldots");
        assert_eq!(expand_math_aliases(r"\le x"), r"\leq x");
        assert_eq!(expand_math_aliases(r"a \ge b"), r"a \geq b");
    }
}
