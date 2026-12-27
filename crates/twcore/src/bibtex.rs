//! BibTeX parse / in-place edit / analysis — a port of `app/bibtex.py`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use fancy_regex::Regex;
use serde_json::{json, Value};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BibError(pub String);

pub type BibMap = BTreeMap<String, String>;

// ── data model ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Field {
    /// lowercase
    pub name: String,
    /// editor form: inner text, macros as #name#
    pub value: String,
    /// exactly as in the file (or as it will be written)
    pub raw: String,
    pub name_raw: String,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub etype: String,
    pub key: String,
    pub fields: Vec<Field>,
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub type_raw: String,
}

impl Entry {
    pub fn get(&self, name: &str) -> String {
        let name = name.to_lowercase();
        self.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.value.clone())
            .unwrap_or_default()
    }

    pub fn has(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.fields
            .iter()
            .any(|f| f.name == name && !f.value.trim().is_empty())
    }

    pub fn as_dict(&self) -> BibMap {
        self.fields
            .iter()
            .map(|f| (f.name.clone(), f.value.clone()))
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub text: String,
    pub entries: Vec<Entry>,
    pub strings: BibMap,
    pub preambles: Vec<String>,
    pub errors: Vec<(u32, String)>, // (line, message)
}

impl Database {
    pub fn find(&self, key: &str) -> Option<&Entry> {
        if let Some(e) = self.entries.iter().find(|e| e.key == key) {
            return Some(e);
        }
        let lower = key.to_lowercase();
        self.entries.iter().find(|e| e.key.to_lowercase() == lower)
    }
}

// ── constants ──────────────────────────────────────────────────────────────

pub const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const MONTHS_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
pub const DEFAULT_KEY_PATTERN: &str = "[auth][year]";
const ALIASES: [(&str, &str); 3] = [
    ("conference", "inproceedings"),
    ("electronic", "online"),
    ("www", "online"),
];
pub const FIELD_ORDER: [&str; 31] = [
    "author",
    "editor",
    "title",
    "subtitle",
    "journal",
    "journaltitle",
    "booktitle",
    "series",
    "edition",
    "volume",
    "number",
    "chapter",
    "pages",
    "school",
    "institution",
    "organization",
    "publisher",
    "address",
    "howpublished",
    "type",
    "month",
    "year",
    "date",
    "isbn",
    "issn",
    "doi",
    "eprint",
    "archiveprefix",
    "primaryclass",
    "url",
    "urldate",
];

fn alias(kind: &str) -> &str {
    ALIASES
        .iter()
        .find(|(a, _)| *a == kind)
        .map(|(_, b)| *b)
        .unwrap_or(kind)
}

/// (type, required[with a/b alternatives], optional)
fn types() -> &'static Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    static T: OnceLock<Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)>> = OnceLock::new();
    T.get_or_init(|| {
        vec![
            (
                "article",
                vec!["author", "title", "journal", "year/date"],
                vec![
                    "volume", "number", "pages", "month", "doi", "url", "note", "issn",
                ],
            ),
            (
                "book",
                vec!["author/editor", "title", "publisher", "year/date"],
                vec![
                    "volume", "number", "series", "address", "edition", "month", "isbn", "doi",
                    "url", "note",
                ],
            ),
            (
                "inproceedings",
                vec!["author", "title", "booktitle", "year/date"],
                vec![
                    "editor",
                    "volume",
                    "number",
                    "series",
                    "pages",
                    "address",
                    "month",
                    "organization",
                    "publisher",
                    "doi",
                    "url",
                    "note",
                ],
            ),
            (
                "incollection",
                vec!["author", "title", "booktitle", "publisher", "year/date"],
                vec![
                    "editor", "volume", "number", "series", "type", "chapter", "pages", "address",
                    "edition", "month", "doi", "url", "note",
                ],
            ),
            (
                "inbook",
                vec![
                    "author/editor",
                    "title",
                    "chapter/pages",
                    "publisher",
                    "year/date",
                ],
                vec![
                    "volume", "number", "series", "type", "address", "edition", "month", "doi",
                    "url", "note",
                ],
            ),
            (
                "phdthesis",
                vec!["author", "title", "school", "year/date"],
                vec!["type", "address", "month", "doi", "url", "note"],
            ),
            (
                "mastersthesis",
                vec!["author", "title", "school", "year/date"],
                vec!["type", "address", "month", "doi", "url", "note"],
            ),
            (
                "techreport",
                vec!["author", "title", "institution", "year/date"],
                vec!["type", "number", "address", "month", "doi", "url", "note"],
            ),
            (
                "proceedings",
                vec!["title", "year/date"],
                vec![
                    "editor",
                    "volume",
                    "number",
                    "series",
                    "address",
                    "month",
                    "organization",
                    "publisher",
                    "doi",
                    "url",
                    "note",
                ],
            ),
            (
                "booklet",
                vec!["title"],
                vec![
                    "author",
                    "howpublished",
                    "address",
                    "month",
                    "year",
                    "doi",
                    "url",
                    "note",
                ],
            ),
            (
                "manual",
                vec!["title"],
                vec![
                    "author",
                    "organization",
                    "address",
                    "edition",
                    "month",
                    "year",
                    "doi",
                    "url",
                    "note",
                ],
            ),
            (
                "misc",
                vec![],
                vec![
                    "author",
                    "title",
                    "howpublished",
                    "month",
                    "year",
                    "eprint",
                    "archiveprefix",
                    "primaryclass",
                    "doi",
                    "url",
                    "note",
                ],
            ),
            (
                "unpublished",
                vec!["author", "title", "note"],
                vec!["month", "year", "doi", "url"],
            ),
            (
                "online",
                vec!["author/editor", "title", "url", "year/date"],
                vec!["subtitle", "urldate", "organization", "note"],
            ),
            (
                "thesis",
                vec!["author", "title", "type", "institution", "year/date"],
                vec!["address", "month", "doi", "url", "note"],
            ),
            (
                "report",
                vec!["author", "title", "type", "institution", "year/date"],
                vec!["number", "address", "month", "doi", "url", "note"],
            ),
            (
                "software",
                vec!["author/editor", "title", "url/doi", "year/date"],
                vec!["version", "publisher", "note"],
            ),
            (
                "dataset",
                vec!["author/editor", "title", "year/date"],
                vec!["publisher", "version", "doi", "url", "note"],
            ),
        ]
    })
}

pub fn type_specs() -> Value {
    let mut out = serde_json::Map::new();
    for (t, req, opt) in types() {
        out.insert(t.to_string(), json!({ "required": req, "optional": opt }));
    }
    Value::Object(out)
}

// ── scanning ───────────────────────────────────────────────────────────────

struct Scanner<'a> {
    t: &'a [u8],
    s: &'a str,
    i: usize,
}

impl<'a> Scanner<'a> {
    fn new(s: &'a str) -> Scanner<'a> {
        Scanner {
            t: s.as_bytes(),
            s,
            i: 0,
        }
    }
    fn ws(&mut self) {
        while self.i < self.t.len() && self.t[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&self) -> u8 {
        if self.i < self.t.len() {
            self.t[self.i]
        } else {
            0
        }
    }
    fn ident(&mut self) -> &'a str {
        let start = self.i;
        while self.i < self.t.len() {
            let c = self.t[self.i] as char;
            if c.is_ascii_alphanumeric() || "_-:.+/'!$&*?^`|~".contains(c) {
                self.i += 1;
            } else {
                break;
            }
        }
        &self.s[start..self.i]
    }
    /// Read a {balanced} group starting at '{'; return it including braces.
    fn braced(&mut self) -> Result<&'a str, BibError> {
        let start = self.i;
        let mut depth = 0i64;
        while self.i < self.t.len() {
            let c = self.t[self.i];
            if c == b'\\' {
                self.i += 2;
                continue;
            }
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 {
                    self.i += 1;
                    return Ok(&self.s[start..self.i]);
                }
            }
            self.i += 1;
        }
        Err(BibError("unbalanced braces".into()))
    }
    fn quoted(&mut self) -> Result<&'a str, BibError> {
        let start = self.i;
        let mut depth = 0i64;
        self.i += 1;
        while self.i < self.t.len() {
            let c = self.t[self.i];
            if c == b'\\' {
                self.i += 2;
                continue;
            }
            if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth < 0 {
                    return Err(BibError("unbalanced braces in a quoted value".into()));
                }
            } else if c == b'"' && depth == 0 {
                self.i += 1;
                return Ok(&self.s[start..self.i]);
            }
            self.i += 1;
        }
        Err(BibError("unterminated quoted value".into()))
    }
    /// Raw text of a field value: part (# part)*. Stops before ',' or close.
    fn value(&mut self, close: u8) -> Result<&'a str, BibError> {
        let start = self.i;
        loop {
            self.ws();
            let c = self.peek();
            if c == b'{' {
                self.braced()?;
            } else if c == b'"' {
                self.quoted()?;
            } else if c != 0 && (c.is_ascii_alphanumeric() || b"_-:.+".contains(&c)) {
                self.ident();
            } else {
                return Err(BibError("expected a value".into()));
            }
            let end = self.i;
            self.ws();
            if self.peek() == b'#' {
                self.i += 1;
                continue;
            }
            return Ok(self.s[start..end].trim());
        }
    }
}

fn line_of(text: &str, pos: usize) -> u32 {
    text.as_bytes()[..pos]
        .iter()
        .filter(|&&c| c == b'\n')
        .count() as u32
        + 1
}

/// Raw value → [(kind, text)], kind in {"str","num","macro"}.
fn split_parts(raw: &str) -> Result<Vec<(&'static str, String)>, BibError> {
    let mut s = Scanner::new(raw);
    let mut parts = Vec::new();
    loop {
        s.ws();
        let c = s.peek();
        if c == 0 {
            break;
        }
        if c == b'{' {
            let g = s.braced()?;
            parts.push(("str", g[1..g.len() - 1].to_string()));
        } else if c == b'"' {
            let g = s.quoted()?;
            parts.push(("str", g[1..g.len() - 1].to_string()));
        } else {
            let word = s.ident();
            if word.is_empty() {
                return Err(BibError(format!("unexpected {c:?} in a value")));
            }
            parts.push((
                if word.chars().all(|c| c.is_ascii_digit()) {
                    "num"
                } else {
                    "macro"
                },
                word.to_string(),
            ));
        }
        s.ws();
        if s.peek() == b'#' {
            s.i += 1;
        }
    }
    Ok(parts)
}

/// Raw field text → editor form (macros as #name#).
pub fn decode_value(raw: &str) -> String {
    let mut out = String::new();
    if let Ok(parts) = split_parts(raw) {
        for (kind, text) in parts {
            if kind == "macro" {
                out.push_str(&format!("#{text}#"));
            } else {
                out.push_str(&text);
            }
        }
    }
    out
}

fn macro_in_value_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"#([A-Za-z][\w:.+-]*)#").unwrap())
}

pub fn check_braces(value: &str) -> Result<(), BibError> {
    let mut depth = 0i64;
    let b: Vec<char> = value.chars().collect();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            '\\' => i += 1,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return Err(BibError("a '}' has no matching '{'".into()));
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(BibError("a '{' is never closed".into()));
    }
    Ok(())
}

/// Editor form → raw BibTeX: `#name#` becomes a bare macro when defined
/// (@string or month); everything else is a {braced} string.
pub fn encode_value(
    value: &str,
    known_macros: impl IntoIterator<Item = String>,
) -> Result<String, BibError> {
    check_braces(value)?;
    let mut known: Vec<String> = known_macros.into_iter().map(|m| m.to_lowercase()).collect();
    known.extend(MONTHS.iter().map(|m| m.to_string()));
    let mut pieces: Vec<String> = Vec::new();
    let mut pos = 0usize;
    let mut buf = String::new();
    // fancy-regex captures over value
    if let Ok(cs) = macro_in_value_re()
        .captures_iter(value)
        .collect::<Result<Vec<_>, _>>()
    {
        for c in cs {
            let m = c.get(1).unwrap();
            if !known.contains(&m.as_str().to_lowercase()) {
                continue;
            }
            let (ms, me) = (c.get(0).unwrap().start(), c.get(0).unwrap().end());
            if ms > pos {
                pieces.push(format!("{{{}}}", &value[pos..ms]));
            }
            pieces.push(m.as_str().to_string());
            pos = me;
        }
    }
    if pos < value.len() || pieces.is_empty() {
        pieces.push(format!("{{{}}}", &value[pos..]));
    }
    buf.push_str(&pieces.join(" # "));
    Ok(buf)
}

/// Parse a .bib file. Errors are collected, not raised.
pub fn parse(text: &str) -> Database {
    let mut db = Database {
        text: text.to_string(),
        ..Default::default()
    };
    let mut s = Scanner::new(text);
    let next_at = Regex::new(r"(?m)^\s*@").unwrap();
    loop {
        let at = match text[s.i..].find('@') {
            Some(off) => s.i + off,
            None => break,
        };
        s.i = at + 1;
        let kind_raw = s.ident().to_string();
        let kind = kind_raw.to_lowercase();
        s.ws();
        let opener = s.peek();
        if kind.is_empty() || (opener != b'{' && opener != b'(') {
            continue; // stray '@' (e.g. an e-mail in a comment)
        }
        let close = if opener == b'{' { b'}' } else { b')' };
        let r: Result<(), String> = (|| {
            if kind == "comment" {
                if opener == b'{' {
                    s.braced().map_err(|e| e.to_string())?;
                } else {
                    let end = text[s.i..].find(')').map(|p| s.i + p);
                    s.i = end.map(|e| e + 1).unwrap_or(text.len());
                }
                return Ok(());
            }
            s.i += 1;
            s.ws();
            if kind == "preamble" {
                let raw = s.value(close).map_err(|e| e.to_string())?;
                db.preambles.push(raw.to_string());
                s.ws();
                if s.peek() != close {
                    return Err("expected the end of @preamble".into());
                }
                s.i += 1;
                return Ok(());
            }
            if kind == "string" {
                let name = s.ident().to_lowercase();
                s.ws();
                if s.peek() != b'=' {
                    return Err("expected '=' in @string".into());
                }
                s.i += 1;
                let raw = s.value(close).map_err(|e| e.to_string())?;
                db.strings.insert(name, decode_value(raw));
                s.ws();
                if s.peek() != close {
                    return Err("expected the end of @string".into());
                }
                s.i += 1;
                return Ok(());
            }
            // a regular entry: key, then fields
            let kstart = s.i;
            while s.i < text.len()
                && !b",\n\r\t ".contains(&text.as_bytes()[s.i])
                && text.as_bytes()[s.i] != close
            {
                s.i += 1;
            }
            let key = text[kstart..s.i].trim().to_string();
            s.ws();
            let mut entry = Entry {
                etype: alias(&kind).to_string(),
                key: key.clone(),
                fields: Vec::new(),
                start: at,
                end: 0,
                line: line_of(text, at),
                type_raw: kind_raw.clone(),
            };
            if s.peek() == b',' {
                s.i += 1;
            }
            loop {
                s.ws();
                if s.peek() == close {
                    s.i += 1;
                    break;
                }
                if s.peek() == 0 {
                    return Err(format!(
                        "entry {} is never closed",
                        if key.is_empty() {
                            "(no key)".into()
                        } else {
                            key
                        }
                    ));
                }
                let fname = s.ident().to_string();
                if fname.is_empty() {
                    return Err(format!(
                        "expected a field name in {}",
                        if key.is_empty() {
                            "an entry".to_string()
                        } else {
                            key.clone()
                        }
                    ));
                }
                s.ws();
                if s.peek() != b'=' {
                    return Err(format!("expected '=' after {fname} in {key}"));
                }
                s.i += 1;
                let raw = s.value(close).map_err(|e| e.to_string())?;
                entry.fields.push(Field {
                    name: fname.to_lowercase(),
                    value: decode_value(raw),
                    raw: raw.to_string(),
                    name_raw: fname.clone(),
                });
                s.ws();
                if s.peek() == b',' {
                    s.i += 1;
                } else if s.peek() != close {
                    return Err(format!("expected ',' or the end of {key} after {fname}"));
                }
            }
            entry.end = s.i;
            if key.is_empty() {
                db.errors.push((
                    entry.line,
                    format!("an @{kind_raw} entry has no citation key"),
                ));
            }
            db.entries.push(entry);
            Ok(())
        })();
        if let Err(msg) = r {
            db.errors.push((line_of(text, at), msg));
            s.i = next_at
                .find(&text[at + 1..])
                .ok()
                .flatten()
                .map(|m| at + 1 + m.start())
                .unwrap_or(text.len());
        }
    }
    db
}

// ── writing ────────────────────────────────────────────────────────────────

pub fn format_entry(entry: &Entry, order: bool) -> String {
    let mut fields = entry.fields.clone();
    if order {
        fields.sort_by_key(|f| {
            FIELD_ORDER
                .iter()
                .position(|n| *n == f.name)
                .unwrap_or(FIELD_ORDER.len())
        });
    }
    let head = if entry.type_raw.is_empty() {
        entry.etype.clone()
    } else {
        entry.type_raw.clone()
    };
    let mut lines = vec![format!("@{}{}{},", head, "{", entry.key)];
    for f in &fields {
        let n = if f.name_raw.is_empty() {
            &f.name
        } else {
            &f.name_raw
        };
        lines.push(format!("  {n} = {},", f.raw));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

pub fn format_entry_ordered(entry: &Entry) -> String {
    format_entry(entry, true)
}

/// An Entry from editor values. Unchanged fields keep their original raw text.
pub fn build_entry(
    db: &Database,
    etype: &str,
    key: &str,
    values: &BibMap,
    old: Option<&Entry>,
) -> Result<Entry, BibError> {
    let mut etype = if etype.is_empty() { "misc" } else { etype }
        .trim()
        .to_lowercase();
    etype = alias(&etype).to_string();
    if etype.is_empty() || !etype.chars().all(|c| c.is_ascii_lowercase()) {
        return Err(BibError(format!("invalid entry type: '{etype}'")));
    }
    let key = key.trim();
    if key.is_empty() {
        return Err(BibError("the citation key is empty".into()));
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_:./+-".contains(c))
    {
        return Err(BibError(format!(
            "the citation key '{key}' may only use letters, digits and _ : . / + -"
        )));
    }
    let prev: BibMap = old
        .map(|o| {
            o.fields
                .iter()
                .map(|f| (f.name.clone(), f.raw.clone()))
                .collect()
        })
        .unwrap_or_default();
    let prev_names: BibMap = old
        .map(|o| {
            o.fields
                .iter()
                .map(|f| (f.name.clone(), f.name_raw.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut fields: Vec<Field> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in values {
        let name = name.trim().to_lowercase();
        if name.is_empty() || seen.contains(&name) {
            continue;
        }
        let mut cs = name.chars();
        let ok = cs.next().map(|c| c.is_ascii_lowercase()).unwrap_or(false)
            && cs.all(|c| c.is_ascii_alphanumeric() || "_-:.+".contains(c));
        if !ok {
            return Err(BibError(format!("invalid field name: '{name}'")));
        }
        seen.push(name.clone());
        if value.trim().is_empty() {
            continue;
        }
        if let Some(raw) = prev.get(&name) {
            // unchanged (compare editor values via decode)
            if let Some(o) = old {
                if o.get(&name) == *value {
                    fields.push(Field {
                        name: name.clone(),
                        value: value.clone(),
                        raw: raw.clone(),
                        name_raw: prev_names.get(&name).cloned().unwrap_or_default(),
                    });
                    continue;
                }
            }
        }
        let raw = encode_value(value, db.strings.keys().cloned())
            .map_err(|e| BibError(format!("{name}: {}", e.0)))?;
        fields.push(Field {
            name: name.clone(),
            value: value.clone(),
            raw,
            name_raw: name.clone(),
        });
    }
    let keep_type_raw = old
        .filter(|o| o.etype == etype)
        .map(|o| o.type_raw.clone())
        .unwrap_or_default();
    Ok(Entry {
        etype,
        key: key.to_string(),
        fields,
        start: 0, // sentinel; callers overwrite spans when editing in place
        end: usize::MAX,
        line: 0,
        type_raw: keep_type_raw,
    })
}

/// The file text with entry `key` rewritten (only its span changes).
pub fn replace_entry(db: &Database, key: &str, new: &Entry) -> Result<String, BibError> {
    let old = db
        .find(key)
        .ok_or_else(|| BibError(format!("no entry {key}")))?;
    let keep_order: Vec<String> = old.fields.iter().map(|f| f.name.clone()).collect();
    let names: std::collections::HashSet<String> =
        new.fields.iter().map(|f| f.name.clone()).collect();
    let overlapping = keep_order.iter().any(|n| names.contains(n));
    let body = if overlapping {
        let mut sorted = new.fields.clone();
        let idx: std::collections::HashMap<String, usize> = keep_order
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();
        sorted.sort_by_key(|f| {
            let base = idx.get(&f.name).cloned().unwrap_or(keep_order.len());
            (
                base,
                FIELD_ORDER
                    .iter()
                    .position(|n| *n == f.name)
                    .unwrap_or(FIELD_ORDER.len()),
            )
        });
        format_entry(
            &Entry {
                fields: sorted,
                ..new.clone()
            },
            false,
        )
    } else {
        format_entry(new, true)
    };
    Ok(format!(
        "{}{}{}",
        &db.text[..old.start],
        body,
        &db.text[old.end..]
    ))
}

pub fn append_entry(db: &Database, entry: &Entry) -> String {
    let text = &db.text;
    let stripped = text.trim();
    let sep = if stripped.is_empty() {
        ""
    } else if text.ends_with("\n\n") {
        "\n"
    } else if !text.ends_with('\n') {
        "\n\n"
    } else {
        "\n"
    };
    format!(
        "{}{}{}\n",
        if stripped.is_empty() { "" } else { text },
        sep,
        format_entry(entry, true)
    )
}

pub fn delete_entry(db: &Database, key: &str) -> Result<String, BibError> {
    let old = db
        .find(key)
        .ok_or_else(|| BibError(format!("no entry {key}")))?;
    let (mut start, mut end) = (old.start, old.end);
    let text = &db.text;
    while end < text.len() && (text.as_bytes()[end] == b' ' || text.as_bytes()[end] == b'\t') {
        end += 1;
    }
    if end < text.len() && text.as_bytes()[end] == b'\n' {
        end += 1;
    }
    if start >= 2
        && text.as_bytes()[start - 1] == b'\n'
        && text.as_bytes()[start - 2] == b'\n'
        && (end >= text.len() || text.as_bytes()[end] == b'\n')
    {
        start -= 1;
    }
    Ok(format!("{}{}", &text[..start], &text[end..]))
}

// ── LaTeX → plain text ─────────────────────────────────────────────────────

fn accents(c: char) -> char {
    match c {
        '\'' => '\u{0301}',
        '`' => '\u{0300}',
        '^' => '\u{0302}',
        '"' => '\u{0308}',
        '~' => '\u{0303}',
        '=' => '\u{0304}',
        '.' => '\u{0307}',
        'u' => '\u{0306}',
        'v' => '\u{030c}',
        'H' => '\u{030b}',
        'c' => '\u{0327}',
        'k' => '\u{0328}',
        'r' => '\u{030a}',
        'd' => '\u{0323}',
        'b' => '\u{0331}',
        _ => '\u{0301}',
    }
}

fn special(word: &str) -> Option<&'static str> {
    Some(match word {
        "ss" => "ß",
        "ae" => "æ",
        "AE" => "Æ",
        "oe" => "œ",
        "OE" => "Œ",
        "o" => "ø",
        "O" => "Ø",
        "aa" => "å",
        "AA" => "Å",
        "l" => "ł",
        "L" => "Ł",
        "i" => "ı",
        "j" => "ȷ",
        "dh" => "ð",
        "DH" => "Ð",
        "th" => "þ",
        "TH" => "Þ",
        "&" => "&",
        "%" => "%",
        "$" => "$",
        "_" => "_",
        "#" => "#",
        "{" => "{",
        "}" => "}",
        "textendash" => "–",
        "textemdash" => "—",
        "ldots" => "…",
        "dots" => "…",
        "textquoteright" => "’",
        "textquoteleft" => "‘",
        "S" => "§",
        "P" => "¶",
        "copyright" => "©",
        "textregistered" => "®",
        "texttrademark" => "™",
        _ => return None,
    })
}

/// Best-effort LaTeX → Unicode for display.
pub fn latex_to_text(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut out: String = s.to_string();
    // accents: \'e \'{e} \'e etc. (hand scan; regex replace with closures on chars)
    let chars: Vec<char> = out.chars().collect();
    let mut buf = String::with_capacity(out.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            let nxt = chars[i + 1];
            if "'`^\"~=.".contains(nxt) {
                // consume optional spaces, optional brace, letter, optional brace
                let mut j = i + 2;
                while j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                let mut braced = false;
                if j < chars.len() && chars[j] == '{' {
                    braced = true;
                    j += 1;
                }
                if j < chars.len() && chars[j] == '\\' {
                    j += 1;
                }
                if j < chars.len() && chars[j].is_alphabetic() {
                    buf.push(chars[j]);
                    buf.push(accents(nxt));
                    j += 1;
                    if braced && j < chars.len() && chars[j] == '}' {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            } else if "uvHckrdb".contains(nxt) {
                let mut j = i + 2;
                let mut braced = false;
                if j < chars.len() && chars[j] == '{' {
                    braced = true;
                    j += 1;
                }
                if j < chars.len() && chars[j] == '\\' {
                    j += 1;
                }
                if j < chars.len() && chars[j].is_alphabetic() {
                    buf.push(chars[j]);
                    buf.push(accents(nxt));
                    j += 1;
                    if braced && j < chars.len() && chars[j] == '}' {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            } else if "uvHckrdb".contains(nxt)
                && i + 2 < chars.len()
                && chars[i + 2] == ' '
                && i + 3 < chars.len()
                && chars[i + 3].is_alphabetic()
            {
                buf.push(chars[i + 3]);
                buf.push(accents(nxt));
                i += 4;
                continue;
            }
            // \command or \symbol
            let mut j = i + 1;
            let mut word = String::new();
            while j < chars.len() && chars[j].is_alphabetic() {
                word.push(chars[j]);
                j += 1;
            }
            if !word.is_empty() {
                if let Some(sp) = special(&word) {
                    buf.push_str(sp);
                    // optional trailing {}
                    if j < chars.len()
                        && chars[j] == ' '
                        && j + 1 < chars.len()
                        && chars[j + 1] == '{'
                        && j + 2 < chars.len()
                        && chars[j + 2] == '}'
                    {
                        j += 3;
                    } else if word.chars().all(|c| c.is_lowercase())
                        && j < chars.len()
                        && chars[j] == ' '
                    {
                        // \ss etc. may consume one space (python's \s?)
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                if matches!(word.as_str(), "LaTeXe" | "LaTeX" | "TeX" | "BibTeX") {
                    buf.push_str(&word);
                    i = j;
                    continue;
                }
                if matches!(
                    word.as_str(),
                    "textit"
                        | "textbf"
                        | "emph"
                        | "textsc"
                        | "texttt"
                        | "textrm"
                        | "textsf"
                        | "mbox"
                        | "text"
                        | "url"
                ) {
                    // skip command + following spaces
                    while j < chars.len() && chars[j] == ' ' {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                if word == "href" {
                    // \href{..} → skip braces group
                    if j < chars.len() && chars[j] == '{' {
                        let mut depth = 0;
                        while j < chars.len() {
                            if chars[j] == '{' {
                                depth += 1;
                            } else if chars[j] == '}' {
                                depth -= 1;
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                            j += 1;
                        }
                        while j < chars.len() && chars[j] == ' ' {
                            j += 1;
                        }
                    }
                    i = j;
                    continue;
                }
                buf.push('\\');
                buf.push_str(&word);
                i = j;
                continue;
            }
            // single special char escape: \& \% \$ \_ \# \{ \}
            if let Some(sp) = special(&nxt.to_string()) {
                buf.push_str(sp);
                i += 2;
                continue;
            }
            buf.push('\\');
            buf.push(nxt);
            i += 2;
            continue;
        }
        buf.push(c);
        i += 1;
    }
    let mut t = buf;
    t = t
        .replace("---", "—")
        .replace("--", "–")
        .replace('~', " ")
        .replace("``", "“")
        .replace("''", "”");
    // drop unescaped braces
    let mut t2 = String::with_capacity(t.len());
    let mut esc = false;
    for c in t.chars() {
        if esc {
            t2.push('\\');
            t2.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' => esc = true,
            '{' | '}' => {}
            c => t2.push(c),
        }
    }
    let t3 = t2.split_whitespace().collect::<Vec<_>>().join(" ");
    use unicode_normalization::UnicodeNormalization;
    t3.nfc().collect::<String>()
}

/// ascii-fold for key generation and comparisons.
pub fn ascii_fold(s: &str) -> String {
    let t = latex_to_text(s);
    let mut folded = String::with_capacity(t.len());
    for c in t.chars() {
        match c {
            'ß' => folded.push_str("ss"),
            'æ' => folded.push_str("ae"),
            'Æ' => folded.push_str("AE"),
            'œ' => folded.push_str("oe"),
            'Œ' => folded.push_str("OE"),
            'ø' => folded.push('o'),
            'Ø' => folded.push('O'),
            'ł' => folded.push('l'),
            'Ł' => folded.push('L'),
            'ı' => folded.push('i'),
            'ð' => folded.push('d'),
            'þ' => folded.push_str("th"),
            c => folded.push(c),
        }
    }
    // strip remaining non-ascii
    folded.chars().filter(|c| c.is_ascii()).collect()
}

// ── names ──────────────────────────────────────────────────────────────────

fn split_top(s: &str, sep: &str) -> Vec<String> {
    let depth = 0i64;
    let mut out: Vec<String> = Vec::new();
    let mut last = 0usize;
    let b: Vec<char> = s.chars().collect();
    let sep_chars: Vec<char> = sep.chars().collect();
    let mut i = 0usize;
    let mut d = depth;
    while i < b.len() {
        let c = b[i];
        if c == '{' {
            d += 1;
        } else if c == '}' {
            d -= 1;
        } else if d == 0 && sep_chars.contains(&c) {
            out.push(b[last..i].iter().collect());
            last = i + 1;
        }
        i += 1;
    }
    out.push(b[last..].iter().collect());
    out.into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

pub fn split_names(value: &str) -> Vec<String> {
    // split on " and " outside braces
    let b: Vec<char> = value.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut last = 0usize;
    let mut depth = 0i64;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
        } else if depth == 0
            && b.get(i..i + 3)
                .is_some_and(|w| w.iter().map(char::to_ascii_lowercase).eq("and".chars()))
            && (i == 0 || b[i - 1].is_whitespace())
            && (i + 3 == b.len() || b[i + 3].is_whitespace())
        {
            out.push(b[last..i].iter().collect());
            last = i + 3;
            i += 3;
            continue;
        }
        i += 1;
    }
    out.push(b[last..].iter().collect());
    out.into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// BibTeX name → {first, von, last, jr}.
pub fn parse_name(name: &str) -> (String, String, String, String) {
    let parts = split_top(name, ",");
    let words = |s: &str| -> Vec<String> { s.split_whitespace().map(|w| w.to_string()).collect() };
    let is_von = |w: &str| -> bool {
        let t = latex_to_text(w);
        !t.is_empty()
            && t.chars().next().map(|c| c.is_lowercase()).unwrap_or(false)
            && !w.starts_with('{')
    };
    if parts.len() >= 2 {
        let vl = words(&parts[0]);
        let mut k = 0;
        while k + 1 < vl.len() && is_von(&vl[k]) {
            k += 1;
        }
        return (
            parts.last().unwrap().clone(),
            vl[..k].join(" "),
            vl[k..].join(" "),
            if parts.len() == 3 {
                parts[1].clone()
            } else {
                String::new()
            },
        );
    }
    let ws = words(name);
    if ws.len() <= 1 {
        return (
            String::new(),
            String::new(),
            name.trim().to_string(),
            String::new(),
        );
    }
    let last_i = ws.len() - 1;
    let von_i = ws[..last_i].iter().position(|w| is_von(w));
    match von_i {
        None => (
            ws[..last_i].join(" "),
            String::new(),
            ws[last_i].clone(),
            String::new(),
        ),
        Some(vi) => {
            let mut j = vi;
            while j < last_i && is_von(&ws[j]) {
                j += 1;
            }
            (
                ws[..vi].join(" "),
                ws[vi..j].join(" "),
                ws[j..].join(" "),
                String::new(),
            )
        }
    }
}

pub fn last_names(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    for n in split_names(value) {
        if n.to_lowercase() == "others" {
            out.push("others".to_string());
            continue;
        }
        let (_, _, last, _) = parse_name(&n);
        out.push(latex_to_text(&last));
    }
    out
}

pub fn authors_short(value: &str) -> String {
    let names: Vec<String> = last_names(value)
        .into_iter()
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        return String::new();
    }
    if names.len() == 1 {
        return names[0].clone();
    }
    if names.len() == 2 && names[1] != "others" {
        return format!("{} and {}", names[0], names[1]);
    }
    format!("{} et al.", names[0])
}

pub fn year_of(e: &Entry) -> String {
    let y = if e.get("year").is_empty() {
        e.get("date")
    } else {
        e.get("year")
    };
    let mut n = String::new();
    for c in y.chars() {
        if c.is_ascii_digit() {
            n.push(c);
            if n.len() == 4 {
                return n;
            }
        } else if !n.is_empty() {
            n.clear();
        }
    }
    String::new()
}

/// Editor form with macros expanded (@string values, month names).
pub fn resolve(value: &str, strings: &BibMap) -> String {
    if let Ok(cs) = macro_in_value_re()
        .captures_iter(value)
        .collect::<Result<Vec<_>, _>>()
    {
        let mut out = value.to_string();
        for c in cs.iter().rev() {
            let whole = c.get(0).unwrap();
            let name = c.get(1).unwrap().as_str().to_lowercase();
            let repl = if let Some(v) = strings.get(&name) {
                v.clone()
            } else if let Some(pos) = MONTHS.iter().position(|m| *m == name) {
                MONTHS_FULL[pos].to_string()
            } else {
                c.get(1).unwrap().as_str().to_string()
            };
            out.replace_range(whole.range(), &repl);
        }
        return out;
    }
    value.to_string()
}

pub fn display(e: &Entry, strings: &BibMap) -> Value {
    let resolved: Vec<(String, String)> = e
        .fields
        .iter()
        .map(|f| (f.name.clone(), resolve(&f.value, strings)))
        .collect();
    let getr = |n: &str| -> String {
        resolved
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let who = {
        let a = getr("author");
        if a.is_empty() {
            getr("editor")
        } else {
            a
        }
    };
    let venue = {
        let mut v = getr("journal");
        for k in [
            "journaltitle",
            "booktitle",
            "publisher",
            "school",
            "institution",
            "howpublished",
        ] {
            if v.is_empty() {
                v = getr(k);
            }
        }
        if v.is_empty() && !getr("eprint").is_empty() {
            v = format!("arXiv:{}", getr("eprint"));
        }
        v
    };
    json!({
        "authors": authors_short(&who),
        "author_list": last_names(&who).into_iter().filter(|n| n != "others").collect::<Vec<_>>().join(", "),
        "title": latex_to_text(&getr("title")),
        "year": year_of(e),
        "venue": latex_to_text(&venue),
    })
}

pub fn links(e: &Entry) -> Value {
    let mut out = serde_json::Map::new();
    let doi = clean_doi(&e.get("doi"));
    if !doi.is_empty() {
        out.insert(
            "doi".into(),
            Value::String(format!("https://doi.org/{doi}")),
        );
    }
    let ax = arxiv_id(e);
    if !ax.is_empty() {
        out.insert(
            "arxiv".into(),
            Value::String(format!("https://arxiv.org/abs/{ax}")),
        );
    }
    let url = e.get("url");
    if url.starts_with("http://") || url.starts_with("https://") {
        out.insert("url".into(), Value::String(url));
    }
    Value::Object(out)
}

// ── citation keys ──────────────────────────────────────────────────────────

const STOP_WORDS: [&str; 32] = [
    "a", "an", "the", "of", "on", "in", "at", "to", "for", "and", "or", "with", "from", "by", "is",
    "are", "as", "via", "towards", "toward", "into", "its", "their", "der", "die", "das", "le",
    "la", "les", "de", "des", "du",
];

fn title_words(title: &str) -> Vec<String> {
    let folded = ascii_fold(title);
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in folded.chars() {
        if c.is_ascii_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn clean_key_part(s: &str) -> String {
    ascii_fold(s)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn key_field(e: &Entry, token: &str) -> String {
    let who = {
        let a = e.get("author");
        if a.is_empty() {
            e.get("editor")
        } else {
            a
        }
    };
    let lasts_all = last_names(&who);
    let etal = lasts_all.iter().any(|n| n == "others");
    let lasts: Vec<String> = lasts_all
        .iter()
        .filter(|n| !n.is_empty() && n.as_str() != "others")
        .map(|n| clean_key_part(n))
        .collect();
    let t = token.to_lowercase();
    match t.as_str() {
        "auth" => lasts.first().cloned().unwrap_or_default(),
        "authors" => lasts.concat(),
        "authetal" => {
            if lasts.is_empty() {
                String::new()
            } else if lasts.len() == 1 && !etal {
                lasts[0].clone()
            } else if lasts.len() == 2 && !etal {
                format!("{}And{}", lasts[0], lasts[1])
            } else {
                format!("{}EtAl", lasts[0])
            }
        }
        "auth.etal" => {
            if lasts.is_empty() {
                String::new()
            } else if lasts.len() == 1 && !etal {
                lasts[0].clone()
            } else if lasts.len() == 2 && !etal {
                format!("{}.{}", lasts[0], lasts[1])
            } else {
                format!("{}.etal", lasts[0])
            }
        }
        "authors2" | "authorsalpha" => {
            lasts[..2.min(lasts.len())].concat() + if lasts.len() > 2 || etal { "EtAl" } else { "" }
        }
        "year" => year_of(e),
        "shortyear" => {
            let y = year_of(e);
            if y.len() >= 2 {
                y[y.len() - 2..].to_string()
            } else {
                y
            }
        }
        _ if matches!(
            t.as_str(),
            "veryshorttitle" | "shorttitle" | "title" | "camel"
        ) =>
        {
            let ws = title_words(&e.get("title"));
            let content: Vec<&String> = ws
                .iter()
                .filter(|w| !STOP_WORDS.contains(&w.to_lowercase().as_str()))
                .collect();
            let content: Vec<&String> = if content.is_empty() {
                ws.iter().collect()
            } else {
                content
            };
            match t.as_str() {
                "veryshorttitle" => content.first().map(|w| w.to_string()).unwrap_or_default(),
                "shorttitle" => {
                    let n = 3.min(content.len());
                    content[..n].iter().map(|w| capitalize_first(w)).collect()
                }
                "camel" => content.iter().map(|w| capitalize_first(w)).collect(),
                _ => content
                    .iter()
                    .map(|w| w.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
            }
        }
        _ => String::new(),
    }
}

fn capitalize_first(w: &str) -> String {
    let mut cs = w.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().collect::<String>() + cs.as_str(),
        None => String::new(),
    }
}

/// The `[token]`s a key pattern understands, each optionally followed by
/// `:lower`, `:upper` or `:capitalize`.
pub const KEY_TOKENS: [&str; 11] = [
    "auth",
    "authors",
    "authetal",
    "auth.etal",
    "authorsalpha",
    "year",
    "shortyear",
    "veryshorttitle",
    "shorttitle",
    "title",
    "camel",
];

pub fn make_key(e: &Entry, pattern: &str) -> String {
    let pat = if pattern.is_empty() {
        DEFAULT_KEY_PATTERN
    } else {
        pattern
    };
    // \[([^\]]+)\] → expand token, empty token content dropped with brackets
    let chars: Vec<char> = pat.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close) = chars[i..].iter().position(|&c| c == ']') {
                let token: String = chars[i + 1..i + close].iter().collect();
                let (name, modifier) = token.split_once(':').unwrap_or((&token, ""));
                let v = key_field(e, name);
                out.push_str(&match modifier {
                    "lower" => v.to_lowercase(),
                    "upper" => v.to_uppercase(),
                    "capitalize" => capitalize_first(&v),
                    _ => v,
                });
                i += close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn unique_key(base: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if base.is_empty() {
        let mut k = "key".to_string();
        let mut i = 1;
        while taken(&k) {
            i += 1;
            k = format!("key{i}");
        }
        return k;
    }
    if !taken(base) {
        return base.to_string();
    }
    for suffix in [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ] {
        let k = format!("{base}{suffix}");
        if !taken(&k) {
            return k;
        }
    }
    let mut n = 2;
    loop {
        let k = format!("{base}{n}");
        if !taken(&k) {
            return k;
        }
        n += 1;
    }
}

// ── ids ────────────────────────────────────────────────────────────────────

pub fn clean_doi(s: &str) -> String {
    doi_re()
        .find(s)
        .ok()
        .flatten()
        .map(|m| {
            m.as_str()
                .trim_end_matches(|c: char| c.is_ascii_punctuation())
                .to_string()
        })
        .unwrap_or_default()
}

fn doi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\b(10\.\d{4,9}/[^\s"<>{}]+)"#).unwrap())
}

pub fn arxiv_id(e: &Entry) -> String {
    for v in [
        e.get("eprint"),
        e.get("arxiv_id"),
        e.get("url"),
        e.get("journal"),
    ] {
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        let lower = v.to_lowercase();
        if let Some(rest) = lower.strip_prefix("arxiv.org/abs/") {
            return rest.trim().to_string();
        }
        if lower.starts_with("http") && lower.contains("arxiv.org/abs/") {
            if let Some(p) = lower.find("arxiv.org/abs/") {
                return v[p + 14..]
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
            }
        }
        // new-style id in eprint
        let re =
            Regex::new(r"^\d{4}\.\d{4,5}(v\d+)?$|^[a-z\-]+(?:\.[A-Z]{2})?/\d{7}(v\d+)?$").unwrap();
        if re.is_match(v).unwrap_or(false) {
            return v.to_string();
        }
        let jre = Regex::new(r"(?i)arxiv\s*(?:preprint)?\s*:?\s*(\d{4}\.\d{4,5}(?:v\d+)?|[a-z\-]+(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)").unwrap();
        if let Ok(Some(m)) = jre.captures(v) {
            if let Some(g) = m.get(1) {
                return g.as_str().to_string();
            }
        }
    }
    String::new()
}

// ── problems ───────────────────────────────────────────────────────────────

fn requirement_met(e: &Entry, req: &str) -> bool {
    req.split('/').any(|alt| e.has(alt))
}

pub fn entry_problems(e: &Entry) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    match types().iter().find(|(t, ..)| *t == e.etype) {
        None => out.push(json!({
            "level": "info", "code": "unknown_type", "field": "",
            "message": format!("@{} is not a standard entry type; styles may print it as @misc", e.etype)
        })),
        Some((_, req, _)) => {
            for r in req {
                if !requirement_met(e, r) {
                    out.push(json!({
                        "level": "error", "code": "missing_required",
                        "field": r.split('/').next().unwrap_or(""),
                        "message": format!("missing required field {}", r.replace('/', " or "))
                    }));
                }
            }
        }
    }
    if !e.key.is_empty()
        && !e
            .key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_:./+-".contains(c))
    {
        out.push(json!({
            "level": "error", "code": "key_chars", "field": "",
            "message": "the key has characters BibTeX/biber may reject (spaces, braces, commas…)"
        }));
    }
    for f in &e.fields {
        if f.value.trim().is_empty() {
            out.push(json!({
                "level": "warn", "code": "empty_field", "field": f.name,
                "message": format!("{} is empty", f.name)
            }));
        }
    }
    let y = e.get("year");
    let y = y.trim();
    let year_ok = y.is_empty()
        || y.len() == 4 && y.chars().all(|c| c.is_ascii_digit())
        || (y.starts_with('#') && y.ends_with('#'));
    if !year_ok {
        out.push(json!({
            "level": "warn", "code": "year_format", "field": "year",
            "message": format!("year should be four digits (got \u{201c}{y}\u{201d})")
        }));
    }
    let pages = e.get("pages");
    let pages_re = Regex::new(r"\d\s*(?:-|–|—)\s*\d").unwrap();
    if pages_re.is_match(&pages).unwrap_or(false) && !pages.contains("--") {
        out.push(json!({
            "level": "warn", "code": "page_range", "field": "pages", "fix": "pages",
            "message": "page ranges use a double hyphen (12--15)"
        }));
    }
    let doi = e.get("doi");
    let doi = doi.trim();
    if !doi.is_empty() && (doi != clean_doi(doi) || clean_doi(doi).is_empty()) {
        out.push(json!({
            "level": "warn", "code": "doi_format", "field": "doi", "fix": "doi",
            "message": if clean_doi(doi).is_empty() {
                "doi doesn't look like a DOI"
            } else {
                "doi should be the bare identifier (10.xxxx/…)"
            }
        }));
    }
    let url = e.get("url");
    if doi.is_empty() && !clean_doi(&url).is_empty() && url.contains("doi.org") {
        out.push(json!({
            "level": "info", "code": "doi_in_url", "field": "url", "fix": "doi",
            "message": "the url is a DOI link — it belongs in the doi field"
        }));
    }
    let month = e.get("month");
    let month = month.trim();
    let month_macro = month.starts_with('#') && month.ends_with('#') && month.len() > 2;
    let full_names: Vec<String> = MONTHS_FULL.iter().map(|m| m.to_lowercase()).collect();
    let short3: Vec<String> = MONTHS.iter().map(|m| m.to_ascii_lowercase()).collect();
    let mlower = month.to_lowercase();
    if !month.is_empty()
        && !month_macro
        && (month.chars().all(|c| c.is_ascii_digit()) || full_names.contains(&mlower))
    {
        out.push(json!({
            "level": "info", "code": "month_format", "field": "month", "fix": "month",
            "message": "use a month macro (jan, feb, …) so styles can format it"
        }));
    }
    if !arxiv_id(e).is_empty() && e.get("eprint").is_empty() {
        out.push(json!({
            "level": "info", "code": "arxiv_fields", "field": "eprint", "fix": "arxiv",
            "message": "an arXiv id is in the entry but not in eprint / archiveprefix"
        }));
    }
    let acr = unprotected_acronyms(&e.get("title"));
    if !acr.is_empty() {
        out.push(json!({
            "level": "info", "code": "acronyms", "field": "title", "fix": "acronyms",
            "message": format!(
                "acronyms in the title aren't in braces, so styles may lowercase them: {}",
                acr[..4.min(acr.len())].join(", ")
            )
        }));
    }
    out
}

fn is_acronym(w: &str) -> bool {
    let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 2 {
        return false;
    }
    let uppers = letters.iter().filter(|c| c.is_uppercase()).count();
    uppers >= 2 && (uppers == letters.len() || w.chars().skip(1).any(|c| c.is_uppercase()))
}

fn unprotected_acronyms(title: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut depth = 0i64;
    let b: Vec<char> = title.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '{' {
            depth += 1;
            i += 1;
        } else if c == '}' {
            depth -= 1;
            i += 1;
        } else if c == '\\' {
            // skip \command
            i += 1;
            while i < b.len() && b[i].is_alphabetic() {
                i += 1;
            }
        } else if c.is_ascii_alphanumeric() || c == '-' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '-') {
                i += 1;
            }
            let tok: String = b[start..i].iter().collect();
            if depth == 0 && is_acronym(&tok) {
                found.push(tok);
            }
        } else {
            i += 1;
        }
    }
    found
}

pub fn database_problems(db: &Database) -> Vec<Value> {
    let mut out: Vec<Value> = db
        .errors
        .iter()
        .map(|(line, msg)| json!({ "level": "error", "code": "parse", "line": line, "key": "", "message": msg }))
        .collect();
    let mut seen: BibMap = BibMap::new();
    for e in &db.entries {
        let k = e.key.to_lowercase();
        if let Some(first_line) = seen.get(&k) {
            out.push(json!({
                "level": "error", "code": "duplicate_key", "line": e.line, "key": e.key,
                "message": format!("the key {} is used twice (lines {} and {})", e.key, first_line, e.line)
            }));
        } else {
            seen.insert(k, e.line.to_string());
        }
    }
    out
}

// ── cleanup ────────────────────────────────────────────────────────────────

pub const CLEANUPS: [(&str, &str); 6] = [
    ("pages", "Page ranges: 12-15 → 12--15"),
    ("doi", "DOI: bare identifier; a doi.org url moves to doi"),
    ("month", "Months: 3, March → mar"),
    (
        "arxiv",
        "arXiv: eprint, archiveprefix and primaryclass from the url or journal",
    ),
    ("whitespace", "Trim and collapse spaces; drop empty fields"),
    (
        "acronyms",
        "Protect acronyms in the title with braces: BERT → {BERT}",
    ),
];

pub fn cleanup_values(e: &Entry, actions: &[String]) -> BibMap {
    let mut v = e.as_dict();
    let has = |a: &str| actions.iter().any(|x| x == a);
    if has("whitespace") {
        let keys: Vec<String> = v.keys().cloned().collect();
        for k in keys {
            let cleaned = if k == "abstract" {
                v[&k].trim().to_string()
            } else {
                v[&k].split_whitespace().collect::<Vec<_>>().join(" ")
            };
            if cleaned.is_empty() {
                v.remove(&k);
            } else {
                v.insert(k, cleaned);
            }
        }
    }
    if has("pages") {
        if let Some(p) = v.get("pages").filter(|p| !p.is_empty()) {
            let re = Regex::new(r"(\w)\s*(?:–|—|-{1,3})\s*(\w)").unwrap();
            v.insert("pages".into(), re.replace_all(p, "${1}--${2}").to_string());
        }
    }
    if has("doi") {
        if let Some(d) = v.get("doi").filter(|d| !d.is_empty()) {
            let cd = clean_doi(d);
            if !cd.is_empty() {
                v.insert("doi".into(), cd);
            }
        } else if let Some(url) = v.get("url").filter(|u| u.contains("doi.org")).cloned() {
            let cd = clean_doi(&url);
            if !cd.is_empty() {
                v.remove("url");
                v.insert("doi".into(), cd);
            }
        }
    }
    if has("month") {
        if let Some(m) = v.get("month").cloned() {
            let m = m.trim().to_lowercase();
            let m = m.trim_end_matches('.');
            let m: &str = &m;
            let full_names: Vec<String> = MONTHS_FULL.iter().map(|x| x.to_lowercase()).collect();
            if !m.is_empty() {
                if m.chars().all(|c| c.is_ascii_digit())
                    && m.parse::<u32>()
                        .map(|n| (1..=12).contains(&n))
                        .unwrap_or(false)
                {
                    v.insert(
                        "month".into(),
                        format!("#{}#", MONTHS[m.parse::<usize>().unwrap() - 1]),
                    );
                } else if let Some(pos) = full_names.iter().position(|x| x == m) {
                    v.insert("month".into(), format!("#{}#", MONTHS[pos]));
                } else if m.len() <= 4 && MONTHS.contains(&m.get(..3).unwrap_or("")) {
                    v.insert("month".into(), format!("#{}#", &m[..3]));
                }
            }
        }
    }
    if has("arxiv") {
        let ax = arxiv_id(e);
        if !ax.is_empty() && !v.contains_key("eprint") {
            let no_ver = Regex::new(r"v\d+$").unwrap();
            v.insert("eprint".into(), no_ver.replace(&ax, "").to_string());
            v.insert("archiveprefix".into(), "arXiv".into());
            let j = v.get("journal").cloned().unwrap_or_default();
            let jre =
                Regex::new(r"(?i)^\s*arxiv(?: preprint)?(?: arxiv)?[:\s]*[\w./\-]+\s*$").unwrap();
            if jre.is_match(&j).unwrap_or(false) {
                v.remove("journal");
            }
        }
    }
    if has("acronyms") {
        if let Some(t) = v.get("title").cloned() {
            v.insert("title".into(), protect_acronyms(&t));
        }
    }
    v
}

pub fn protect_acronyms(title: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    let mut depth = 0i64;
    let b: Vec<char> = title.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '{' {
            depth += 1;
            i += 1;
        } else if c == '}' {
            depth -= 1;
            i += 1;
        } else if c == '\\' {
            i += 1;
            while i < b.len() && b[i].is_alphabetic() {
                i += 1;
            }
        } else if c.is_ascii_alphanumeric() || c == '-' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '-') {
                i += 1;
            }
            if depth == 0 {
                let tok: String = b[start..i].iter().collect();
                if is_acronym(&tok) {
                    let byte_start = title
                        .char_indices()
                        .nth(start)
                        .map(|(bi, _)| bi)
                        .unwrap_or(pos);
                    out.push_str(&title[pos..byte_start]);
                    out.push('{');
                    out.push_str(&tok);
                    out.push('}');
                    pos = title
                        .char_indices()
                        .nth(i)
                        .map(|(bi, _)| bi)
                        .unwrap_or(title.len());
                }
            }
        } else {
            i += 1;
        }
    }
    out.push_str(&title[pos..]);
    out
}

// ── duplicates ─────────────────────────────────────────────────────────────

pub fn norm_title(t: &str) -> String {
    let folded = ascii_fold(t).to_lowercase();
    let mut out = String::new();
    let mut prev_space = false;
    for c in folded.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn lcs_ratio(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut prev = vec![0usize; b.len() + 1];
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            cur[j] = if a[i - 1] == b[j - 1] {
                prev[j - 1] + 1
            } else {
                prev[j].max(cur[j - 1])
            };
        }
        std::mem::swap(&mut prev, &mut cur);
        cur.iter_mut().for_each(|x| *x = 0);
    }
    let lcs = prev[b.len()] as f64;
    2.0 * lcs / (a.len() + b.len()) as f64
}

pub fn is_duplicate(a: &BibMap, b: &BibMap) -> String {
    let da = clean_doi(a.get("doi").map(|s| s.as_str()).unwrap_or("")).to_lowercase();
    let db_ = clean_doi(b.get("doi").map(|s| s.as_str()).unwrap_or("")).to_lowercase();
    if !da.is_empty() && !db_.is_empty() {
        return if da == db_ {
            "same DOI".into()
        } else {
            String::new()
        };
    }
    let vstrip = Regex::new(r"v\d+$").unwrap();
    let ea = vstrip
        .replace(
            &a.get("eprint")
                .map(|s| s.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase(),
            "",
        )
        .to_string();
    let eb = vstrip
        .replace(
            &b.get("eprint")
                .map(|s| s.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase(),
            "",
        )
        .to_string();
    if !ea.is_empty() && !eb.is_empty() && ea == eb {
        return "same arXiv id".into();
    }
    let ta = norm_title(a.get("title").map(|x| x.as_str()).unwrap_or(""));
    let tb = norm_title(b.get("title").map(|x| x.as_str()).unwrap_or(""));
    if ta.is_empty() || tb.is_empty() || ta.len().min(tb.len()) < 12 {
        return String::new();
    }
    let year4 = |m: &BibMap| -> Option<i32> {
        let y = if m.get("year").map(|y| !y.is_empty()).unwrap_or(false) {
            m.get("year").unwrap().clone()
        } else {
            m.get("date").cloned().unwrap_or_default()
        };
        let mut n = String::new();
        for c in y.chars() {
            if c.is_ascii_digit() {
                n.push(c);
                if n.len() == 4 {
                    return n.parse().ok();
                }
            } else {
                n.clear();
            }
        }
        None
    };
    if let (Some(ya), Some(yb)) = (year4(a), year4(b)) {
        if (ya - yb).abs() > 1 {
            return String::new();
        }
    }
    if ta == tb {
        return "same title".into();
    }
    if lcs_ratio(&ta, &tb) >= 0.93 {
        return "nearly the same title".into();
    }
    String::new()
}

pub fn find_duplicates(db: &Database) -> Vec<Value> {
    let vals: Vec<BibMap> = db.entries.iter().map(|e| e.as_dict()).collect();
    let mut groups: Vec<Value> = Vec::new();
    let mut used: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for i in 0..db.entries.len() {
        if used.contains(&i) {
            continue;
        }
        let mut group = vec![i];
        let mut why = String::new();
        for j in i + 1..db.entries.len() {
            if used.contains(&j) {
                continue;
            }
            let r = is_duplicate(&vals[i], &vals[j]);
            if !r.is_empty() {
                if why.is_empty() {
                    why = r;
                }
                group.push(j);
            }
        }
        if group.len() > 1 {
            used.extend(group.iter().copied());
            groups.push(json!({
                "keys": group.iter().map(|&k| db.entries[k].key.clone()).collect::<Vec<_>>(),
                "reason": why,
            }));
        }
    }
    groups
}

pub fn merge_values(base: &BibMap, other: &BibMap) -> (BibMap, Vec<String>) {
    let mut merged = base.clone();
    let mut conflicts = Vec::new();
    for (k, v) in other {
        if v.trim().is_empty() {
            continue;
        }
        let cur = merged.get(k).cloned().unwrap_or_default();
        if cur.trim().is_empty() {
            merged.insert(k.clone(), v.clone());
        } else if norm_title(&cur) != norm_title(v) {
            conflicts.push(k.clone());
        }
    }
    (merged, conflicts)
}

// ── citations in LaTeX sources ─────────────────────────────────────────────

fn cite_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\\(?:[a-zA-Z]*cite[a-zA-Z]*|nocite)\*?\s*(?:\[[^\]]*\]\s*){0,2}\{([^}]*)\}")
            .unwrap()
    })
}

fn strip_tex_comments(src: &str) -> String {
    // (?<!\\)%.* → spaces (same length)
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '%' && (i == 0 || b[i - 1] != '\\') {
            while i < b.len() && b[i] != '\n' {
                // one space per byte, so offsets in the mask match `src`
                out.extend(std::iter::repeat_n(' ', b[i].len_utf8()));
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// key → [{file, line}] for every \cite-family command in .tex files.
pub fn citations(files: &BTreeMap<String, String>) -> BTreeMap<String, Vec<(String, u32)>> {
    let mut out: BTreeMap<String, Vec<(String, u32)>> = BTreeMap::new();
    for (path, src) in files {
        if !(path.to_lowercase().ends_with(".tex") || path.to_lowercase().ends_with(".ltx")) {
            continue;
        }
        let clean = strip_tex_comments(src);
        if let Ok(cs) = cite_re()
            .captures_iter(&clean)
            .collect::<Result<Vec<_>, _>>()
        {
            for c in cs {
                let whole = c.get(0).unwrap();
                let line = clean[..whole.start()].matches('\n').count() as u32 + 1;
                let keys = c.get(1).unwrap().as_str();
                for key in keys.split(',') {
                    let key = key.trim();
                    if !key.is_empty() && key != "*" {
                        out.entry(key.to_string())
                            .or_default()
                            .push((path.clone(), line));
                    }
                }
            }
        }
    }
    out
}

/// Replace citation key `old` by `new` inside \cite-family commands.
pub fn rename_citations(src: &str, old: &str, new: &str) -> (String, usize) {
    rename_citations_map(src, &BibMap::from([(old.to_string(), new.to_string())]))
}

/// Apply every `old → new` citation key rename at once, so that renames which
/// chain or swap (`a→b`, `b→a`) don't run into each other.
pub fn rename_citations_map(src: &str, renames: &BibMap) -> (String, usize) {
    // commands are found in the comment-free mask; offsets hold for `src`
    let mask = strip_tex_comments(src);
    let mut count = 0usize;
    let mut out = String::with_capacity(src.len());
    let mut last = 0usize;
    for c in cite_re().captures_iter(&mask).flatten() {
        let group = c.get(1).unwrap();
        let mut offset = group.start();
        for part in group.as_str().split(',') {
            let key = part.trim();
            if let Some(new) = renames.get(key) {
                let at = offset + (part.len() - part.trim_start().len());
                out.push_str(&src[last..at]);
                out.push_str(new);
                last = at + key.len();
                count += 1;
            }
            offset += part.len() + 1;
        }
    }
    out.push_str(&src[last..]);
    (out, count)
}

/// Whether `key` uses only characters BibTeX/biber accept in a citation key.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_:./+-".contains(c))
}

/// The file text with new citation keys for some entries (by position in
/// `db.entries`). Only the key itself changes; entries with the same old key
/// stay distinct, and nothing else is reformatted.
pub fn rekey_entries(db: &Database, new_keys: &BTreeMap<usize, String>) -> String {
    let mut text = db.text.clone();
    // back to front, so earlier spans keep their offsets
    for (i, key) in new_keys.iter().rev() {
        let Some(e) = db.entries.get(*i) else {
            continue;
        };
        let Some(open) = db.text[e.start..e.end].find(['{', '(']) else {
            continue;
        };
        let after = &db.text[e.start + open + 1..e.end];
        let at = e.start + open + 1 + (after.len() - after.trim_ascii_start().len());
        if db.text[at..].starts_with(&e.key) {
            text.replace_range(at..at + e.key.len(), key);
        }
    }
    text
}

/// .bib files named by \bibliography / \addbibresource (resolved to paths).
pub fn bib_resources(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (path, src) in files {
        if !path.to_lowercase().ends_with(".tex") {
            continue;
        }
        let clean = strip_tex_comments(src);
        let re = Regex::new(
            r"\\(?:bibliography|addbibresource|addglobalbib)\s*(?:\[[^\]]*\])?\{([^}]*)\}",
        )
        .unwrap();
        if let Ok(cs) = re.captures_iter(&clean).collect::<Result<Vec<_>, _>>() {
            for c in cs {
                for n in c.get(1).unwrap().as_str().split(',') {
                    let n = n.trim();
                    if !n.is_empty() {
                        names.push(if n.to_lowercase().ends_with(".bib") {
                            n.to_string()
                        } else {
                            format!("{n}.bib")
                        });
                    }
                }
            }
        }
    }
    let paths: Vec<&String> = files
        .keys()
        .filter(|p| p.to_lowercase().ends_with(".bib"))
        .collect();
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let hit = paths.iter().find(|p| {
            p.as_str() == n
                || p.ends_with(&format!("/{n}"))
                || p.rsplit('/').next() == n.rsplit('/').next().map(|s| s.to_string()).as_deref()
        });
        if let Some(h) = hit {
            if !out.contains(h) {
                out.push((*h).clone());
            }
        }
    }
    out
}

// ── API shapes ─────────────────────────────────────────────────────────────

pub fn entry_public(
    e: &Entry,
    text: &str,
    cited: &BTreeMap<String, Vec<(String, u32)>>,
    strings: &BibMap,
) -> Value {
    let uses = cited.get(&e.key).map(|v| v.len()).unwrap_or(0);
    json!({
        "key": e.key,
        "type": e.etype,
        "line": e.line,
        "fields": e.fields.iter().map(|f| json!({ "name": f.name, "value": f.value })).collect::<Vec<_>>(),
        "display": display(e, strings),
        "links": links(e),
        "problems": entry_problems(e),
        "cited": uses,
        "source": if !text.is_empty() && e.start < text.len() {
            Value::String(text[e.start..e.end.min(text.len())].to_string())
        } else {
            Value::String(format_entry(e, false))
        },
    })
}

// ── .bbl → .bib (arXiv sources without a bibliography database) ─────────────

/// Clean one .bbl entry body into plain text: drop formatting commands,
/// unwrap {\em …}-style spans, `~` → space, braces off, whitespace
/// collapsed. LaTeX quoting (``…'') survives for the title extraction.
fn bbl_clean(raw: &str) -> String {
    let mut t = raw.replace("\\newblock", " ");
    for _ in 0..3 {
        let re =
            Regex::new(r"\\(?:emph|em|textit|textbf|it|bf|textsc|textrm|url|href)\{([^{}]*)\}")
                .unwrap();
        let next = re.replace_all(&t, "$1").to_string();
        if next == t {
            break;
        }
        t = next;
    }
    let t = t.replace('~', " ");
    let t = Regex::new(r"\\[A-Za-z]+")
        .unwrap()
        .replace_all(&t, "")
        .to_string();
    let t = t.replace(['{', '}'], "");
    let mut out = String::with_capacity(t.len());
    let mut space = false;
    for c in t.trim().chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(c);
        }
    }
    out
}

/// The quoted title of a cleaned .bbl entry (``Title,'' / "Title,") —
/// the .bst convention — with trailing punctuation trimmed.
fn bbl_title(note: &str) -> Option<(String, usize, usize)> {
    let (open, close) = if note.contains("``") {
        ("``", "''")
    } else if note.contains('"') {
        ("\"", "\"")
    } else {
        return None;
    };
    let a = note.find(open)?;
    let rest = &note[a + open.len()..];
    let b = rest.find(close)?;
    let title: String = rest[..b]
        .trim_matches(|c: char| c == ',' || c == '.' || c == ';' || c == ' ')
        .to_string();
    if title.is_empty() {
        return None;
    }
    Some((title, a, a + open.len() + b + close.len()))
}

/// Transform a `.bbl` (the formatted, compiled bibliography arXiv
/// sources ship when the authors used no separate database) into BibTeX
/// entries. Fields are best-effort heuristics: the ``quoted'' title,
/// the author list before it, the first 19xx/20xx year, and the venue
/// between title and year — enough for the References panel and the KG.
pub fn bbl_to_bib(text: &str) -> String {
    let re = Regex::new(r"\\bibitem\s*(?:\[(?:[^\[\]]|\[[^\]]*\])*\])?\s*\{([^}]*)\}").unwrap();
    let ms: Vec<(usize, usize, String)> = re
        .captures_iter(text)
        .flatten()
        .filter_map(|c| {
            let key = c
                .get(1)
                .map(|g| g.as_str().trim().to_string())
                .unwrap_or_default();
            if key.is_empty() {
                None
            } else {
                Some((c.get(0).unwrap().start(), c.get(0).unwrap().end(), key))
            }
        })
        .collect();
    let mut out = String::from("% generated from a .bbl — fields are best-effort\n");
    for (i, (mstart, mend, key)) in ms.iter().enumerate() {
        let end = ms.get(i + 1).map(|(s, _, _)| *s).unwrap_or(text.len());
        let note = bbl_clean(&text[*mend..end]);
        if note.is_empty() {
            continue;
        }
        let year = Regex::new(r"\b(?:19|20)\d{2}\b")
            .unwrap()
            .find(&note)
            .ok()
            .flatten()
            .map(|m| m.as_str().to_string());
        let (title, authors, venue) = match bbl_title(&note) {
            Some((t, a, b)) => {
                let authors = note[..a]
                    .trim_end_matches(|c: char| c == ',' || c == '.' || c == ':' || c == ' ')
                    .trim_end_matches(" and")
                    .trim_end_matches("In")
                    .trim()
                    .to_string();
                let after = &note[b..];
                let venue = after
                    .trim_start_matches(|c: char| c == ',' || c == '.' || c == ' ')
                    .split_once(',')
                    .map(|(v, _)| v)
                    .unwrap_or(after)
                    .trim_end_matches(|c: char| c == ',' || c == '.' || c == ' ')
                    .to_string();
                (Some(t), authors, venue)
            }
            None => (None, String::new(), String::new()),
        };
        let has_core = title.is_some() || !authors.is_empty();
        let etype = if venue.is_empty() { "misc" } else { "article" };
        out.push_str(&format!("@{etype}{{{key},\n"));
        if !authors.is_empty() {
            out.push_str(&format!("  author = {{{authors}}},\n"));
        }
        if let Some(t) = &title {
            out.push_str(&format!("  title = {{{t}}},\n"));
        }
        if !venue.is_empty() {
            out.push_str(&format!("  journal = {{{venue}}},\n"));
        }
        if let Some(y) = &year {
            out.push_str(&format!("  year = {{{y}}},\n"));
        }
        if !has_core {
            let brief: String = note.chars().take(200).collect();
            out.push_str(&format!("  note = {{{brief}}},\n"));
        }
        out.push_str("}\n");
    }
    out
}

/// When a project ships a `.bbl` but no `.bib` (typical for arXiv),
/// synthesize one: `(path, content)` where the path follows the
/// `\\bibliography{…}` reference when there is one (so the document
/// resolves), else the .bbl's stem. None when a .bib already exists or
/// there is no .bbl.
pub fn bib_from_bbl_if_missing(files: &BibMap) -> Option<(String, String)> {
    if files.keys().any(|p| p.to_lowercase().ends_with(".bib")) {
        return None;
    }
    let (path, bbl) = files
        .iter()
        .find(|(p, _)| p.to_lowercase().ends_with(".bbl"))?;
    let stem = path
        .strip_suffix(".bbl")
        .or_else(|| path.strip_suffix(".BBL"))
        .unwrap_or(path);
    // name it after the \bibliography{...} reference when there is one, so
    // the document resolves; bib_resources only lists names that already
    // exist as files, hence the local scan
    let re = Regex::new(r"\\(?:bibliography|addbibresource)\s*(?:\[[^\]]*\])?\{([^}]*)\}").unwrap();
    let referenced = files
        .iter()
        .filter(|(p, _)| p.to_lowercase().ends_with(".tex"))
        .find_map(|(_, src)| {
            re.captures_iter(src)
                .flatten()
                .find_map(|c| {
                    c.get(1).map(|g| {
                        g.as_str()
                            .split(',')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string()
                    })
                })
                .filter(|n| !n.is_empty())
        })
        .map(|n| {
            // `./refs` is common and means `refs`
            let mut n = n.as_str();
            while let Some(rest) = n.strip_prefix("./") {
                n = rest;
            }
            if n.to_lowercase().ends_with(".bib") {
                n.to_string()
            } else {
                format!("{n}.bib")
            }
        })
        // a name that would leave the project falls back to the .bbl's own
        .filter(|n| crate::safepath::is_safe(n));
    let name = referenced
        .or_else(|| Some(format!("{stem}.bib")).filter(|n| crate::safepath::is_safe(n)))?;
    Some((name, bbl_to_bib(bbl)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIB: &str = r#"@string{jl = "Journal of Things"}

@article{vaswani2017,
  author = {Ashish Vaswani and Noam Shazeer and others},
  title = {Attention Is All You Need},
  journal = jl,
  year = {2017},
  pages = {12-15},
  doi = {https://doi.org/10.5555/3295222}
}

@inproceedings{ other20 ,
  author = {Liu, Jane and Bob von Smith},
  title = {A {Study} of stuff},
  booktitle = {Proc.\ of X},
  year 2017,
}

@misc{nokey, title={T}}
"#;

    #[test]
    fn parses_entries_and_strings() {
        let db = parse(BIB);
        assert_eq!(db.entries.len(), 2); // the malformed @inproceedings block is skipped
        assert_eq!(db.strings.get("jl").unwrap(), "Journal of Things");
        let e = db.find("vaswani2017").unwrap();
        assert_eq!(e.etype, "article");
        assert_eq!(e.get("title"), "Attention Is All You Need");
        assert_eq!(e.get("journal"), "#jl#"); // macro in editor form
        assert_eq!(
            e.get("author"),
            "Ashish Vaswani and Noam Shazeer and others"
        );
        // case-insensitive find
        assert!(db.find("NOKEY").is_some());
        // the malformed `year 2017,` block records an error and recovers
        assert!(!db.errors.is_empty());
        assert!(db.entries.iter().any(|e| e.key == "nokey"));
    }

    #[test]
    fn in_place_edit_keeps_other_entries() {
        let db = parse(BIB);
        let old = db.find("vaswani2017").unwrap();
        let mut values = old.as_dict();
        values.insert("year".into(), "2018".into());
        values.remove("pages");
        let new = build_entry(&db, "article", "vaswani2017", &values, Some(old)).unwrap();
        let text = replace_entry(&db, "vaswani2017", &new).unwrap();
        let db2 = parse(&text);
        assert_eq!(db2.find("vaswani2017").unwrap().get("year"), "2018");
        assert!(db2.find("vaswani2017").unwrap().get("pages").is_empty());
        // siblings untouched
        assert!(db2.find("nokey").is_some());
        assert!(db2.find("nokey").is_some());
        // delete
        let text2 = delete_entry(&db2, "vaswani2017").unwrap();
        let db3 = parse(&text2);
        assert!(db3.find("vaswani2017").is_none());
        assert!(db3.find("nokey").is_some());
    }

    #[test]
    fn append_formats_nicely() {
        let db = parse("");
        let mut values = BibMap::new();
        values.insert("author".into(), "A. Author".into());
        values.insert("title".into(), "Some {Title}".into());
        values.insert("year".into(), "2024".into());
        let e = build_entry(&db, "article", "au24", &values, None).unwrap();
        let text = append_entry(&db, &e);
        assert!(text.starts_with("@article{au24,\n  author = {A. Author},\n  title = {Some {Title}},\n  year = {2024},\n}"));
    }

    #[test]
    fn names_and_keys() {
        let mut v = BibMap::new();
        v.insert(
            "author".into(),
            "Jane von Neumann and John Smith and others".into(),
        );
        v.insert("title".into(), "The Art of A Study on Things".into());
        v.insert("year".into(), "1999".into());
        let db = Database::default();
        let e = build_entry(&db, "misc", "x", &v, None).unwrap();
        assert_eq!(
            last_names(&e.get("author")),
            vec!["Neumann", "Smith", "others"]
        );
        assert_eq!(authors_short(&e.get("author")), "Neumann et al.");
        assert_eq!(make_key(&e, ""), "Neumann1999"); // [auth][year]
        assert_eq!(make_key(&e, "[authetal][shortyear]"), "NeumannEtAl99");
        assert_eq!(make_key(&e, "[auth.etal]"), "Neumann.etal");
        // comma form
        let (first, von, last, jr) = parse_name("Smith, Jr, John");
        assert_eq!(
            (first.as_str(), von.as_str(), last.as_str(), jr.as_str()),
            ("John", "", "Smith", "Jr")
        );
    }

    #[test]
    fn latex_to_text_basics() {
        assert_eq!(latex_to_text(r#"J\"urgen M\"{u}ller"#), "Jürgen Müller");
        assert_eq!(latex_to_text("A--B and C---D"), "A–B and C—D");
        assert_eq!(
            latex_to_text(r#"G{\"o}del {von} Neumann"#),
            "Gödel von Neumann"
        );
        assert_eq!(latex_to_text("100\\% \\& stuff"), "100% & stuff");
        assert_eq!(
            latex_to_text(r#"G{\"o}del {von} Neumann"#),
            "Gödel von Neumann"
        );
    }

    #[test]
    fn problems_and_cleanup() {
        let mut v = BibMap::new();
        v.insert("author".into(), "A".into());
        v.insert("title".into(), "Deep BERT Models for GPT-3 Analysis".into());
        v.insert("year".into(), "2017".into());
        v.insert("pages".into(), "12-15".into());
        v.insert("doi".into(), "https://doi.org/10.1234/abc.def".into());
        v.insert("month".into(), "March".into());
        let db = Database::default();
        let e = build_entry(&db, "article", "k", &v, None).unwrap();
        let probs = entry_problems(&e);
        let codes: Vec<&str> = probs.iter().map(|p| p["code"].as_str().unwrap()).collect();
        assert!(codes.contains(&"missing_required"), "{probs:?}"); // no journal
        assert!(codes.contains(&"page_range"));
        assert!(codes.contains(&"doi_format"));
        assert!(codes.contains(&"month_format"));
        assert!(codes.contains(&"acronyms"));
        // cleanup fixes them
        let cleaned = cleanup_values(
            &e,
            &["pages", "doi", "month", "acronyms", "whitespace"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
        );
        assert_eq!(cleaned.get("pages").unwrap(), "12--15");
        assert_eq!(cleaned.get("doi").unwrap(), "10.1234/abc.def");
        assert_eq!(cleaned.get("month").unwrap(), "#mar#");
        assert!(cleaned.get("title").unwrap().contains("{BERT}"));
        assert!(!cleaned.contains_key("url"));
    }

    #[test]
    fn duplicates_found_and_merged() {
        let mut a = BibMap::new();
        a.insert("title".into(), "Attention Is All You Need".into());
        a.insert("year".into(), "2017".into());
        a.insert("doi".into(), "10.1/xyz".into());
        let mut b = BibMap::new();
        b.insert("title".into(), "Attention is all you need".into());
        b.insert("year".into(), "2017".into());
        b.insert("url".into(), "https://x/other".into());
        assert_eq!(is_duplicate(&a, &b), "same title");
        let (merged, conflicts) = merge_values(&a, &b);
        assert!(conflicts.is_empty());
        assert_eq!(merged.get("url").unwrap(), "https://x/other");
        b.insert("title".into(), "A Completely Different Work".into());
        assert_eq!(is_duplicate(&a, &b), "");
    }

    #[test]
    fn citations_scan_and_rename() {
        let mut files = BTreeMap::new();
        files.insert(
            "main.tex".to_string(),
            "Intro \\cite{vaswani2017} and \\cite[p.~5]{other20, third}.\n% \\cite{nope}\n\\nocite{*}\n".to_string(),
        );
        let cites = citations(&files);
        assert_eq!(cites.get("vaswani2017").unwrap().len(), 1);
        assert_eq!(cites.get("other20").unwrap().len(), 1);
        assert_eq!(cites.get("third").unwrap().len(), 1);
        assert!(!cites.contains_key("nope"), "comment cite must be skipped");
        assert!(!cites.contains_key("*"));
        let (renamed, n) = rename_citations(&files["main.tex"], "other20", "renamed20");
        assert_eq!(n, 1);
        assert!(renamed.contains("renamed20, third"));
        assert!(renamed.contains("\\cite{vaswani2017}"));
        assert!(renamed.contains("% \\cite{nope}"), "comment untouched");
    }

    #[test]
    fn arxiv_extraction() {
        let mut v = BibMap::new();
        v.insert("url".into(), "https://arxiv.org/abs/2301.12345v2".into());
        let db = Database::default();
        let e = build_entry(&db, "misc", "a", &v, None).unwrap();
        assert_eq!(arxiv_id(&e), "2301.12345v2");
        let cleaned = cleanup_values(&e, &["arxiv".to_string()].into_iter().collect::<Vec<_>>());
        assert_eq!(cleaned.get("eprint").unwrap(), "2301.12345");
        assert_eq!(cleaned.get("archiveprefix").unwrap(), "arXiv");
    }

    #[test]
    fn bbl_to_bib_extracts_fields() {
        let bbl = r#"\\begin{thebibliography}{10}

\\bibitem{Cary2018}
M.~Cary and A.~Pecoraro, ``On the Caccetta-H\\"aggkvist conjecture,'' {\\em arXiv preprint arXiv:1809.01573}, 2018.

\\bibitem[Aldred(1994)]{aldred1994}
R.~E.~L. Aldred and B.~Jackson, ``Edge colourings of cubic graphs,'', Discrete Math., vol.~128, pp. 1--3, 1994.

\\bibitem{weird}
No fields here at all.

\\end{thebibliography}
"#;
        let bib = bbl_to_bib(bbl);
        let db = parse(&bib);
        assert_eq!(db.entries.len(), 3, "{bib}");
        let e = db.find("Cary2018").unwrap();
        assert!(e.get("title").contains("Caccetta"), "{bib}");
        assert!(e.get("author").starts_with("M. Cary"), "{bib}");
        assert_eq!(e.get("year"), "2018");
        let e2 = db.find("aldred1994").unwrap();
        assert!(e2.get("title").contains("Edge colourings"), "{bib}");
        assert!(e2.get("journal").contains("Discrete"), "{bib}");
        // nothing extractable falls back to a note-bearing @misc
        let e3 = db.find("weird").unwrap();
        assert_eq!(e3.etype, "misc");
        assert!(e3.get("note").contains("No fields"));
    }

    #[test]
    fn bib_from_bbl_only_when_missing_and_named_after_the_document() {
        let mut files = BibMap::new();
        files.insert("main.tex".into(), "\\bibliography{refs}".into());
        files.insert(
            "paper.bbl".into(),
            "\\bibitem{k} A. Author, ``T,'' J. 2020.".into(),
        );
        // no .bib yet -> generated, named after the \\bibliography reference
        let (path, content) = bib_from_bbl_if_missing(&files).unwrap();
        assert_eq!(path, "refs.bib");
        assert!(content.contains("@article{k,"));
        // with a .bib present nothing is generated
        files.insert("refs.bib".into(), String::new());
        assert!(bib_from_bbl_if_missing(&files).is_none());
        // no reference -> the .bbl stem names it
        files.remove("refs.bib");
        files.insert("main.tex".into(), "no bib command".into());
        let (path, _) = bib_from_bbl_if_missing(&files).unwrap();
        assert_eq!(path, "paper.bib");
    }

    #[test]
    fn non_ascii_authors_split_without_panicking() {
        assert_eq!(split_names("王小明 and 李雷"), ["王小明", "李雷"]);
        assert_eq!(
            split_names("Gödel, Kurt AND Turing, Alan"),
            ["Gödel, Kurt", "Turing, Alan"]
        );
        assert_eq!(split_names("éa"), ["éa"]);
    }

    #[test]
    fn renames_apply_at_once_and_skip_comments() {
        let swap = BibMap::from([("a".into(), "b".into()), ("b".into(), "a".into())]);
        let (out, n) = rename_citations_map("\\cite{a} \\cite{b, a}", &swap);
        assert_eq!((out.as_str(), n), ("\\cite{b} \\cite{a, b}", 3));
        // a non-ASCII comment used to shift the comment mask
        let src = "% éééééééééé\n\\cite{old} a b % \\cite{old}\n\\cite{x,% ü old\n old}\n";
        let (out, n) = rename_citations(src, "old", "new");
        assert_eq!(n, 2, "{out}");
        assert!(out.contains("\n\\cite{new} a b % \\cite{old}\n"), "{out}");
        assert!(out.ends_with("\\cite{x,% ü old\n new}\n"), "{out}");
    }

    #[test]
    fn key_pattern_modifiers() {
        let db = parse("@misc{k, author={Smith, Ann}, year={2020}}");
        assert_eq!(make_key(&db.entries[0], "[auth:lower][year]"), "smith2020");
        assert_eq!(make_key(&db.entries[0], "[auth:upper]"), "SMITH");
    }

    #[test]
    fn bbl_name_from_the_document_stays_inside_the_project() {
        let bbl = "\\bibitem{k} A. Author, ``T,'' 2020.\n";
        for (arg, want) in [
            ("/tmp/pwn", "main.bib"),
            ("../../x", "main.bib"),
            (".git/x", "main.bib"),
            ("./refs", "refs.bib"),
            ("bib/refs.bib", "bib/refs.bib"),
        ] {
            let files = BibMap::from([
                ("main.bbl".into(), bbl.into()),
                ("main.tex".into(), format!("\\bibliography{{{arg}}}")),
            ]);
            assert_eq!(bib_from_bbl_if_missing(&files).unwrap().0, want, "{arg}");
        }
    }
}
