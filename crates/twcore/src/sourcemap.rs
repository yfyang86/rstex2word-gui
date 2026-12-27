//! Source map for the preview — a port of `app/sourcemap.py`.
//!
//! tex2word flattens `\input`/`\include` textually and its IR carries no
//! source positions, so the web layer builds its own map: flatten with
//! per-character origins, insert invisible PUA markers at safe places, and
//! split the body into chunks (the basis of the quick preview). All offsets
//! are byte offsets into UTF-8 strings.

use std::collections::BTreeMap;

use fancy_regex::Regex;
use std::sync::OnceLock;

const MAX_DEPTH: usize = 20;

// ── Marker encoding (Unicode private-use area) ─────────────────────────────

pub const M_START: char = '\u{e000}';
pub const M_END: char = '\u{e001}';
pub const M_MID: char = '\u{e002}';
pub const S_START: char = '\u{e003}';
const DIGIT0: u32 = 0xE010;

fn is_digit_char(c: char) -> bool {
    (c as u32) >= DIGIT0 && (c as u32) <= DIGIT0 + 15
}

fn enc(n: u32) -> String {
    format!("{n:x}")
        .chars()
        .map(|d| char::from_u32(DIGIT0 + d.to_digit(16).unwrap()).unwrap())
        .collect()
}

fn dec(s: &str) -> u32 {
    let mut v: u32 = 0;
    for c in s.chars() {
        v = v.wrapping_mul(16).wrapping_add(c as u32 - DIGIT0);
    }
    v
}

pub fn marker(serial: u32, k: u32) -> String {
    format!("{M_START}{}{M_MID}{}{M_END}", enc(serial), enc(k))
}

pub fn separator(serial: u32) -> String {
    format!("\n\n{S_START}{}{M_END}\n\n", enc(serial))
}

/// All markers in `text` as `(start, end, serial, k)` byte offsets.
pub fn find_markers(text: &str) -> Vec<(usize, usize, u32, u32)> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut i = 0usize;
    let at = |i: usize| text[i..].chars().next().unwrap_or('\0');
    while i < text.len() {
        if at(i) == M_START {
            let mut j = i + M_START.len_utf8();
            let mut serial = String::new();
            while j < text.len() && is_digit_char(at(j)) {
                serial.push(at(j));
                j += at(j).len_utf8();
            }
            if j < text.len() && at(j) == M_MID {
                j += M_MID.len_utf8();
                let mut k = String::new();
                while j < text.len() && is_digit_char(at(j)) {
                    k.push(at(j));
                    j += at(j).len_utf8();
                }
                if j < text.len() && at(j) == M_END {
                    j += M_END.len_utf8();
                    out.push((i, j, dec(&serial), dec(&k)));
                    i = j;
                    continue;
                }
            }
        }
        i += at(i).len_utf8();
    }
    let _ = b;
    out
}

/// The serial of a separator-only paragraph, or `None`.
pub fn separator_serial(text: &str) -> Option<u32> {
    let t = text.trim();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() < 2 || chars[0] != S_START || *chars.last().unwrap() != M_END {
        return None;
    }
    let mid: String = chars[1..chars.len() - 1].iter().collect();
    if !mid.is_empty() && mid.chars().all(is_digit_char) {
        Some(dec(&mid))
    } else {
        None
    }
}

pub fn strip_markers(text: &str) -> String {
    text.chars()
        .filter(|c| !('\u{e000}'..='\u{e01f}').contains(c))
        .collect()
}

// ── The engine's own regexes (flattening must be byte-identical) ───────────

fn comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?<!\\)%[^\n]*(?:\n[ \t]*)?").unwrap())
}

fn input_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\(?:input|include)\s*\{([^}]+)\}").unwrap())
}

fn import_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:sub)?(?:import|includefrom|inputfrom)\s*\{([^}]+)\}\s*\{([^}]+)\}")
            .unwrap()
    })
}

/// fancy-regex yields `Result<Match>`; flatten to (start, end, groups).
fn caps(re: &Regex, text: &str) -> Vec<(usize, usize, Vec<Option<String>>)> {
    let mut out = Vec::new();
    for c in re.captures_iter(text) {
        let Ok(c) = c else { continue };
        let m = c.get(0).unwrap();
        let groups = (1..c.len())
            .map(|i| c.get(i).map(|g| g.as_str().to_string()))
            .collect();
        out.push((m.start(), m.end(), groups));
    }
    out
}

fn find_first(re: &Regex, text: &str) -> Option<(usize, usize)> {
    re.find(text).ok().flatten().map(|m| (m.start(), m.end()))
}

// ── Flattening with origins ────────────────────────────────────────────────

pub struct FileText {
    pub path: String,
    pub stripped: String,
    /// piece start offsets in the stripped text …
    seg_s: Vec<usize>,
    /// … and the matching offsets in the raw text
    seg_o: Vec<usize>,
    /// raw newline offsets
    nl: Vec<usize>,
}

impl FileText {
    /// 1-based line in the raw file for a stripped-text offset.
    fn line_of(&self, spos: usize) -> u32 {
        if self.seg_s.is_empty() {
            return 1;
        }
        let i = self.seg_s.partition_point(|&s| s <= spos).saturating_sub(1);
        let o = self.seg_o[i] + (spos - self.seg_s[i]);
        (self.nl.partition_point(|&n| n < o)) as u32 + 1
    }
}

fn strip_with_map(raw: &str) -> FileText {
    let mut parts: Vec<&str> = Vec::new();
    let mut seg_s: Vec<usize> = Vec::new();
    let mut seg_o: Vec<usize> = Vec::new();
    let mut last = 0usize;
    let mut pos = 0usize;
    for (ms, me, _) in caps(comment_re(), raw) {
        if ms > last {
            seg_s.push(pos);
            seg_o.push(last);
            parts.push(&raw[last..ms]);
            pos += ms - last;
        }
        last = me;
    }
    if last < raw.len() || seg_s.is_empty() {
        seg_s.push(pos);
        seg_o.push(last);
        parts.push(&raw[last..]);
    }
    let nl: Vec<usize> = raw.match_indices('\n').map(|(i, _)| i).collect();
    FileText {
        path: String::new(),
        stripped: parts.concat(),
        seg_s,
        seg_o,
        nl,
    }
}

/// The flattened document plus a byte-offset → (file, line) origin map.
pub struct Flat {
    pub text: String,
    /// paths, by first appearance
    pub files: Vec<String>,
    /// (flat_start, file_idx, stripped_start)
    pub pieces: Vec<(usize, usize, usize)>,
    /// (file_idx, line, target_idx)
    pub includes: Vec<(usize, u32, usize)>,
    texts: Vec<FileText>,
}

impl Flat {
    /// `(file_idx, line)` of a flattened-text offset (1-based line).
    pub fn origin(&self, pos: usize) -> (usize, u32) {
        if self.pieces.is_empty() {
            return (0, 1);
        }
        let i = self
            .pieces
            .partition_point(|p| p.0 <= pos)
            .saturating_sub(1);
        let (fstart, fi, sstart) = self.pieces[i];
        (fi, self.texts[fi].line_of(sstart + (pos - fstart)))
    }
}

/// `posixpath.normpath`, lexically (no filesystem).
fn normpath(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !out.is_empty() && *out.last().unwrap() != ".." {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn resolve(files: &BTreeMap<String, String>, base: &str, name: &str) -> Option<String> {
    let name = name.trim();
    let cands: Vec<String> = if name.ends_with(".tex") {
        vec![name.to_string()]
    } else {
        vec![name.to_string(), format!("{name}.tex")]
    };
    for cand in cands {
        let p = if base.is_empty() {
            normpath(&cand)
        } else {
            normpath(&format!("{base}/{cand}"))
        };
        if files.contains_key(&p) {
            return Some(p);
        }
    }
    None
}

struct Flattener<'a> {
    files: &'a BTreeMap<String, String>,
    texts: Vec<FileText>,
    index: BTreeMap<String, usize>,
    pieces: Vec<(usize, usize, usize)>,
    includes: Vec<(usize, u32, usize)>,
    out: Vec<String>,
    length: usize,
}

impl<'a> Flattener<'a> {
    fn file_idx(&mut self, path: &str) -> usize {
        if let Some(&i) = self.index.get(path) {
            return i;
        }
        let i = self.texts.len();
        self.index.insert(path.to_string(), i);
        let mut ft = strip_with_map(self.files.get(path).map(String::as_str).unwrap_or(""));
        ft.path = path.to_string();
        self.texts.push(ft);
        i
    }

    fn emit(&mut self, fi: usize, s: usize, e: usize) {
        if e <= s {
            return;
        }
        self.pieces.push((self.length, fi, s));
        let piece = self.texts[fi].stripped[s..e].to_string();
        self.out.push(piece);
        self.length += e - s;
    }

    fn walk(&mut self, path: &str, depth: usize) {
        let fi = self.file_idx(path);
        if depth > MAX_DEPTH {
            let end = self.texts[fi].stripped.len();
            self.emit(fi, 0, end);
            return;
        }
        let text = self.texts[fi].stripped.clone();
        let base = match path.rfind('/') {
            Some(p) => &path[..p],
            None => "",
        };
        // imports first, then inputs; sorted by start (Python's matches.sort())
        let mut matches: Vec<(usize, usize, Option<String>)> = Vec::new();
        for (ms, me, g) in caps(import_re(), &text) {
            let d = g[0].as_deref().unwrap_or("").trim().to_string();
            let n = g[1].as_deref().unwrap_or("").trim().to_string();
            let dir = if base.is_empty() {
                d
            } else {
                format!("{base}/{d}")
            };
            matches.push((ms, me, resolve(self.files, &dir, &n)));
        }
        for (ms, me, g) in caps(input_re(), &text) {
            let name = g[0].clone().unwrap_or_default();
            matches.push((ms, me, resolve(self.files, base, &name)));
        }
        matches.sort_by_key(|(s, _, _)| *s);

        let mut pos = 0usize;
        let mut mi = 0usize;
        while mi < matches.len() {
            let (s, e, target) = matches[mi].clone();
            mi += 1;
            if s < pos {
                continue; // overlapping
            }
            let line = self.texts[fi].line_of(s);
            self.emit(fi, pos, s);
            if let Some(t) = target {
                let tfi = self.file_idx(&t);
                self.includes.push((fi, line, tfi));
                self.walk(&t, depth + 1);
            }
            pos = e;
        }
        self.emit(fi, pos, text.len());
    }
}

/// Inline `\input`/`\include`/`\import` the way tex2word does, comments
/// stripped, keeping an origin for every character.
pub fn flatten(files: &BTreeMap<String, String>, root: &str) -> Flat {
    let mut f = Flattener {
        files,
        texts: Vec::new(),
        index: BTreeMap::new(),
        pieces: Vec::new(),
        includes: Vec::new(),
        out: Vec::new(),
        length: 0,
    };
    f.walk(root, 0);
    Flat {
        text: f.out.concat(),
        files: f.texts.iter().map(|t| t.path.clone()).collect(),
        pieces: f.pieces,
        includes: f.includes,
        texts: f.texts,
    }
}

// ── Instrumentation + chunking ─────────────────────────────────────────────

const MATH_ENVS: &[&str] = &[
    "equation",
    "align",
    "gather",
    "multline",
    "flalign",
    "alignat",
    "eqnarray",
    "math",
    "displaymath",
    "split",
    "cases",
    "array",
    "matrix",
    "pmatrix",
    "bmatrix",
    "vmatrix",
    "Vmatrix",
    "smallmatrix",
    "subequations",
    "dmath",
];
const VERBATIM_ENVS: &[&str] = &[
    "verbatim",
    "Verbatim",
    "lstlisting",
    "minted",
    "comment",
    "filecontents",
    "alltt",
    "BVerbatim",
    "LVerbatim",
];
const OPAQUE_ENVS: &[&str] = &[
    "tikzpicture",
    "pgfpicture",
    "tikzcd",
    "forest",
    "circuitikz",
    "tabular",
    "tabularx",
    "tabulary",
    "longtable",
    "supertabular",
    "tabbing",
    "algorithmic",
    "algorithm",
    "algorithm2e",
    "thebibliography",
    "figure",
    "table",
    "wrapfigure",
    "wraptable",
    "subfigure",
    "subtable",
    "sidewaysfigure",
    "sidewaystable",
    "axis",
];
const FLOAT_ENVS: &[&str] = &[
    "figure",
    "table",
    "wrapfigure",
    "wraptable",
    "subfigure",
    "subtable",
    "sidewaysfigure",
    "sidewaystable",
];
const NO_CAPTION_ENVS: &[&str] = &[
    "tikzpicture",
    "pgfpicture",
    "tabular",
    "tabularx",
    "tabulary",
    "longtable",
    "algorithmic",
];
const LIST_ENVS: &[&str] = &[
    "itemize",
    "enumerate",
    "description",
    "compactitem",
    "compactenum",
    "inparaenum",
    "asparaenum",
    "asparaitem",
];

fn heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\\(?:part|chapter|section|subsection|subsubsection|paragraph|subparagraph)\*?\s*(?:\[[^\]\n]*\])?\s*\{",
        )
        .unwrap()
    })
}

fn item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\item(?![A-Za-z@])\s*(?:\[[^\]\n]*\])?\s*").unwrap())
}

fn inline_cmd_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\\(?:textbf|textit|emph|texttt|textsc|textsf|textrm|textup|textsl|underline|noindent|cite[a-zA-Z]*|[cC]ref|ref|eqref|autoref|href|url|mbox|LaTeX|TeX|footnote|textcolor|hl|enquote)(?![A-Za-z@])",
        )
        .unwrap()
    })
}

fn caption_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:sub)?caption(?![A-Za-z@])\*?\s*(?:\[[^\]\n]*\])?\s*\{").unwrap()
    })
}

fn begin_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\begin\s*\{([^}]*)\}").unwrap())
}

fn end_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\end\s*\{([^}]*)\}").unwrap())
}

fn title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\\title\s*(?:\[[^\]]*\])?\s*\{").unwrap())
}

fn base_env(name: &str) -> &str {
    name.trim().trim_end_matches('*')
}

fn is_text_start(ch: char) -> bool {
    ch.is_alphanumeric() || "(`'\"$".contains(ch) || (ch as u32 > 127 && !is_pua(ch))
}

fn is_pua(ch: char) -> bool {
    ('\u{e000}'..='\u{e01f}').contains(&ch)
}

/// One chunk of the body: raw flattened text plus its marker insert points.
#[derive(Debug, Clone)]
pub struct Chunk {
    pub start: usize,
    pub end: usize,
    pub text: String,
    /// marker insert positions, relative to `start`
    pub marks: Vec<usize>,
    /// per marker: (file_idx, line)
    pub origins: Vec<(usize, u32)>,
    /// where the chunk starts
    pub origin: (usize, u32),
}

impl Chunk {
    pub fn marked(&self, serial: u32) -> String {
        let mut out = String::new();
        let mut last = 0usize;
        for (k, rel) in self.marks.iter().enumerate() {
            out.push_str(&self.text[last..*rel]);
            out.push_str(&marker(serial, k as u32));
            last = *rel;
        }
        out.push_str(&self.text[last..]);
        out
    }
}

/// The instrumented document: prefix + chunked body + suffix.
pub struct Instrumented {
    pub flat: Flat,
    /// preamble up to and including `\begin{document}`
    pub prefix: String,
    /// `\end{document}` and beyond
    pub suffix: String,
    pub chunks: Vec<Chunk>,
    pub title_origin: Option<(usize, u32)>,
}

impl Instrumented {
    pub fn assemble(&self, serials: &[u32]) -> String {
        let mut parts = vec![self.prefix.clone()];
        for (ch, s) in self.chunks.iter().zip(serials) {
            parts.push(separator(*s));
            parts.push(ch.marked(*s));
        }
        parts.push(self.suffix.clone());
        parts.concat()
    }
}

/// Line-oriented TeX state machine over the (comment-free) body text.
#[derive(Default)]
struct Scanner {
    depth: i64,
    math: Option<char>, // '$', '(' or '[' for the $ / $$ / \( / \[ families
    display: bool,      // inside $$
    envs: Vec<String>,
    verb: Option<String>,
}

impl Scanner {
    fn top_level(&self) -> bool {
        self.depth == 0
            && self.math.is_none()
            && !self.display
            && self.envs.is_empty()
            && self.verb.is_none()
    }

    fn text_ok(&self) -> bool {
        if self.depth != 0 || self.math.is_some() || self.display || self.verb.is_some() {
            return false;
        }
        !self
            .envs
            .iter()
            .any(|e| MATH_ENVS.contains(&e.as_str()) || OPAQUE_ENVS.contains(&e.as_str()))
    }

    fn caption_ok(&self) -> bool {
        if self.depth != 0 || self.math.is_some() || self.display || self.verb.is_some() {
            return false;
        }
        if !self.envs.iter().any(|e| FLOAT_ENVS.contains(&e.as_str())) {
            return false;
        }
        !self
            .envs
            .iter()
            .any(|e| MATH_ENVS.contains(&e.as_str()) || NO_CAPTION_ENVS.contains(&e.as_str()))
    }

    fn scan(&mut self, line: &str, captions: &mut Vec<usize>) {
        let chars: Vec<char> = line.chars().collect();
        let byte_of: Vec<usize> = {
            let mut v = Vec::with_capacity(chars.len() + 1);
            let mut b = 0usize;
            for c in &chars {
                v.push(b);
                b += c.len_utf8();
            }
            v.push(b);
            v
        };
        let n = chars.len();
        let mut i = 0usize;
        while i < n {
            if self.verb.is_some() {
                let verb = self.verb.clone().unwrap();
                let pat = format!(r"\\end\s*\{{{}\*?\}}", fancy_regex::escape(&verb));
                let re = Regex::new(&pat).unwrap();
                if let Some((_, me)) = find_first(&re, &line[byte_of[i]..]) {
                    let abs = byte_of[i] + me;
                    self.verb = None;
                    self.envs.pop();
                    let nb = line[abs..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(0);
                    i = chars.len() - line[abs + nb..].chars().count();
                    // recompute index: simpler to scan forward char by char
                    let consumed = line[..abs + nb].chars().count();
                    i = consumed;
                    continue;
                }
                return;
            }
            let c = chars[i];
            if c == '\\' {
                let mut j = i + 1;
                if j < n && (chars[j].is_alphabetic() || chars[j] == '@') {
                    while j < n && (chars[j].is_alphabetic() || chars[j] == '@') {
                        j += 1;
                    }
                    let name: String = chars[i + 1..j].iter().collect();
                    if name == "begin" || name == "end" {
                        let sub = &line[byte_of[i]..];
                        let re = if name == "begin" {
                            begin_re()
                        } else {
                            end_re()
                        };
                        if let Some((mstart, mend)) = find_first(re, sub) {
                            let full = sub[mstart..mend].to_string();
                            let inner = full
                                .trim_start_matches("\\begin")
                                .trim_start_matches("\\end")
                                .trim_start();
                            let env_name: String = inner
                                .trim_start_matches('{')
                                .trim_end_matches('}')
                                .to_string();
                            let env = base_env(&env_name).to_string();
                            if name == "begin" {
                                self.envs.push(env.clone());
                                if VERBATIM_ENVS.contains(&env.as_str()) {
                                    self.verb = Some(env);
                                }
                            } else if self.envs.contains(&env) {
                                while let Some(top) = self.envs.pop() {
                                    if top == env {
                                        break;
                                    }
                                }
                            }
                            let consumed = line[..byte_of[i] + mend].chars().count();
                            i = consumed;
                            continue;
                        }
                    } else if (name == "verb" || name == "lstinline") && j < n {
                        let mut k = j;
                        if name == "lstinline" && chars.get(k) == Some(&'[') {
                            // skip to after ']'
                            while k < n && chars[k] != ']' {
                                k += 1;
                            }
                            k = (k + 1).min(n);
                        }
                        if chars.get(k) == Some(&'*') {
                            k += 1;
                        }
                        if k < n && chars[k] != '{' && chars[k] != ' ' {
                            let delim = chars[k];
                            let close = chars[k + 1..].iter().position(|&c| c == delim);
                            i = match close {
                                Some(p) => k + 1 + p + 1,
                                None => n,
                            };
                            continue;
                        }
                    } else if (name == "caption" || name == "subcaption") && self.caption_ok() {
                        let sub = &line[byte_of[i]..];
                        if let Some((_, mend)) = find_first(caption_re(), sub) {
                            captions.push(byte_of[i] + mend);
                            self.depth += 1;
                            let consumed = line[..byte_of[i] + mend].chars().count();
                            i = consumed;
                            continue;
                        }
                    }
                    i = j;
                    continue;
                }
                if j < n {
                    let nxt = chars[j];
                    match nxt {
                        '(' if self.math.is_none() && !self.display => self.math = Some('('),
                        ')' if self.math == Some('(') => self.math = None,
                        '[' if self.math.is_none() && !self.display => self.math = Some('['),
                        ']' if self.math == Some('[') => self.math = None,
                        _ => {}
                    }
                }
                i = j + 1;
                continue;
            }
            match c {
                '{' => self.depth += 1,
                '}' => self.depth = (self.depth - 1).max(0),
                '$' => {
                    if chars.get(i + 1) == Some(&'$') {
                        if !self.display {
                            self.display = true;
                        } else {
                            self.display = false;
                        }
                        i += 2;
                        continue;
                    } else if self.math.is_some() && self.math == Some('$') {
                        self.math = None;
                    } else if self.math.is_none() && !self.display {
                        self.math = Some('$');
                    } else if self.display {
                        // $ inside $$ stays display
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// Offset in `line` for a line-start marker (None = no marker here).
fn line_mark(line: &str, sc: &Scanner) -> Option<usize> {
    if !sc.text_ok() {
        return None;
    }
    let stripped = line.trim_start();
    if stripped.is_empty() {
        return None;
    }
    let off = line.len() - stripped.len();
    let ch = stripped.chars().next().unwrap();
    if ch != '\\' {
        return if is_text_start(ch) && !stripped.starts_with("$$") {
            Some(off)
        } else {
            None
        };
    }
    if let Some((_, he)) = find_first(heading_re(), stripped) {
        return Some(off + he);
    }
    let innermost = sc.envs.last().cloned();
    if stripped.starts_with("\\item") {
        let (_, ie) = find_first(item_re(), stripped)?;
        if !LIST_ENVS.contains(&innermost.as_deref().unwrap_or("")) {
            return None;
        }
        let rest = &stripped[ie..];
        let first = rest.chars().next();
        let ok = match first {
            Some(c) if is_text_start(c) && !rest.starts_with("$$") => true,
            _ => find_first(inline_cmd_re(), rest).is_some(),
        };
        if ok {
            return Some(off + ie);
        }
        return None;
    }
    if find_first(inline_cmd_re(), stripped).is_some() {
        return Some(off);
    }
    if (stripped.starts_with("\\begin") || stripped.starts_with("\\["))
        && innermost.as_deref() != Some("")
    // (None env is allowed; mirror python's `innermost not in _LIST_ENVS`)
    {
        if let Some((bs, be)) = find_first(begin_re(), stripped) {
            let inner = stripped[bs..be].trim_start_matches("\\begin").trim_start();
            let name = inner.trim_start_matches('{').trim_end_matches('}');
            if base_env(name) == "document" {
                return None;
            }
        }
        if innermost
            .map(|e| !LIST_ENVS.contains(&e.as_str()))
            .unwrap_or(true)
        {
            return Some(off);
        }
        return None;
    }
    None
}

/// Walk the flattened body and produce the chunked, marker-ready form.
pub fn instrument(flat: &Flat) -> Instrumented {
    let text = &flat.text;
    let begin = text.find("\\begin{document}");
    let (body_start, prefix) = match begin {
        Some(b) => (
            b + "\\begin{document}".len(),
            text[..b + "\\begin{document}".len()].to_string(),
        ),
        None => (0, String::new()),
    };
    let end = text.rfind("\\end{document}");
    let body_end = match end {
        Some(e) if e >= body_start => e,
        _ => text.len(),
    };
    let suffix = text[body_end..].to_string();

    let mut sc = Scanner::default();
    let mut boundaries = vec![body_start];
    // insert position → origin position (Python's `marks` dict)
    let mut marks: BTreeMap<usize, usize> = BTreeMap::new();
    let mut pos = body_start;
    let mut prev_end: Option<usize> = None;
    let body = &text[body_start..body_end];
    for line in body.split('\n') {
        if line.trim().is_empty() {
            if sc.top_level() && pos > *boundaries.last().unwrap() {
                boundaries.push(pos);
            }
            if sc.math == Some('$') {
                sc.math = None; // an inline $ cannot span a paragraph break
            }
            prev_end = None;
        } else {
            if let Some(off) = line_mark(line, &sc) {
                let at = pos + off;
                let ls = line.trim_start();
                if prev_end.is_some() && (ls.starts_with("\\begin") || ls.starts_with("\\[")) {
                    // the marker would join the paragraph above: put it at that
                    // paragraph's end so the engine still trims the whitespace
                    marks.entry(prev_end.unwrap()).or_insert(at);
                } else {
                    marks.entry(at).or_insert(at);
                }
            }
            let mut captions: Vec<usize> = Vec::new();
            sc.scan(line, &mut captions);
            for c in captions {
                marks.entry(pos + c).or_insert(pos + c);
            }
            prev_end = Some(pos + line.trim_end().len());
        }
        pos += line.len() + 1;
    }
    boundaries.push(body_end);
    let order: Vec<usize> = marks.keys().copied().collect();

    let mut chunks: Vec<Chunk> = Vec::new();
    let mut mi = 0usize;
    for pair in boundaries.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b <= a {
            continue;
        }
        let mut rel: Vec<usize> = Vec::new();
        while mi < order.len() && order[mi] < b {
            if order[mi] >= a {
                rel.push(order[mi] - a);
            }
            mi += 1;
        }
        let origins: Vec<(usize, u32)> = rel.iter().map(|r| flat.origin(marks[&(a + r)])).collect();
        let chunk_text = &text[a..b];
        let lead_ws = chunk_text.len() - chunk_text.trim_start().len();
        chunks.push(Chunk {
            start: a,
            end: b,
            text: chunk_text.to_string(),
            marks: rel,
            origins,
            origin: flat.origin((b - 1).min(a + lead_ws)),
        });
    }

    let title_origin = find_first(title_re(), &prefix).map(|(ts, _)| flat.origin(ts));
    Instrumented {
        flat: Flat {
            text: flat.text.clone(),
            files: flat.files.clone(),
            pieces: flat.pieces.clone(),
            includes: flat.includes.clone(),
            texts: Vec::new(),
        },
        prefix,
        suffix,
        chunks,
        title_origin,
    }
}

pub fn build(files: &BTreeMap<String, String>, root: &str) -> Instrumented {
    instrument(&flatten(files, root))
}

pub fn is_root_source(text: &str) -> bool {
    let code = comment_re().replace_all(text, "").to_string();
    code.contains("\\documentclass") || code.contains("\\begin{document}")
}

/// A root file whose include graph reaches `target` (`prefer` first).
pub fn including_root(
    files: &BTreeMap<String, String>,
    target: &str,
    prefer: Option<&str>,
) -> Option<String> {
    let mut roots: Vec<&String> = files
        .iter()
        .filter(|(p, t)| p.ends_with(".tex") && is_root_source(t))
        .map(|(p, _)| p)
        .collect();
    roots.sort_by_key(|p| {
        let not_preferred = prefer.map(|pr| p.as_str() != pr).unwrap_or(true);
        (not_preferred, p.to_string())
    });
    for r in roots {
        let fl = flatten(files, r);
        if fl.files.iter().any(|f| f == target) {
            return Some(r.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn marker_roundtrip() {
        let m = marker(5, 12);
        assert_eq!(
            find_markers(&format!("x{m}y")),
            vec![(1, m.len() + 1, 5, 12)]
        );
        assert_eq!(strip_markers(&format!("a{m}b")), "ab");
        let s = separator(9);
        assert_eq!(separator_serial(s.trim()), Some(9));
        assert_eq!(separator_serial("plain"), None);
    }

    #[test]
    fn flatten_origins_and_includes() {
        let f = files(&[
            ("main.tex", "\\documentclass{article} % note\n\\begin{document}\n\\input{ch1}\ntail\n\\end{document}\n"),
            ("ch1.tex", "line-a\n% gone\nline-b\n"),
        ]);
        let flat = flatten(&f, "main.tex");
        assert_eq!(flat.files, vec!["main.tex", "ch1.tex"]);
        assert!(flat.text.contains("line-a"));
        assert!(!flat.text.contains("% note"));
        assert!(!flat.text.contains("% gone"));
        assert!(flat.text.contains("\\documentclass{article}"));
        assert!(flat.text.contains("tail"));
        // the include came from main.tex line 3 → ch1 (idx 1)
        assert_eq!(flat.includes, vec![(0, 3, 1)]);
        // origin of "line-a" is (ch1=1, line 1)
        let p = flat.text.find("line-a").unwrap();
        assert_eq!(flat.origin(p), (1, 1));
        let q = flat.text.find("line-b").unwrap();
        assert_eq!(flat.origin(q), (1, 3)); // comment line removed → raw line 3
        let t = flat.text.find("tail").unwrap();
        assert_eq!(flat.origin(t), (0, 4));
    }

    #[test]
    fn flatten_nested_and_resolution() {
        let f = files(&[
            (
                "main.tex",
                "\\begin{document}\n\\input{dir/a}\n\\end{document}\n",
            ),
            ("dir/a.tex", "\\input{b}\n"),
            ("dir/b.tex", "deep\n"),
        ]);
        let flat = flatten(&f, "main.tex");
        assert!(flat.text.contains("deep"));
        assert_eq!(flat.files.len(), 3);
    }

    #[test]
    fn instrument_marks_and_chunks() {
        let f = files(&[(
            "main.tex",
            "\\documentclass{article}\n\\title{Title Here}\n\\begin{document}\nFirst paragraph words.\n\nSecond \\textbf{bold} line.\n\n\\section{Head}\nBody text.\n\\end{document}\n",
        )]);
        let inst = build(&f, "main.tex");
        assert!(inst.prefix.ends_with("\\begin{document}"));
        assert!(inst.suffix.starts_with("\\end{document}"));
        // three chunks (two paragraphs + section+body)
        assert_eq!(
            inst.chunks.len(),
            3,
            "{:?}",
            inst.chunks
                .iter()
                .map(|c| c.text.clone())
                .collect::<Vec<_>>()
        );
        // every chunk has at least one marker with a valid origin
        for (i, ch) in inst.chunks.iter().enumerate() {
            assert!(!ch.marks.is_empty(), "chunk {i} has no marks");
            assert_eq!(ch.marks.len(), ch.origins.len());
        }
        // title origin present (in the prefix, file 0)
        let (fi, line) = inst.title_origin.unwrap();
        assert_eq!((fi, line), (0, 2));
        // assemble: markers+separators between prefix/suffix, parses
        let serials: Vec<u32> = (0..inst.chunks.len() as u32).collect();
        let assembled = inst.assemble(&serials);
        assert!(assembled.starts_with(inst.prefix.as_str()));
        assert!(assembled.contains(&marker(1, 0)));
        assert!(assembled.contains(&separator(1).trim()));
    }

    #[test]
    fn no_markers_inside_math_or_tikz() {
        let f = files(&[(
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\ntext $a+b$ more\n\n\\begin{tikzpicture}\\node {x};\\end{tikzpicture}\n\n\\begin{equation}x=y\\end{equation}\n\\end{document}\n",
        )]);
        let inst = build(&f, "main.tex");
        for (i, ch) in inst.chunks.iter().enumerate() {
            let m = ch.marked(0);
            // marker must not land inside $...$, tikzpicture or equation bodies
            let stripped_env = strip_markers(&ch.text);
            let _ = stripped_env;
            for (start, _end, _, _) in find_markers(&m) {
                let before = &m[..start];
                let dollar = before.matches('$').count();
                assert_eq!(dollar % 2, 0, "marker inside math in chunk {i}: {m:?}");
                assert!(!before
                    .rfind("\\begin{tikzpicture}")
                    .map(|p| !m[p..].contains("\\end{tikzpicture}"))
                    .unwrap_or(false));
                assert!(!before
                    .rfind("\\begin{equation}")
                    .map(|p| !m[p..start].contains("\\end{equation}"))
                    .unwrap_or(false));
            }
        }
    }

    #[test]
    fn root_detection() {
        let f = files(&[
            (
                "main.tex",
                "\\documentclass{article}\\begin{document}\\input{ch}\\end{document}",
            ),
            ("ch.tex", "\\section{x}"),
        ]);
        assert!(is_root_source(f["main.tex"].as_str()));
        assert!(!is_root_source(f["ch.tex"].as_str()));
        assert_eq!(
            including_root(&f, "ch.tex", None).as_deref(),
            Some("main.tex")
        );
        assert_eq!(
            including_root(&f, "main.tex", None).as_deref(),
            Some("main.tex")
        );
    }
}
