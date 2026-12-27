//! Live preview engine — a port of `app/livepreview.py` (full + quick).
//!
//! **Full** re-parses the whole (instrumented) project; **quick** re-parses
//! only the chunks whose text changed, in one small synthetic document, and
//! splices their blocks into the cached IR (cross-refs recomputed over the
//! whole spliced document). Quick falls back to full — with a reason —
//! whenever a local re-parse could differ from a full one.

use crate::diffutil::diff_opcodes;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use fancy_regex::Regex;
use serde_json::{json, Value};
use tex2word_ir::{Block, Document, Inline};

use crate::preview::render_document;
use crate::sourcemap::{self, Instrumented};

const MAX_SESSIONS: usize = 8;

// Edits containing any of these can change more than their own chunk.
fn global_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|def|gdef|edef|xdef|let|(?:re)?newenvironment|newtheorem|theoremstyle|DeclareMathOperator|definecolor|colorlet|newacronym|newglossaryentry|newcounter|setcounter|addtocounter|stepcounter|refstepcounter|numberwithin|counterwithin|appendix|bibliography|printbibliography|bibliographystyle|addbibresource|nocite|maketitle|title|author|date|twocolumn|onecolumn|tableofcontents|listoffigures|listoftables|makeatletter|makeatother|usepackage|documentclass|if(?!f(?![A-Za-z@]))[A-Za-z]*|fi|else|ac|acp|acs|acl|acf|acsp|aclp|acfp|Ac|Acp|Acl|Acf|Acs|iac|Iac|sisetup|setcitestyle|bibpunct|citestyle|AtBeginDocument|AtEndDocument|acro|acrshort|acrlong|acrfull|gls|Gls|GLS|glspl|Glspl|GLSpl|glsentry[A-Za-z]*)(?![A-Za-z@])|\\begin\s*\{(?:abstract|thebibliography|multicols\*?|document)\}",
        )
        .unwrap()
    })
}

fn def_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|def|gdef|edef|xdef|let|(?:re)?newenvironment|newtheorem|theoremstyle|DeclareMathOperator|definecolor|colorlet|newacronym|newglossaryentry|newtcolorbox|newmdenv|newcounter|sisetup)(?![A-Za-z@])",
        )
        .unwrap()
    })
}

fn label_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\label\s*\{([^}]*)\}").unwrap())
}

fn bibres_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:addbibresource|bibliography)\s*(?:\[[^\]]*\])?\s*\{[^}]*\}").unwrap()
    })
}

fn appendix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\appendix(?![A-Za-z@])").unwrap())
}

fn bib_marker_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:bibliography|printbibliography)(?![A-Za-z@])|thebibliography").unwrap()
    })
}

/// A heading number set by hand: later headings count from it.
fn section_counter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\\(?:setcounter|addtocounter)\s*\{(?:part|chapter|section|subsection|subsubsection)\}",
        )
        .unwrap()
    })
}

fn sectioning_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:part|chapter|section|subsection|subsubsection)(?![A-Za-z@])").unwrap()
    })
}

/// Whether one of the `changed` chunks lies inside an `\if0`/`\iffalse` block
/// opened by an earlier chunk (a partial parse would show the disabled text).
fn in_disabled_block<'a>(chunks: impl Iterator<Item = &'a str>, changed: &BTreeSet<usize>) -> bool {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    static CLOSE: OnceLock<Regex> = OnceLock::new();
    let open_re = OPEN.get_or_init(|| Regex::new(r"\\(?:iffalse|if0)(?![A-Za-z@])").unwrap());
    let close_re = CLOSE.get_or_init(|| Regex::new(r"\\fi(?![A-Za-z@])").unwrap());
    let mut open = false;
    for (j, text) in chunks.enumerate() {
        if open && changed.contains(&j) {
            return true;
        }
        let opens = open_re.find_iter(text).count();
        let closes = close_re.find_iter(text).count();
        if opens != closes {
            open = opens > closes;
        }
    }
    false
}

fn chunk_hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex()[..12].to_string()
}

// ── IR walking (Python's `_walk`) ──────────────────────────────────────────

pub enum Node<'a> {
    B(&'a Block),
    I(&'a Inline),
}

fn visit(blocks: &[Block], f: &mut dyn FnMut(Node<'_>)) {
    fn vblocks(blocks: &[Block], f: &mut dyn FnMut(Node<'_>)) {
        for b in blocks {
            f(Node::B(b));
            match b {
                Block::Paragraph(p) => vinl(&p.inlines, f),
                Block::Heading(h) => vinl(&h.inlines, f),
                Block::ItemList(l) => {
                    for it in &l.items {
                        vblocks(&it.blocks, f);
                        if let Some(term) = &it.term {
                            vinl(term, f);
                        }
                    }
                }
                Block::Table(t) => {
                    for cap in t.caption.iter().chain(&t.subcaption) {
                        vinl(cap, f);
                    }
                    for row in &t.rows {
                        for cell in &row.cells {
                            vblocks(&cell.blocks, f);
                        }
                    }
                }
                Block::Figure(fig) => {
                    if let Some(cap) = &fig.caption {
                        vinl(cap, f);
                    }
                    vblocks(&fig.blocks, f);
                    for sub in &fig.subfigures {
                        if let Some(cap) = &sub.caption {
                            vinl(cap, f);
                        }
                    }
                }
                Block::Quote(q) => vblocks(&q.blocks, f),
                Block::Theorem(t) => {
                    if let Some(title) = &t.title {
                        vinl(title, f);
                    }
                    vblocks(&t.blocks, f);
                }
                Block::Algorithm(a) => {
                    if let Some(cap) = &a.caption {
                        vinl(cap, f);
                    }
                    for l in &a.lines {
                        vinl(&l.inlines, f);
                    }
                }
                _ => {}
            }
        }
    }
    fn vinl(inlines: &[Inline], f: &mut dyn FnMut(Node<'_>)) {
        for i in inlines {
            f(Node::I(i));
            match i {
                Inline::Emphasis(e) => vinl(&e.inlines, f),
                Inline::Link(l) => vinl(&l.inlines, f),
                Inline::Colored(c) => vinl(&c.inlines, f),
                Inline::FontSize(fs) => vinl(&fs.inlines, f),
                Inline::Footnote(fn_) => vinl(&fn_.inlines, f),
                Inline::Endnote(e) => vinl(&e.inlines, f),
                _ => {}
            }
        }
    }
    vblocks(blocks, f);
}

/// What makes two citations render alike: keys, mode, pre/post notes, and the
/// bare (`\cite`) and starred forms.
type CiteKey = (Vec<String>, String, String, String, bool, bool);

/// The Cite nodes the citation pass formats, in walk order.
fn engine_cites(blocks: &[Block]) -> Vec<(CiteKey, Option<String>)> {
    // (cite_key, rendered) pairs in walk order — owned, to keep lifetimes simple
    let mut out: Vec<(CiteKey, Option<String>)> = Vec::new();
    visit(blocks, &mut |n| {
        if let Node::I(Inline::Cite(c)) = n {
            out.push((cite_key(c), c.rendered.clone()));
        }
    });
    out
}

fn cite_order(cites: &[(CiteKey, Option<String>)]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for ((keys, ..), _) in cites {
        for k in keys {
            if !seen.contains(k) {
                seen.push(k.clone());
            }
        }
    }
    seen
}

fn cite_key(c: &tex2word_ir::Cite) -> CiteKey {
    (
        c.keys.clone(),
        c.mode.clone(),
        sourcemap::strip_markers(c.prefix.as_deref().unwrap_or("")).to_string(),
        sourcemap::strip_markers(c.suffix.as_deref().unwrap_or("")).to_string(),
        c.bare,
        c.full,
    )
}

fn ir_labels(blocks: &[Block]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    visit(blocks, &mut |n| match n {
        Node::B(b) => {
            if let Some(l) = b.label() {
                if !l.is_empty() {
                    out.insert(l.to_string());
                }
            }
            if let Block::MathBlock(m) = b {
                for l in m.line_labels.iter().flatten() {
                    out.insert(l.clone());
                }
            }
            if let Block::ItemList(l) = b {
                for it in &l.items {
                    if let Some(lab) = &it.label {
                        out.insert(lab.clone());
                    }
                }
            }
        }
        Node::I(_) => {}
    });
    out
}

fn text_labels(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Ok(cs) = label_re()
        .captures_iter(text)
        .collect::<Result<Vec<_>, _>>()
    {
        for c in cs {
            if let Some(g) = c.get(1) {
                out.insert(g.as_str().trim().to_string());
            }
        }
    }
    out
}

fn is_labelable(b: &Block) -> bool {
    matches!(
        b,
        Block::Heading(_)
            | Block::MathBlock(_)
            | Block::Theorem(_)
            | Block::Algorithm(_)
            | Block::Figure(_)
            | Block::Table(_)
    )
}

/// Whether the chunk's labels ended up anywhere but in its own blocks.
fn entangled(text: &str, blocks: &[Block]) -> bool {
    text_labels(text) != ir_labels(blocks)
}

#[derive(Clone)]
struct ChunkState {
    hash: String,
    text: String,
    serial: u32,
    blocks: Vec<Block>,
    origins: Vec<(usize, u32)>,
    entangled: bool,
}

/// Chunk index ranges tied together by an externally-attached label
/// (Python's `_label_spans`).
fn label_spans(chunks: &[ChunkState]) -> Vec<(usize, usize)> {
    let text: Vec<BTreeSet<String>> = chunks.iter().map(|c| text_labels(&c.text)).collect();
    let irl: Vec<BTreeSet<String>> = chunks.iter().map(|c| ir_labels(&c.blocks)).collect();
    let has_slot: Vec<bool> = chunks
        .iter()
        .map(|c| {
            let mut any = false;
            visit(&c.blocks, &mut |n| {
                if let Node::B(b) = n {
                    if is_labelable(b) {
                        any = true;
                    }
                }
            });
            any
        })
        .collect();
    let mut spans = Vec::new();
    for g in 0..chunks.len() {
        for lab in text[g].difference(&irl[g]) {
            let recv: Vec<usize> = (0..chunks.len())
                .filter(|&r| irl[r].contains(lab) && !text[r].contains(lab))
                .collect();
            let (lo, hi) = if !recv.is_empty() {
                (
                    recv.iter()
                        .copied()
                        .chain(std::iter::once(g))
                        .min()
                        .unwrap(),
                    recv.iter()
                        .copied()
                        .chain(std::iter::once(g))
                        .max()
                        .unwrap(),
                )
            } else {
                ((0..=g).rev().find(|&r| has_slot[r]).unwrap_or(0), g)
            };
            spans.push((lo, hi));
        }
    }
    spans
}

/// Is this paragraph a chunk separator inserted by `assemble`?
fn block_serial(b: &Block) -> Option<u32> {
    if let Block::Paragraph(p) = b {
        if !p.inlines.is_empty() && p.inlines.iter().all(|n| matches!(n, Inline::Text(_))) {
            let joined: String = p
                .inlines
                .iter()
                .map(|n| match n {
                    Inline::Text(t) => t.value.clone(),
                    _ => String::new(),
                })
                .collect();
            return sourcemap::separator_serial(&joined);
        }
    }
    None
}

/// Cut top-level blocks at separator paragraphs; `None` when the mapping is
/// unusable (Python's `_split`: leading non-separator block or serial mismatch).
fn split_blocks(blocks: &[Block], serials: &[u32]) -> Option<Vec<Vec<Block>>> {
    let mut out: Vec<Vec<Block>> = Vec::new();
    let mut seen: Vec<u32> = Vec::new();
    for b in blocks {
        if let Some(s) = block_serial(b) {
            seen.push(s);
            out.push(Vec::new());
        } else if out.is_empty() {
            return None;
        } else {
            out.last_mut().unwrap().push(b.clone());
        }
    }
    if seen == serials {
        Some(out)
    } else {
        None
    }
}

/// LCS opcodes over old/new chunk hashes: (tag, i1, i2, j1, j2) with

struct Session {
    prefix: String,
    suffix: String,
    chunks: Vec<ChunkState>,
    meta: tex2word_ir::DocumentMeta,
    book: bool,
    /// cross-reference data only a full parse sees whole (`Document`'s
    /// `label_aliases`, `sub_labels` and `cref`)
    label_aliases: tex2word_ir::Dict<String>,
    sub_labels: tex2word_ir::Dict<Vec<String>>,
    cref: tex2word_ir::Value,
    report: tex2word_ir::ConversionReport,
    cite_map: HashMap<CiteKey, Option<String>>,
    cite_order: Vec<String>,
    tail: Vec<Block>,
    spans: Vec<(usize, usize)>,
    quick_ok: bool,
    instrumented: bool,
    files: Vec<String>,
    includes: Vec<(usize, u32, usize)>,
    title_origin: Option<(usize, u32)>,
    next_serial: u32,
    rev: u64,
    last_keys: HashSet<String>,
}

impl Session {
    fn new() -> Session {
        Session {
            prefix: String::new(),
            suffix: String::new(),
            chunks: Vec::new(),
            meta: Default::default(),
            book: false,
            label_aliases: Default::default(),
            sub_labels: Default::default(),
            cref: tex2word_ir::Value::Object(Vec::new()),
            report: Default::default(),
            cite_map: HashMap::new(),
            cite_order: Vec::new(),
            tail: Vec::new(),
            spans: Vec::new(),
            quick_ok: false,
            instrumented: false,
            files: Vec::new(),
            includes: Vec::new(),
            title_origin: None,
            next_serial: 1,
            rev: 0,
            last_keys: HashSet::new(),
        }
    }
}

pub struct PreviewEngine {
    sessions: Mutex<Vec<((String, String, String), Session)>>,
}

impl Default for PreviewEngine {
    fn default() -> Self {
        PreviewEngine {
            sessions: Mutex::new(Vec::new()),
        }
    }
}

/// Parse `source` with `files` materialized on disk (the engine reads
/// `.bib`/`.csl` from `base_dir`). With `mat` the files go into the
/// workspace's persistent per-project dir (only changed files are rewritten —
/// S1); without it, a private temp dir is used and removed (tests, one-shots).
fn parse_in_tmp(
    source: &str,
    files: &BTreeMap<String, String>,
    csl: &str,
    mat: Option<(&crate::workspace::Workspace, &str)>,
) -> Result<(Document, tex2word_ir::ConversionReport), String> {
    let base = match mat {
        Some((ws, pid)) => ws
            .materialize(pid, files)
            .map_err(|e| format!("materialize: {e}"))?,
        None => std::env::temp_dir().join(format!("tw-preview-{}", crate::db::new_id())),
    };
    if mat.is_none() {
        for (path, content) in files {
            if path.split('/').any(|c| c == "..") {
                return Err(format!("illegal file path: '{path}'"));
            }
            let dest = base.join(path);
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&dest, content).map_err(|e| format!("write {path}: {e}"))?;
        }
    }
    let csl_path = if csl.is_empty() {
        None
    } else {
        Some(base.join(csl).display().to_string())
    };
    let (mut doc, mut report) = tex2word_frontend::parser::parse_document(
        source,
        &base.display().to_string(),
        csl_path.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    if mat.is_none() {
        let _ = std::fs::remove_dir_all(&base);
    }
    tex2word_ir::crossref::resolve_crossrefs(&mut doc, &mut report);
    Ok((doc, report))
}

impl PreviewEngine {
    pub fn forget<F: Fn(&(&String, &String, &String)) -> bool>(&self, f: F) {
        self.sessions
            .lock()
            .unwrap()
            .retain(|(k, _)| !f(&(&k.0, &k.1, &k.2)));
    }

    fn full(
        &self,
        s: &mut Session,
        inst: &Instrumented,
        files: &BTreeMap<String, String>,
        csl: &str,
        mat: Option<(&crate::workspace::Workspace, &str)>,
    ) -> Result<(Document, f64), String> {
        let serials: Vec<u32> = (s.next_serial..s.next_serial + inst.chunks.len() as u32).collect();
        s.next_serial += serials.len() as u32;
        let t0 = std::time::Instant::now();
        let assembled = inst.assemble(&serials);
        let (doc, report) = match parse_in_tmp(&assembled, files, csl, mat) {
            Ok(x) => x,
            Err(_) => match parse_in_tmp(&inst.flat.text, files, csl, mat) {
                // markers must never cost a preview
                Ok(x) => x,
                Err(e) => return Err(format!("conversion failed: {e}")),
            },
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut parts = split_blocks(&doc.blocks, &serials);
        s.tail = Vec::new();
        if let Some(p) = parts.as_mut() {
            let last_chunk_text = inst.chunks.last().map(|c| c.text.as_str()).unwrap_or("");
            let has_bib_cmd = bib_marker_re().is_match(last_chunk_text).unwrap_or(false);
            if let Some(last_part) = p.last_mut() {
                if matches!(last_part.last(), Some(Block::Bibliography(_))) && !has_bib_cmd {
                    s.tail = vec![last_part.pop().unwrap()];
                }
            }
        }
        let mut blocks: Vec<Block>;
        match parts {
            Some(p) => {
                blocks = Vec::new();
                for part in &p {
                    blocks.extend(part.iter().cloned());
                }
                blocks.extend(s.tail.iter().cloned());
                s.chunks = inst
                    .chunks
                    .iter()
                    .zip(p.iter().zip(serials.iter()))
                    .map(|(c, (part, ser))| ChunkState {
                        hash: chunk_hash(&c.text),
                        text: c.text.clone(),
                        serial: *ser,
                        blocks: part.clone(),
                        origins: c.origins.clone(),
                        entangled: entangled(&c.text, part),
                    })
                    .collect();
                s.quick_ok = true;
                s.spans = label_spans(&s.chunks);
            }
            None => {
                blocks = doc
                    .blocks
                    .iter()
                    .filter(|b| block_serial(b).is_none())
                    .cloned()
                    .collect();
                s.chunks = Vec::new();
                s.quick_ok = false;
            }
        }
        s.instrumented = !s.chunks.is_empty();
        s.prefix = inst.prefix.clone();
        s.suffix = inst.suffix.clone();
        s.meta = doc.meta.clone();
        s.book = doc.book;
        s.label_aliases = doc.label_aliases.clone();
        s.sub_labels = doc.sub_labels.clone();
        s.cref = doc.cref.clone();
        s.report = report;
        let cites = engine_cites(&blocks);
        s.cite_map.clear();
        for (key, rendered) in &cites {
            s.cite_map
                .entry(key.clone())
                .or_insert_with(|| rendered.clone());
        }
        s.cite_order = cite_order(&cites);
        s.title_origin = inst.title_origin;
        if !s.instrumented {
            s.chunks.clear();
        }
        let doc = Document { blocks, ..doc };
        Ok((doc, ms))
    }

    /// Incremental re-parse: `(doc, parse_ms, reason_for_full, reparsed)`.
    fn quick(
        &self,
        s: &mut Session,
        inst: &Instrumented,
        files: &BTreeMap<String, String>,
        csl: &str,
        mat: Option<(&crate::workspace::Workspace, &str)>,
    ) -> (Option<Document>, f64, Option<String>, usize) {
        if !s.quick_ok || s.chunks.is_empty() {
            return (None, 0.0, Some("no reusable parse yet".into()), 0);
        }
        if inst.prefix != s.prefix {
            return (None, 0.0, Some("the preamble changed".into()), 0);
        }
        if inst.suffix != s.suffix {
            return (None, 0.0, Some("the document end changed".into()), 0);
        }
        let new_hashes: Vec<String> = inst.chunks.iter().map(|c| chunk_hash(&c.text)).collect();
        let old_hashes: Vec<String> = s.chunks.iter().map(|c| c.hash.clone()).collect();
        let ops = diff_opcodes(&old_hashes, &new_hashes);
        let changed_new: Vec<usize> = ops
            .iter()
            .filter(|(t, ..)| *t != 0)
            .flat_map(|(_, _, _, j1, j2)| (*j1..*j2).collect::<Vec<_>>())
            .collect();
        let changed_old: Vec<usize> = ops
            .iter()
            .filter(|(t, ..)| *t != 0)
            .flat_map(|(_, i1, i2, _, _)| (*i1..*i2).collect::<Vec<_>>())
            .collect();
        let texts: Vec<&str> = changed_old
            .iter()
            .map(|&i| s.chunks[i].text.as_str())
            .chain(changed_new.iter().map(|&j| inst.chunks[j].text.as_str()))
            .collect();
        for t in texts {
            if let Ok(Some(m)) = global_re().find(t) {
                let g = m.as_str().trim().to_string();
                return (None, 0.0, Some(format!("the edit touches {g}")), 0);
            }
        }
        if changed_old.iter().any(|&i| s.chunks[i].entangled) {
            return (
                None,
                0.0,
                Some("the edited block shares labels with its neighbours".into()),
                0,
            );
        }
        for (lo, hi) in &s.spans {
            for (t, i1, i2, _, _) in &ops {
                if *t == 0 {
                    continue;
                }
                let overlaps =
                    (i1 == i2 && lo < i1 && *i1 <= *hi) || (i1 < i2 && *i1 <= *hi && *i2 > *lo);
                if overlaps {
                    return (
                        None,
                        0.0,
                        Some("the edit sits between a label and its target".into()),
                        0,
                    );
                }
            }
        }
        let changed: BTreeSet<usize> = changed_new.iter().copied().collect();
        if in_disabled_block(inst.chunks.iter().map(|c| c.text.as_str()), &changed) {
            return (
                None,
                0.0,
                Some("the edit is inside a disabled block".into()),
                0,
            );
        }
        let matches = |re: &Regex, t: &str| re.is_match(t).unwrap_or(false);
        if inst
            .chunks
            .iter()
            .any(|c| matches(section_counter_re(), &c.text))
            && changed_old
                .iter()
                .map(|&i| s.chunks[i].text.as_str())
                .chain(changed_new.iter().map(|&j| inst.chunks[j].text.as_str()))
                .any(|t| matches(sectioning_re(), t))
        {
            return (None, 0.0, Some("section numbers are set by hand".into()), 0);
        }
        let limit = 12usize.max(inst.chunks.len() / 4);
        if changed_new.len() > limit {
            return (
                None,
                0.0,
                Some(format!("{} chunks changed at once", changed_new.len())),
                0,
            );
        }

        let mut parsed: HashMap<usize, Vec<Block>> = HashMap::new();
        let mut ms = 0.0f64;
        let mut new_serials: HashMap<usize, u32> = HashMap::new();
        if !changed_new.is_empty() {
            let changed_set: BTreeSet<usize> = changed_new.iter().copied().collect();
            let first = *changed_set.iter().min().unwrap();
            let context: Vec<usize> = (0..inst.chunks.len())
                .filter(|&j| {
                    !changed_set.contains(&j)
                        && (def_re().is_match(&inst.chunks[j].text).unwrap_or(false)
                            || (j < first
                                && appendix_re()
                                    .is_match(&inst.chunks[j].text)
                                    .unwrap_or(false)))
                })
                .collect();
            let mut order: Vec<usize> = changed_set
                .iter()
                .copied()
                .chain(context.iter().copied())
                .collect();
            order.sort();
            order.dedup();
            let serials: Vec<u32> = (s.next_serial..s.next_serial + order.len() as u32).collect();
            s.next_serial += serials.len() as u32;
            let mut src = bibres_re().replace(&inst.prefix, "").to_string();
            for (j, ser) in order.iter().zip(serials.iter()) {
                src.push_str(&sourcemap::separator(*ser));
                src.push_str(&inst.chunks[*j].marked(*ser));
            }
            src.push_str("\n\\end{document}\n");
            let t0 = std::time::Instant::now();
            let part_doc = match parse_in_tmp(&src, files, csl, mat) {
                Ok((d, _)) => d,
                Err(e) => return (None, 0.0, Some(format!("partial parse failed ({e})")), 0),
            };
            ms = t0.elapsed().as_secs_f64() * 1000.0;
            let split = match split_blocks(&part_doc.blocks, &serials) {
                Some(x) => x,
                None => {
                    return (
                        None,
                        ms,
                        Some("chunk boundaries were not recovered".into()),
                        0,
                    )
                }
            };
            if part_doc.meta.abstract_.is_some() {
                return (None, ms, Some("the abstract changed".into()), 0);
            }
            let by_index: HashMap<usize, (u32, Vec<Block>)> = order
                .iter()
                .cloned()
                .zip(serials.iter().cloned().zip(split.into_iter()))
                .collect();
            for &j in &changed_new {
                let (_, blocks) = by_index.get(&j).unwrap();
                if entangled(&inst.chunks[j].text, blocks) {
                    return (
                        None,
                        ms,
                        Some("the edited block's labels depend on its neighbours".into()),
                        0,
                    );
                }
            }
            for &j in &changed_new {
                let (ser, mut blocks) = by_index.get(&j).unwrap().clone();
                let mut missing = false;
                visit_mut(&mut blocks, &mut |n| {
                    if let NodeMut::I(Inline::Cite(c)) = n {
                        c.rendered = None;
                    }
                });
                for (key, _) in &engine_cites(&blocks) {
                    if !s.cite_map.contains_key(&key) {
                        missing = true;
                        break;
                    }
                }
                if missing {
                    return (None, ms, Some("a new citation appeared".into()), 0);
                }
                visit_mut(&mut blocks, &mut |n| {
                    if let NodeMut::I(Inline::Cite(c)) = n {
                        let key = cite_key(c);
                        if let Some(r) = s.cite_map.get(&key) {
                            c.rendered = r.clone();
                        }
                    }
                });
                new_serials.insert(j, ser);
                parsed.insert(j, blocks);
            }
        }

        // splice: equal chunks keep their (serial, blocks); changed ones are new
        let mut old_for_new: HashMap<usize, usize> = HashMap::new();
        for (t, i1, i2, j1, j2) in &ops {
            if *t == 0 {
                for k in 0..(*i2 - *i1) {
                    old_for_new.insert(j1 + k, i1 + k);
                }
            }
        }
        let old_chunks = std::mem::take(&mut s.chunks);
        let mut chunks: Vec<ChunkState> = Vec::with_capacity(inst.chunks.len());
        for (j, c) in inst.chunks.iter().enumerate() {
            if let Some(blocks) = parsed.remove(&j) {
                chunks.push(ChunkState {
                    hash: new_hashes[j].clone(),
                    text: c.text.clone(),
                    serial: new_serials[&j],
                    blocks,
                    origins: c.origins.clone(),
                    entangled: false,
                });
            } else if let Some(&i) = old_for_new.get(&j) {
                let mut old = old_chunks[i].clone();
                old.origins = c.origins.clone(); // same text, possibly moved lines
                chunks.push(old);
            } else {
                return (None, ms, Some("chunk mapping was lost".into()), 0);
            }
        }
        let mut blocks: Vec<Block> = Vec::new();
        for c in &chunks {
            blocks.extend(c.blocks.iter().cloned());
        }
        if cite_order(&engine_cites(&blocks)) != s.cite_order {
            return (None, ms, Some("the citation order changed".into()), 0);
        }
        s.chunks = chunks;
        s.title_origin = inst.title_origin;
        blocks.extend(s.tail.iter().cloned());
        let mut doc = Document {
            blocks,
            meta: s.meta.clone(),
            book: s.book,
            labels: Default::default(),
            label_aliases: s.label_aliases.clone(),
            sub_labels: s.sub_labels.clone(),
            cref: s.cref.clone(),
        };
        let mut throwaway = tex2word_ir::ConversionReport::new();
        tex2word_ir::crossref::resolve_crossrefs(&mut doc, &mut throwaway);
        (Some(doc), ms, None, changed_new.len())
    }

    /// Render a preview (Python's `render`). `mat` — when the caller has a
    /// workspace — materializes project files into its persistent dir instead
    /// of a per-render temp dir.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        key: (String, String, String),
        files: &BTreeMap<String, String>,
        number_by_section: bool,
        mode: &str,
        base_rev: Option<u64>,
        asset_url: Option<&dyn Fn(&str) -> String>,
        fig_html: Option<&dyn Fn(&tex2word_ir::Figure) -> Option<String>>,
        mat: Option<&crate::workspace::Workspace>,
    ) -> Result<Value, String> {
        let main = &key.1;
        let main_src = files
            .get(main)
            .ok_or_else(|| format!("main file '{main}' is not in the project"))?;
        if main_src.trim().is_empty() {
            return Err(format!("main file '{main}' is empty"));
        }
        let t0 = std::time::Instant::now();
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.len() > MAX_SESSIONS {
            let excess = sessions.len() - MAX_SESSIONS;
            sessions.drain(0..excess);
        }
        let pos = sessions.iter().position(|(k, _)| *k == key);
        let idx = match pos {
            Some(i) => {
                let e = sessions.remove(i);
                sessions.push(e);
                sessions.len() - 1
            }
            None => {
                sessions.push((key.clone(), Session::new()));
                sessions.len() - 1
            }
        };
        let (_, s) = sessions.last_mut().unwrap();

        let inst = sourcemap::build(files, main);
        let mut reason: Option<String> = None;
        let mut reparsed = inst.chunks.len();
        let mut actual = "full";
        let mut doc: Option<Document> = None;
        let mut ms = 0.0f64;
        if mode == "quick" {
            let (d, qms, why, n) =
                self.quick(s, &inst, files, &key.2, mat.map(|w| (w, key.0.as_str())));
            ms += qms;
            if let Some(r) = why {
                reason = Some(r);
            } else if d.is_some() {
                reparsed = n;
                doc = d;
                actual = "quick";
                // nothing changed and the client holds every segment: the
                // IR→HTML walk would be discarded by the delta protocol
                // anyway — skip it (S1: 49 ms → ~0 on large documents)
                if reparsed == 0 && base_rev == Some(s.rev) && !s.last_keys.is_empty() {
                    return Ok(serde_json::json!({
                        "mode": "quick",
                        "rev": s.rev,
                        "html": serde_json::Value::Null,
                        "segments": [],
                        "unchanged": true,
                    }));
                }
            }
        }
        let doc = match doc {
            Some(d) => d,
            None => {
                let (d, full_ms) =
                    self.full(s, &inst, files, &key.2, mat.map(|w| (w, key.0.as_str())))?;
                ms += full_ms;
                reparsed = inst.chunks.len();
                d
            }
        };
        s.files = inst.flat.files.clone();
        s.includes = inst.flat.includes.clone();

        let t1 = std::time::Instant::now();
        let origins: HashMap<u32, &Vec<(usize, u32)>> =
            s.chunks.iter().map(|c| (c.serial, &c.origins)).collect();
        let src_fn = |serial: u32, k: u32| -> Option<String> {
            origins
                .get(&serial)
                .and_then(|o| o.get(k as usize))
                .map(|(f, l)| format!("{f}:{l}"))
        };
        let title_src = if s.instrumented {
            s.title_origin.map(|(f, l)| format!("{f}:{l}"))
        } else {
            None
        };

        let mut data = render_document(
            &doc,
            number_by_section,
            asset_url,
            fig_html,
            if s.instrumented { Some(&src_fn) } else { None },
            title_src.as_deref(),
        );
        let render_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let known: HashSet<String> = if base_rev == Some(s.rev) && s.rev > 0 {
            s.last_keys.clone()
        } else {
            HashSet::new()
        };
        s.rev += 1;
        s.last_keys = data["segments"]
            .as_array()
            .map(|segs| {
                segs.iter()
                    .map(|s2| s2[0].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(segs) = data["segments"].as_array_mut() {
            for s2 in segs.iter_mut() {
                let k = s2[0].as_str().unwrap_or("").to_string();
                if known.contains(&k) {
                    s2[1] = Value::Null;
                }
            }
        }
        if !known.is_empty() {
            data["html"] = Value::Null;
        }
        let obj = data.as_object_mut().unwrap();
        obj.insert("rev".into(), json!(s.rev));
        obj.insert("mode".into(), json!(actual));
        obj.insert(
            "reason".into(),
            reason.map(Value::String).unwrap_or(Value::Null),
        );
        obj.insert("main_path".into(), json!(main));
        obj.insert("report".into(), crate::service::report_to_dict(&s.report));
        obj.insert(
            "source_map".into(),
            if s.instrumented {
                json!({ "files": s.files, "includes": s.includes })
            } else {
                Value::Null
            },
        );
        obj.insert(
            "timings".into(),
            json!({
                "parse_ms": (ms * 10.0).round() / 10.0,
                "render_ms": (render_ms * 10.0).round() / 10.0,
                "total_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
            }),
        );
        obj.insert(
            "chunks".into(),
            json!({ "total": inst.chunks.len(), "reparsed": reparsed }),
        );
        Ok(data)
    }
}

// a mutable-visit variant used by the quick path

enum NodeMut<'a> {
    B(&'a mut Block),
    I(&'a mut Inline),
}

fn visit_mut(blocks: &mut [Block], f: &mut dyn FnMut(NodeMut<'_>)) {
    fn vblocks(blocks: &mut [Block], f: &mut dyn FnMut(NodeMut<'_>)) {
        for b in blocks {
            f(NodeMut::B(b));
            match b {
                Block::Paragraph(p) => vinl(&mut p.inlines, f),
                Block::Heading(h) => vinl(&mut h.inlines, f),
                Block::ItemList(l) => {
                    for it in &mut l.items {
                        vblocks(&mut it.blocks, f);
                        if let Some(term) = &mut it.term {
                            vinl(term, f);
                        }
                    }
                }
                Block::Table(t) => {
                    for cap in t.caption.iter_mut().chain(&mut t.subcaption) {
                        vinl(cap, f);
                    }
                    for row in &mut t.rows {
                        for cell in &mut row.cells {
                            vblocks(&mut cell.blocks, f);
                        }
                    }
                }
                Block::Figure(fig) => {
                    if let Some(cap) = &mut fig.caption {
                        vinl(cap, f);
                    }
                    vblocks(&mut fig.blocks, f);
                    for sub in &mut fig.subfigures {
                        if let Some(cap) = &mut sub.caption {
                            vinl(cap, f);
                        }
                    }
                }
                Block::Quote(q) => vblocks(&mut q.blocks, f),
                Block::Theorem(t) => {
                    if let Some(title) = &mut t.title {
                        vinl(title, f);
                    }
                    vblocks(&mut t.blocks, f);
                }
                Block::Algorithm(a) => {
                    if let Some(cap) = &mut a.caption {
                        vinl(cap, f);
                    }
                    for l in &mut a.lines {
                        vinl(&mut l.inlines, f);
                    }
                }
                _ => {}
            }
        }
    }
    fn vinl(inlines: &mut [Inline], f: &mut dyn FnMut(NodeMut<'_>)) {
        for i in inlines {
            f(NodeMut::I(i));
            match i {
                Inline::Emphasis(e) => vinl(&mut e.inlines, f),
                Inline::Link(l) => vinl(&mut l.inlines, f),
                Inline::Colored(c) => vinl(&mut c.inlines, f),
                Inline::FontSize(fs) => vinl(&mut fs.inlines, f),
                Inline::Footnote(fn_) => vinl(&mut fn_.inlines, f),
                Inline::Endnote(e) => vinl(&mut e.inlines, f),
                _ => {}
            }
        }
    }
    vblocks(blocks, f);
}

/// The per-app engine instance.
pub fn shared_engine() -> &'static PreviewEngine {
    static ENGINE: std::sync::OnceLock<PreviewEngine> = std::sync::OnceLock::new();
    ENGINE.get_or_init(PreviewEngine::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "\\documentclass{article}\n\\title{T}\n\\begin{document}\nFirst para.\n\nSecond para.\n\n\\section{S}\nBody text.\n\\end{document}\n";

    fn files_with(main: &str) -> BTreeMap<String, String> {
        let mut f = BTreeMap::new();
        f.insert("main.tex".to_string(), main.to_string());
        f
    }

    #[test]
    fn full_render_with_sync_anchors() {
        let eng = PreviewEngine::default();
        let data = eng
            .render(
                ("p1".into(), "main.tex".into(), String::new()),
                &files_with(MAIN),
                false,
                "full",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let html = data["html"].as_str().unwrap();
        assert!(html.contains("First para."), "{html}");
        assert!(html.contains("<h1"), "section: {html}");
        assert!(html.contains("data-src=\"0:"), "no anchors: {html}");
        assert_eq!(data["mode"], "full");
        assert_eq!(data["rev"], 1);
        assert!(data["chunks"]["total"].as_i64().unwrap() >= 3);
        assert_eq!(data["source_map"]["files"][0], "main.tex");
    }

    #[test]
    fn quick_mode_splices_only_changed_chunks() {
        let eng = PreviewEngine::default();
        let key = ("q1".into(), "main.tex".into(), String::new());
        let first = eng
            .render(
                key.clone(),
                &files_with(MAIN),
                false,
                "full",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(first["mode"], "full");

        // a small text edit in one paragraph → quick
        let edited = MAIN.replace("Second para.", "Second paragraph revised.");
        let second = eng
            .render(
                key.clone(),
                &files_with(&edited),
                false,
                "quick",
                Some(1),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(second["mode"], "quick", "reason={:?}", second["reason"]);
        assert!(
            second["chunks"]["reparsed"].as_i64().unwrap()
                < second["chunks"]["total"].as_i64().unwrap(),
            "reparsed={} total={}",
            second["chunks"]["reparsed"],
            second["chunks"]["total"]
        );
        assert!(second["html"].is_null());
        let segs = second["segments"].as_array().unwrap();
        assert!(
            segs.iter()
                .any(|s| !s[1].is_null() && s[1].as_str().unwrap().contains("revised")),
            "{second}"
        );

        // an unchanged quick render with the current base_rev short-circuits:
        // no segments, no IR→HTML walk
        let rev = second["rev"].as_u64().unwrap();
        let fourth = eng
            .render(
                key.clone(),
                &files_with(&edited),
                false,
                "quick",
                Some(rev),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(fourth["mode"], "quick");
        assert_eq!(fourth["rev"].as_u64().unwrap(), rev);
        assert_eq!(fourth["segments"].as_array().unwrap().len(), 0);
        assert_eq!(fourth["unchanged"], true, "{fourth}");

        // an edit touching a global construct (in the body) → full with a reason
        let global_edit = MAIN.replace("Body text.", "\\setcounter{equation}{5} text.");
        let third = eng
            .render(
                key,
                &files_with(&global_edit),
                false,
                "quick",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(third["mode"], "full");
        let reason = third["reason"].as_str().unwrap_or("");
        assert!(reason.contains("the edit touches"), "{third}");
    }

    #[test]
    fn preamble_change_forces_full() {
        let eng = PreviewEngine::default();
        let key = ("q2".into(), "main.tex".into(), String::new());
        eng.render(
            key.clone(),
            &files_with(MAIN),
            false,
            "full",
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let edited = MAIN.replace("\\title{T}", "\\title{New Title}");
        let second = eng
            .render(
                key,
                &files_with(&edited),
                false,
                "quick",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(second["mode"], "full");
        assert_eq!(second["reason"], "the preamble changed");
    }

    fn quick_after(main: &str, from: &str, to: &str) -> Value {
        let eng = PreviewEngine::default();
        let key = ("k".to_string(), "main.tex".to_string(), String::new());
        let render = |src: &str, mode: &str, rev: Option<u64>| {
            eng.render(
                key.clone(),
                &files_with(src),
                false,
                mode,
                rev,
                None,
                None,
                None,
            )
            .unwrap()
        };
        render(main, "full", None);
        render(&main.replace(from, to), "quick", None)
    }

    #[test]
    fn quick_mode_keeps_full_parse_answers() {
        // a citation in a caption keeps its number from the whole document
        let main = "\\documentclass{article}\n\\begin{document}\nFirst \\cite{a}.\n\n\\begin{figure}\\caption{From \\cite{b}}\\end{figure}\n\n\\begin{thebibliography}{9}\n\\bibitem{a} A.\n\\bibitem{b} B.\n\\end{thebibliography}\n\\end{document}\n";
        let data = quick_after(main, "From", "Taken from");
        assert_eq!(data["mode"], "quick", "{data}");
        let segments = data["segments"].to_string();
        assert!(
            segments.contains("Taken from") && segments.contains("[2]"),
            "{data}"
        );

        // \setcounter in an untouched chunk changes a later heading's number
        let main = "\\documentclass{article}\n\\begin{document}\n\\setcounter{section}{3}\n\nText.\n\n\\section{Four}\n\nMore.\n\\end{document}\n";
        let data = quick_after(main, "{Four}", "{The fourth}");
        assert_eq!(data["mode"], "full", "{data}");
        assert_eq!(data["outline"][0]["number"], "4", "{data}");

        // editing inside \if0 ... \fi must not show the disabled text
        let main = "\\documentclass{article}\n\\begin{document}\nShown.\n\n\\if0\n\nHidden one.\n\n\\fi\n\nTail.\n\\end{document}\n";
        let data = quick_after(main, "Hidden one", "Hidden two");
        assert!(!data.to_string().contains("Hidden two"), "{data}");
    }

    #[test]
    fn multi_file_input_sync() {
        let mut f = BTreeMap::new();
        f.insert(
            "main.tex".to_string(),
            "\\documentclass{article}\n\\begin{document}\n\\input{ch1}\n\\end{document}\n"
                .to_string(),
        );
        f.insert("ch1.tex".to_string(), "Chapter text here.\n".to_string());
        let eng = PreviewEngine::default();
        let data = eng
            .render(
                ("p3".into(), "main.tex".into(), String::new()),
                &f,
                false,
                "full",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let html = data["html"].as_str().unwrap();
        assert!(html.contains("Chapter text here."), "{html}");
        assert!(
            html.contains("data-src=\"1:1"),
            "expected file-1 anchor: {html}"
        );
        assert_eq!(data["source_map"]["files"][1], "ch1.tex");
    }

    #[test]
    fn opcode_diff_shapes() {
        let h = |s: &str| s.to_string();
        let ops = diff_opcodes(&[h("a"), h("b")], &[h("a"), h("x"), h("b")]);
        assert!(ops.iter().any(|(t, ..)| *t == 3));
        let ops = diff_opcodes(&[h("a"), h("x"), h("b")], &[h("a"), h("b")]);
        assert!(ops.iter().any(|(t, ..)| *t == 2));
        let ops = diff_opcodes(&[h("a"), h("b"), h("c")], &[h("a"), h("z"), h("c")]);
        assert!(ops.iter().any(|(t, ..)| *t == 1), "{ops:?}");
        let ops = diff_opcodes(&[h("a"), h("b")], &[h("a"), h("b")]);
        assert_eq!(ops, vec![(0, 0, 2, 0, 2)]);
    }
}
