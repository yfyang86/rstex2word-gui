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
    let mut in_table_head = false;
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
                Tag::TableHead => in_table_head = true,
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
                    out.push('\n');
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
                TagEnd::TableHead => in_table_head = false,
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

/// Extract one member stream into (text, assets) with budget checks.
fn take_member(
    name: &str,
    bytes: Vec<u8>,
    text: &mut BTreeMap<String, String>,
    assets: &mut BTreeMap<String, Vec<u8>>,
    used: &mut u64,
    max_bytes: u64,
    count: &mut u64,
    max_files: u64,
) -> Result<(), IngestTooLarge> {
    let Some(safe) = safe_name(name) else {
        return Ok(());
    };
    let ext = ext_of(&safe);
    let is_text = TEXT_EXT.contains(&ext.as_str()) || ext == TEXT_EXT_TXT;
    let is_asset = ASSET_EXT.contains(&ext.as_str());
    if !is_text && !is_asset {
        return Ok(()); // anything else dropped
    }
    *count += 1;
    if *count > max_files {
        return Err(IngestTooLarge(format!(
            "archive has more than {max_files} files (raise `[import] max_archive_files`)"
        )));
    }
    *used += bytes.len() as u64;
    if *used > max_bytes {
        return Err(IngestTooLarge(format!(
            "extracted archive exceeds {} MB (raise `[import] max_archive_mb`)",
            max_bytes / (1024 * 1024)
        )));
    }
    if is_text {
        text.insert(safe, String::from_utf8_lossy(&bytes).into_owned());
    } else {
        assets.insert(safe, bytes);
    }
    Ok(())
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
/// `(text files, binary assets)` — a port of `_extract_members`.
pub fn extract_members(
    data: &[u8],
    max_bytes: u64,
    max_files: u64,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, Vec<u8>>), Box<dyn std::error::Error>> {
    let mut text = BTreeMap::new();
    let mut assets = BTreeMap::new();
    let mut used = 0u64;
    let mut count = 0u64;

    let is_zip = data.len() >= 4 && &data[..2] == b"PK";
    if is_zip {
        let cursor = std::io::Cursor::new(data.to_vec());
        let mut zip = zip::ZipArchive::new(cursor)?;
        for i in 0..zip.len() {
            let mut f = zip.by_index(i)?;
            if f.is_dir() || f.size() as u64 + used > max_bytes {
                if f.size() as u64 + used > max_bytes {
                    return Err(IngestTooLarge(format!(
                        "extracted archive exceeds {} MB (raise `[import] max_archive_mb`)",
                        max_bytes / (1024 * 1024)
                    ))
                    .into());
                }
                continue;
            }
            let name = f.name().to_string();
            let mut buf = Vec::with_capacity(f.size() as usize);
            f.read_to_end(&mut buf)?;
            take_member(
                &name,
                buf,
                &mut text,
                &mut assets,
                &mut used,
                max_bytes,
                &mut count,
                max_files,
            )?;
        }
        strip_common_prefix(&mut text, &mut assets);
        return Ok((text, assets));
    }

    // tar with optional compression
    let cursor = std::io::Cursor::new(data.to_vec());
    let gz = flate2::read::GzDecoder::new(cursor);
    if gz.header().is_some() {
        let mut entries = tar::Archive::new(gz);
        entries.set_unpack_xattrs(false);
        for e in entries.entries()? {
            let mut e = e?;
            if e.header().entry_type().is_dir() {
                continue;
            }
            let name = e.header().path()?.display().to_string();
            let mut buf = Vec::new();
            e.read_to_end(&mut buf)?;
            take_member(
                &name,
                buf,
                &mut text,
                &mut assets,
                &mut used,
                max_bytes,
                &mut count,
                max_files,
            )?;
        }
        strip_common_prefix(&mut text, &mut assets);
        return Ok((text, assets));
    }
    let cursor = std::io::Cursor::new(data.to_vec());
    let bz = bzip2::read::BzDecoder::new(cursor);
    if let Ok(mut entries) = tar::Archive::new(bz).entries() {
        let mut any = false;
        for e in entries.by_ref() {
            any = true;
            let mut e = e?;
            if e.header().entry_type().is_dir() {
                continue;
            }
            let name = e.header().path()?.display().to_string();
            let mut buf = Vec::new();
            e.read_to_end(&mut buf)?;
            take_member(
                &name,
                buf,
                &mut text,
                &mut assets,
                &mut used,
                max_bytes,
                &mut count,
                max_files,
            )?;
        }
        if any {
            strip_common_prefix(&mut text, &mut assets);
            return Ok((text, assets));
        }
    }
    // plain tar
    let cursor = std::io::Cursor::new(data.to_vec());
    let mut entries = tar::Archive::new(cursor);
    let mut any = false;
    for e in entries.entries()? {
        any = true;
        let mut e = e?;
        if e.header().entry_type().is_dir() {
            continue;
        }
        let name = e.header().path()?.display().to_string();
        let mut buf = Vec::new();
        e.read_to_end(&mut buf)?;
        take_member(
            &name,
            buf,
            &mut text,
            &mut assets,
            &mut used,
            max_bytes,
            &mut count,
            max_files,
        )?;
    }
    if any {
        strip_common_prefix(&mut text, &mut assets);
        return Ok((text, assets));
    }
    // a single gzipped .tex
    let mut gz = flate2::read::GzDecoder::new(std::io::Cursor::new(data.to_vec()));
    let mut buf = Vec::new();
    if gz.read_to_end(&mut buf).is_ok() && gz.header().is_some() {
        take_member(
            "main.tex",
            buf,
            &mut text,
            &mut assets,
            &mut used,
            max_bytes,
            &mut count,
            max_files,
        )?;
        return Ok((text, assets));
    }
    Err("not a zip, tar, or gzip archive".into())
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
    let data = resp
        .bytes()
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
