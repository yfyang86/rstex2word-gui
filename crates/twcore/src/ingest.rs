//! Ingestion — a port of `app/ingest.py`: build projects from Markdown, an
//! arXiv source bundle, or an uploaded `.zip`/`.tar(.gz)` archive.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::OnceLock;

use fancy_regex::Regex;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IngestError(pub String);

/// Over-the-limit errors map to HTTP 413 (with a hint at the config knob).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IngestTooLarge(pub String);

// ── Markdown → LaTeX ───────────────────────────────────────────────────────

pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '&' => out.push_str("\\&"),
            '%' => out.push_str("\\%"),
            '$' => out.push_str("\\$"),
            '#' => out.push_str("\\#"),
            '_' => out.push_str("\\_"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            c => out.push(c),
        }
    }
    out
}

fn heading_cmd(level: u32) -> &'static str {
    match level {
        1 => "section",
        2 => "subsection",
        3 => "subsubsection",
        4 => "paragraph",
        _ => "subparagraph",
    }
}

const PREAMBLE: &str = "\\documentclass{article}\n\\usepackage{amsmath,amssymb}\n\\usepackage{graphicx}\n\\usepackage[normalem]{ulem}\n\\usepackage{hyperref}\n";

// Math is extracted *before* Markdown parsing and restored *after*, so its
// LaTeX is never Markdown-escaped and every common delimiter is recognised.
fn math_scan_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)(?P<fence>^[ \t]*(?P<f>`{3,}|~{3,})[^\n]*\n[\s\S]*?^[ \t]*(?P=f)[^\n]*$)|(?P<code>`+[^`\n]*`+)|(?P<dd>(?<!\\)\$\$(?P<dd_c>[\s\S]+?)\$\$)|(?P<db>\\\[(?P<db_c>[\s\S]+?)\\\])|(?P<ip>\\\((?P<ip_c>[\s\S]+?)\\\))|(?P<is>(?<!\\)\$(?!\s)(?P<is_c>(?:[^$\\]|\\.)+?)(?<!\s)\$)",
        )
        .unwrap()
    })
}

fn math_token(i: usize) -> String {
    format!("ZtexwordmathZ{i}Z")
}

/// Replace math spans with opaque tokens; returns (text, [(is_display, latex)]).
fn protect_math(markdown: &str) -> (String, Vec<(bool, String)>) {
    let mut spans: Vec<(bool, String)> = Vec::new();
    let mut out = String::with_capacity(markdown.len());
    let mut pos = 0usize;
    for m in math_scan_re().find_iter(markdown).flatten() {
        out.push_str(&markdown[pos..m.start()]);
        pos = m.end();
        let whole = m.as_str().to_string();
        let groups = math_scan_re().captures(whole.as_str()).ok().flatten();
        let get = |name: &str| {
            groups
                .as_ref()
                .and_then(|c| c.name(name))
                .map(|g| g.as_str().to_string())
        };
        if get("fence").is_some() || get("code").is_some() {
            out.push_str(&whole); // leave code exactly as written
            continue;
        }
        let (display, content) = if let Some(c) = get("dd_c") {
            (true, c)
        } else if let Some(c) = get("db_c") {
            (true, c)
        } else if let Some(c) = get("ip_c") {
            (false, c)
        } else if let Some(c) = get("is_c") {
            (false, c)
        } else {
            out.push_str(&whole);
            continue;
        };
        out.push_str(&math_token(spans.len()));
        spans.push((display, content.trim().to_string()));
    }
    out.push_str(&markdown[pos..]);
    (out, spans)
}

fn restore_math(latex: &str, spans: &[(bool, String)]) -> String {
    let mut out = latex.to_string();
    for (i, (display, content)) in spans.iter().enumerate() {
        let repl = if *display {
            format!("\\begin{{equation}}\n{content}\n\\end{{equation}}")
        } else {
            format!("${content}$")
        };
        out = out.replace(&math_token(i), &repl);
    }
    out
}

/// Render the (math-protected) markdown through a tag-depth machine.
fn render_markdown_body(protected: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    let parser = Parser::new_ext(protected, opts);

    let mut out = String::new();
    let mut inline: Vec<String> = vec![String::new()]; // inline buffer stack
    let mut list_stack: Vec<bool> = Vec::new(); // ordered?
    let mut table_aligns: Vec<char> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut table_cells: Vec<String> = Vec::new();
    let mut in_code_block = false; // verbatim content stays raw (no escaping)

    macro_rules! flush_inline {
        ($sep:expr) => {{
            let buf = inline.last_mut().unwrap();
            out.push_str(buf.trim());
            out.push_str($sep);
            buf.clear();
        }};
    }

    for ev in parser {
        // a block opening inside a tight list item must not overtake the
        // item's own text, which is still in the inline buffer
        if matches!(
            ev,
            Event::Start(Tag::List(_) | Tag::CodeBlock(_) | Tag::BlockQuote(_))
        ) && !inline.last().unwrap().trim().is_empty()
        {
            flush_inline!("\n");
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    out.push_str(&format!("\\{}{{", heading_cmd(level as u32)));
                }
                Tag::List(Some(_)) => {
                    list_stack.push(true);
                    out.push_str("\\begin{enumerate}\n");
                }
                Tag::List(None) => {
                    list_stack.push(false);
                    out.push_str("\\begin{itemize}\n");
                }
                Tag::Item => out.push_str("\\item "),
                Tag::BlockQuote(_) => out.push_str("\\begin{quote}\n"),
                Tag::CodeBlock(_) => {
                    in_code_block = true;
                    out.push_str("\\begin{verbatim}\n")
                }
                Tag::Emphasis => inline.last_mut().unwrap().push_str("\\textit{"),
                Tag::Strong => inline.last_mut().unwrap().push_str("\\textbf{"),
                Tag::Strikethrough => inline.last_mut().unwrap().push_str("\\sout{"),
                Tag::Link { dest_url, .. } => {
                    inline
                        .last_mut()
                        .unwrap()
                        .push_str(&format!("\\href{{{}}}", dest_url));
                    inline.last_mut().unwrap().push('{');
                    inline.push(String::new());
                }
                Tag::Image { dest_url, .. } => {
                    inline.last_mut().unwrap().push_str(&format!(
                        "\\includegraphics[width=\\linewidth]{{{dest_url}}}"
                    ));
                }
                Tag::Table(aligns) => {
                    table_aligns = aligns
                        .iter()
                        .map(|a| match a {
                            pulldown_cmark::Alignment::Center => 'c',
                            pulldown_cmark::Alignment::Right => 'r',
                            _ => 'l',
                        })
                        .collect();
                    table_rows.clear();
                }
                Tag::TableRow => table_cells.clear(),
                Tag::TableCell => {}
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => flush_inline!("\n\n"),
                TagEnd::Heading(_) => {
                    let buf = inline.last_mut().unwrap();
                    out.push_str(buf.trim());
                    out.push_str("}\n\n");
                    buf.clear();
                }
                TagEnd::List(_) => {
                    let was_ordered = list_stack.pop().unwrap_or(false);
                    out.push_str(if was_ordered {
                        "\\end{enumerate}\n\n"
                    } else {
                        "\\end{itemize}\n\n"
                    });
                }
                TagEnd::Item => {
                    let buf = inline.last_mut().unwrap();
                    let t = buf.trim().to_string();
                    buf.clear();
                    out.push_str(&t);
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                TagEnd::BlockQuote(_) => out.push_str("\\end{quote}\n\n"),
                TagEnd::CodeBlock => {
                    in_code_block = false;
                    out.push_str("\n\\end{verbatim}\n\n")
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    inline.last_mut().unwrap().push('}');
                }
                TagEnd::Link => {
                    let inner = inline.pop().unwrap();
                    inline.last_mut().unwrap().push_str(&inner);
                    inline.last_mut().unwrap().push('}');
                }
                TagEnd::Image => {}
                TagEnd::Table => {
                    let colspec: String = if table_aligns.is_empty() {
                        "l".to_string()
                    } else {
                        table_aligns.iter().collect()
                    };
                    out.push_str("\\begin{center}\n");
                    out.push_str(&format!("\\begin{{tabular}}{{{colspec}}}\n\\hline\n"));
                    for (i, r) in table_rows.iter().enumerate() {
                        out.push_str(&r.join(" & "));
                        out.push_str(" \\\\\n");
                        if i == 0 {
                            out.push_str("\\hline\n");
                        }
                    }
                    out.push_str("\\hline\n\\end{tabular}\n\\end{center}\n\n");
                }
                // the header's cells have no TableRow of their own
                TagEnd::TableHead => table_rows.push(std::mem::take(&mut table_cells)),
                TagEnd::TableRow => {
                    table_rows.push(std::mem::take(&mut table_cells));
                }
                TagEnd::TableCell => {
                    let cell = inline.last_mut().unwrap().trim().to_string();
                    inline.last_mut().unwrap().clear();
                    table_cells.push(cell);
                }
                _ => {}
            },
            Event::Text(t) => {
                if in_code_block {
                    out.push_str(&t);
                } else {
                    inline.last_mut().unwrap().push_str(&esc(&t));
                }
            }
            Event::Code(t) => {
                inline
                    .last_mut()
                    .unwrap()
                    .push_str(&format!("\\texttt{{{}}}", esc(&t)));
            }
            Event::SoftBreak => inline.last_mut().unwrap().push('\n'),
            Event::HardBreak => inline.last_mut().unwrap().push_str("\\\\\n"),
            Event::Rule => {
                out.push_str("\\begin{center}\\rule{0.5\\linewidth}{0.4pt}\\end{center}\n\n")
            }
            Event::Html(h) => inline.last_mut().unwrap().push_str(&esc(&h)),
            Event::InlineHtml(h) => inline.last_mut().unwrap().push_str(&esc(&h)),
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
            Event::TaskListMarker(_) => {}
        }
    }
    // any trailing inline (loose text outside blocks) — dropped like upstream
    out
}

pub fn markdown_to_latex(markdown: &str, title: Option<&str>) -> String {
    let (protected, spans) = protect_math(markdown);
    let body = render_markdown_body(&protected);
    let mut head = PREAMBLE.to_string();
    if let Some(t) = title {
        head.push_str(&format!("\\title{{{}}}\n", esc(t)));
    }
    head.push_str("\\begin{document}\n");
    if title.is_some() {
        head.push_str("\\maketitle\n");
    }
    restore_math(&format!("{head}{body}\\end{{document}}\n"), &spans)
}

/// Project files for a Markdown import: converted `main.tex` + the source.
pub fn from_markdown(name: &str, markdown: &str) -> Result<BTreeMap<String, String>, IngestError> {
    if markdown.trim().is_empty() {
        return Err(IngestError("markdown is empty".into()));
    }
    let mut files = BTreeMap::new();
    files.insert(
        "main.tex".to_string(),
        markdown_to_latex(markdown, Some(name)),
    );
    files.insert("source.md".to_string(), markdown.to_string());
    Ok(files)
}

// ── Archives (zip / tar.gz / tar.bz2 / tar / single gzip) ──────────────────

const TEXT_EXT: [&str; 6] = [".tex", ".bib", ".bbl", ".cls", ".sty", ".tikz"];
const TEXT_EXT_TXT: &str = ".txt";
const ASSET_EXT: [&str; 9] = [
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".pdf", ".eps",
];

fn safe_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    for seg in name.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        segs.push(seg);
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("/"))
    }
}

fn ext_of(name: &str) -> String {
    name.rfind('.')
        .map(|i| name[i..].to_lowercase())
        .unwrap_or_default()
}

fn too_large(max_bytes: u64) -> IngestTooLarge {
    IngestTooLarge(format!(
        "extracted archive exceeds {} MB (raise `[import] max_archive_mb`)",
        max_bytes / (1024 * 1024)
    ))
}

/// The files kept from an archive, with the size/count budgets applied
/// *while* reading, so a decompression bomb is never held in memory.
struct Members {
    text: BTreeMap<String, String>,
    assets: BTreeMap<String, Vec<u8>>,
    used: u64,
    count: u64,
    max_bytes: u64,
    max_files: u64,
}

impl Members {
    fn new(max_bytes: u64, max_files: u64) -> Members {
        Members {
            text: BTreeMap::new(),
            assets: BTreeMap::new(),
            used: 0,
            count: 0,
            max_bytes,
            max_files,
        }
    }

    /// Read one member if it is a kind we keep; anything else is left unread.
    fn take(&mut self, name: &str, reader: impl Read) -> Result<(), Box<dyn std::error::Error>> {
        let Some(safe) = safe_name(name).filter(|s| crate::safepath::is_safe(s)) else {
            return Ok(());
        };
        let ext = ext_of(&safe);
        let is_text = TEXT_EXT.contains(&ext.as_str()) || ext == TEXT_EXT_TXT;
        let is_asset = ASSET_EXT.contains(&ext.as_str());
        if !is_text && !is_asset {
            return Ok(()); // anything else dropped
        }
        self.count += 1;
        if self.count > self.max_files {
            return Err(IngestTooLarge(format!(
                "archive has more than {} files (raise `[import] max_archive_files`)",
                self.max_files
            ))
            .into());
        }
        // one byte past the budget is enough to know it is exceeded
        let left = self.max_bytes.saturating_sub(self.used);
        let mut bytes = Vec::new();
        reader
            .take(left.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > left {
            return Err(too_large(self.max_bytes).into());
        }
        self.used += bytes.len() as u64;
        if is_text {
            self.text
                .insert(safe, String::from_utf8_lossy(&bytes).into_owned());
        } else {
            self.assets.insert(safe, bytes);
        }
        Ok(())
    }

    fn finish(mut self) -> (BTreeMap<String, String>, BTreeMap<String, Vec<u8>>) {
        strip_common_prefix(&mut self.text, &mut self.assets);
        (self.text, self.assets)
    }
}

/// Bounds a whole decompressed stream, including what the tar reader buffers
/// itself (long-name records) and members we skip over.
struct Capped<R> {
    inner: R,
    left: u64,
    hit: std::rc::Rc<std::cell::Cell<bool>>,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 && !buf.is_empty() {
            self.hit.set(true);
            return Err(std::io::Error::other("decompressed stream too large"));
        }
        let max = buf.len().min(self.left.try_into().unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..max])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Whether `block` is a tar header, judged by its checksum (which old
/// pre-`ustar` tars carry too).
fn is_tar_header(block: &[u8]) -> bool {
    if block.len() < 512 {
        return false;
    }
    let stored = std::str::from_utf8(&block[148..156])
        .ok()
        .map(|s| s.trim_matches(|c: char| c == '\0' || c == ' '))
        .and_then(|s| u64::from_str_radix(s, 8).ok());
    let sum: u64 = block[..512]
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                *b as u64
            }
        })
        .sum();
    stored == Some(sum)
}

fn take_tar(reader: impl Read, m: &mut Members) -> Result<(), Box<dyn std::error::Error>> {
    let mut archive = tar::Archive::new(reader);
    for e in archive.entries()? {
        let e = e?;
        let kind = e.header().entry_type();
        // directories, links and devices carry no file content of their own
        if !(kind.is_file() || kind.is_gnu_sparse()) {
            continue;
        }
        // `path()` applies GNU / PAX long names, the raw header does not
        let name = e.path()?.display().to_string();
        m.take(&name, e)?;
    }
    Ok(())
}

/// A decompressed gzip / bzip2 stream: a tarball, or one `.tex` file.
fn take_compressed(decoder: impl Read, m: &mut Members) -> Result<(), Box<dyn std::error::Error>> {
    let hit = std::rc::Rc::new(std::cell::Cell::new(false));
    let cap = m.max_bytes.saturating_mul(4).saturating_add(64 << 20);
    let mut stream = Capped {
        inner: decoder,
        left: cap,
        hit: hit.clone(),
    };
    let mut head = Vec::new();
    (&mut stream).take(512).read_to_end(&mut head)?;
    let is_tar = is_tar_header(&head);
    let not_latex = head.starts_with(b"%PDF") || head.starts_with(b"%!PS");
    let body = std::io::Cursor::new(head).chain(stream);
    let result = if is_tar {
        take_tar(body, m)
    } else if not_latex {
        Err(IngestError("the download is not LaTeX source".into()).into())
    } else {
        m.take("main.tex", body)
    };
    match result {
        Err(_) if hit.get() => Err(too_large(m.max_bytes).into()),
        other => other,
    }
}

/// Strip a single shared top-level folder (upstream `_strip_common_prefix`).
fn strip_common_prefix(
    text: &mut BTreeMap<String, String>,
    assets: &mut BTreeMap<String, Vec<u8>>,
) {
    let mut tops: Vec<String> = Vec::new();
    for p in text.keys().chain(assets.keys()) {
        let top = p.split('/').next().unwrap_or(p).to_string();
        if !tops.contains(&top) {
            tops.push(top);
        }
    }
    if tops.len() != 1 {
        return;
    }
    let all_have_slash = text.keys().chain(assets.keys()).all(|p| p.contains('/'));
    if !all_have_slash {
        return;
    }
    let prefix = format!("{}/", tops[0]);
    let rekey = |p: &String| {
        p.strip_prefix(&prefix)
            .map(|s| s.to_string())
            .unwrap_or_else(|| p.clone())
    };
    *text = text.iter().map(|(k, v)| (rekey(k), v.clone())).collect();
    *assets = assets.iter().map(|(k, v)| (rekey(k), v.clone())).collect();
}

/// Extract a `.zip` / `.tar(.gz|.bz2)` / single-file `.gz` archive into
/// `(text files, binary assets)` — a port of `_extract_members`. The format
/// is told by its magic bytes, not by trying decoders in turn.
pub fn extract_members(
    data: &[u8],
    max_bytes: u64,
    max_files: u64,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, Vec<u8>>), Box<dyn std::error::Error>> {
    let mut m = Members::new(max_bytes, max_files);
    if data.starts_with(b"PK") && data.len() >= 4 {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))?;
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            if f.is_dir() {
                continue;
            }
            // the declared size is only a hint; `take` enforces the real one
            if f.size().saturating_add(m.used) > max_bytes {
                return Err(too_large(max_bytes).into());
            }
            let name = f.name().to_string();
            m.take(&name, f)?;
        }
    } else if data.starts_with(&[0x1f, 0x8b]) {
        take_compressed(flate2::read::GzDecoder::new(data), &mut m)?;
    } else if data.starts_with(b"BZh") {
        take_compressed(bzip2::read::BzDecoder::new(data), &mut m)?;
    } else if is_tar_header(data) {
        take_tar(data, &mut m)?;
    } else {
        return Err("not a zip, tar, or gzip archive".into());
    }
    Ok(m.finish())
}

/// `(project_name, text, assets, main_path)` from an uploaded archive.
pub fn from_archive(
    name: Option<&str>,
    filename: &str,
    data: &[u8],
    max_bytes: u64,
    max_files: u64,
) -> Result<
    (
        String,
        BTreeMap<String, String>,
        BTreeMap<String, Vec<u8>>,
        String,
    ),
    Box<dyn std::error::Error>,
> {
    if data.len() as u64 > max_bytes {
        return Err(IngestTooLarge(format!(
            "archive is larger than {} MB (raise `[import] max_archive_mb`)",
            max_bytes / (1024 * 1024)
        ))
        .into());
    }
    let (mut text, assets) = extract_members(data, max_bytes, max_files)?;
    if text.is_empty() {
        return Err(IngestError("no LaTeX files found in the archive".into()).into());
    }
    // arXiv sources often ship only the compiled .bbl; the References
    // panel, the KG and conversions want a .bib — synthesize one
    if let Some((path, content)) = crate::bibtex::bib_from_bbl_if_missing(&text) {
        text.insert(path, content);
    }
    let main = crate::projects::pick_main(&text)
        .ok_or_else(|| IngestError("no .tex file in the bundle".into()))?;
    let mut project_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_default();
    if project_name.is_empty() {
        for suffix in [".tar.gz", ".tgz", ".tar.bz2", ".tar", ".zip", ".gz", ".tex"] {
            if let Some(stripped) = filename.strip_suffix(suffix) {
                project_name = stripped.to_string();
                break;
            }
        }
        if project_name.is_empty() {
            project_name = filename.to_string();
        }
    }
    Ok((project_name, text, assets, main))
}

// ── arXiv ──────────────────────────────────────────────────────────────────

fn arxiv_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:arxiv:)?\s*(?P<id>\d{4}\.\d{4,5}(?:v\d+)?|[a-z\-]+(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)$").unwrap()
    })
}

pub fn normalize_arxiv_id(raw: &str) -> Result<String, IngestError> {
    let m = arxiv_id_re().captures(raw.trim()).ok().flatten();
    match m.and_then(|c| c.name("id").map(|g| g.as_str().to_string())) {
        Some(id) => Ok(id.to_lowercase()),
        None => Err(IngestError(
            "please give a valid arXiv id (e.g. 2301.12345 or hep-th/9901001)".into(),
        )),
    }
}

/// `(arxiv_id, text files, assets, main_path)` for an arXiv paper.
pub fn from_arxiv(
    arxiv_id: &str,
    max_bytes: u64,
    max_files: u64,
) -> Result<
    (
        String,
        BTreeMap<String, String>,
        BTreeMap<String, Vec<u8>>,
        String,
    ),
    Box<dyn std::error::Error>,
> {
    let norm = normalize_arxiv_id(arxiv_id)?;
    let url = format!("https://arxiv.org/e-print/{norm}");
    let client = crate::net::http_client(std::time::Duration::from_secs(60));
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| IngestError(format!("arXiv download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(IngestError(format!("arXiv download failed: HTTP {}", resp.status())).into());
    }
    let mut data = Vec::new();
    resp.take(max_bytes.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|e| IngestError(format!("arXiv download failed: {e}")))?;
    if data.len() as u64 > max_bytes {
        return Err(IngestTooLarge(format!(
            "arXiv source exceeds {} MB (raise `[import] max_archive_mb`)",
            max_bytes / (1024 * 1024)
        ))
        .into());
    }
    let (_name, text, assets, main) =
        from_archive(Some(&norm), &norm, &data, max_bytes, max_files)?;
    Ok((norm, text, assets, main))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn markdown_conversion() {
        let md = "# Title Here\n\nSome **bold** and *italic* and `code` text.\n\nInline $x^2$ and display $$E=mc^2$$ plus \\(y\\) and \\[z\\].\n\n## Section Two\n\n- item one\n- item **two**\n\n1. first\n2. second\n\n> quoted text\n\n```rust\nfn main() {}\n```\n\n---\n\n| A | B |\n|---|:-:|\n| 1 | 2 |\n\n[A link](https://example.com) and an image ![alt](fig.png).\n";
        let tex = markdown_to_latex(md, Some("My Doc"));
        assert!(tex.contains("\\documentclass{article}"), "{tex}");
        assert!(tex.contains("\\title{My Doc}"));
        assert!(tex.contains("\\maketitle"));
        assert!(tex.contains("\\section{Title Here}"));
        assert!(tex.contains("\\subsection{Section Two}"));
        assert!(tex.contains("\\textbf{bold}"));
        assert!(tex.contains("\\textit{italic}"));
        assert!(tex.contains("\\texttt{code}"));
        assert!(tex.contains("$x^2$"), "inline math: {tex}");
        assert!(tex.contains("\\begin{equation}\nE=mc^2"), "{tex}");
        assert!(tex.contains("$y$"), "escaped-paren math");
        assert!(tex.contains("\\begin{equation}\nz"), "{tex}");
        assert!(tex.contains("\\begin{itemize}"));
        assert!(tex.contains("\\item item one"));
        assert!(tex.contains("\\begin{enumerate}"));
        assert!(tex.contains("\\begin{quote}"));
        assert!(tex.contains("\\begin{verbatim}"));
        assert!(tex.contains("fn main() {}"));
        assert!(tex.contains("\\rule{0.5"));
        assert!(tex.contains("\\begin{tabular}{lc}"), "table aligns: {tex}");
        assert!(tex.contains("1 & 2"));
        assert!(tex.contains("\\href{https://example.com}"));
        assert!(tex.contains("\\includegraphics[width=\\linewidth]{fig.png}"));
        // markdown specials escaped in text
        assert!(!tex.contains("100% sure"), "no raw % in body");
    }

    #[test]
    fn math_protection_keeps_code() {
        let md = "text `$x$` stays code, and $$m$$ is math.\n\n```\ncode $not math$\n```\n";
        let (protected, spans) = protect_math(md);
        assert!(protected.contains("`$x$`"), "inline code untouched");
        assert!(protected.contains("code $not math$"), "fence untouched");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], (true, "m".to_string()));
    }

    #[test]
    fn from_markdown_files() {
        let files = from_markdown("demo", "# H\n\nbody").unwrap();
        assert_eq!(files.len(), 2);
        assert!(files["main.tex"].contains("\\section{H}"));
        assert!(files["main.tex"].contains("\\title{demo}"));
        assert!(files["source.md"].contains("# H"));
        assert!(from_markdown("x", "  ").is_err());
    }

    #[test]
    fn zip_archive_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            w.start_file("paper/main.tex", opts)?;
            w.write_all(b"\\documentclass{article}\n\\begin{document}\nhi\n\\end{document}\n")?;
            w.start_file("paper/refs.bib", opts)?;
            w.write_all(b"@article{k, title={T}}")?;
            w.start_file("paper/fig.png", opts)?;
            w.write_all(&[1, 2, 3])?;
            w.start_file("paper/skip.exe", opts)?;
            w.write_all(b"nope")?;
            w.finish()?;
        }
        let (text, assets) = extract_members(buf.get_ref(), 10_000_000, 500)?;
        // shared top folder stripped; .exe dropped
        assert_eq!(
            text.keys().collect::<Vec<_>>(),
            vec!["main.tex", "refs.bib"]
        );
        assert_eq!(assets.keys().collect::<Vec<_>>(), vec!["fig.png"]);
        let (name, text, assets, main) =
            from_archive(None, "paper.zip", buf.get_ref(), 10_000_000, 500)?;
        assert_eq!(name, "paper");
        assert_eq!(main, "main.tex");
        assert_eq!(assets.len(), 1);
        Ok(())
    }

    #[test]
    fn tar_gz_archive() -> Result<(), Box<dyn std::error::Error>> {
        let mut tarbuf = Vec::new();
        {
            let mut b = tar::Builder::new(&mut tarbuf);
            let mut h = tar::Header::new_gnu();
            let data = b"\\documentclass{article} hi";
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, "doc.tex", std::io::Cursor::new(data))?;
            b.finish()?;
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &tarbuf)?;
        let gz = gz.finish()?;
        let (text, assets) = extract_members(&gz, 10_000_000, 500)?;
        assert!(text.contains_key("doc.tex"));
        assert!(assets.is_empty());
        Ok(())
    }

    #[test]
    fn limits_trip() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            for i in 0..5 {
                w.start_file(format!("f{i}.tex"), opts).unwrap();
                w.write_all(b"x").unwrap();
            }
            w.finish().unwrap();
        }
        let err = extract_members(buf.get_ref(), 1_000_000, 3).unwrap_err();
        assert!(err.to_string().contains("max_archive_files"), "{err}");
    }

    fn tar_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, name, *data).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        w.write_all(data).unwrap();
        w.finish().unwrap()
    }

    #[test]
    fn plain_tar_bz2_long_names_and_single_gzipped_tex() {
        let tex = format!("\\documentclass{{article}}\n{}", "hello ".repeat(300));
        let long = format!("figures/{}.png", "a".repeat(120));
        let tar = tar_of(&[("main.tex", tex.as_bytes()), (&long, b"x")]);
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        bz.write_all(&tar).unwrap();
        for data in [tar.clone(), gz(&tar), bz.finish().unwrap()] {
            let (text, assets) = extract_members(&data, 1 << 20, 10).unwrap();
            assert_eq!(text["main.tex"], tex);
            assert!(assets.contains_key(&long), "{:?}", assets.keys());
        }
        // arXiv serves a single-file paper as one gzipped .tex
        let (text, _) = extract_members(&gz(tex.as_bytes()), 1 << 20, 10).unwrap();
        assert_eq!(text["main.tex"], tex);
        assert!(extract_members(&gz(b"%PDF-1.5 ..."), 1 << 20, 10).is_err());
        assert!(extract_members(b"just some text", 1 << 20, 10).is_err());
    }

    #[test]
    fn oversized_members_stop_at_the_budget() {
        let big = vec![b'a'; 3 << 20];
        let mut zip = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut zip);
            w.start_file("a.tex", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(&big).unwrap();
            w.finish().unwrap();
        }
        for data in [zip.into_inner(), gz(&tar_of(&[("a.tex", &big)])), gz(&big)] {
            let err = extract_members(&data, 1 << 20, 10).unwrap_err();
            assert!(err.downcast_ref::<IngestTooLarge>().is_some(), "{err}");
        }
        // a stream far past the budget is cut off even when nothing is kept
        let huge = vec![0u8; 80 << 20];
        let err = extract_members(&gz(&tar_of(&[("x.dat", &huge)])), 1 << 20, 10).unwrap_err();
        assert!(err.downcast_ref::<IngestTooLarge>().is_some(), "{err}");
    }

    #[test]
    fn unsafe_member_names_are_dropped() {
        let tar = tar_of(&[
            ("main.tex", b"x"),
            (".git/hooks/a.tex", b"x"),
            ("C:/b.tex", b"x"),
        ]);
        let (text, _) = extract_members(&tar, 1 << 20, 10).unwrap();
        assert_eq!(text.keys().collect::<Vec<_>>(), vec!["main.tex"]);
    }

    #[test]
    fn markdown_table_header_and_nested_list() {
        let tex = markdown_to_latex(
            "| Name | Score |\n|---|---|\n| a | 1 |\n\n- parent\n  - child\n",
            None,
        );
        assert!(
            tex.contains("\\hline\nName & Score \\\\\n\\hline\na & 1"),
            "{tex}"
        );
        assert!(
            tex.contains("\\item parent\n\\begin{itemize}\n\\item child\n"),
            "{tex}"
        );
    }

    #[test]
    fn arxiv_ids() {
        assert_eq!(normalize_arxiv_id("2301.12345").unwrap(), "2301.12345");
        assert_eq!(
            normalize_arxiv_id("arXiv:2301.12345v2").unwrap(),
            "2301.12345v2"
        );
        assert_eq!(
            normalize_arxiv_id("hep-th/9901001").unwrap(),
            "hep-th/9901001"
        );
        assert!(normalize_arxiv_id("not-an-id").is_err());
    }
}
