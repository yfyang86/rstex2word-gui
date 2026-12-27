//! Word templates — a port of `app/wordtemplates.py`: built-ins generated
//! from a spec (deterministic `.docx` that doubles as a restyleable style
//! sheet), plus the style summary of any template the UI turns into CSS.

use std::collections::BTreeMap;
use std::io::Write;

use serde_json::{json, Map, Value};

pub const DEFAULT_ID: &str = "default";
const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CM: f64 = 567.0; // twips per cm

fn page_size(name: &str) -> (i64, i64) {
    match name {
        "Letter" => (12240, 15840),
        _ => (11906, 16838), // A4
    }
}

/// Python `round()` (half-to-even) for the pt/twips conversions.
fn py_round(x: f64) -> i64 {
    let f = x.floor();
    let diff = x - f;
    if diff > 0.5 {
        f as i64 + 1
    } else if diff < 0.5 {
        f as i64
    } else if f as i64 % 2 == 0 {
        f as i64
    } else {
        f as i64 + 1
    }
}

pub const ENGINE_STYLES: [&str; 15] = [
    "Normal",
    "Title",
    "Subtitle",
    "Abstract",
    "Heading1",
    "Heading2",
    "Heading3",
    "Heading4",
    "Heading5",
    "Caption",
    "Quote",
    "SourceCode",
    "Bibliography",
    "FootnoteText",
    "Hyperlink",
];

pub fn style_label(sid: &str) -> &'static str {
    match sid {
        "Normal" => "Body text",
        "Title" => "Title",
        "Subtitle" => "Subtitle / authors",
        "Abstract" => "Abstract",
        "Heading1" => "Heading 1",
        "Heading2" => "Heading 2",
        "Heading3" => "Heading 3",
        "Heading4" => "Heading 4",
        "Heading5" => "Heading 5",
        "Caption" => "Caption",
        "Quote" => "Quote",
        "SourceCode" => "Code",
        "Bibliography" => "Bibliography",
        "FootnoteText" => "Footnote",
        "Hyperlink" => "Link",
        _ => "Style",
    }
}

fn style_name(sid: &str) -> &'static str {
    match sid {
        "Normal" => "normal",
        "Title" => "title",
        "Subtitle" => "subtitle",
        "Heading1" => "heading 1",
        "Heading2" => "heading 2",
        "Heading3" => "heading 3",
        "Heading4" => "heading 4",
        "Heading5" => "heading 5",
        "Caption" => "caption",
        "Quote" => "quote",
        "FootnoteText" => "footnote text",
        "Hyperlink" => "hyperlink",
        "Bibliography" => "bibliography",
        "Abstract" => "abstract",
        "SourceCode" => "source code",
        _ => "",
    }
}

#[derive(Debug, Clone, Default)]
pub struct Look {
    pub size: Option<f64>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub caps: bool,
    pub small_caps: bool,
    pub color: Option<&'static str>,
    pub align: Option<&'static str>,
    pub before: Option<f64>,
    pub after: Option<f64>,
    pub font: Option<&'static str>,
    pub east_asia: Option<&'static str>,
    pub line: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub page: &'static str,
    pub margins_cm: (f64, f64, f64, f64), // top right bottom left
    pub body_font: &'static str,
    pub heading_font: Option<&'static str>,
    pub mono_font: &'static str,
    pub east_asia: Option<&'static str>,
    pub heading_east_asia: Option<&'static str>,
    pub body_size: f64,
    pub line: f64,
    pub after: f64,
    pub first_line_cm: f64,
    pub justify: bool,
    pub title: Look,
    pub subtitle: Look,
    pub headings: [Look; 5],
    pub caption: Look,
    pub abstract_: Look,
    pub abstract_indent_cm: f64,
    pub quote_indent_cm: f64,
    pub link_color: &'static str,
    pub header: Option<(&'static str, &'static str)>,
    pub footer: Option<(&'static str, &'static str)>,
    pub recommended: Vec<(&'static str, Value)>,
    pub accent: &'static str,
    pub language: Option<&'static str>,
}

const fn look(
    size: Option<f64>,
    bold: Option<bool>,
    italic: Option<bool>,
    align: Option<&'static str>,
    before: Option<f64>,
    after: Option<f64>,
) -> Look {
    Look {
        size,
        bold,
        italic,
        align,
        before,
        after,
        ..Look::DEFAULT
    }
}

impl Look {
    const DEFAULT: Look = Look {
        size: None,
        bold: None,
        italic: None,
        caps: false,
        small_caps: false,
        color: None,
        align: None,
        before: None,
        after: None,
        font: None,
        east_asia: None,
        line: None,
    };
}

fn default_spec(
    id: &'static str,
    name: &'static str,
    description: &'static str,
    category: &'static str,
) -> Spec {
    Spec {
        id,
        name,
        description,
        category,
        page: "A4",
        margins_cm: (2.54, 2.54, 2.54, 2.54),
        body_font: "Calibri",
        heading_font: None,
        mono_font: "Consolas",
        east_asia: None,
        heading_east_asia: None,
        body_size: 11.0,
        line: 1.15,
        after: 8.0,
        first_line_cm: 0.0,
        justify: false,
        title: look(
            Some(24.0),
            Some(true),
            None,
            Some("center"),
            None,
            Some(6.0),
        ),
        subtitle: look(
            Some(12.0),
            None,
            Some(true),
            Some("center"),
            None,
            Some(12.0),
        ),
        headings: [
            look(Some(16.0), Some(true), None, None, Some(18.0), Some(6.0)),
            look(Some(13.0), Some(true), None, None, Some(14.0), Some(4.0)),
            look(Some(12.0), Some(true), None, None, Some(12.0), Some(4.0)),
            look(
                Some(11.0),
                Some(true),
                Some(true),
                None,
                Some(10.0),
                Some(2.0),
            ),
            look(Some(11.0), Some(true), None, None, Some(8.0), Some(2.0)),
        ],
        caption: look(
            Some(9.0),
            None,
            Some(true),
            Some("center"),
            Some(4.0),
            Some(10.0),
        ),
        abstract_: look(Some(10.0), None, None, None, None, Some(10.0)),
        abstract_indent_cm: 1.0,
        quote_indent_cm: 1.0,
        link_color: "0563C1",
        header: None,
        footer: Some(("{PAGE}", "center")),
        recommended: Vec::new(),
        accent: "2B579A",
        language: None,
    }
}

pub fn builtins() -> &'static [Spec] {
    static B: std::sync::OnceLock<Vec<Spec>> = std::sync::OnceLock::new();
    B.get_or_init(|| {
        vec![
            {
                let mut s = default_spec(
                    "academic", "Academic article",
                    "Times New Roman 12 pt on A4, 1.15 spacing, numbered sections — a safe default for papers and preprints.",
                    "Papers");
                s.body_font = "Times New Roman";
                s.body_size = 12.0;
                s.justify = true;
                s.after = 6.0;
                s.title = look(Some(18.0), Some(true), None, Some("center"), None, Some(6.0));
                s.subtitle = look(Some(12.0), None, None, Some("center"), None, Some(14.0));
                s.headings = [
                    look(Some(14.0), Some(true), None, None, Some(16.0), Some(6.0)),
                    look(Some(12.0), Some(true), None, None, Some(12.0), Some(4.0)),
                    look(Some(12.0), Some(true), Some(true), None, Some(10.0), Some(4.0)),
                    look(Some(12.0), Some(false), Some(true), None, Some(8.0), Some(2.0)),
                    look(Some(11.0), Some(true), None, None, Some(6.0), Some(2.0)),
                ];
                s.abstract_ = look(Some(11.0), None, None, None, None, Some(12.0));
                s.recommended = vec![("number_by_section", Value::Bool(false))];
                s.accent = "1F3864";
                s
            },
            {
                let mut s = default_spec(
                    "ieee", "Two-column conference",
                    "IEEE-style: Times 10 pt, US Letter, narrow margins, two columns, small-caps section headings.",
                    "Papers");
                s.page = "Letter";
                s.margins_cm = (1.9, 1.57, 2.54, 1.57);
                s.body_font = "Times New Roman";
                s.body_size = 10.0;
                s.line = 1.0;
                s.after = 0.0;
                s.first_line_cm = 0.35;
                s.justify = true;
                s.title = look(Some(24.0), None, None, Some("center"), None, Some(10.0));
                s.subtitle = look(Some(11.0), None, None, Some("center"), None, Some(14.0));
                s.headings = [
                    Look { size: Some(10.0), bold: Some(false), small_caps: true, align: Some("center"), before: Some(10.0), after: Some(4.0), ..Look::DEFAULT },
                    look(Some(10.0), Some(false), Some(true), None, Some(8.0), Some(3.0)),
                    look(Some(10.0), Some(false), Some(true), None, Some(6.0), Some(2.0)),
                    look(Some(10.0), Some(false), Some(true), None, Some(4.0), Some(0.0)),
                    look(Some(10.0), Some(false), Some(true), None, Some(4.0), Some(0.0)),
                ];
                s.caption = look(Some(8.0), None, None, Some("center"), Some(4.0), Some(8.0));
                s.abstract_ = Look { size: Some(9.0), bold: Some(true), after: Some(8.0), ..Look::DEFAULT };
                s.abstract_indent_cm = 0.0;
                s.footer = None;
                s.recommended = vec![("columns", Value::from(2))];
                s.accent = "00629B";
                s
            },
            {
                let mut s = default_spec(
                    "apa", "APA 7 student paper",
                    "Times New Roman 12 pt, double-spaced, 1-inch margins, first-line indents, centred bold level-1 headings, page number top right.",
                    "Papers");
                s.page = "Letter";
                s.body_font = "Times New Roman";
                s.body_size = 12.0;
                s.line = 2.0;
                s.after = 0.0;
                s.first_line_cm = 1.27;
                s.title = Look { size: Some(12.0), bold: Some(true), align: Some("center"), before: Some(72.0), after: Some(24.0), line: Some(2.0), ..Look::DEFAULT };
                s.subtitle = Look { size: Some(12.0), align: Some("center"), after: Some(0.0), line: Some(2.0), ..Look::DEFAULT };
                s.headings = [
                    look(Some(12.0), Some(true), None, Some("center"), Some(0.0), Some(0.0)),
                    look(Some(12.0), Some(true), None, None, Some(0.0), Some(0.0)),
                    look(Some(12.0), Some(true), Some(true), None, Some(0.0), Some(0.0)),
                    look(Some(12.0), Some(true), None, None, Some(0.0), Some(0.0)),
                    look(Some(12.0), Some(true), Some(true), None, Some(0.0), Some(0.0)),
                ];
                s.caption = look(Some(12.0), None, Some(true), Some("left"), Some(0.0), Some(0.0));
                s.abstract_ = Look { size: Some(12.0), after: Some(0.0), line: Some(2.0), ..Look::DEFAULT };
                s.abstract_indent_cm = 0.0;
                s.header = Some(("{PAGE}", "right"));
                s.footer = None;
                s.accent = "5B2C6F";
                s
            },
            {
                let mut s = default_spec(
                    "report", "Modern report",
                    "Calibri 11 pt, coloured headings in Calibri Light, generous spacing, “Page N” footer — for reports and documentation.",
                    "Reports");
                s.heading_font = Some("Calibri Light");
                s.title = Look { size: Some(28.0), align: Some("left"), color: Some("1F4E79"), after: Some(4.0), ..Look::DEFAULT };
                s.subtitle = Look { size: Some(13.0), align: Some("left"), color: Some("595959"), after: Some(18.0), ..Look::DEFAULT };
                s.headings = [
                    Look { size: Some(16.0), color: Some("2E74B5"), before: Some(18.0), after: Some(6.0), ..Look::DEFAULT },
                    Look { size: Some(13.0), color: Some("2E74B5"), before: Some(12.0), after: Some(4.0), ..Look::DEFAULT },
                    Look { size: Some(12.0), color: Some("1F4E79"), before: Some(10.0), after: Some(2.0), ..Look::DEFAULT },
                    Look { size: Some(11.0), italic: Some(true), color: Some("2E74B5"), before: Some(8.0), after: Some(0.0), ..Look::DEFAULT },
                    Look { size: Some(11.0), color: Some("2E74B5"), before: Some(8.0), after: Some(0.0), ..Look::DEFAULT },
                ];
                s.caption = Look { size: Some(9.0), italic: Some(true), color: Some("44546A"), align: Some("left"), before: Some(2.0), after: Some(10.0), ..Look::DEFAULT };
                s.abstract_ = Look { size: Some(11.0), italic: Some(true), color: Some("404040"), after: Some(12.0), ..Look::DEFAULT };
                s.footer = Some(("Page {PAGE}", "right"));
                s.accent = "2E74B5";
                s
            },
            {
                let mut s = default_spec(
                    "thesis", "Thesis / dissertation",
                    "Cambria 12 pt on A4, 1.5 spacing, wide binding margin, large chapter headings.",
                    "Long documents");
                s.margins_cm = (2.5, 2.5, 2.5, 3.5);
                s.body_font = "Cambria";
                s.body_size = 12.0;
                s.line = 1.5;
                s.after = 6.0;
                s.justify = true;
                s.title = look(Some(26.0), Some(true), None, Some("center"), Some(60.0), Some(12.0));
                s.subtitle = look(Some(14.0), None, None, Some("center"), None, Some(30.0));
                s.headings = [
                    look(Some(20.0), Some(true), None, None, Some(36.0), Some(18.0)),
                    look(Some(14.0), Some(true), None, None, Some(18.0), Some(8.0)),
                    look(Some(12.0), Some(true), None, None, Some(12.0), Some(6.0)),
                    look(Some(12.0), Some(true), Some(true), None, Some(10.0), Some(4.0)),
                    look(Some(12.0), Some(false), Some(true), None, Some(8.0), Some(2.0)),
                ];
                s.abstract_ = Look { size: Some(12.0), after: Some(10.0), line: Some(1.5), ..Look::DEFAULT };
                s.recommended = vec![("number_by_section", Value::Bool(true))];
                s.accent = "7B241C";
                s
            },
            {
                let mut s = default_spec(
                    "notes", "Compact notes",
                    "Arial 10 pt, narrow margins, tight spacing — handouts, notes, drafts.",
                    "Reports");
                s.margins_cm = (1.5, 1.5, 1.5, 1.5);
                s.body_font = "Arial";
                s.body_size = 10.0;
                s.line = 1.0;
                s.after = 4.0;
                s.title = look(Some(16.0), Some(true), None, Some("left"), None, Some(4.0));
                s.subtitle = Look { size: Some(10.0), color: Some("666666"), align: Some("left"), after: Some(8.0), ..Look::DEFAULT };
                s.headings = [
                    look(Some(12.0), Some(true), None, None, Some(10.0), Some(2.0)),
                    look(Some(11.0), Some(true), None, None, Some(8.0), Some(2.0)),
                    look(Some(10.0), Some(true), None, None, Some(6.0), Some(0.0)),
                    look(Some(10.0), Some(true), Some(true), None, Some(4.0), Some(0.0)),
                    look(Some(10.0), Some(false), Some(true), None, Some(4.0), Some(0.0)),
                ];
                s.caption = look(Some(8.0), None, Some(true), Some("center"), Some(2.0), Some(6.0));
                s.abstract_ = look(Some(9.0), None, None, None, None, Some(6.0));
                s.footer = Some(("{PAGE}", "right"));
                s.accent = "117A65";
                s
            },
            {
                let mut s = default_spec(
                    "zh", "中文论文 (宋体 / 黑体)",
                    "Chinese academic layout: 宋体 小四 body, 黑体 headings, A4 with 2.54 / 3.17 cm margins, 1.5 spacing, two-character first-line indent.",
                    "中文");
                s.margins_cm = (2.54, 3.17, 2.54, 3.17);
                s.body_font = "Times New Roman";
                s.east_asia = Some("SimSun");
                s.heading_font = Some("Times New Roman");
                s.heading_east_asia = Some("SimHei");
                s.body_size = 12.0;
                s.line = 1.5;
                s.after = 0.0;
                s.first_line_cm = 0.85;
                s.justify = true;
                s.title = look(Some(18.0), Some(true), None, Some("center"), Some(12.0), Some(12.0));
                s.subtitle = Look { size: Some(12.0), align: Some("center"), after: Some(12.0), east_asia: Some("KaiTi"), ..Look::DEFAULT };
                s.headings = [
                    look(Some(15.0), Some(true), None, Some("left"), Some(12.0), Some(6.0)),
                    look(Some(14.0), Some(true), None, None, Some(10.0), Some(6.0)),
                    look(Some(12.0), Some(true), None, None, Some(6.0), Some(6.0)),
                    look(Some(12.0), Some(false), None, None, Some(6.0), Some(0.0)),
                    look(Some(12.0), Some(false), None, None, Some(6.0), Some(0.0)),
                ];
                s.caption = Look { size: Some(10.5), align: Some("center"), before: Some(6.0), after: Some(6.0), east_asia: Some("SimHei"), ..Look::DEFAULT };
                s.abstract_ = Look { size: Some(10.5), after: Some(6.0), east_asia: Some("KaiTi"), ..Look::DEFAULT };
                s.abstract_indent_cm = 0.0;
                s.recommended = vec![("language", Value::String("zh-CN".into()))];
                s.accent = "C0392B";
                s.language = Some("zh-CN");
                s
            },
        ]
    })
}

pub fn builtin_by_id(tid: &str) -> Option<&'static Spec> {
    builtins().iter().find(|s| s.id == tid)
}

fn x(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

fn rpr(look: &Look, spec: &Spec, heading: bool, base_size: Option<f64>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let font = look.font.or(if heading { spec.heading_font } else { None });
    let ea = look.east_asia.or(if heading {
        spec.heading_east_asia
    } else {
        None
    });
    if font.is_some() || ea.is_some() {
        let mut attrs = String::new();
        if let Some(f) = font {
            attrs.push_str(&format!(
                " w:ascii=\"{}\" w:hAnsi=\"{}\" w:cs=\"{}\"",
                x(f),
                x(f),
                x(f)
            ));
        }
        if let Some(e) = ea {
            attrs.push_str(&format!(" w:eastAsia=\"{}\"", x(e)));
        }
        parts.push(format!("<w:rFonts{attrs}/>"));
    }
    if let Some(b) = look.bold {
        parts.push(if b {
            "<w:b/>".into()
        } else {
            "<w:b w:val=\"0\"/>".into()
        });
    }
    if let Some(i) = look.italic {
        parts.push(if i {
            "<w:i/>".into()
        } else {
            "<w:i w:val=\"0\"/>".into()
        });
    }
    if look.caps {
        parts.push("<w:caps/>".into());
    }
    if look.small_caps {
        parts.push("<w:smallCaps/>".into());
    }
    if let Some(c) = look.color {
        parts.push(format!("<w:color w:val=\"{c}\"/>"));
    }
    let size = look.size.or(base_size);
    if let Some(sz) = size {
        if sz != 0.0 {
            let h = py_round(sz * 2.0);
            parts.push(format!("<w:sz w:val=\"{h}\"/><w:szCs w:val=\"{h}\"/>"));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("<w:rPr>{}</w:rPr>", parts.join(""))
    }
}

fn ppr(look: &Look, keep_next: bool, outline: Option<i64>, ind: &str, extra: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if keep_next {
        parts.push("<w:keepNext/>".into());
    }
    let mut sp: Vec<String> = Vec::new();
    if let Some(b) = look.before {
        sp.push(format!("w:before=\"{}\"", py_round(b * 20.0)));
    }
    if let Some(a) = look.after {
        sp.push(format!("w:after=\"{}\"", py_round(a * 20.0)));
    }
    if let Some(l) = look.line {
        sp.push(format!(
            "w:line=\"{}\" w:lineRule=\"auto\"",
            py_round(l * 240.0)
        ));
    }
    if !sp.is_empty() {
        parts.push(format!("<w:spacing {}/>", sp.join(" ")));
    }
    if !ind.is_empty() {
        parts.push(ind.to_string());
    }
    if let Some(a) = look.align {
        parts.push(format!("<w:jc w:val=\"{a}\"/>"));
    }
    if let Some(o) = outline {
        parts.push(format!("<w:outlineLvl w:val=\"{o}\"/>"));
    }
    parts.push(extra.to_string());
    let body = parts.join("");
    if body.is_empty() {
        String::new()
    } else {
        format!("<w:pPr>{body}</w:pPr>")
    }
}

fn style_el(
    sid: &str,
    name: &str,
    ppr: &str,
    rpr: &str,
    kind: &str,
    default: bool,
    based: Option<&str>,
) -> String {
    let d = if default { " w:default=\"1\"" } else { "" };
    let b = if based.is_some() && kind == "paragraph" {
        format!(
            "<w:basedOn w:val=\"{}\"/><w:next w:val=\"Normal\"/>",
            based.unwrap()
        )
    } else {
        String::new()
    };
    format!("<w:style w:type=\"{kind}\"{d} w:styleId=\"{sid}\"><w:name w:val=\"{name}\"/>{b}<w:qFormat/>{ppr}{rpr}</w:style>")
}

pub fn styles_xml(spec: &Spec) -> String {
    let ea = spec
        .east_asia
        .map(|e| format!(" w:eastAsia=\"{}\"", x(e)))
        .unwrap_or_default();
    let lang = spec
        .language
        .map(|l| format!("<w:lang w:val=\"{l}\" w:eastAsia=\"{l}\"/>"))
        .unwrap_or_default();
    let body_ind = if spec.first_line_cm != 0.0 {
        format!(
            "<w:ind w:firstLine=\"{}\"/>",
            py_round(spec.first_line_cm * CM)
        )
    } else {
        String::new()
    };
    let jc = if spec.justify {
        "<w:jc w:val=\"both\"/>"
    } else {
        ""
    };
    let normal_ppr = format!(
        "<w:pPr><w:spacing w:after=\"{}\" w:line=\"{}\" w:lineRule=\"auto\"/>{body_ind}{jc}</w:pPr>",
        py_round(spec.after * 20.0),
        py_round(spec.line * 240.0)
    );
    let bs = py_round(spec.body_size * 2.0);
    let mut out = vec![
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:styles xmlns:w=\"{W}\">"),
        format!(
            "<w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"{f}\" w:hAnsi=\"{f}\" w:cs=\"{f}\"{ea}/><w:sz w:val=\"{bs}\"/><w:szCs w:val=\"{bs}\"/>{lang}</w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after=\"{af}\" w:line=\"{ln}\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults>",
            f = x(spec.body_font),
            af = py_round(spec.after * 20.0),
            ln = py_round(spec.line * 240.0),
        ),
        style_el("Normal", "Normal", &normal_ppr, "", "paragraph", true, None),
    ];
    let no_indent = "<w:ind w:firstLine=\"0\"/>";
    out.push(style_el(
        "Title",
        "Title",
        &ppr(&spec.title, false, None, no_indent, ""),
        &rpr(&spec.title, spec, true, None),
        "paragraph",
        false,
        Some("Normal"),
    ));
    out.push(style_el(
        "Subtitle",
        "Subtitle",
        &ppr(&spec.subtitle, false, None, no_indent, ""),
        &rpr(&spec.subtitle, spec, false, None),
        "paragraph",
        false,
        Some("Normal"),
    ));
    for (i, h) in spec.headings.iter().enumerate() {
        out.push(style_el(
            &format!("Heading{}", i + 1),
            &format!("heading {}", i + 1),
            &ppr(h, true, Some(i as i64), no_indent, ""),
            &rpr(h, spec, true, None),
            "paragraph",
            false,
            Some("Normal"),
        ));
    }
    out.push(style_el(
        "Caption",
        "caption",
        &ppr(&spec.caption, false, None, no_indent, ""),
        &rpr(&spec.caption, spec, false, None),
        "paragraph",
        false,
        Some("Normal"),
    ));
    let q = py_round(spec.quote_indent_cm * CM);
    out.push(style_el(
        "Quote",
        "Quote",
        &ppr(
            &Look::DEFAULT,
            false,
            None,
            &format!("<w:ind w:left=\"{q}\" w:right=\"{q}\" w:firstLine=\"0\"/>"),
            "",
        ),
        &rpr(
            &Look {
                italic: Some(true),
                ..Look::DEFAULT
            },
            spec,
            false,
            None,
        ),
        "paragraph",
        false,
        Some("Normal"),
    ));
    let a = py_round(spec.abstract_indent_cm * CM);
    out.push(style_el(
        "Abstract",
        "Abstract",
        &ppr(
            &spec.abstract_,
            false,
            None,
            &format!("<w:ind w:left=\"{a}\" w:right=\"{a}\" w:firstLine=\"0\"/>"),
            "",
        ),
        &rpr(&spec.abstract_, spec, false, None),
        "paragraph",
        false,
        Some("Normal"),
    ));
    let mono = x(spec.mono_font);
    let code_size = py_round((spec.body_size - 1.0).max(8.0) * 2.0);
    out.push(style_el(
        "SourceCode", "Source Code",
        "<w:pPr><w:shd w:val=\"clear\" w:fill=\"F5F5F5\"/><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/><w:ind w:firstLine=\"0\"/><w:jc w:val=\"left\"/></w:pPr>",
        &format!("<w:rPr><w:rFonts w:ascii=\"{mono}\" w:hAnsi=\"{mono}\" w:cs=\"{mono}\"/><w:sz w:val=\"{code_size}\"/></w:rPr>"),
        "paragraph", false, Some("Normal"),
    ));
    out.push(style_el(
        "Bibliography", "Bibliography",
        "<w:pPr><w:spacing w:after=\"80\"/><w:ind w:left=\"360\" w:hanging=\"360\" w:firstLine=\"0\"/><w:jc w:val=\"left\"/></w:pPr>",
        "", "paragraph", false, Some("Normal"),
    ));
    let fn_size = py_round((spec.body_size - 2.0).max(7.0) * 2.0);
    out.push(style_el(
        "FootnoteText", "footnote text",
        "<w:pPr><w:spacing w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/><w:ind w:firstLine=\"0\"/></w:pPr>",
        &format!("<w:rPr><w:sz w:val=\"{fn_size}\"/></w:rPr>"),
        "paragraph", false, Some("Normal"),
    ));
    out.push(style_el(
        "FootnoteReference",
        "footnote reference",
        "",
        "<w:rPr><w:vertAlign w:val=\"superscript\"/></w:rPr>",
        "character",
        false,
        None,
    ));
    out.push(style_el(
        "Hyperlink",
        "Hyperlink",
        "",
        &format!(
            "<w:rPr><w:color w:val=\"{}\"/><w:u w:val=\"single\"/></w:rPr>",
            spec.link_color
        ),
        "character",
        false,
        None,
    ));
    out.push("</w:styles>".to_string());
    out.join("")
}

fn hf_xml(kind: &str, text: &str, align: &str) -> String {
    let tag = if kind == "header" { "hdr" } else { "ftr" };
    let mut runs = String::new();
    for piece in text.split("{PAGE}") {
        if !piece.is_empty() {
            runs.push_str(&format!(
                "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                x(piece)
            ));
        }
        runs.push_str("<w:fldSimple w:instr=\" PAGE \"><w:r><w:t>1</w:t></w:r></w:fldSimple>");
    }
    // the trailing PAGE after the last piece is only wanted if text ends with it
    if !text.ends_with("{PAGE}") {
        runs = runs
            .strip_suffix("<w:fldSimple w:instr=\" PAGE \"><w:r><w:t>1</w:t></w:r></w:fldSimple>")
            .map(|s| s.to_string())
            .unwrap_or(runs);
    }
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:{tag} xmlns:w=\"{W}\" xmlns:r=\"{R_NS}\"><w:p><w:pPr><w:jc w:val=\"{align}\"/></w:pPr>{runs}</w:p></w:{tag}>")
}

const SAMPLE: &[(&str, &str)] = &[
    ("Title", "A Sample Title in the Template’s Style"),
    ("Subtitle", "Ada Lovelace · Charles Babbage"),
    ("Abstract", "Abstract. This page shows each style tex2word uses. Restyle it in Word (Home → Styles → Modify) and upload the file as a project template."),
    ("Heading1", "1  Introduction"),
    ("Normal", "Body text is set in the Normal style. Paragraph spacing, indents and line spacing come from it, and every other style builds on it unless it says otherwise."),
    ("Heading2", "1.1  Method"),
    ("Normal", "A second paragraph shows the spacing between paragraphs and the first-line indent."),
    ("Quote", "A displayed quotation uses the Quote style."),
    ("Caption", "Figure 1. Captions use the Caption style."),
    ("Heading3", "1.1.1  Details"),
    ("SourceCode", "def hello():  # Source Code"),
    ("Heading1", "References"),
    ("Bibliography", "[1] A. Author, “A paper,” Journal, vol. 1, pp. 1–10, 2024."),
];

const SAMPLE_ZH: &[(&str, &str)] = &[
    ("Title", "模板样式示例标题"),
    ("Subtitle", "张三 · 李四"),
    ("Abstract", "摘要：本页展示 tex2word 使用的每一种样式。可在 Word 中修改样式（开始 → 样式 → 修改），再把文件作为项目模板上传。"),
    ("Heading1", "1  引言"),
    ("Normal", "正文使用“正文”（Normal）样式。段落间距、缩进和行距都来自这里，其他样式默认在它的基础上修改。"),
    ("Heading2", "1.1  方法"),
    ("Normal", "第二段用来显示段落之间的间距和首行缩进。Body text mixes 中文 and English."),
    ("Quote", "独立引文使用“引用”（Quote）样式。"),
    ("Caption", "图 1  图题使用“题注”（Caption）样式。"),
    ("Heading3", "1.1.1  细节"),
    ("SourceCode", "def hello():  # 代码"),
    ("Heading1", "参考文献"),
    ("Bibliography", "[1] 作者. 论文题目[J]. 期刊, 2024, 1(1): 1–10."),
];

/// A complete deterministic `.docx` for `spec`.
pub fn build_docx(spec: &Spec) -> Vec<u8> {
    let (w, h) = page_size(spec.page);
    let (t, r, b, l) = (
        py_round(spec.margins_cm.0 * CM),
        py_round(spec.margins_cm.1 * CM),
        py_round(spec.margins_cm.2 * CM),
        py_round(spec.margins_cm.3 * CM),
    );
    let mut rels = vec![r#"<Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#.to_string()];
    let mut refs = Vec::new();
    let mut parts: BTreeMap<String, String> = BTreeMap::new();
    for (kind, val) in [("header", &spec.header), ("footer", &spec.footer)] {
        let Some((text, align)) = val else { continue };
        let name = format!("{kind}1.xml");
        parts.insert(format!("word/{name}"), hf_xml(kind, text, align));
        let rid = format!("rId{}", capitalize(kind));
        rels.push(format!(r#"<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{name}"/>"#));
        refs.push(format!(
            r#"<w:{kind}Reference w:type="default" r:id="{rid}"/>"#
        ));
    }
    let sample = if spec.language.unwrap_or("").starts_with("zh") {
        SAMPLE_ZH
    } else {
        SAMPLE
    };
    let body: String = sample
        .iter()
        .map(|(sid, text)| {
            format!("<w:p><w:pPr><w:pStyle w:val=\"{sid}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>", x(text))
        })
        .collect();
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"{W}\" xmlns:r=\"{R_NS}\"><w:body>{body}<w:sectPr>{}<w:pgSz w:w=\"{w}\" w:h=\"{h}\"/><w:pgMar w:top=\"{t}\" w:right=\"{r}\" w:bottom=\"{b}\" w:left=\"{l}\" w:header=\"708\" w:footer=\"708\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>",
        refs.join("")
    );
    let mut overrides = vec![
        "<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>".to_string(),
        "<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>".to_string(),
        "<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>".to_string(),
    ];
    for p in parts.keys() {
        let kind = if p.contains("header") {
            "header"
        } else {
            "footer"
        };
        overrides.push(format!("<Override PartName=\"/{p}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.{kind}+xml\"/>"));
    }
    let mut files: Vec<(String, String)> = vec![
        ("[Content_Types].xml".into(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>{}</Types>", overrides.join(""))),
        ("_rels/.rels".into(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/></Relationships>")),
        ("docProps/core.xml".into(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>{} — Tex Word Studio template</dc:title></cp:coreProperties>", x(spec.name))),
        ("word/document.xml".into(), document),
        ("word/styles.xml".into(), styles_xml(spec)),
        ("word/_rels/document.xml.rels".into(), format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG}\">{}</Relationships>", rels.join(""))),
    ];
    for (k, v) in parts {
        files.push((k, v));
    }
    zip_files(&files)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Deterministic zip (all entries stamped 2024-01-01, deflated).
fn zip_files(files: &[(String, String)]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        for (name, text) in files {
            let date = zip::DateTime::from_date_and_time(2024, 1, 1, 0, 0, 0).unwrap();
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .last_modified_time(date);
            z.start_file(name.as_str(), opts).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }
    buf.into_inner()
}

fn cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>> =
        std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TemplateError(pub String);

pub fn builtin_docx(tid: &str) -> Result<Vec<u8>, TemplateError> {
    let spec =
        builtin_by_id(tid).ok_or_else(|| TemplateError(format!("unknown template: '{tid}'")))?;
    if let Some(hit) = cache().lock().unwrap().get(tid) {
        return Ok(hit.clone());
    }
    let data = build_docx(spec);
    cache()
        .lock()
        .unwrap()
        .insert(tid.to_string(), data.clone());
    Ok(data)
}

/// tex2word's own styles on its default page (US Letter), as a `.docx`.
pub fn default_docx() -> Vec<u8> {
    if let Some(hit) = cache().lock().unwrap().get(DEFAULT_ID) {
        return hit.clone();
    }
    let spec = default_spec(DEFAULT_ID, "", "", "");
    let mut patched = default_spec(DEFAULT_ID, "", "", "");
    patched.page = "Letter";
    patched.footer = None;
    patched.id = DEFAULT_ID;
    let _ = spec;
    let data = build_docx(&patched);
    // swap in the engine's own styles.xml
    let engine_styles_bytes = tex2word_backend::templates::load_styles_xml();
    let engine_styles = String::from_utf8_lossy(&engine_styles_bytes).into_owned();
    let mut out_files: Vec<(String, String)> = Vec::new();
    {
        let cursor = std::io::Cursor::new(data);
        let mut src = zip::ZipArchive::new(cursor).unwrap();
        for i in 0..src.len() {
            let mut f = src.by_index(i).unwrap();
            let name = f.name().to_string();
            let mut body = String::new();
            use std::io::Read;
            f.read_to_string(&mut body).unwrap();
            if name == "word/styles.xml" {
                body = engine_styles.to_string();
            }
            out_files.push((name, body));
        }
    }
    let out = zip_files(&out_files);
    cache()
        .lock()
        .unwrap()
        .insert(DEFAULT_ID.to_string(), out.clone());
    out
}

pub fn template_docx(tid: &str) -> Result<Vec<u8>, TemplateError> {
    if tid == DEFAULT_ID {
        Ok(default_docx())
    } else {
        builtin_docx(tid)
    }
}

pub fn builtin_public(spec: &Spec) -> Value {
    json!({
        "id": spec.id, "name": spec.name, "description": spec.description,
        "category": spec.category, "page": spec.page,
        "recommended": spec.recommended.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<serde_json::Map<String, Value>>(),
        "accent": spec.accent,
    })
}

pub fn list_builtins() -> Vec<Value> {
    let mut out = vec![json!({
        "id": DEFAULT_ID, "name": "tex2word default",
        "description": "No template: tex2word's own styles (Calibri 11 pt) on US Letter with 1-inch margins.",
        "category": "Default", "page": "Letter", "recommended": {}, "accent": "6B7280",
    })];
    for s in builtins() {
        out.push(builtin_public(s));
    }
    out
}

// ── reading a template's effective styles ──────────────────────────────────

fn num_attr(el: roxmltree::Node, attr: &str) -> Option<f64> {
    el.attribute((W, attr))?.parse().ok()
}

fn child<'a>(el: roxmltree::Node<'a, 'a>, tag: &str) -> Option<roxmltree::Node<'a, 'a>> {
    el.children().find(|c| c.has_tag_name((W, tag)))
}

fn on_toggle(el: Option<roxmltree::Node>) -> Option<bool> {
    let el = el?;
    match el.attribute((W, "val")) {
        Some(v) if matches!(v.to_lowercase().as_str(), "0" | "false" | "off" | "none") => {
            Some(false)
        }
        _ => Some(true),
    }
}

/// An uploaded template is untrusted: its parts are read up to this size...
const MAX_PART_BYTES: u64 = 32 << 20;
/// ...and may nest this deep (the XML parser recurses once per level).
const MAX_XML_DEPTH: usize = 256;
/// Longest `basedOn` chain that is followed.
const MAX_STYLE_CHAIN: usize = 64;

/// One XML part of an uploaded `.docx`, as text safe to hand to the parser.
fn read_part(
    z: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>,
    name: &str,
) -> Result<String, TemplateError> {
    use std::io::Read;
    let bad = |why: String| TemplateError(format!("not a readable Word file: {name}: {why}"));
    let f = z.by_name(name).map_err(|e| bad(e.to_string()))?;
    let mut bytes = Vec::new();
    f.take(MAX_PART_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| bad(e.to_string()))?;
    if bytes.len() as u64 > MAX_PART_BYTES {
        return Err(bad("the part is too large".into()));
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if nests_too_deep(&text) {
        return Err(bad("the XML is nested too deeply".into()));
    }
    Ok(text)
}

/// Whether elements nest past [`MAX_XML_DEPTH`], found without recursing.
fn nests_too_deep(xml: &str) -> bool {
    let mut rest = xml;
    let mut depth = 0usize;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->")
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>")
        } else if rest.starts_with("<?") {
            rest.find("?>")
        } else if rest.starts_with("</") {
            depth = depth.saturating_sub(1);
            rest.find('>')
        } else {
            // a start tag: `>` may appear inside a quoted attribute
            let mut quote = None;
            let mut previous = '<';
            let mut end = None;
            for (i, c) in rest.char_indices().skip(1) {
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == '"' || c == '\'' => quote = Some(c),
                    None if c == '>' => {
                        end = Some(i);
                        break;
                    }
                    None => {}
                }
                previous = c;
            }
            if end.is_some() && previous != '/' && !rest.starts_with("<!") {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return true;
                }
            }
            end
        };
        let Some(end) = end else { break };
        rest = &rest[end + 1..];
    }
    false
}

fn theme_of(z: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>) -> Value {
    let mut out =
        json!({ "major": null, "minor": null, "major_ea": null, "minor_ea": null, "colors": {} });
    let name = {
        let mut names: Vec<String> = z.file_names().map(|n| n.to_string()).collect();
        names.sort();
        names
            .into_iter()
            .find(|n| n.starts_with("word/theme/") && n.ends_with(".xml"))
    };
    let Some(name) = name else { return out };
    let Ok(text) = read_part(z, &name) else {
        return out;
    };
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return out;
    };
    for which in ["major", "minor"] {
        if let Some(f) = doc
            .descendants()
            .find(|n| n.has_tag_name((A, format!("{which}Font").as_str())))
        {
            let lat = f.children().find(|c| c.has_tag_name((A, "latin")));
            let ea = f.children().find(|c| c.has_tag_name((A, "ea")));
            out[which] = lat
                .and_then(|l| l.attribute("typeface"))
                .map(Value::from)
                .unwrap_or(Value::Null);
            out[&format!("{which}_ea")] = ea
                .and_then(|e| e.attribute("typeface"))
                .filter(|s| !s.is_empty())
                .map(Value::from)
                .unwrap_or(Value::Null);
        }
    }
    if let Some(scheme) = doc.descendants().find(|n| n.has_tag_name((A, "clrScheme"))) {
        for c in scheme.children().filter(|c| c.is_element()) {
            let srgb = c.children().find(|n| n.has_tag_name((A, "srgbClr")));
            let sysc = c.children().find(|n| n.has_tag_name((A, "sysClr")));
            let val = srgb
                .and_then(|s| s.attribute("val"))
                .or_else(|| sysc.and_then(|s| s.attribute("lastClr")));
            if let Some(v) = val {
                out["colors"].as_object_mut().unwrap().insert(
                    c.tag_name().name().to_string(),
                    Value::String(v.to_uppercase()),
                );
            }
        }
    }
    out
}

fn theme_color_map(tc: &str) -> &str {
    match tc {
        "text1" => "dk1",
        "text2" => "dk2",
        "background1" => "lt1",
        "background2" => "lt2",
        "dark1" => "dk1",
        "dark2" => "dk2",
        "light1" => "lt1",
        "light2" => "lt2",
        "hyperlink" => "hlink",
        other => other,
    }
}

fn props(
    ppr: Option<roxmltree::Node>,
    rpr: Option<roxmltree::Node>,
    theme: &Value,
) -> Map<String, Value> {
    let mut p = Map::new();
    if let Some(rpr) = rpr {
        if let Some(fonts) = child(rpr, "rFonts") {
            let asc = fonts
                .attribute((W, "ascii"))
                .or(fonts.attribute((W, "hAnsi")));
            let at = fonts
                .attribute((W, "asciiTheme"))
                .or(fonts.attribute((W, "hAnsiTheme")));
            if let Some(a) = asc {
                p.insert("font".into(), Value::String(a.to_string()));
            } else if let Some(t) = at {
                let key = if t.starts_with("major") {
                    "major"
                } else {
                    "minor"
                };
                p.insert("font".into(), theme[key].clone());
            }
            let ea = fonts.attribute((W, "eastAsia"));
            let eat = fonts.attribute((W, "eastAsiaTheme"));
            if let Some(e) = ea {
                p.insert("east_asia".into(), Value::String(e.to_string()));
            } else if let Some(t) = eat {
                let key = if t.starts_with("major") {
                    "major_ea"
                } else {
                    "minor_ea"
                };
                p.insert("east_asia".into(), theme[key].clone());
            }
        }
        for (tag, key) in [
            ("b", "bold"),
            ("i", "italic"),
            ("caps", "caps"),
            ("smallCaps", "small_caps"),
            ("strike", "strike"),
        ] {
            if let Some(v) = on_toggle(child(rpr, tag)) {
                p.insert(key.into(), Value::Bool(v));
            }
        }
        if let Some(u) = child(rpr, "u") {
            p.insert(
                "underline".into(),
                Value::Bool(u.attribute((W, "val")).unwrap_or("single") != "none"),
            );
        }
        if let Some(szel) = child(rpr, "sz") {
            if let Some(sz) = num_attr(szel, "val") {
                if sz != 0.0 {
                    p.insert("size".into(), Value::from(sz / 2.0));
                }
            }
        }
        if let Some(col) = child(rpr, "color") {
            let tc = col.attribute((W, "themeColor"));
            let val = col.attribute((W, "val"));
            if let Some(tc) = tc {
                let mapped = theme_color_map(tc);
                let resolved = theme["colors"].get(mapped).and_then(Value::as_str);
                if let Some(r) = resolved {
                    p.insert("color".into(), Value::String(r.to_string()));
                } else if let Some(v) = val {
                    if v.to_lowercase() != "auto"
                        && v.len() == 6
                        && v.chars().all(|c| c.is_ascii_hexdigit())
                    {
                        p.insert("color".into(), Value::String(v.to_uppercase()));
                    }
                }
            } else if let Some(v) = val {
                if v.to_lowercase() != "auto"
                    && v.len() == 6
                    && v.chars().all(|c| c.is_ascii_hexdigit())
                {
                    p.insert("color".into(), Value::String(v.to_uppercase()));
                }
            }
        }
        if let Some(va) = child(rpr, "vertAlign") {
            p.insert(
                "vert".into(),
                Value::String(va.attribute((W, "val")).unwrap_or("").to_string()),
            );
        }
    }
    if let Some(ppr) = ppr {
        if let Some(jc) = child(ppr, "jc") {
            let v = jc.attribute((W, "val")).unwrap_or("");
            let mapped = match v {
                "both" | "distribute" => "justify",
                "start" => "left",
                "end" => "right",
                other => other,
            };
            p.insert("align".into(), Value::String(mapped.to_string()));
        }
        if let Some(sp) = child(ppr, "spacing") {
            for attr in ["before", "after"] {
                if let Some(n) = num_attr(sp, attr) {
                    p.insert(attr.into(), Value::from(n / 20.0));
                }
            }
            if let Some(line) = num_attr(sp, "line") {
                let rule = sp.attribute((W, "lineRule")).unwrap_or("auto");
                if rule == "auto" {
                    p.insert(
                        "line".into(),
                        Value::from((line / 240.0 * 1000.0).round() / 1000.0),
                    );
                    p.remove("line_pt");
                } else {
                    p.insert("line_pt".into(), Value::from(line / 20.0));
                    p.remove("line");
                }
            }
        }
        if let Some(ind) = child(ppr, "ind") {
            for (attr, key) in [
                ("left", "indent_left"),
                ("start", "indent_left"),
                ("right", "indent_right"),
                ("end", "indent_right"),
                ("firstLine", "first_line"),
                ("hanging", "hanging"),
            ] {
                if let Some(n) = num_attr(ind, attr) {
                    p.insert(key.into(), Value::from(n / 20.0));
                }
            }
        }
        if let Some(shd) = child(ppr, "shd") {
            let fill = shd.attribute((W, "fill")).unwrap_or("auto");
            if fill.to_lowercase() != "auto" && fill.to_lowercase() != "ffffff" {
                p.insert("shade".into(), Value::String(fill.to_uppercase()));
            }
        }
    }
    p
}

fn hf_text(z: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, part: &str) -> Vec<Value> {
    let Ok(text) = read_part(z, part) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for para in doc.descendants().filter(|n| n.has_tag_name((W, "p"))) {
        let mut bits = String::new();
        for el in para.descendants() {
            if el.has_tag_name((W, "fldSimple"))
                && el
                    .attribute((W, "instr"))
                    .map(|i| i.to_uppercase().contains("PAGE"))
                    .unwrap_or(false)
            {
                bits.push_str("{PAGE}");
            } else if el.has_tag_name((W, "instrText"))
                && el
                    .text()
                    .map(|t| t.to_uppercase().contains("PAGE"))
                    .unwrap_or(false)
            {
                bits.push_str("{PAGE}");
            } else if el.has_tag_name((W, "t")) {
                if let Some(t) = el.text() {
                    // skip text inside a fldSimple (cached field result)
                    let inside_field = el.ancestors().any(|a| a.has_tag_name((W, "fldSimple")));
                    if !inside_field {
                        bits.push_str(t);
                    }
                }
            }
        }
        let jc = para
            .children()
            .find(|c| c.has_tag_name((W, "pPr")))
            .and_then(|p| child(p, "jc"))
            .and_then(|j| j.attribute((W, "val")))
            .unwrap_or("left");
        let text = bits.trim().to_string();
        if !text.is_empty() {
            lines.push(json!({ "text": text, "align": jc }));
        }
    }
    // drop the cached digit after a PAGE field
    let re = fancy_regex::Regex::new(r"\{PAGE\}\s*\d+").unwrap();
    for ln in lines.iter_mut() {
        if let Some(t) = ln["text"].as_str() {
            let cleaned = re.replace_all(t, "{PAGE}").to_string();
            ln["text"] = Value::String(cleaned);
        }
    }
    lines
}

fn page_name(wmm: f64, hmm: f64) -> String {
    let (a, b) = if wmm < hmm { (wmm, hmm) } else { (hmm, wmm) };
    for (name, (x, y)) in [
        ("A4", (210.0, 297.0)),
        ("Letter", (215.9, 279.4)),
        ("A5", (148.0, 210.0)),
        ("Legal", (215.9, 355.6)),
        ("B5", (176.0, 250.0)),
    ] {
        if (a - x).abs() < 2.0 && (b - y).abs() < 2.0 {
            return name.to_string();
        }
    }
    format!("{}×{} mm", wmm.round() as i64, hmm.round() as i64)
}

fn engine_styles() -> &'static std::collections::HashMap<String, Map<String, Value>> {
    static E: std::sync::OnceLock<std::collections::HashMap<String, Map<String, Value>>> =
        std::sync::OnceLock::new();
    E.get_or_init(|| {
        let xml = tex2word_backend::templates::load_styles_xml();
        let text = String::from_utf8_lossy(&xml).into_owned();
        let Ok(doc) = roxmltree::Document::parse(&text) else {
            return std::collections::HashMap::new();
        };
        let empty = json!({});
        let mut m = std::collections::HashMap::new();
        for s in doc.descendants().filter(|n| n.has_tag_name((W, "style"))) {
            if let Some(sid) = s.attribute((W, "styleId")) {
                m.insert(
                    sid.to_string(),
                    props(child(s, "pPr"), child(s, "rPr"), &empty),
                );
            }
        }
        m
    })
}

/// The effective look of the styles tex2word uses, the page and the
/// headers/footers of any template `.docx`.
pub fn styles_summary(docx: &[u8]) -> Result<Value, TemplateError> {
    let cursor = std::io::Cursor::new(docx);
    let mut z = zip::ZipArchive::new(cursor)
        .map_err(|e| TemplateError(format!("not a readable Word file: {e}")))?;
    let names: std::collections::HashSet<String> = z.file_names().map(|n| n.to_string()).collect();
    if !names.contains("word/styles.xml") {
        return Err(TemplateError(
            "this .docx has no styles (word/styles.xml)".into(),
        ));
    }
    let styles_text = read_part(&mut z, "word/styles.xml")?;
    let root = roxmltree::Document::parse(&styles_text)
        .map_err(|e| TemplateError(format!("not a readable Word file: {e}")))?;
    let theme = theme_of(&mut z);

    let dd = root
        .descendants()
        .find(|n| n.has_tag_name((W, "docDefaults")));
    let dppr = dd.and_then(|d| {
        d.children()
            .find(|c| c.has_tag_name((W, "pPrDefault")))
            .and_then(|c| child(c, "pPr"))
    });
    let drpr = dd.and_then(|d| {
        d.children()
            .find(|c| c.has_tag_name((W, "rPrDefault")))
            .and_then(|c| child(c, "rPr"))
    });
    let mut defaults = props(dppr, drpr, &theme);
    if !defaults.contains_key("font") {
        if let Some(minor) = theme["minor"].as_str() {
            defaults.insert("font".into(), Value::String(minor.to_string()));
        }
    }
    defaults
        .entry("size".to_string())
        .or_insert_with(|| Value::from(10.0));

    let root_el = root.root_element();
    let mut by_id: std::collections::HashMap<String, roxmltree::Node> =
        std::collections::HashMap::new();
    let mut by_name: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for s in root_el.children().filter(|c| c.has_tag_name((W, "style"))) {
        let Some(sid) = s.attribute((W, "styleId")) else {
            continue;
        };
        by_id.insert(sid.to_string(), s);
        if let Some(n) = child(s, "name").and_then(|n| n.attribute((W, "val"))) {
            by_name
                .entry(n.to_lowercase())
                .or_insert_with(|| sid.to_string());
        }
    }
    let default_para = by_id
        .iter()
        .find(|(_, s)| {
            s.attribute((W, "type")) == Some("paragraph")
                && matches!(s.attribute((W, "default")), Some("1") | Some("true"))
        })
        .map(|(sid, _)| sid.clone())
        .unwrap_or_else(|| "Normal".to_string());

    /// The style's properties laid over those of the styles it is based on.
    fn effective(
        sid: &str,
        by_id: &std::collections::HashMap<String, roxmltree::Node>,
        theme: &Value,
    ) -> Map<String, Value> {
        let mut chain: Vec<roxmltree::Node> = Vec::new();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut next = Some(sid);
        while let Some(id) = next.filter(|id| seen.len() < MAX_STYLE_CHAIN && seen.insert(*id)) {
            let Some(s) = by_id.get(id) else { break };
            chain.push(*s);
            next = child(*s, "basedOn").and_then(|b| b.attribute((W, "val")));
        }
        let mut merged = Map::new();
        for s in chain.into_iter().rev() {
            for (k, v) in props(child(s, "pPr"), child(s, "rPr"), theme) {
                merged.insert(k, v);
            }
        }
        merged
    }

    let mut styles = Map::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let engine = engine_styles();
    let normal_id = if by_id.contains_key("Normal") {
        "Normal".to_string()
    } else {
        default_para
    };
    for sid in ENGINE_STYLES {
        let is_char = sid == "Hyperlink";
        let mut base = if is_char {
            Map::new()
        } else {
            defaults.clone()
        };
        if by_id.contains_key(sid) {
            let eff = effective(sid, &by_id, &theme);
            base.insert("label".into(), Value::String(style_label(sid).into()));
            base.insert("defined".into(), Value::Bool(true));
            base.insert("id".into(), Value::String(sid.into()));
            for (k, v) in eff {
                base.insert(k, v);
            }
            styles.insert(sid.to_string(), Value::Object(base));
            continue;
        }
        let alias = by_name.get(style_name(sid));
        if let Some(a) = alias {
            if sid != "Normal" {
                warnings.push(format!(
                    "Its “{}” style has the id “{}”, but tex2word looks for “{}”, so the converted document uses tex2word's own {} style.",
                    style_name(sid), a, sid, style_label(sid)
                ));
            }
        }
        missing.push(sid.to_string());
        if let Some(own) = engine.get(sid) {
            for (k, v) in own {
                base.insert(k.clone(), v.clone());
            }
        }
        if !is_char && by_id.contains_key(&normal_id) {
            let normal = effective(&normal_id, &by_id, &theme);
            // normal first, then engine definitions win
            let mut layer = normal;
            if let Some(own) = engine.get(sid) {
                for (k, v) in own {
                    layer.insert(k.clone(), v.clone());
                }
            }
            for (k, v) in layer {
                base.insert(k, v);
            }
        }
        base.insert("label".into(), Value::String(style_label(sid).into()));
        base.insert("defined".into(), Value::Bool(false));
        styles.insert(sid.to_string(), Value::Object(base));
    }

    let mut page = json!({
        "width_mm": 210.0, "height_mm": 297.0,
        "margins_mm": { "top": 25.4, "right": 25.4, "bottom": 25.4, "left": 25.4 },
        "size": "A4", "from_template": false,
    });
    let mut headers: Vec<Value> = Vec::new();
    if names.contains("word/document.xml") {
        let doc_text = read_part(&mut z, "word/document.xml")?;
        if let Ok(doc) = roxmltree::Document::parse(&doc_text) {
            let sect = doc
                .root_element()
                .children()
                .find(|c| c.has_tag_name((W, "body")))
                .map(|body| {
                    body.children()
                        .filter(|c| c.has_tag_name((W, "sectPr")))
                        .last()
                })
                .flatten();
            if let Some(sect) = sect {
                if let Some(pgsz) = child(sect, "pgSz") {
                    if let (Some(wv), Some(hv)) = (num_attr(pgsz, "w"), num_attr(pgsz, "h")) {
                        let wmm = wv / CM * 10.0;
                        let hmm = hv / CM * 10.0;
                        let po = page.as_object_mut().unwrap();
                        po.insert("width_mm".into(), Value::from((wmm * 10.0).round() / 10.0));
                        po.insert("height_mm".into(), Value::from((hmm * 10.0).round() / 10.0));
                        po.insert("from_template".into(), Value::Bool(true));
                        po.insert("size".into(), Value::String(page_name(wmm, hmm)));
                        po.insert("landscape".into(), Value::Bool(wmm > hmm));
                    }
                }
                if let Some(pgmar) = child(sect, "pgMar") {
                    let mut mm = Map::new();
                    for k in ["top", "right", "bottom", "left"] {
                        mm.insert(
                            k.into(),
                            Value::from(
                                (num_attr(pgmar, k).unwrap_or(0.0) / CM * 10.0 * 10.0).round()
                                    / 10.0,
                            ),
                        );
                    }
                    let po = page.as_object_mut().unwrap();
                    po.insert("margins_mm".into(), Value::Object(mm));
                    po.insert("from_template".into(), Value::Bool(true));
                }
                // header/footer references
                let mut rels: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();
                if names.contains("word/_rels/document.xml.rels") {
                    let rel_text = read_part(&mut z, "word/_rels/document.xml.rels")?;
                    if let Ok(rdoc) = roxmltree::Document::parse(&rel_text) {
                        for r_ in rdoc
                            .descendants()
                            .filter(|n| n.has_tag_name((PKG, "Relationship")))
                        {
                            rels.insert(
                                r_.attribute("Id").unwrap_or("").to_string(),
                                r_.attribute("Target").unwrap_or("").to_string(),
                            );
                        }
                    }
                }
                for ref_el in sect.children() {
                    let local = ref_el.tag_name().name().to_string();
                    let kind = match local.as_str() {
                        "headerReference" => "header",
                        "footerReference" => "footer",
                        _ => continue,
                    };
                    let rid = ref_el.attribute((R_NS, "id")).unwrap_or("");
                    let target = rels.get(rid).cloned().unwrap_or_default();
                    if target.is_empty() {
                        continue;
                    }
                    let part = format!("word/{}", target.rsplit('/').next().unwrap_or(&target));
                    if names.contains(&part) {
                        for line in hf_text(&mut z, &part) {
                            let mut obj = line.as_object().cloned().unwrap_or_default();
                            obj.insert("kind".into(), Value::String(kind.into()));
                            obj.insert(
                                "type".into(),
                                Value::String(
                                    ref_el.attribute((W, "type")).unwrap_or("default").into(),
                                ),
                            );
                            headers.push(Value::Object(obj));
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "styles": styles, "page": page, "headers": headers,
        "missing": missing, "warnings": warnings,
        "theme": { "major": theme["major"], "minor": theme["minor"] },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_generate_valid_docx() {
        for spec in builtins() {
            let data = builtin_docx(spec.id).unwrap();
            assert!(data.len() > 3000, "{} too small", spec.id);
            let c = std::io::Cursor::new(&data);
            let mut z = zip::ZipArchive::new(c).unwrap();
            for name in [
                "[Content_Types].xml",
                "word/document.xml",
                "word/styles.xml",
                "docProps/core.xml",
            ] {
                assert!(
                    z.file_names().any(|n| n == name),
                    "{}: {} missing",
                    spec.id,
                    name
                );
            }
            // styles summary of our own output round-trips
            let s = styles_summary(&data).unwrap();
            let styles = s["styles"].as_object().unwrap();
            assert!(styles.len() == ENGINE_STYLES.len());
            assert!(
                styles["Title"]["defined"].as_bool().unwrap(),
                "{} Title defined",
                spec.id
            );
            assert!(
                styles["Normal"]["size"].as_f64().is_some(),
                "{} Normal size",
                spec.id
            );
            let page = &s["page"];
            assert!(
                page["from_template"].as_bool().unwrap(),
                "{} page from template",
                spec.id
            );
            assert_eq!(page["size"].as_str().unwrap(), spec.page);
        }
    }

    #[test]
    fn default_docx_uses_engine_styles() {
        let data = default_docx();
        let c = std::io::Cursor::new(&data);
        let mut z = zip::ZipArchive::new(c).unwrap();
        let mut styles = String::new();
        use std::io::Read;
        z.by_name("word/styles.xml")
            .unwrap()
            .read_to_string(&mut styles)
            .unwrap();
        assert_eq!(
            styles.as_bytes(),
            &tex2word_backend::templates::load_styles_xml()[..]
        );
    }

    #[test]
    fn zh_template_language_and_fonts() {
        let s = styles_summary(&builtin_docx("zh").unwrap()).unwrap();
        let normal = &s["styles"]["Normal"];
        assert_eq!(normal["east_asia"].as_str().unwrap(), "SimSun");
        assert_eq!(
            s["styles"]["Heading1"]["east_asia"].as_str().unwrap(),
            "SimHei"
        );
    }

    #[test]
    fn ieee_is_two_column_recommended() {
        let item = list_builtins()
            .into_iter()
            .find(|t| t["id"] == "ieee")
            .unwrap();
        assert_eq!(item["recommended"]["columns"], 2);
        let s = styles_summary(&builtin_docx("ieee").unwrap()).unwrap();
        assert_eq!(s["page"]["size"], "Letter");
        assert!(s["styles"]["Heading1"]["small_caps"].as_bool().unwrap());
    }

    #[test]
    fn unreadable_docx_is_an_error() {
        assert!(styles_summary(b"not a zip").is_err());
        assert!(template_docx("nope").is_err());
    }

    fn docx_with_styles(styles: &str) -> Vec<u8> {
        zip_files(&[("word/styles.xml".into(), styles.into())])
    }

    const W_NS: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";

    #[test]
    fn corrupt_parts_are_errors_not_panics() {
        let mut data = docx_with_styles(&format!("<w:styles {W_NS}/>"));
        // damage the stored checksum of the part (local and central records)
        let crc_at = data.windows(4).position(|w| w == b"PK\x01\x02").unwrap() + 16;
        for i in [14, crc_at] {
            data[i] ^= 0xff;
        }
        assert!(styles_summary(&data).is_err());
    }

    #[test]
    fn a_very_long_style_chain_is_cut_off() {
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(|| {
                let mut xml = format!("<w:styles {W_NS}>");
                for i in 0..20_000 {
                    xml.push_str(&format!(
                        "<w:style w:styleId=\"S{i}\"><w:basedOn w:val=\"S{}\"/></w:style>",
                        i + 1
                    ));
                }
                xml.push_str("<w:style w:styleId=\"Normal\"><w:basedOn w:val=\"S0\"/></w:style>");
                xml.push_str("</w:styles>");
                assert!(styles_summary(&docx_with_styles(&xml)).is_ok());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn deeply_nested_xml_is_refused() {
        let xml = format!(
            "<w:styles {W_NS}>{}{}</w:styles>",
            "<w:a>".repeat(100_000),
            "</w:a>".repeat(100_000)
        );
        assert!(styles_summary(&docx_with_styles(&xml)).is_err());
        // self-closing siblings and `>` in attributes do not count as nesting
        let flat = "<a b=\">/\"/><!-- <a> -->".repeat(1000);
        assert!(!nests_too_deep(&flat));
    }
}
