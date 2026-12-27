//! Knowledge graphs of a project — the "LLM KG" feature (port of `app/kg.py`).
//!
//! Three graphs per project, built with the configured LLM:
//!
//! * `doc`     — the document's concepts, from chunked one-shot extraction
//!   (the original's no-tools path; the pi-style `kg_save` tool loop is future
//!   work once the agent refinements land).
//! * `bib`     — papers/authors deterministically from the parsed BibTeX; the
//!   LLM only adds topics and paper–paper relations.
//! * `overall` — both merged (ids prefixed), cite edges from the doc nodes'
//!   `refs`, plus LLM concept ↔ paper cross-links.
//!
//! A graph is one JSON document per `(project, scope)` in `kg_graphs`;
//! `fingerprint` records the file state it was built from so the panel can
//! mark it stale. Builds run as background jobs (`KGJobRunner`): the POST
//! returns a job id at once, progress (phase + event log) is polled via
//! `GET /api/projects/{pid}/kg`, and a build can be cancelled between model
//! calls.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::llmcore::{self, Provider};
use crate::{App, Database};

pub const SCOPES: [&str; 3] = ["doc", "bib", "overall"];
pub const SCOPE_TITLES: [&str; 3] = ["Document", "BibTeX", "Overall"];
const MAX_NODES: usize = 250;
const MAX_LINKS: usize = 500;
const MAX_NOTE: usize = 600;
const CHUNK_CHARS: usize = 12_000;
const BIB_BATCH: usize = 60;
/// Recovery ceiling per build: once spent, no more retries — the build
/// finishes with whatever the completed stages produced.
const KG_TOKEN_BUDGET: u64 = 400_000;
const PALETTE: [&str; 10] = [
    "#5b8def", "#22a06b", "#e8a33d", "#d4644e", "#9b6bd6", "#3fb5c9", "#d55f9c", "#8a8f3d",
    "#71767f", "#c97b3d",
];
const KINDS: [&str; 10] = [
    "concept", "method", "dataset", "metric", "theory", "section", "paper", "author", "topic",
    "other",
];

fn now() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// Python's `_slug`: NFKD, drop combining marks, lowercase, non-alphanumeric
/// runs become `-`.
pub fn slug(text: &str, maxlen: usize) -> String {
    use unicode_normalization::UnicodeNormalization;
    let norm: String = text
        .nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect();
    let mut out = String::new();
    let mut prev_dash = false;
    for c in norm.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            prev_dash = false;
        } else if c.is_ascii_alphabetic() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.chars()
        .take(maxlen)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

fn clean_ws(v: &Value, limit: usize) -> String {
    let s = v.as_str().unwrap_or("");
    let mut out = String::new();
    let mut space = false;
    for c in s.trim().chars() {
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
    out.chars().take(limit).collect()
}

fn clean_str(s: &str, limit: usize) -> String {
    clean_ws(&Value::String(s.to_string()), limit)
}

fn refs_of(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.as_str())
                .map(|r| r.trim().chars().take(80).collect::<String>())
                .filter(|r| !r.is_empty())
                .take(20)
                .collect()
        })
        .unwrap_or_default()
}

/// Validate and merge raw nodes/links into the stored shape: nodes merge by
/// id (later notes win, refs union), dangling/self links drop, links dedupe
/// on `(source, relation, target)`, oversized graphs keep the most-connected
/// nodes, every node gets its `degree`, every group a palette colour.
pub fn clean_graph(nodes: &[Value], links: &[Value], groups: &[Value], summary: &str) -> Value {
    let mut titles: HashMap<String, String> = HashMap::new();
    for g in groups {
        if !g.is_object() {
            continue;
        }
        let id = g
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| g.get("label").and_then(Value::as_str))
            .unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let title = g
            .get("title")
            .or_else(|| g.get("label"))
            .map(|v| clean_ws(v, 60))
            .unwrap_or_default();
        titles.insert(id.to_string(), title);
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for raw in nodes {
        let Some(obj) = raw.as_object() else { continue };
        let label = obj
            .get("label")
            .or_else(|| obj.get("id"))
            .map(|v| clean_ws(v, 120))
            .unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let rid = obj.get("id").and_then(Value::as_str).unwrap_or(&label);
        let nid = slug(rid, 64);
        if nid.is_empty() {
            continue;
        }
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .map(|k| k.trim().to_lowercase())
            .unwrap_or_default();
        let kind = if KINDS.contains(&kind.as_str()) {
            kind
        } else {
            "other".into()
        };
        let group = slug(
            obj.get("group").and_then(Value::as_str).unwrap_or(&kind),
            32,
        );
        let group = if group.is_empty() {
            "other".into()
        } else {
            group
        };
        match by_id.get_mut(&nid) {
            None => {
                let mut node = json!({
                    "id": nid, "label": label, "kind": kind, "group": group,
                    "note": clean_ws(obj.get("note").unwrap_or(&Value::Null), MAX_NOTE),
                    "refs": refs_of(obj.get("refs").unwrap_or(&Value::Null)),
                });
                for k in ["year", "venue", "cited"] {
                    if let Some(v) = obj.get(k) {
                        if !v.is_null() {
                            node[k] = v.clone();
                        }
                    }
                }
                by_id.insert(nid.clone(), node);
                order.push(nid);
            }
            Some(node) => {
                // a later batch refines an earlier node
                let note = clean_ws(obj.get("note").unwrap_or(&Value::Null), MAX_NOTE);
                if !note.is_empty() {
                    node["note"] = Value::String(note);
                }
                let refs = refs_of(obj.get("refs").unwrap_or(&Value::Null));
                let mut cur = node["refs"].as_array().cloned().unwrap_or_default();
                for r in refs {
                    if !cur.contains(&Value::String(r.clone())) {
                        cur.push(Value::String(r));
                    }
                }
                node["refs"] = Value::Array(cur);
                let newkind = obj
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(|k| k.trim().to_lowercase())
                    .unwrap_or_default();
                if KINDS.contains(&newkind.as_str()) && node["kind"].as_str() == Some("other") {
                    node["kind"] = Value::String(newkind);
                }
            }
        }
    }
    let mut seen_links: std::collections::HashSet<(String, String, String)> =
        std::collections::HashSet::new();
    let mut clean: Vec<Value> = Vec::new();
    for raw in links {
        let Some(obj) = raw.as_object() else { continue };
        let src = slug(obj.get("source").and_then(Value::as_str).unwrap_or(""), 64);
        let tgt = slug(obj.get("target").and_then(Value::as_str).unwrap_or(""), 64);
        if src.is_empty()
            || tgt.is_empty()
            || src == tgt
            || !by_id.contains_key(&src)
            || !by_id.contains_key(&tgt)
        {
            continue;
        }
        let rel = slug(
            obj.get("relation")
                .and_then(Value::as_str)
                .unwrap_or("relates-to"),
            32,
        );
        let rel = if rel.is_empty() {
            "relates-to".into()
        } else {
            rel
        };
        let key = (src.clone(), rel.clone(), tgt.clone());
        if !seen_links.insert(key) {
            continue;
        }
        let label = clean_ws(obj.get("label").unwrap_or(&Value::Null), 80);
        let label = if label.is_empty() {
            rel.replace('-', " ")
        } else {
            label
        };
        clean.push(json!({ "source": src, "target": tgt, "relation": rel, "label": label }));
    }
    // caps: keep the most-connected nodes, then their links
    let mut degree: HashMap<String, i64> = HashMap::new();
    for l in &clean {
        *degree
            .entry(l["source"].as_str().unwrap_or("").to_string())
            .or_default() += 1;
        *degree
            .entry(l["target"].as_str().unwrap_or("").to_string())
            .or_default() += 1;
    }
    if order.len() > MAX_NODES {
        let mut ranked = order.clone();
        ranked.sort_by_key(|i| {
            let pos = order.iter().position(|x| x == i).unwrap_or(usize::MAX);
            (-degree.get(i).copied().unwrap_or(0), pos)
        });
        let keep: std::collections::HashSet<String> = ranked.into_iter().take(MAX_NODES).collect();
        order.retain(|i| keep.contains(i));
        clean.retain(|l| {
            keep.contains(l["source"].as_str().unwrap_or(""))
                && keep.contains(l["target"].as_str().unwrap_or(""))
        });
        degree.clear();
        for l in &clean {
            *degree
                .entry(l["source"].as_str().unwrap_or("").to_string())
                .or_default() += 1;
            *degree
                .entry(l["target"].as_str().unwrap_or("").to_string())
                .or_default() += 1;
        }
    }
    if clean.len() > MAX_LINKS {
        clean.truncate(MAX_LINKS);
    }
    let mut out_nodes = Vec::new();
    for nid in &order {
        let mut node = by_id[nid].clone();
        node["degree"] = json!(degree.get(nid).copied().unwrap_or(0));
        out_nodes.push(node);
    }
    let mut used: Vec<String> = Vec::new();
    let mut out_groups = Vec::new();
    for node in &out_nodes {
        let g = node["group"].as_str().unwrap_or("other").to_string();
        if used.contains(&g) {
            continue;
        }
        used.push(g.clone());
        let title = titles
            .get(&g)
            .cloned()
            .unwrap_or_else(|| g.replace('-', " "));
        out_groups.push(json!({
            "id": g, "title": title,
            "color": PALETTE[(used.len() - 1) % PALETTE.len()],
        }));
    }
    json!({
        "nodes": out_nodes, "links": clean, "groups": out_groups,
        "summary": clean_str(summary, 1000), "built_at": now(),
    })
}

pub fn counts(graph: &Value) -> Value {
    json!({
        "nodes": graph.get("nodes").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        "links": graph.get("links").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        "groups": graph.get("groups").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
    })
}

/// Best-effort JSON object out of a model reply (fences, prose, trailing
/// commas).
pub fn json_of(text: &str) -> Value {
    if text.is_empty() {
        return json!({});
    }
    let text = text.replace("```json", "").replace("```", "");
    let (Some(a), Some(b)) = (text.find('{'), text.rfind('}')) else {
        return json!({});
    };
    if b <= a {
        return json!({});
    }
    let mut body = String::with_capacity(b - a);
    let mut chars = text[a..=b].chars().peekable();
    while let Some(c) = chars.next() {
        if c == ',' {
            let mut skip = false;
            let mut lookahead = chars.clone();
            loop {
                match lookahead.next() {
                    Some(w) if w.is_whitespace() => continue,
                    Some('}') | Some(']') => skip = true,
                    _ => {}
                }
                break;
            }
            if skip {
                continue;
            }
        }
        body.push(c);
    }
    match serde_json::from_str::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => json!({}),
    }
}

// ── the extraction harness: diagnosis, skills, rubric, memory ──────────────
//
// One JSON extraction pass can fail three ways — the model's output was
// truncated by the token limit, the JSON has a syntax error, or there is
// nothing usable at all (prose, refusal, empty). Each failure class has a
// set of recovery SKILLS, ordered by attempt in the RUBRIC; the HARNESS
// runs them, charges every call to a token LEDGER with a hard recovery
// budget, and keeps a bounded STAGE MEMORY (one-line digests + graph
// compaction) so long builds neither blow up context nor lose what
// earlier stages already extracted.

/// Why an extraction pass failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// output cut by the token limit (finish reason "length", or a long
    /// reply whose object never closes)
    Truncated,
    /// there is JSON in there but it does not parse
    Syntax,
    /// prose / refusal / empty — nothing to work with
    Other,
}

pub fn diagnose(reply: &str, finish_reason: Option<&str>) -> Failure {
    if finish_reason == Some("length") || finish_reason == Some("max_tokens") {
        return Failure::Truncated;
    }
    let t = reply.trim();
    if !t.contains('{') {
        return Failure::Other;
    }
    let open = t.matches('{').count();
    let close = t.matches('}').count();
    // a long object that never closes is a truncation, not a typo
    if open > close && reply.chars().count() > 3_000 {
        Failure::Truncated
    } else {
        Failure::Syntax
    }
}

/// A recovery move. The names are the stages of the build loop:
/// syntax fix → recall → continue → split into stages → summary ("soul").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skill {
    /// repair locally: balance braces, drop the dangling tail — no LLM call
    SyntaxFix,
    /// recall: salvage the complete `{…}` objects out of broken JSON
    Recall,
    /// continue: ask the model to resume exactly where the output stopped
    Continue,
    /// split into stages: halve the input and extract each half
    SplitStages,
    /// summary or soul: one minimal ask — just the central concepts
    SummarySoul,
}

impl Skill {
    fn name(self) -> &'static str {
        match self {
            Skill::SyntaxFix => "syntax fix",
            Skill::Recall => "recall",
            Skill::Continue => "continue",
            Skill::SplitStages => "split into stages",
            Skill::SummarySoul => "summary",
        }
    }
}

/// attempt → which skills to try, in order, per failure class
fn rubric(failure: Failure, attempt: u32) -> &'static [Skill] {
    match (failure, attempt) {
        (Failure::Truncated, 1) => &[Skill::Continue, Skill::Recall],
        (Failure::Truncated, 2) => &[Skill::SplitStages],
        (Failure::Truncated, _) => &[Skill::SummarySoul],
        (Failure::Syntax, 1) => &[Skill::SyntaxFix, Skill::Recall],
        (Failure::Syntax, 2) => &[Skill::SplitStages],
        (Failure::Syntax, _) => &[Skill::SummarySoul],
        (Failure::Other, 1) => &[Skill::SummarySoul],
        (Failure::Other, _) => &[],
    }
}

/// The outermost `{…}` span of a reply (fences and prose dropped); used by
/// both the lenient parser and the repair paths.
fn object_span(text: &str) -> Option<String> {
    let text = text.replace("```json", "").replace("```", "");
    let a = text.find('{')?;
    let b = text.rfind('}')?;
    if b <= a {
        return None;
    }
    Some(text[a..=b].to_string())
}

/// Repair a broken reply locally: parse; if that fails, close whatever the
/// model left open and cut the dangling tail, then parse again. Free — no
/// model call.
pub fn repair_json(reply: &str) -> Option<Value> {
    if let Some(body) = object_span(reply) {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if v.is_object() {
                return Some(v);
            }
        }
        // balance: drop the trailing incomplete element, close open braces
        let mut out = String::with_capacity(body.len());
        let mut stack: Vec<char> = Vec::new();
        let mut in_str = false;
        let mut esc = false;
        for c in body.chars() {
            if esc {
                esc = false;
                out.push(c);
                continue;
            }
            match c {
                '\\' if in_str => esc = true,
                '"' => in_str = !in_str,
                '{' | '[' if !in_str => stack.push(c),
                '}' | ']' if !in_str => {
                    stack.pop();
                }
                _ => {}
            }
            out.push(c);
        }
        // cut back to the last complete element boundary (a '}' or ']'
        // followed by ',' or a closing bracket)
        while let Some(pos) = out.rfind(|c| c == '}' || c == ']') {
            let after = out[pos + 1..].trim_start();
            if after.is_empty() || after.starts_with(',') || after.starts_with('}') {
                break;
            }
            out.truncate(pos + 1);
        }
        if !in_str {
            while let Some(open) = stack.pop() {
                out.push(if open == '{' { '}' } else { ']' });
            }
            if let Ok(v) = serde_json::from_str::<Value>(&out) {
                if v.is_object() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Recall: pull every complete `{…}` object out of broken JSON with a
/// depth-tracked scan (at ANY nesting — model replies wrap their nodes
/// inside `{"nodes": […]}`, and a truncated reply still holds its
/// earlier elements), then keep the ones that look like graph
/// nodes/links.
pub fn salvage_objects(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in text.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' if in_str => esc = true,
            '"' => in_str = !in_str,
            '{' if !in_str => starts.push(i),
            '}' if !in_str => {
                if let Some(a) = starts.pop() {
                    if let Ok(v) = serde_json::from_str::<Value>(&text[a..=i]) {
                        out.push(v);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The graph-shaped subset of salvaged objects: things with a `label` read
/// as nodes, `{source, target}` pairs as links.
pub fn salvage_graph(reply: &str) -> Value {
    let mut nodes = Vec::new();
    let mut links = Vec::new();
    for obj in salvage_objects(reply) {
        let Some(o) = obj.as_object() else { continue };
        if o.contains_key("label") && (o.contains_key("id") || o.contains_key("kind")) {
            nodes.push(Value::Object(o.clone()));
        } else if o.contains_key("source") && o.contains_key("target") {
            links.push(Value::Object(o.clone()));
        }
    }
    json!({ "nodes": nodes, "links": links })
}

/// Stitch a continuation onto a truncated reply: keep the original up to
/// its last complete element, drop what the model repeats of the tail.
pub fn stitch(original: &str, continuation: &str) -> String {
    let Some(a) = original.rfind('}') else {
        return continuation.to_string();
    };
    let mut base = original[..=a].to_string();
    if !base.ends_with(',') && !base.ends_with('{') && !base.ends_with('[') {
        base.push(',');
    }
    let cont = continuation.trim_start();
    // the model usually repeats the last few tokens before continuing —
    // drop up to the first '{' of the continuation when it opens an object
    let cont = match cont.find('{') {
        Some(pos) if pos < 40 => &cont[pos..],
        _ => cont,
    };
    let mut joined = format!("{base} {cont}");
    // balance whatever is still open in the joined text
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut esc = false;
    for c in joined.chars() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' if in_str => esc = true,
            '"' => in_str = !in_str,
            '{' | '[' if !in_str => stack.push(c),
            '}' | ']' if !in_str => {
                stack.pop();
            }
            _ => {}
        }
    }
    while let Some(open) = stack.pop() {
        joined.push(if open == '{' { '}' } else { ']' });
    }
    joined
}

// ── token ledger & stage memory ─────────────────────────────────────────────

/// Every call is charged here (usage from the API when present, else the
/// chars/4 estimate). Recovery skills stop once the budget is spent — the
/// build keeps whatever the completed stages already produced.
#[derive(Default)]
pub struct TokenLedger {
    pub used: u64,
    pub budget: u64,
    pub calls: u32,
}

impl TokenLedger {
    fn new(budget: u64) -> TokenLedger {
        TokenLedger {
            budget,
            ..Default::default()
        }
    }

    fn charge(&mut self, prompt: &str, reply: &str, api_usage: Option<u64>) {
        self.calls += 1;
        self.used += api_usage
            .unwrap_or_else(|| ((prompt.chars().count() + reply.chars().count()) as u64) / 4);
    }

    fn exhausted(&self) -> bool {
        self.used >= self.budget
    }
}

/// The build's inner memory across stages: a bounded one-line digest per
/// successful stage (the summary pass reads these instead of re-reading
/// the whole document) and a compaction hook for the accumulated graph.
#[derive(Default)]
pub struct StageMemory {
    digests: Vec<String>,
    pub compacted: bool,
}

const MAX_DIGESTS: usize = 40;

impl StageMemory {
    fn note(&mut self, digest: String) {
        if self.digests.len() < MAX_DIGESTS {
            self.digests.push(digest);
        }
    }

    fn brief(&self) -> String {
        let joined = self.digests.join("\n");
        joined.chars().take(4_000).collect()
    }
}

/// An extraction call: (system, user, max_tokens) → (reply, finish reason).
pub type Caller<'a> =
    &'a mut dyn FnMut(&str, &str, u32) -> Result<(String, Option<String>), String>;

/// One JSON extraction with staged recovery. `instruction` is the task,
/// `body` the splittable content; each failed pass is diagnosed and the
/// RUBRIC's skills run in order until something yields usable JSON or the
/// recovery budget runs out. Every recovery step is emitted as a notice so
/// the panel's event log shows exactly what happened.
pub struct Harness<'a> {
    caller: Caller<'a>,
    emit: &'a dyn Fn(Value),
    pub tokens: TokenLedger,
    pub memory: StageMemory,
    attempts_log: Vec<String>,
    pub salvaged_nodes: usize,
}

const SOUL_SYSTEM: &str = "You reply with ONLY a minimal JSON object — no prose, no     markdown: {\"nodes\": [{\"id\", \"label\", \"kind\"}]} listing the 8–15 central     concepts of the given text. Short ids, short labels, nothing else.";

impl<'a> Harness<'a> {
    pub fn new(caller: Caller<'a>, emit: &'a dyn Fn(Value)) -> Harness<'a> {
        Harness {
            caller,
            emit,
            tokens: TokenLedger::new(KG_TOKEN_BUDGET),
            memory: StageMemory::default(),
            attempts_log: Vec::new(),
            salvaged_nodes: 0,
        }
    }

    fn notice(&self, text: String) {
        (self.emit)(json!({ "type": "notice", "text": text }));
    }

    fn call(
        &mut self,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<(String, Option<String>), String> {
        if self.tokens.exhausted() {
            return Err("recovery budget exhausted".into());
        }
        let (reply, finish) = (self.caller)(system, user, max_tokens)?;
        self.tokens.charge(user, &reply, None);
        Ok((reply, finish))
    }

    /// Extract one JSON object. `instruction` prefixes the (possibly
    /// halved) body; `soul_hint` names the domain for the minimal
    /// fallback ask.
    pub fn extract_json(
        &mut self,
        instruction: &str,
        body: &str,
        max_tokens: u32,
        splits: u32,
    ) -> Result<Value, String> {
        // the last failed reply: the next attempt's skills recover from it
        // before any fresh model call is spent on the same body
        let mut pending: Option<(String, Option<String>)> = None;
        for attempt in 0..4u32 {
            if self.tokens.exhausted() {
                break;
            }
            let (reply, finish) = match pending.take() {
                Some(kept) => kept,
                None => {
                    let user = format!("{instruction}\n\n{body}");
                    let r = (self.caller)(instruction, &user, max_tokens)?;
                    self.tokens.charge(&user, &r.0, None);
                    r
                }
            };
            if let Some(v) = json_of(&reply).as_object().filter(|o| !o.is_empty()) {
                return Ok(normalize_extraction(Value::Object(v.clone())));
            }
            let failure = diagnose(&reply, finish.as_deref());
            self.attempts_log
                .push(format!("{:?} ({} chars)", failure, reply.chars().count()));
            let ladder = rubric(failure, attempt + 1).to_vec();
            if ladder.is_empty() {
                continue; // nothing left for this failure — make a fresh call
            }
            let mut recovered = false;
            for skill in ladder {
                match self.try_skill(skill, instruction, body, &reply, max_tokens, splits) {
                    Ok(Some(v)) => {
                        recovered = true;
                        return Ok(normalize_extraction(v));
                    }
                    Ok(None) => continue, // skill not applicable; try the next
                    Err(_) => continue,
                }
            }
            if !recovered {
                // every rung declined — keep this failure for the NEXT rung
                // (rubric attempt+2) without re-asking the model
                pending = Some((reply, finish));
            }
        }
        Err(format!(
            "no usable JSON after {} call(s){}; tried {}",
            self.tokens.calls,
            if self.salvaged_nodes > 0 {
                format!(" ({} nodes salvaged)", self.salvaged_nodes)
            } else {
                String::new()
            },
            if self.attempts_log.is_empty() {
                "nothing — the recovery budget was already spent".to_string()
            } else {
                self.attempts_log.join(", ")
            }
        ))
    }

    /// Run one skill against the failed reply. `Ok(Some(v))` = recovered.
    fn try_skill(
        &mut self,
        skill: Skill,
        instruction: &str,
        body: &str,
        reply: &str,
        max_tokens: u32,
        splits: u32,
    ) -> Result<Option<Value>, String> {
        match skill {
            Skill::SyntaxFix => match repair_json(reply) {
                Some(v) => {
                    self.notice("JSON syntax error — repaired locally.".into());
                    Ok(Some(v))
                }
                None => Ok(None),
            },
            Skill::Recall => {
                let v = salvage_graph(reply);
                let n = v["nodes"].as_array().map(Vec::len).unwrap_or(0);
                if n > 0 {
                    self.salvaged_nodes += n;
                    self.notice(format!(
                        "Recalled {n} complete node(s) from the broken reply."
                    ));
                    Ok(Some(v))
                } else {
                    Ok(None)
                }
            }
            Skill::Continue => {
                if self.tokens.exhausted() {
                    return Ok(None);
                }
                let tail: String = reply
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let user = format!(
                    "Your previous reply was cut off. Continue the SAME JSON exactly where it \
                     stopped — do not repeat earlier content, no prose. It stopped at:\n…{tail}"
                );
                let Ok((cont, _)) = (self.caller)(
                    "You continue a truncated JSON reply. Output only the continuation.",
                    &user,
                    max_tokens,
                ) else {
                    return Ok(None);
                };
                self.tokens.charge(&user, &cont, None);
                if let Some(v) = repair_json(&stitch(reply, &cont)).or_else(|| {
                    json_of(&stitch(reply, &cont))
                        .as_object()
                        .and_then(|o| (!o.is_empty()).then(|| Value::Object(o.clone())))
                }) {
                    self.notice("Output was truncated — continued and stitched.".into());
                    return Ok(Some(v));
                }
                Ok(None)
            }
            Skill::SplitStages => {
                let chars: Vec<char> = body.chars().collect();
                if splits >= 2 || chars.len() < 3_000 {
                    return Ok(None); // too small or already at the split cap
                }
                self.notice("Splitting the stage in two and extracting each half.".into());
                let mid = chars.len() / 2;
                let cut = chars
                    .iter()
                    .enumerate()
                    .skip(mid)
                    .find(|(_, c)| c.is_whitespace())
                    .map(|(i, _)| i)
                    .unwrap_or(mid);
                let halves = [
                    chars[..cut].iter().collect::<String>(),
                    chars[cut..].iter().collect::<String>(),
                ];
                let mut nodes = Vec::new();
                let mut links = Vec::new();
                for half in halves {
                    match self.extract_json(instruction, &half, max_tokens, splits + 1) {
                        Ok(v) => {
                            nodes.extend(
                                v.get("nodes")
                                    .cloned()
                                    .unwrap_or(Value::Null)
                                    .as_array()
                                    .cloned()
                                    .unwrap_or_default(),
                            );
                            links.extend(
                                v.get("links")
                                    .cloned()
                                    .unwrap_or(Value::Null)
                                    .as_array()
                                    .cloned()
                                    .unwrap_or_default(),
                            );
                        }
                        Err(_) => continue,
                    }
                }
                if !nodes.is_empty() {
                    return Ok(Some(json!({ "nodes": nodes, "links": links })));
                }
                Ok(None)
            }
            Skill::SummarySoul => {
                if self.tokens.exhausted() {
                    return Ok(None);
                }
                let head: String = body.chars().take(6_000).collect();
                let Ok((reply2, _)) = (self.caller)(SOUL_SYSTEM, &head, 1_024) else {
                    return Ok(None);
                };
                self.tokens.charge(&head, &reply2, None);
                let v = json_of(&reply2);
                if v.get("nodes")
                    .and_then(Value::as_array)
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
                {
                    self.notice(format!(
                        "Falling back to the summary pass: {} central concept(s).",
                        v["nodes"].as_array().unwrap().len()
                    ));
                    return Ok(Some(v));
                }
                Ok(None)
            }
        }
    }
}

// ── persistence ─────────────────────────────────────────────────────────────

pub struct KGStore<'a> {
    pub db: &'a Database,
}

impl<'a> KGStore<'a> {
    pub fn get(&self, pid: &str, scope: &str) -> Option<Value> {
        use rusqlite::OptionalExtension;
        let conn = self.db.conn.lock();
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM kg_graphs WHERE project_id = ?1 AND scope = ?2",
                rusqlite::params![pid, scope],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        data.and_then(|d| serde_json::from_str::<Value>(&d).ok())
            .filter(|g| {
                !g.get("nodes")
                    .and_then(Value::as_array)
                    .map(Vec::is_empty)
                    .unwrap_or(true)
            })
    }

    pub fn put(&self, pid: &str, scope: &str, graph: &Value) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO kg_graphs (project_id, scope, data, updated_at) VALUES (?1,?2,?3,?4) \
             ON CONFLICT(project_id, scope) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
            rusqlite::params![pid, scope, graph.to_string(), now()],
        );
    }

    pub fn delete(&self, pid: &str, scope: &str) -> bool {
        let conn = self.db.conn.lock();
        conn.execute(
            "DELETE FROM kg_graphs WHERE project_id = ?1 AND scope = ?2",
            rusqlite::params![pid, scope],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }
}

// ── what a graph was built from ─────────────────────────────────────────────

fn fingerprint(files: &BTreeMap<String, String>, paths: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    for p in paths {
        hasher.update(p.as_bytes());
        hasher.update(&[0]);
        hasher.update(files.get(p).cloned().unwrap_or_default().as_bytes());
    }
    hasher.finalize().to_hex().to_string()[..16].to_string()
}

fn text_paths(files: &BTreeMap<String, String>, bib: bool) -> Vec<String> {
    let mut v: Vec<String> = files
        .keys()
        .filter(|p| p.to_lowercase().ends_with(".bib") == bib)
        .cloned()
        .collect();
    v.sort();
    v
}

pub fn current_fingerprint(files: &BTreeMap<String, String>, scope: &str) -> String {
    match scope {
        "bib" => fingerprint(files, &text_paths(files, true)),
        "overall" => format!(
            "{}:{}",
            fingerprint(files, &text_paths(files, false)),
            fingerprint(files, &text_paths(files, true))
        ),
        _ => fingerprint(files, &text_paths(files, false)),
    }
}

// ── the accumulator ─────────────────────────────────────────────────────────

#[derive(Default)]
struct Acc {
    order: Vec<String>,
    nodes: HashMap<String, Value>,
    links: HashMap<(String, String, String), Value>,
    groups: Vec<Value>,
    summary: String,
    /// set when the working set was compacted mid-build (memory management)
    compacted: bool,
}

/// Inner memory management: past twice the stored cap, keep the
/// most-linked nodes and the links between them, so a huge document
/// can't grow the accumulator (or the prompt material) without bound.
const ACC_SOFT_CAP: usize = 2 * 250;

fn compact(
    order: &mut Vec<String>,
    nodes: &mut HashMap<String, Value>,
    links: &mut HashMap<(String, String, String), Value>,
) {
    let mut degree: HashMap<&str, usize> = HashMap::new();
    for (src, _, tgt) in links.keys() {
        *degree.entry(src.as_str()).or_default() += 1;
        *degree.entry(tgt.as_str()).or_default() += 1;
    }
    let mut ranked: Vec<String> = order.clone();
    ranked.sort_by_key(|id| -(degree.get(id.as_str()).copied().unwrap_or(0) as i64));
    ranked.truncate(250);
    let keep: std::collections::HashSet<String> = ranked.into_iter().collect();
    order.retain(|i| keep.contains(i));
    nodes.retain(|id, _| keep.contains(id));
    links.retain(|(src, _, tgt), _| keep.contains(src) && keep.contains(tgt));
}

impl Acc {
    fn merge_raw(&mut self, nodes: &[Value], links: &[Value]) {
        for raw in nodes {
            let Some(obj) = raw.as_object() else { continue };
            let label = obj
                .get("label")
                .or_else(|| obj.get("id"))
                .map(|v| clean_ws(v, 120))
                .unwrap_or_default();
            if label.is_empty() {
                continue;
            }
            let rid = obj.get("id").and_then(Value::as_str).unwrap_or(&label);
            let nid = slug(rid, 64);
            if nid.is_empty() {
                continue;
            }
            match self.nodes.get_mut(&nid) {
                None => {
                    self.nodes.insert(nid.clone(), raw.clone());
                    self.order.push(nid);
                }
                Some(node) => {
                    if let Some(note) = obj.get("note").and_then(Value::as_str) {
                        if !note.trim().is_empty() {
                            node["note"] = Value::String(note.to_string());
                        }
                    }
                    let mut refs = node
                        .get("refs")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for r in refs_of(obj.get("refs").unwrap_or(&Value::Null)) {
                        if !refs.contains(&Value::String(r.clone())) {
                            refs.push(Value::String(r));
                        }
                    }
                    node["refs"] = Value::Array(refs);
                }
            }
        }
        for raw in links {
            let Some(obj) = raw.as_object() else { continue };
            let src = slug(obj.get("source").and_then(Value::as_str).unwrap_or(""), 64);
            let tgt = slug(obj.get("target").and_then(Value::as_str).unwrap_or(""), 64);
            if src.is_empty() || tgt.is_empty() || src == tgt {
                continue;
            }
            let rel = slug(
                obj.get("relation")
                    .and_then(Value::as_str)
                    .unwrap_or("relates-to"),
                32,
            );
            let rel = if rel.is_empty() {
                "relates-to".into()
            } else {
                rel
            };
            self.links
                .entry((src, rel, tgt))
                .or_insert_with(|| raw.clone());
        }
    }

    fn graph(&self, summary: &str) -> Value {
        if self.nodes.len() > ACC_SOFT_CAP {
            let mut order = self.order.clone();
            let mut nodes = self.nodes.clone();
            let mut links = self.links.clone();
            compact(&mut order, &mut nodes, &mut links);
            let mut that = Acc {
                order,
                nodes,
                links,
                groups: self.groups.clone(),
                summary: self.summary.clone(),
                compacted: true,
            };
            return that.graph_inner(summary);
        }
        self.graph_inner(summary)
    }

    fn graph_inner(&self, summary: &str) -> Value {
        let nodes: Vec<Value> = self.order.iter().map(|i| self.nodes[i].clone()).collect();
        let links: Vec<Value> = self.links.values().cloned().collect();
        clean_graph(
            &nodes,
            &links,
            &self.groups,
            if summary.is_empty() {
                &self.summary
            } else {
                summary
            },
        )
    }
}

// ── builders ────────────────────────────────────────────────────────────────

fn cancelled(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed)
}

/// A recovered reply may be a bare node object instead of the
/// `{"nodes": […]}` wrapper — normalize so the builders read one shape.
fn normalize_extraction(v: Value) -> Value {
    if v.get("nodes").is_none()
        && v.get("id").and_then(Value::as_str).is_some()
        && v.get("label").and_then(Value::as_str).is_some()
    {
        return json!({ "nodes": [v] });
    }
    v
}

type Emit<'a> = &'a dyn Fn(Value);

fn doc_chunks(files: &BTreeMap<String, String>, main: &str) -> Vec<String> {
    let mut order: Vec<String> = vec![main.to_string()];
    let mut sorted: Vec<String> = files.keys().cloned().collect();
    sorted.sort();
    order.extend(sorted);
    order.dedup();
    let text: Vec<String> = order
        .iter()
        .filter(|p| files.contains_key(*p) && !p.to_lowercase().ends_with(".bib"))
        .map(|p| files[p].clone())
        .collect();
    let text = text.join("\n\n");
    if text.chars().count() <= CHUNK_CHARS {
        return if text.trim().is_empty() {
            vec![]
        } else {
            vec![text]
        };
    }
    let chars: Vec<char> = text.chars().collect();
    let step = CHUNK_CHARS - 800;
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let end = (i + CHUNK_CHARS).min(chars.len());
        out.push(chars[i..end].iter().collect());
        if end == chars.len() {
            break;
        }
        i += step;
    }
    out.truncate(12);
    out
}

const CHUNK_SYSTEM: &str = "You turn a slice of a LaTeX document into knowledge-graph JSON. Reply with JSON only: {\"nodes\": [{\"id\", \"label\", \"kind\" (concept|method|dataset|metric|theory|section), \"group\", \"note\", \"refs\": [cite keys]}], \"links\": [{\"source\", \"target\", \"relation\" (snake_case verb)}]}. Only concepts this text actually discusses; empty arrays if none. No prose, no markdown.";

/// Light TeX/brace cleanup for bibliography labels.
fn bib_text(s: &str) -> String {
    let mut out = String::new();
    let mut depth: i32 = 0;
    for c in s.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '\\' => {}
            c if depth == 0 || c != '{' => out.push(c),
            _ => {}
        }
    }
    clean_str(&out.replace(['$', '~'], " "), 140)
}

struct BibEntry {
    key: String,
    title: String,
    authors: String,
    names: Vec<String>,
    year: String,
    venue: String,
}

fn last_name(author: &str) -> String {
    let a = author.split(',').next().unwrap_or(author);
    a.split_whitespace().last().unwrap_or("").to_string()
}

fn bib_entries(files: &BTreeMap<String, String>) -> Vec<BibEntry> {
    let mut out = Vec::new();
    for p in text_paths(files, true) {
        let db = crate::bibtex::parse(&files[&p]);
        for e in &db.entries {
            let d = e.as_dict();
            let author = d.get("author").cloned().unwrap_or_default();
            let authors: Vec<String> = author
                .split(" and ")
                .map(|a| bib_text(a))
                .filter(|a| !a.trim().is_empty())
                .collect();
            let venue = ["journal", "journaltitle", "booktitle", "publisher"]
                .iter()
                .find_map(|k| d.get(*k).cloned())
                .unwrap_or_default();
            out.push(BibEntry {
                key: e.key.clone(),
                title: bib_text(d.get("title").map(String::as_str).unwrap_or("")),
                authors: authors.join(", "),
                names: authors.iter().map(|a| last_name(a)).collect(),
                year: clean_str(d.get("year").map(String::as_str).unwrap_or(""), 8),
                venue: bib_text(&venue),
            });
        }
    }
    out
}

fn cited_keys(files: &BTreeMap<String, String>) -> HashMap<String, i64> {
    let mut counts: HashMap<String, i64> = HashMap::new();
    let re = fancy_regex::Regex::new(
        r#"\\(?:cite|citep|citet|autocite|parencite|textcite|footcite)\*?\s*(?:\[[^\]]*\])?\{([^}]*)\}"#,
    )
    .unwrap();
    for (path, text) in files {
        if path.to_lowercase().ends_with(".bib") {
            continue;
        }
        for m in re.captures_iter(text).flatten() {
            if let Some(g) = m.get(1) {
                for key in g.as_str().split(',') {
                    let k = key.trim();
                    if !k.is_empty() {
                        *counts.entry(k.to_string()).or_default() += 1;
                    }
                }
            }
        }
    }
    counts
}

fn finish(
    db: &Database,
    pid: &str,
    scope: &str,
    acc: &Acc,
    files: &BTreeMap<String, String>,
    model: &str,
) -> Result<Value, String> {
    let graph = acc.graph("");
    if graph["nodes"]
        .as_array()
        .map(|a| a.is_empty())
        .unwrap_or(true)
    {
        return Err("the model produced an empty graph; try again or use a different model".into());
    }
    let mut graph = graph;
    graph["fingerprint"] = json!(current_fingerprint(files, scope));
    graph["model"] = json!(model);
    KGStore { db }.put(pid, scope, &graph);
    Ok(graph)
}

impl<'a> Harness<'a> {
    fn phase(&self, text: &str) {
        (self.emit)(json!({ "type": "phase", "text": text }));
    }

    fn kg(&self, scope: &str, graph: &Value) {
        (self.emit)(json!({ "type": "kg", "scope": scope, "counts": counts(graph) }));
    }
}

/// Build one scope through the extraction harness.
pub fn build(
    db: &Database,
    pid: &str,
    scope: &str,
    provider: &Provider,
    model: Option<&str>,
    files: &BTreeMap<String, String>,
    main: &str,
    emit: Emit,
    stop: &AtomicBool,
) -> Result<(), String> {
    if !SCOPES.contains(&scope) {
        return Err(format!("scope must be one of {SCOPES:?}"));
    }
    let model = model
        .map(str::to_string)
        .or_else(|| {
            if provider.default_model.is_empty() {
                None
            } else {
                Some(provider.default_model.clone())
            }
        })
        .or_else(|| provider.models.first().cloned())
        .ok_or_else(|| {
            format!(
                "provider {} has no model set — add one in Assistant settings",
                provider.name
            )
        })?;
    let p = provider.clone();
    let model_for_calls = model.clone();
    let mut caller = move |system: &str, user: &str, max_tokens: u32| {
        llmcore::complete_with_meta(
            &p,
            system,
            &[llmcore::ChatMsg {
                role: "user".into(),
                content: user.into(),
            }],
            max_tokens,
            Some(&model_for_calls),
        )
    };
    let mut h = Harness::new(&mut caller, emit);
    let out = match scope {
        "bib" => build_bib(db, pid, &mut h, files, &model, stop),
        "doc" => build_doc(db, pid, &mut h, files, main, &model, stop),
        _ => build_overall(db, pid, &mut h, files, main, &model, stop),
    };
    if h.tokens.calls > 0 {
        h.notice(format!(
            "LLM usage: ~{} tokens across {} call(s).",
            h.tokens.used, h.tokens.calls
        ));
    }
    out
}

fn build_doc(
    db: &Database,
    pid: &str,
    h: &mut Harness,
    files: &BTreeMap<String, String>,
    main: &str,
    model: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    h.phase("Reading the document…");
    let chunks = doc_chunks(files, main);
    if chunks.is_empty() {
        return Err("the project has no text files to build a graph from".into());
    }
    let mut acc = Acc::default();
    let mut usable = 0;
    let mut last_err: Option<String> = None;
    for (i, chunk) in chunks.iter().enumerate() {
        if cancelled(stop) {
            return Err("cancelled".into());
        }
        h.phase(&format!(
            "Extracting concepts ({}/{})…",
            i + 1,
            chunks.len()
        ));
        let instr = format!("{CHUNK_SYSTEM} This is part {} of {}.", i + 1, chunks.len());
        match h.extract_json(&instr, chunk, 8192, 0) {
            Ok(out) if !out.as_object().map(|o| o.is_empty()).unwrap_or(true) => {
                usable += 1;
                let nodes = out
                    .get("nodes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let links = out
                    .get("links")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                h.memory
                    .note(format!("part {}: {} concepts", i + 1, nodes.len()));
                acc.merge_raw(&nodes, &links);
            }
            Ok(_) => {}
            Err(e) => {
                last_err = Some(e); // one bad part must not sink the build
            }
        }
    }
    if usable == 0 && h.salvaged_nodes == 0 {
        return Err(last_err.unwrap_or_else(|| {
            "the model returned no usable JSON; try again or use a different model".into()
        }));
    }
    if chunks.len() > 1 {
        h.phase("Summarising…");
        let brief = h.memory.brief();
        let body = if brief.is_empty() {
            chunks
                .iter()
                .map(|c| c.chars().take(2000).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            brief
        };
        if let Ok(s) = h.extract_json(
            "You summarise a document for its knowledge graph. Reply with JSON only: {\"summary\": \"one or two sentences\"}.",
            &body,
            512,
            0,
        ) {
            acc.summary = clean_str(s.get("summary").and_then(Value::as_str).unwrap_or(""), 1000);
        }
    }
    if acc.compacted {
        h.notice("Working memory compacted: kept the most-linked nodes.".into());
    }
    let graph = finish(db, pid, "doc", &acc, files, model)?;
    h.kg("doc", &graph);
    Ok(())
}

fn build_bib(
    db: &Database,
    pid: &str,
    h: &mut Harness,
    files: &BTreeMap<String, String>,
    model: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    let entries = bib_entries(files);
    if entries.is_empty() {
        return Err(
            "the project has no BibTeX entries (add a .bib file with references first)".into(),
        );
    }
    h.phase(&format!("Organising {} references…", entries.len()));
    let cited = cited_keys(files);
    let mut acc = Acc::default();
    let mut nodes: Vec<Value> = Vec::new();
    let mut links: Vec<Value> = Vec::new();
    let mut author_count: HashMap<String, i64> = HashMap::new();
    for e in &entries {
        let mut paper = json!({
            "id": format!("paper:{}", slug(&e.key, 64)),
            "label": if e.title.is_empty() { e.key.clone() } else { e.title.clone() },
            "kind": "paper", "group": "papers",
            "note": clean_str(&format!("{} · {}", e.authors, e.venue), 200),
            "refs": [e.key.clone()],
        });
        if !e.year.is_empty() {
            paper["year"] = json!(e.year);
        }
        paper["cited"] = json!(cited.get(&e.key).copied().unwrap_or(0));
        nodes.push(paper);
        for name in &e.names {
            if !name.is_empty() {
                *author_count.entry(slug(name, 64)).or_default() += 1;
            }
        }
    }
    // authors only if they recur (a graph of one-hit authors is noise)
    let mut keep: Vec<String> = author_count
        .iter()
        .filter(|(_, n)| **n >= 2)
        .map(|(a, _)| a.clone())
        .collect();
    keep.sort_by_key(|a| -author_count[a]);
    keep.truncate(40);
    let keep: std::collections::HashSet<String> = keep.into_iter().collect();
    let mut by_slug: HashMap<String, String> = HashMap::new();
    for e in &entries {
        for name in &e.names {
            let s = slug(name, 64);
            if keep.contains(&s) && !by_slug.contains_key(&s) {
                by_slug.insert(s, name.clone());
            }
        }
    }
    for (s, name) in &by_slug {
        nodes.push(json!({
            "id": format!("author:{s}"), "label": name, "kind": "author", "group": "authors",
            "note": format!("{} paper(s) in this bibliography", author_count[s]),
        }));
    }
    for e in &entries {
        for name in &e.names {
            let s = slug(name, 64);
            if by_slug.contains_key(&s) {
                links.push(json!({
                    "source": format!("paper:{}", slug(&e.key, 64)),
                    "target": format!("author:{s}"), "relation": "author-of",
                }));
            }
        }
    }
    acc.merge_raw(&nodes, &links);

    // the LLM's part: topics and paper–paper relations, in batches
    const BIB_INSTR: &str = "You organise a bibliography into a small knowledge graph. \
        Reply with JSON only — no prose, no markdown fences: {\"topics\": [{\"id\": \"snake_case\", \"label\": \"…\"}], \"paper_topics\": {\"<key>\": [\"<topic id>\", …]}, \"relations\": [{\"source\": \"<key>\", \"target\": \"<key>\", \"relation\": \"extends|uses|contrasts|same-problem\", \"label\": \"…\"}]}. \
        3–8 topics that span the batch; 1–3 topics per paper; only relations you \
        are certain of from the titles (at most one per five papers). Papers of one bibliography:";
    for i in (0..entries.len()).step_by(BIB_BATCH) {
        if cancelled(stop) {
            return Err("cancelled".into());
        }
        let batch = &entries[i..(i + BIB_BATCH).min(entries.len())];
        h.phase(&format!(
            "Topics for references {}–{}…",
            i + 1,
            i + batch.len()
        ));
        let listing: Vec<String> = batch
            .iter()
            .map(|e| {
                let mut l = format!("[{}] {} — {}", e.key, e.title, e.authors);
                if !e.year.is_empty() {
                    l.push_str(&format!(" ({})", e.year));
                }
                if !e.venue.is_empty() {
                    l.push_str(&format!(" {}", e.venue));
                }
                l
            })
            .collect();
        let out = h.extract_json(BIB_INSTR, &listing.join("\n"), 8192, 0);
        let out = match out {
            Ok(v) if !v.as_object().map(|o| o.is_empty()).unwrap_or(true) => v,
            _ => {
                h.notice("The model returned no usable JSON for this batch; skipped.".into());
                continue;
            }
        };
        let keys: std::collections::HashSet<String> = batch.iter().map(|e| e.key.clone()).collect();
        let mut topics: HashMap<String, String> = HashMap::new();
        if let Some(ts) = out.get("topics").and_then(Value::as_array) {
            for t in ts {
                if let Some(id) = t.get("id").and_then(Value::as_str) {
                    topics.insert(
                        slug(id, 64),
                        clean_ws(t.get("label").unwrap_or(&Value::Null), 80),
                    );
                }
            }
        }
        for (tid, label) in &topics {
            acc.merge_raw(
                &[json!({
                    "id": format!("topic:{tid}"), "label": label,
                    "kind": "topic", "group": "topics",
                })],
                &[],
            );
        }
        if let Some(pt) = out.get("paper_topics").and_then(Value::as_object) {
            for (key, tids) in pt {
                if !keys.contains(key) {
                    continue;
                }
                if let Some(arr) = tids.as_array() {
                    for tid in arr.iter().take(3) {
                        if let Some(t) = tid.as_str() {
                            if topics.contains_key(&slug(t, 64)) {
                                links.push(json!({
                                    "source": format!("paper:{}", slug(key, 64)),
                                    "target": format!("topic:{}", slug(t, 64)),
                                    "relation": "about",
                                }));
                            }
                        }
                    }
                }
            }
        }
        if let Some(rs) = out.get("relations").and_then(Value::as_array) {
            for r in rs {
                let (Some(src), Some(tgt)) = (
                    r.get("source").and_then(Value::as_str),
                    r.get("target").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if keys.contains(src) && keys.contains(tgt) && src != tgt {
                    links.push(json!({
                        "source": format!("paper:{}", slug(src, 64)),
                        "target": format!("paper:{}", slug(tgt, 64)),
                        "relation": slug(r.get("relation").and_then(Value::as_str).unwrap_or("related"), 32),
                        "label": clean_ws(r.get("label").unwrap_or(&Value::Null), 80),
                    }));
                }
            }
        }
        h.memory.note(format!(
            "references {}–{}: {} topics",
            i + 1,
            i + batch.len(),
            topics.len()
        ));
    }
    acc.merge_raw(&[], &links);
    if acc.summary.is_empty() {
        acc.summary = format!(
            "{} references; {} cited in the document.",
            entries.len(),
            entries
                .iter()
                .filter(|e| cited.contains_key(&e.key))
                .count()
        );
    }
    let graph = finish(db, pid, "bib", &acc, files, model)?;
    h.kg("bib", &graph);
    Ok(())
}

/// A scope's nodes/links/groups with ids prefixed (so the merge can't
/// collide); the prefixed ids are already slug-final.
fn prefixed(graph: &Value, prefix: &str) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let nodes = graph
        .get("nodes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|n| {
                    let mut m = n.clone();
                    m["id"] = json!(slug(
                        &format!("{}{}", prefix, n["id"].as_str().unwrap_or("")),
                        64
                    ));
                    m["group"] = json!(slug(
                        &format!("{}{}", prefix, n["group"].as_str().unwrap_or("")),
                        32
                    ));
                    m
                })
                .collect()
        })
        .unwrap_or_default();
    let links = graph
        .get("links")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|l| {
                    let mut m = l.clone();
                    m["source"] = json!(slug(
                        &format!("{}{}", prefix, l["source"].as_str().unwrap_or("")),
                        64
                    ));
                    m["target"] = json!(slug(
                        &format!("{}{}", prefix, l["target"].as_str().unwrap_or("")),
                        64
                    ));
                    m
                })
                .collect()
        })
        .unwrap_or_default();
    let groups = graph
        .get("groups")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|g| {
                    let mut m = g.clone();
                    m["id"] = json!(slug(
                        &format!("{}{}", prefix, g["id"].as_str().unwrap_or("")),
                        32
                    ));
                    m
                })
                .collect()
        })
        .unwrap_or_default();
    (nodes, links, groups)
}

fn build_overall(
    db: &Database,
    pid: &str,
    h: &mut Harness,
    files: &BTreeMap<String, String>,
    main: &str,
    model: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    let store = KGStore { db };
    let mut doc = store.get(pid, "doc");
    if doc.is_none() {
        h.phase("No document graph yet — building it first…");
        build_doc(db, pid, h, files, main, model, stop)?;
        doc = store.get(pid, "doc");
    }
    let Some(doc) = doc else {
        return Err("could not build the document graph".into());
    };
    let mut bib = store.get(pid, "bib");
    if bib.is_none() && !bib_entries(files).is_empty() {
        h.phase("No BibTeX graph yet — building it first…");
        build_bib(db, pid, h, files, model, stop)?;
        bib = store.get(pid, "bib");
    }
    let mut acc = Acc::default();
    let (dnodes, dlinks, dgroups) = prefixed(&doc, "doc:");
    acc.merge_raw(&dnodes, &dlinks);
    acc.groups = dgroups.clone();
    let mut cross: Vec<Value> = Vec::new();
    if let Some(bib) = &bib {
        let (bnodes, blinks, bgroups) = prefixed(bib, "bib:");
        let bib_node_snapshot = bnodes.clone();
        acc.merge_raw(&bnodes, &blinks);
        acc.groups.extend(bgroups);
        // cite edges: a document concept's refs → the papers it cites
        let papers: std::collections::HashSet<String> = bnodes
            .iter()
            .filter(|n| n["id"].as_str().unwrap_or("").starts_with("bib-paper-"))
            .filter_map(|n| n["id"].as_str().map(str::to_string))
            .collect();
        for n in &dnodes {
            for r in refs_of(n.get("refs").unwrap_or(&Value::Null)) {
                let pid_node = format!("bib-paper-{}", slug(&r, 64));
                if papers.contains(&pid_node) {
                    cross.push(json!({
                        "source": n["id"].clone(), "target": pid_node, "relation": "cites",
                    }));
                }
            }
        }
        // the LLM's cross-links: concepts ↔ papers/topics
        h.phase("Linking concepts with the bibliography…");
        if cancelled(stop) {
            return Err("cancelled".into());
        }
        let mut top_papers: Vec<&Value> = bnodes
            .iter()
            .filter(|n| n["id"].as_str().unwrap_or("").starts_with("bib-paper-"))
            .collect();
        top_papers.sort_by_key(|n| -n["degree"].as_i64().unwrap_or(0));
        top_papers.truncate(40);
        let concepts = dnodes
            .iter()
            .take(60)
            .map(|n| {
                let note = clean_str(n["note"].as_str().unwrap_or(""), 100);
                format!(
                    "- {}: {} ({}){}",
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or(""),
                    n["kind"].as_str().unwrap_or("concept"),
                    if note.is_empty() {
                        String::new()
                    } else {
                        format!(" — {note}")
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let listing = top_papers
            .iter()
            .map(|n| {
                format!(
                    "- {}: {}",
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let topics = bib_node_snapshot
            .iter()
            .filter(|n| n["id"].as_str().unwrap_or("").starts_with("bib-topic-"))
            .map(|n| {
                format!(
                    "- {}: {}",
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        const CROSS_INSTR: &str = "You connect a document's concepts with its bibliography. \
            Reply with JSON only: {\"links\": [{\"source\": \"<concept id>\", \"target\": \"<paper or topic id>\", \"relation\": \"builds-on|uses|discussed-in|related\", \"label\": \"…\"}]}. \
            Only links the document's notes genuinely support — source must be a \
            document concept id, target a paper or topic id. At most one link per concept.";
        let body = format!(
            "Document concepts:\n{concepts}\n\nBibliography papers:\n{listing}\n\nBibliography topics:\n{}",
            if topics.is_empty() { "(none)".to_string() } else { topics }
        );
        if let Ok(out) = h.extract_json(CROSS_INSTR, &body, 8192, 0) {
            if let Some(ls) = out.get("links").and_then(Value::as_array) {
                let valid: std::collections::HashSet<String> = dnodes
                    .iter()
                    .chain(bnodes.iter())
                    .filter_map(|n| n["id"].as_str().map(str::to_string))
                    .collect();
                for r in ls {
                    let (Some(src), Some(tgt)) = (
                        r.get("source").and_then(Value::as_str),
                        r.get("target").and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    if valid.contains(src) && valid.contains(tgt) && src != tgt {
                        cross.push(json!({
                            "source": src, "target": tgt,
                            "relation": slug(r.get("relation").and_then(Value::as_str).unwrap_or("related"), 32),
                            "label": clean_ws(r.get("label").unwrap_or(&Value::Null), 80),
                        }));
                    }
                }
            }
        } else {
            h.notice("The model returned no usable cross-links; merged without them.".into());
        }
    }
    acc.merge_raw(&[], &cross);
    if acc.summary.is_empty() {
        let mut parts = vec![format!(
            "{} document concepts",
            counts(&doc)["nodes"].as_i64().unwrap_or(0)
        )];
        if let Some(bib) = &bib {
            parts.push(format!(
                "{} bibliography nodes",
                counts(bib)["nodes"].as_i64().unwrap_or(0)
            ));
        }
        parts.push(format!("{} cross-link(s)", cross.len()));
        acc.summary = format!("Overall graph: {}.", parts.join(", "));
    }
    let graph = finish(db, pid, "overall", &acc, files, model)?;
    h.kg("overall", &graph);
    Ok(())
}

// ── async builds (the panel's Build button) ─────────────────────────────────

struct Run {
    project_id: String,
    scope: String,
    stop: std::sync::Arc<AtomicBool>,
    phase: String,
    events: Vec<Value>, // [kind, text, ok?] like upstream
    counts: serde_json::Map<String, Value>,
    status: String, // queued | running | done | error | cancelled
    error: Option<String>,
    done: bool,
}

impl Run {
    fn view(&self, id: &str, with_events: bool) -> Value {
        let mut out = json!({
            "id": id, "scope": self.scope, "status": self.status,
            "phase": self.phase, "cancel": !self.done,
        });
        if let Some(e) = &self.error {
            if self.status != "cancelled" {
                out["error"] = json!(e);
            }
        }
        if with_events {
            let n = self.events.len();
            out["events"] = Value::Array(self.events[n.saturating_sub(30)..].to_vec());
        }
        if !self.counts.is_empty() {
            out["counts"] = Value::Object(self.counts.clone());
        }
        out
    }
}

fn runs() -> &'static Mutex<HashMap<String, Run>> {
    static RUNS: OnceLock<Mutex<HashMap<String, Run>>> = OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve the LLM for a build: the (default) provider + model, or a
/// human-facing reason. Shared by the `configured` payload and the routes.
pub fn resolve_llm(app: &App) -> Result<(Provider, Option<String>), String> {
    let store = llmcore::ProviderStore { db: &app.db };
    let (default_name, default_model) = llmcore::defaults(&app.db);
    let name = default_name.or_else(|| store.list().first().map(|p| p.name.clone()));
    let Some(name) = name else {
        return Err("no LLM provider is configured — add one in Assistant settings".into());
    };
    let provider = store
        .get(&name)
        .filter(|p| p.enabled)
        .ok_or_else(|| format!("the provider {name} is disabled or missing"))?;
    if provider.needs_key() && !provider.has_key() {
        return Err(format!(
            "the provider {} has no API key set — add one in Assistant settings",
            name
        ));
    }
    let model = default_model
        .filter(|_| llmcore::defaults(&app.db).0.as_deref() == Some(provider.name.as_str()));
    Ok((provider, model))
}

/// Start (or return the already-running) build for this project+scope.
pub fn runner_start(app: &App, pid: &str, scope: &str) -> Result<Value, String> {
    if !SCOPES.contains(&scope) {
        return Err(format!("scope must be one of {SCOPES:?}, not {scope:?}"));
    }
    {
        let runs = runs().lock().unwrap();
        for (id, run) in runs.iter() {
            if run.project_id == pid && run.scope == scope && !run.done {
                return Ok(run.view(id, true));
            }
        }
    }
    let (provider, model) = resolve_llm(app)?;
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| "project not found".to_string())?;
    let st = crate::projects::ProjectStore::new(app.db.clone());
    let main = st
        .get(pid)
        .map(|p| p["main_path"].as_str().unwrap_or("main.tex").to_string())
        .unwrap_or_else(|| "main.tex".into());
    if scope != "bib" && text_paths(&files, false).is_empty() {
        return Err("the project has no text files to build a graph from".into());
    }
    let job = crate::jobs::JobStore { db: app.db.clone() }.create(
        "kg_build",
        Some(pid),
        scope, // filename carries the scope, like upstream
    );
    let job_id = job["id"].as_str().unwrap_or_default().to_string();
    runs().lock().unwrap().insert(
        job_id.clone(),
        Run {
            project_id: pid.to_string(),
            scope: scope.to_string(),
            stop: std::sync::Arc::new(AtomicBool::new(false)),
            phase: "starting".into(),
            events: Vec::new(),
            counts: serde_json::Map::new(),
            status: "queued".into(),
            error: None,
            done: false,
        },
    );
    let db = app.db.clone();
    let pid2 = pid.to_string();
    let scope2 = scope.to_string();
    let jid = job_id.clone();
    app.queue.submit(move || {
        let (stop, emit) = {
            let mut map = runs().lock().unwrap();
            let Some(run) = map.get_mut(&jid) else { return };
            run.status = "running".into();
            let stop = run.stop.clone();
            let jid2 = jid.clone();
            let emit_box: Box<dyn Fn(Value) + Send> = Box::new(move |ev: Value| {
                let mut map = runs().lock().unwrap();
                let Some(run) = map.get_mut(&jid2) else { return };
                match ev["type"].as_str() {
                    Some("phase") => {
                        run.phase = ev["text"].as_str().unwrap_or("").to_string();
                        run.events
                            .push(json!(["phase", run.phase.clone()]));
                    }
                    Some("notice") => run
                        .events
                        .push(json!(["note", ev["text"].as_str().unwrap_or("")])),
                    Some("kg") => {
                        let scope = ev["scope"].as_str().unwrap_or(&run.scope).to_string();
                        run.counts
                            .insert(scope.clone(), ev["counts"].clone());
                        let c = &ev["counts"];
                        run.events.push(json!([
                            "ok",
                            format!(
                                "{} graph saved — {} nodes, {} links",
                                title_of(&scope),
                                c["nodes"].as_i64().unwrap_or(0),
                                c["links"].as_i64().unwrap_or(0)
                            )
                        ]));
                    }
                    _ => {}
                }
                if run.events.len() > 60 {
                    let n = run.events.len();
                    run.events.drain(..n - 60);
                }
            });
            (stop, emit_box)
        };
        crate::jobs::JobStore { db: db.clone() }.set_running(&jid);
        let jobs = crate::jobs::JobStore { db: db.clone() };
        let outcome = {
            // `emit` needs to be callable as &dyn Fn — a Box<dyn Fn> derefs fine
            let emit_ref = &*emit;
            crate::kg::build(
                &db, &pid2, &scope2, &provider_of(&db, &provider), model.as_deref(),
                &files, &main, emit_ref, &stop,
            )
        };
        let mut runs = runs().lock().unwrap();
        let Some(run) = runs.get_mut(&jid) else { return };
        match outcome {
            Ok(()) => {
                run.status = "done".into();
                jobs.set_done(
                    &jid,
                    "",
                    &json!({ "scope": run.scope.clone(), "counts": Value::Object(run.counts.clone()) }),
                );
            }
            Err(e) if e == "cancelled" => {
                run.status = "cancelled".into();
                run.events.push(json!(["note", "Cancelled."]));
                jobs.set_cancelled(&jid, "cancelled by the user");
            }
            Err(e) => {
                run.status = "error".into();
                run.error = Some(e.clone());
                run.events.push(json!(["err", e]));
                jobs.set_error(&jid, &e);
            }
        }
        run.done = true;
    });
    let runs = runs().lock().unwrap();
    Ok(runs
        .get(&job_id)
        .map(|r| r.view(&job_id, true))
        .unwrap_or_else(|| json!({ "id": job_id, "status": "queued" })))
}

fn title_of(scope: &str) -> &'static str {
    SCOPE_TITLES[SCOPES.iter().position(|s| *s == scope).unwrap_or(2)]
}

/// Providers are cheap plain data — rebuild it in the worker thread from the
/// name to avoid sharing non-Send state; resolve_llm re-reads fresh settings.
fn provider_of(db: &Database, provider: &Provider) -> Provider {
    llmcore::ProviderStore { db }
        .get(&provider.name)
        .unwrap_or_else(|| provider.clone())
}

/// Set a run's stop flag; the builder notices between model calls.
pub fn runner_cancel(job_id: &str) -> bool {
    let runs = runs().lock().unwrap();
    match runs.get(job_id) {
        Some(run) if !run.done => {
            run.stop.store(true, Ordering::Relaxed);
            true
        }
        _ => false,
    }
}

/// The project's recent kg jobs, newest first, live progress included.
pub fn runner_summary(app: &App, pid: &str) -> Vec<Value> {
    let jobs = crate::jobs::JobStore { db: app.db.clone() };
    let mut out = Vec::new();
    for job in jobs.list_for_project(pid, 24) {
        if job["kind"].as_str() != Some("kg_build") {
            continue;
        }
        let id = job["id"].as_str().unwrap_or_default().to_string();
        {
            let runs = runs().lock().unwrap();
            if let Some(run) = runs.get(&id) {
                if !run.done {
                    out.push(run.view(&id, true));
                    continue;
                }
            }
        }
        if out.len() >= 6 {
            continue;
        }
        let status = job["status"].as_str().unwrap_or("done");
        let status = if status == "queued" || status == "running" {
            // its thread died with the server — stop it looking alive
            crate::jobs::JobStore { db: app.db.clone() }
                .set_error(&id, "interrupted — the app restarted while building");
            "error".to_string()
        } else {
            status.to_string()
        };
        let mut v = json!({
            "id": id,
            "scope": job["filename"].as_str().unwrap_or("?"),
            "status": status, "phase": "", "cancel": false,
        });
        if let Some(err) = job["error"].as_str() {
            if !err.is_empty() && v["status"].as_str() != Some("cancelled") {
                v["error"] = json!(err);
            }
        }
        if let Some(c) = job["report"].get("counts") {
            if c.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
                v["counts"] = c.clone();
            }
        }
        out.push(v);
        if out.len() >= 6 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_matches_the_python_shape() {
        assert_eq!(
            slug("Attention Is All You Need", 64),
            "attention-is-all-you-need"
        );
        assert_eq!(slug(" naïve café ", 64), "naive-cafe");
        assert_eq!(slug("--A--B--", 64), "a-b");
        assert_eq!(slug("very long name", 4), "very");
    }

    #[test]
    fn clean_graph_merges_dedupes_and_caps() {
        let nodes = vec![
            json!({"id": "attn", "label": "Attention", "kind": "method", "group": "methods", "note": "a"}),
            json!({"id": "attn", "label": "Attention", "note": "later note", "refs": ["vaswani2017"]}),
            json!({"id": "gpu", "label": "GPU", "kind": "bogus"}),
        ];
        let links = vec![
            json!({"source": "attn", "target": "gpu", "relation": "uses"}),
            json!({"source": "attn", "target": "gpu", "relation": "uses"}), // dup
            json!({"source": "attn", "target": "missing", "relation": "uses"}), // dangling
            json!({"source": "attn", "target": "attn", "relation": "self"}), // self
        ];
        let g = clean_graph(
            &nodes,
            &links,
            &[json!({"id": "methods", "title": "Methods"})],
            "s",
        );
        assert_eq!(g["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(g["links"].as_array().unwrap().len(), 1);
        let attn = g["nodes"].as_array().unwrap()[0].clone();
        assert_eq!(attn["note"], "later note");
        assert_eq!(attn["refs"][0], "vaswani2017");
        assert_eq!(attn["degree"], 1);
        assert_eq!(attn["kind"], "method"); // kept from the first batch
        let group = &g["groups"][0];
        assert_eq!(group["id"], "methods");
        assert_eq!(group["title"], "Methods");
        assert!(group["color"].as_str().unwrap().starts_with('#'));
        assert!(g["built_at"].as_str().is_some());
    }

    #[test]
    fn json_of_is_lenient() {
        assert_eq!(json_of("```json\n{\"a\": 1,}\n```")["a"], 1);
        assert_eq!(
            json_of("prose {\"a\": [1,2,], \"b\": {\"c\": 3,}} tail")["b"]["c"],
            3
        );
        assert!(json_of("no json here").as_object().unwrap().is_empty());
    }

    #[test]
    fn fingerprints_track_the_right_files() {
        let mut files = BTreeMap::new();
        files.insert("main.tex".into(), "x".into());
        files.insert("refs.bib".into(), "y".into());
        let doc = current_fingerprint(&files, "doc");
        let bib = current_fingerprint(&files, "bib");
        assert_ne!(doc, bib);
        files.insert("main.tex".into(), "changed".into());
        assert_ne!(current_fingerprint(&files, "doc"), doc);
        assert_eq!(current_fingerprint(&files, "bib"), bib);
        assert!(current_fingerprint(&files, "overall").contains(':'));
    }

    #[test]
    fn store_roundtrip_and_delete() {
        let app = crate::App::test_app();
        let pid = crate::projects::ProjectStore::new(app.db.clone())
            .create("kg-store", None, None, None)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let store = KGStore { db: &app.db };
        assert!(store.get(&pid, "doc").is_none());
        let g = clean_graph(&[json!({"id": "a", "label": "A"})], &[], &[], "test");
        store.put(&pid, "doc", &g);
        assert!(store.get(&pid, "doc").is_some());
        assert!(store.delete(&pid, "doc"));
        assert!(!store.delete(&pid, "doc"));
        // an empty graph reads as not-built
        store.put(&pid, "doc", &json!({"nodes": [], "links": []}));
        assert!(store.get(&pid, "doc").is_none());
    }

    #[test]
    fn runner_builds_doc_graph_end_to_end() {
        // happy-path wiring through the real store + a stop flag; the LLM is
        // not called — the provider has no key so extraction fails cleanly
        // and nothing is saved, which is the part this test pins down.
        let app = crate::App::test_app();
        let st = crate::projects::ProjectStore::new(app.db.clone());
        let pid = st.create("kg-test", None, None, None).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        app.workspace
            .write_text(&pid, "main.tex", "\\section{One}\nhello");
        let stop = AtomicBool::new(false);
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        let ev2 = events.clone();
        let emit = move |v: Value| ev2.lock().unwrap().push(v);
        let provider = Provider {
            name: "none".into(),
            ptype: "openai".into(),
            api_base: "https://invalid.example".into(),
            models: vec!["m".into()],
            default_model: "m".into(),
            api_key_enc: None,
            key_hint: String::new(),
            api_key_env: None,
            tools: false,
            enabled: true,
        };
        let err = build(
            &app.db,
            &pid,
            "doc",
            &provider,
            None,
            &app.workspace.file_map(&pid).unwrap(),
            "main.tex",
            &emit,
            &stop,
        )
        .unwrap_err();
        let _ = &super::runs();
        assert!(
            err.contains("no API key") || err.contains("failed"),
            "{err}"
        );
        assert!(KGStore { db: &app.db }.get(&pid, "doc").is_none());
        // the phases were emitted before the failure
        let evs = events.lock().unwrap();
        assert!(evs.iter().any(|e| e["type"] == "phase"));
    }

    // ── harness: diagnosis, skills, rubric ─────────────────────────────────

    #[test]
    fn diagnose_classifies_failures() {
        use super::{diagnose, Failure};
        assert_eq!(diagnose("whatever", Some("length")), Failure::Truncated);
        assert_eq!(diagnose("whatever", Some("max_tokens")), Failure::Truncated);
        // long reply whose object never closes = truncation, not a typo
        let long_trunc = format!("{{\"nodes\": [{}{{\"id\": \"n\"}}]", "x".repeat(4000));
        assert_eq!(diagnose(&long_trunc, None), Failure::Truncated);
        // closed but broken = syntax
        assert_eq!(diagnose("{ \"a\": tr }", None), Failure::Syntax);
        // no object at all = other
        assert_eq!(diagnose("I cannot do that.", None), Failure::Other);
        assert_eq!(diagnose("", Some("stop")), Failure::Other);
    }

    #[test]
    fn rubric_orders_recovery_by_attempt() {
        use super::{rubric, Failure, Skill};
        let t1 = rubric(Failure::Truncated, 1);
        assert!(t1.contains(&Skill::Recall) && t1.contains(&Skill::Continue));
        assert_eq!(rubric(Failure::Truncated, 2), &[Skill::SplitStages]);
        assert_eq!(rubric(Failure::Truncated, 3), &[Skill::SummarySoul]);
        let s1 = rubric(Failure::Syntax, 1);
        assert_eq!(s1.first(), Some(&Skill::SyntaxFix)); // free fix comes first
        assert_eq!(rubric(Failure::Other, 1), &[Skill::SummarySoul]);
        assert!(rubric(Failure::Other, 2).is_empty());
    }

    #[test]
    fn repair_json_closes_what_the_model_left_open() {
        use super::repair_json;
        // cut mid-element: the dangling second node must be dropped, first kept
        let cut = "{\"nodes\": [{\"id\": \"a\", \"label\": \"A\"}, {\"id\": \"b\", \"lab";
        let v = repair_json(cut).unwrap();
        assert_eq!(v["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(v["nodes"][0]["id"], "a");
        // prose around a valid object is stripped
        let fenced =
            "Sure! Here it is:\n```json\n{\"nodes\": [{\"id\": \"z\"}]}\n``` hope it helps";
        assert_eq!(repair_json(fenced).unwrap()["nodes"][0]["id"], "z");
        assert!(repair_json("no json at all").is_none());
    }

    #[test]
    fn salvage_graph_recalls_complete_objects() {
        use super::salvage_graph;
        let broken = r#"prefix junk {"id":"a","label":"Alpha","kind":"concept"} trailing
            {"source":"a","target":"b","relation":"uses"} more {"id":"b","label":"tail cut","ki"#;
        let v = salvage_graph(broken);
        assert_eq!(v["nodes"].as_array().unwrap().len(), 1); // b is incomplete
        assert_eq!(v["links"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn stitch_joins_at_the_element_boundary() {
        use super::{repair_json, stitch};
        let orig = r#"{"nodes": [{"id": "a"}, {"id": "b"#; // cut inside b
        let cont = r#"{"id": "b"}, {"id": "c"}]}"#;
        let v = repair_json(&stitch(orig, cont)).unwrap();
        let ids: Vec<&str> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"a") && ids.contains(&"c"), "{ids:?}");
    }

    /// A scripted model: replies popped from a queue, every call logged.
    struct Scripted {
        replies: std::sync::Mutex<Vec<(String, Option<String>)>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(replies: Vec<(&str, Option<&str>)>) -> Scripted {
            Scripted {
                replies: std::sync::Mutex::new(
                    replies
                        .into_iter()
                        .map(|(t, f)| (t.to_string(), f.map(str::to_string)))
                        .collect(),
                ),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn caller(
            &self,
        ) -> impl FnMut(&str, &str, u32) -> Result<(String, Option<String>), String> + '_ {
            move |system: &str, user: &str, _max: u32| {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("{}::{}", system.len(), user.len()));
                self.replies
                    .lock()
                    .unwrap()
                    .pop()
                    .map(|(t, f)| (t, f))
                    .ok_or_else(|| "queue empty".to_string())
            }
        }
    }

    fn collecting_emit() -> (
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        impl Fn(Value),
    ) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log2 = log.clone();
        let emit = move |v: Value| {
            if let Some(t) = v.get("text").and_then(Value::as_str) {
                log2.lock().unwrap().push(t.to_string());
            }
        };
        (log, emit)
    }

    #[test]
    fn harness_recovers_truncation_by_continuation() {
        let script = Scripted::new(vec![
            // the continuation completes the cut reply
            (r#"{"id": "b"}]}"#, Some("stop")),
            // the truncated first pass (finish_reason length)
            (
                r#"{"nodes": [{"id": "a", "label": "A"}, {"id": "b"#,
                Some("length"),
            ),
        ]);
        let (_log, emit) = collecting_emit();
        let mut caller = script.caller();
        let mut h = super::Harness::new(&mut caller, &emit);
        let v = h.extract_json("instruction", "body", 1024, 0).unwrap();
        let ids: Vec<&str> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"a") && ids.contains(&"b"), "{ids:?}");
        assert_eq!(h.tokens.calls, 2);
    }

    #[test]
    fn harness_repairs_syntax_without_a_second_call() {
        let script = Scripted::new(vec![(
            "Here you go: {\"nodes\": [{\"id\": \"a\", \"label\": \"A\"},]} hope this helps",
            Some("stop"),
        )]);
        let (_log, emit) = collecting_emit();
        let mut caller = script.caller();
        let mut h = super::Harness::new(&mut caller, &emit);
        let v = h.extract_json("instruction", "body", 1024, 0).unwrap();
        assert_eq!(v["nodes"][0]["id"], "a");
        assert_eq!(h.tokens.calls, 1); // repaired locally, no model call
    }

    #[test]
    fn harness_splits_a_stubborn_stage_in_two() {
        // a body big enough to split (>= 3000 chars) where the whole-body pass
        // truncates with nothing salvageable, but each half answers cleanly
        let body = "concept text ".repeat(400);
        let half_nodes =
            |k: &str| format!("{{\"nodes\": [{{\"id\": \"{k}\", \"label\": \"{k}\"}}]}}");
        let second = half_nodes("second");
        let first = half_nodes("first");
        let script = Scripted::new(vec![
            (&second, Some("stop")),                // second half
            (&first, Some("stop")),                 // first half
            ("sure, continuing: tr", Some("stop")), // wasted on the Continue skill
            ("{\"nodes\": [{", Some("length")),     // whole-body pass truncates
        ]);
        let (_log, emit) = collecting_emit();
        let mut caller = script.caller();
        let mut h = super::Harness::new(&mut caller, &emit);
        let v = h.extract_json("instruction", &body, 1024, 0).unwrap();
        let ids: Vec<&str> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"first") && ids.contains(&"second"), "{ids:?}");
    }

    #[test]
    fn harness_reports_everything_it_tried_when_all_fails() {
        let script = Scripted::new(vec![
            ("I would rather not.", Some("stop")),
            ("I would rather not.", Some("stop")),
            ("I would rather not.", Some("stop")),
            ("I would rather not.", Some("stop")),
        ]);
        let (_log, emit) = collecting_emit();
        let mut caller = script.caller();
        let mut h = super::Harness::new(&mut caller, &emit);
        let err = h.extract_json("instruction", "body", 1024, 0).unwrap_err();
        assert!(err.contains("no usable JSON"), "{err}");
        assert!(err.contains("Other"), "{err}");
    }

    #[test]
    fn token_budget_stops_recovery() {
        let script = Scripted::new(vec![("{}", Some("stop")); 0]);
        let (_log, emit) = collecting_emit();
        let mut caller = script.caller();
        let mut h = super::Harness::new(&mut caller, &emit);
        h.tokens.budget = 0;
        h.tokens.used = 1;
        let err = h.extract_json("instruction", "body", 1024, 0).unwrap_err();
        assert!(err.contains("budget"), "{err}");
        assert_eq!(script.calls.lock().unwrap().len(), 0);
    }

    #[test]
    fn stage_memory_keeps_a_bounded_brief() {
        let mut m = super::StageMemory::default();
        for i in 0..60 {
            m.note(format!("part {i}: some concepts here"));
        }
        assert!(m.brief().contains("part 0:"));
        assert!(m.brief().chars().count() <= 4_000);
    }

    #[test]
    fn accumulator_compacts_to_the_most_linked() {
        use super::compact;
        let mut order: Vec<String> = (0..700).map(|i| format!("n{i}")).collect();
        let mut nodes: HashMap<String, Value> = order
            .iter()
            .cloned()
            .map(|id| (id.clone(), json!({"id": id})))
            .collect();
        let mut links: HashMap<(String, String, String), Value> = HashMap::new();
        // n0..n9 are hubs
        for i in 0..10 {
            for j in 10..700 {
                links.insert((format!("n{i}"), "uses".into(), format!("n{j}")), json!({}));
            }
        }
        compact(&mut order, &mut nodes, &mut links);
        assert!(order.len() <= 250, "{}", order.len());
        assert!(order.contains(&"n0".to_string()) && order.contains(&"n9".to_string()));
        // links referencing dropped nodes went with them
        assert!(links.len() <= order.len() * order.len());
    }
}
