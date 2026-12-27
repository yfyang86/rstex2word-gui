//! Online bibliography lookups — a port of `app/bibfetch.py` (Crossref,
//! doi.org, arXiv, DBLP, Semantic Scholar, OpenAlex, Open Library; Google
//! Scholar only as a link). All requests go through the system proxy if set.

use std::time::Duration;

use serde_json::{json, Value};

use crate::bibtex::{self, BibMap};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FetchError(pub String);

fn client() -> reqwest::blocking::Client {
    crate::net::http_client(Duration::from_secs(20))
}

fn get(url: &str, accept: &str) -> Result<String, FetchError> {
    let resp = client()
        .get(url)
        .header("Accept", accept)
        .send()
        .map_err(|e| FetchError(format!("network error: {e}")))?;
    if !resp.status().is_success() {
        return Err(FetchError("not found".into()));
    }
    resp.text()
        .map_err(|e| FetchError(format!("read error: {e}")))
}

/// What the References manager needs to draw itself (`GET /api/bib/sources`);
/// the router adds the saved preferences.
pub fn sources() -> Value {
    let source = |id: &str, label: &str, search: bool, about: &str| {
        json!({ "id": id, "label": label, "search": search, "cite": true,
                "enabled": true, "about": about })
    };
    json!({
        "online": true,
        "sources": [
            source("crossref", "Crossref", true, "DOIs of journals, books and proceedings"),
            source("arxiv", "arXiv", true, "preprints"),
            source("dblp", "DBLP", true, "computer science"),
            source("semanticscholar", "Semantic Scholar", true, "papers across fields"),
            source("openalex", "OpenAlex", true, "an open index of scholarly works"),
            source("openlibrary", "Open Library", false, "books, by ISBN"),
        ],
        "scholar": {
            "url": "https://scholar.google.com/scholar?q={q}",
            "note": "Google Scholar has no API: opens in your browser",
        },
        "types": bibtex::type_specs(),
        "cleanups": bibtex::CLEANUPS
            .iter()
            .map(|(id, label)| (id.to_string(), Value::from(*label)))
            .collect::<serde_json::Map<String, Value>>(),
        "cite_commands": [
            "cite", "citep", "citet", "parencite", "textcite", "autocite", "footcite",
        ],
        "key_tokens": bibtex::KEY_TOKENS,
    })
}

/// What a lookup string is: a DOI, an arXiv id, or an ISBN.
pub fn identify(text: &str) -> Option<(&'static str, String)> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let doi = bibtex::clean_doi(t);
    if !doi.is_empty() && t.contains("10.") {
        return Some(("doi", doi));
    }
    let ax = fancy_regex::Regex::new(
        r"(?i)(?:arxiv\.org/abs/)?(\d{4}\.\d{4,5}(?:v\d+)?|[a-z\-]+(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)",
    )
    .unwrap();
    if let Ok(Some(m)) = ax.captures(t) {
        if let Some(g) = m.get(1) {
            return Some(("arxiv", g.as_str().to_string()));
        }
    }
    let digits: String = t
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X')
        .collect();
    if digits.len() == 10 || digits.len() == 13 {
        // ISBN-10 checksum
        if digits.len() == 10 {
            let sum: u32 = digits
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    let v = if c == 'X' {
                        10
                    } else {
                        c.to_digit(10).unwrap_or(0)
                    };
                    v * (10 - i as u32)
                })
                .sum();
            if sum % 11 != 0 {
                return None;
            }
        }
        return Some(("isbn", digits.to_uppercase()));
    }
    None
}

fn tex_escape(s: &str) -> String {
    s.replace('&', "\\&")
        .replace('%', "\\%")
        .replace('#', "\\#")
        .replace('_', "\\_")
}

fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// One search/lookup result in the shape the reference manager renders.
pub fn candidate(source: &str, etype: &str, fields: BibMap, source_id: &str) -> Value {
    let entry = bibtex::Entry {
        etype: etype.to_string(),
        key: String::new(),
        fields: fields
            .iter()
            .map(|(k, v)| bibtex::Field {
                name: k.clone(),
                value: v.clone(),
                raw: String::new(),
                name_raw: k.clone(),
            })
            .collect(),
        start: 0,
        end: 0,
        line: 0,
        type_raw: String::new(),
    };
    let d = bibtex::display(&entry, &BibMap::new());
    let doi = bibtex::clean_doi(fields.get("doi").map(|s| s.as_str()).unwrap_or(""));
    json!({
        "source": source,
        "source_id": source_id,
        "type": etype,
        "fields": fields,
        "title": d["title"],
        "authors": d["authors"],
        "author_list": d["author_list"],
        "year": d["year"],
        "venue": d["venue"],
        "doi": doi,
        "arxiv": bibtex::arxiv_id(&entry),
        "url": fields.get("url").cloned().unwrap_or_default(),
    })
}

fn crossref_type(t: &str) -> &'static str {
    match t {
        "journal-article" => "article",
        "proceedings-article" => "inproceedings",
        "book-chapter" | "book-part" | "book-section" => "incollection",
        "book" | "monograph" | "edited-book" | "reference-book" => "book",
        "dissertation" => "phdthesis",
        "report" => "techreport",
        "dataset" => "dataset",
        "proceedings" => "proceedings",
        "standard" => "manual",
        _ => "misc",
    }
}

pub fn parse_crossref_work(w: &Value) -> Value {
    let etype = crossref_type(&plain(&w["type"]));
    let mut names: Vec<String> = Vec::new();
    if let Some(authors) = w["author"].as_array() {
        for a in authors {
            let family = plain(&a["family"]);
            if !family.is_empty() {
                names.push(
                    format!("{}, {}", family, plain(&a["given"]))
                        .trim_end_matches(',')
                        .to_string(),
                );
            } else {
                let n = plain(&a["name"]);
                if !n.is_empty() {
                    names.push(format!("{{{n}}}"));
                }
            }
        }
    }
    let date = w["issued"]["date-parts"][0]
        .as_array()
        .or_else(|| w["published"]["date-parts"][0].as_array())
        .cloned()
        .unwrap_or_default();
    let year = date.first().map(|v| plain(v)).unwrap_or_default();
    let month = date.get(1).and_then(Value::as_u64);
    let container = w["container-title"][0].as_str().unwrap_or("").to_string();
    let mut title = w["title"][0].as_str().unwrap_or("").to_string();
    let sub = w["subtitle"][0].as_str().unwrap_or("");
    if !sub.is_empty() && !title.to_lowercase().contains(&sub.to_lowercase()) {
        title = format!("{title}: {sub}");
    }
    let mut f = BibMap::new();
    f.insert("author".into(), tex_escape(&names.join(" and ")));
    let editors: Vec<String> = w["editor"]
        .as_array()
        .map(|es| {
            es.iter()
                .filter(|a| !a["family"].as_str().unwrap_or("").is_empty())
                .map(|a| {
                    format!(
                        "{}, {}",
                        a["family"].as_str().unwrap_or(""),
                        a["given"].as_str().unwrap_or("")
                    )
                    .trim_end_matches(',')
                    .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    if matches!(etype, "book" | "proceedings" | "incollection") && !editors.is_empty() {
        f.insert("editor".into(), tex_escape(&editors.join(" and ")));
    }
    f.insert("title".into(), tex_escape(&title));
    if !year.is_empty() {
        f.insert("year".into(), year);
    }
    if let Some(m) = month.filter(|m| (1..=12).contains(m)) {
        f.insert(
            "month".into(),
            format!("#{}#", bibtex::MONTHS[m as usize - 1]),
        );
    }
    let vol = plain(&w["volume"]);
    if !vol.is_empty() {
        f.insert("volume".into(), vol);
    }
    let num = plain(&w["issue"]);
    if !num.is_empty() {
        f.insert("number".into(), num);
    }
    let page = plain(&w["page"]).replace('-', "--");
    if !page.is_empty() {
        f.insert("pages".into(), page);
    }
    let publisher = plain(&w["publisher"]);
    if !publisher.is_empty()
        && matches!(
            etype,
            "book"
                | "incollection"
                | "inproceedings"
                | "proceedings"
                | "techreport"
                | "misc"
                | "dataset"
        )
    {
        f.insert("publisher".into(), tex_escape(&publisher));
    }
    let doi = plain(&w["DOI"]);
    if !doi.is_empty() {
        f.insert("doi".into(), doi);
    }
    match etype {
        "article" => {
            if !container.is_empty() {
                f.insert("journal".into(), tex_escape(&container));
            }
            let issn = w["ISSN"][0].as_str().unwrap_or("");
            if !issn.is_empty() {
                f.insert("issn".into(), issn.to_string());
            }
        }
        "inproceedings" | "incollection" => {
            if !container.is_empty() {
                f.insert("booktitle".into(), tex_escape(&container));
            }
        }
        "phdthesis" => {
            let school = w["institution"][0]["name"].as_str().unwrap_or(&publisher);
            if !school.is_empty() {
                f.insert("school".into(), tex_escape(school));
            }
        }
        "techreport" => {
            if !publisher.is_empty() {
                f.insert("institution".into(), tex_escape(&publisher));
            }
        }
        _ => {}
    }
    if matches!(etype, "book" | "incollection") {
        let isbn = w["ISBN"][0].as_str().unwrap_or("");
        if !isbn.is_empty() {
            f.insert("isbn".into(), isbn.to_string());
        }
    }
    candidate("crossref", etype, f, &plain(&w["DOI"]))
}

pub fn parse_crossref(text: &str) -> Result<Vec<Value>, FetchError> {
    let data: Value =
        serde_json::from_str(text).map_err(|e| FetchError(format!("bad JSON: {e}")))?;
    let msg = &data["message"];
    let items = if msg["items"].is_array() {
        msg["items"].as_array().unwrap().clone()
    } else {
        vec![msg.clone()]
    };
    Ok(items
        .iter()
        .filter(|w| !w.is_null())
        .map(parse_crossref_work)
        .collect())
}

pub fn parse_arxiv(text: &str) -> Result<Vec<Value>, FetchError> {
    let doc = roxmltree::Document::parse(text).map_err(|e| FetchError(format!("bad XML: {e}")))?;
    let a = "http://www.w3.org/2005/Atom";
    let ax = "http://arxiv.org/schemas/atom";
    let mut out = Vec::new();
    for e in doc.descendants().filter(|n| n.has_tag_name((a, "entry"))) {
        let mut f = BibMap::new();
        let id = e
            .children()
            .find(|c| c.has_tag_name((a, "id")))
            .and_then(|c| c.text())
            .unwrap_or("");
        let id = id.rsplit('/').next().unwrap_or(id);
        let mut authors: Vec<String> = Vec::new();
        for au in e.children().filter(|c| c.has_tag_name((a, "author"))) {
            let name = au
                .children()
                .find(|c| c.has_tag_name((a, "name")))
                .and_then(|c| c.text())
                .unwrap_or("");
            if !name.is_empty() {
                authors.push(tex_escape(name));
            }
        }
        f.insert("author".into(), authors.join(" and "));
        let title = e
            .children()
            .find(|c| c.has_tag_name((a, "title")))
            .and_then(|c| c.text())
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        f.insert("title".into(), tex_escape(&title));
        let published = e
            .children()
            .find(|c| c.has_tag_name((a, "published")))
            .and_then(|c| c.text())
            .unwrap_or("");
        if published.len() >= 4 {
            f.insert("year".into(), published[..4].to_string());
            if published.len() >= 7 {
                if let Ok(m) = published[5..7].parse::<usize>() {
                    if (1..=12).contains(&m) {
                        f.insert("month".into(), format!("#{}#", bibtex::MONTHS[m - 1]));
                    }
                }
            }
        }
        let eprint = fancy_regex::Regex::new(r"v\d+$").unwrap();
        f.insert("eprint".into(), eprint.replace(id, "").to_string());
        f.insert("archiveprefix".into(), "arXiv".into());
        let cat = e
            .children()
            .find(|c| c.has_tag_name((ax, "primary_category")))
            .and_then(|c| c.attribute("term"))
            .unwrap_or("");
        if !cat.is_empty() {
            f.insert("primaryclass".into(), cat.to_string());
        }
        let summary = e
            .children()
            .find(|c| c.has_tag_name((a, "summary")))
            .and_then(|c| c.text())
            .unwrap_or("");
        f.insert("abstract".into(), tex_escape(summary.trim()));
        let doi = e
            .children()
            .find(|c| c.has_tag_name((ax, "doi")))
            .and_then(|c| c.text())
            .unwrap_or("");
        if !doi.is_empty() {
            f.insert("doi".into(), doi.to_string());
        }
        f.insert("url".into(), format!("https://arxiv.org/abs/{id}"));
        // journal-ref → journal when present
        let jref = e
            .children()
            .find(|c| c.has_tag_name((ax, "journal_ref")))
            .and_then(|c| c.text())
            .unwrap_or("");
        if !jref.is_empty() {
            f.insert("journal".into(), tex_escape(jref));
        }
        out.push(candidate("arxiv", "misc", f, id));
    }
    Ok(out)
}

pub fn parse_dblp(text: &str) -> Result<Vec<Value>, FetchError> {
    let data: Value =
        serde_json::from_str(text).map_err(|e| FetchError(format!("bad JSON: {e}")))?;
    let hits = data["result"]["hits"]["hit"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for h in hits {
        let i = &h["info"];
        if i.is_null() {
            continue;
        }
        let etype = match plain(&i["type"]).as_str() {
            "Journal Articles" => "article",
            "Conference and Workshop Papers" => "inproceedings",
            "Informal and Other Publications" | "Data and Artifacts" => "misc",
            "Books and Theses" if plain(&i["school"]).is_empty() => "book",
            _ => "phdthesis",
        };
        let mut f = BibMap::new();
        let mut authors: Vec<String> = Vec::new();
        if let Some(arr) = i["authors"]["author"].as_array() {
            for a in arr {
                let t = a["text"].as_str().unwrap_or("");
                if !t.is_empty() {
                    authors.push(tex_escape(t));
                }
            }
        } else if let Some(t) = i["authors"]["author"]["text"].as_str() {
            authors.push(tex_escape(t));
        }
        if !authors.is_empty() {
            f.insert("author".into(), authors.join(" and "));
        }
        f.insert("title".into(), tex_escape(&plain(&i["title"])));
        let venue = plain(&i["venue"]);
        let year = plain(&i["year"]);
        if !venue.is_empty() {
            let key = if etype == "article" {
                "journal"
            } else {
                "booktitle"
            };
            f.insert(key.into(), tex_escape(&venue));
        }
        if !year.is_empty() {
            f.insert("year".into(), year);
        }
        let vol = plain(&i["volume"]);
        if !vol.is_empty() {
            f.insert("volume".into(), vol);
        }
        let doi = plain(&i["doi"]);
        if !doi.is_empty() {
            f.insert("doi".into(), doi);
        }
        let ee = plain(&i["ee"]);
        if !ee.is_empty() {
            f.insert("url".into(), ee);
        }
        let school = plain(&i["school"]);
        if !school.is_empty() {
            f.insert("school".into(), tex_escape(&school));
        }
        out.push(candidate("dblp", etype, f, &plain(&i["key"])));
    }
    Ok(out)
}

pub fn parse_semanticscholar(text: &str) -> Result<Vec<Value>, FetchError> {
    let data: Value =
        serde_json::from_str(text).map_err(|e| FetchError(format!("bad JSON: {e}")))?;
    let items = data["data"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for it in items {
        // search results are the papers themselves; citation lists wrap them
        let p = if it["paper"].is_object() {
            &it["paper"]
        } else {
            &it
        };
        if p["title"].is_null() {
            continue;
        }
        let mut f = BibMap::new();
        if let Some(authors) = p["authors"].as_array() {
            let names: Vec<String> = authors
                .iter()
                .map(|a| plain(&a["name"]))
                .filter(|n| !n.is_empty())
                .map(|n| tex_escape(&n))
                .collect();
            if !names.is_empty() {
                f.insert("author".into(), names.join(" and "));
            }
        }
        f.insert("title".into(), tex_escape(&plain(&p["title"])));
        let year = p["year"].as_i64().unwrap_or_default();
        if year > 0 {
            f.insert("year".into(), year.to_string());
        }
        let venue = plain(&p["venue"]);
        if !venue.is_empty() {
            f.insert("journal".into(), tex_escape(&venue));
        }
        let ext = plain(&p["externalIds"]["DOI"]);
        if !ext.is_empty() {
            f.insert("doi".into(), ext);
        }
        let ax = plain(&p["externalIds"]["ArXiv"]);
        if !ax.is_empty() {
            f.insert("eprint".into(), ax);
            f.insert("archiveprefix".into(), "arXiv".into());
        }
        let url = plain(&p["url"]);
        if !url.is_empty() {
            f.insert("url".into(), url);
        }
        out.push(candidate(
            "semanticscholar",
            "misc",
            f,
            &plain(&p["paperId"]),
        ));
    }
    Ok(out)
}

pub fn parse_openalex(text: &str) -> Result<Vec<Value>, FetchError> {
    let data: Value =
        serde_json::from_str(text).map_err(|e| FetchError(format!("bad JSON: {e}")))?;
    let items = data["results"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for w in items {
        let etype = if w["type"].as_str() == Some("book") {
            "book"
        } else {
            "article"
        };
        let mut f = BibMap::new();
        if let Some(authors) = w["authorships"].as_array() {
            let names: Vec<String> = authors
                .iter()
                .map(|a| plain(&a["author"]["display_name"]))
                .filter(|n| !n.is_empty())
                .map(|n| tex_escape(&n))
                .collect();
            if !names.is_empty() {
                f.insert("author".into(), names.join(" and "));
            }
        }
        f.insert("title".into(), tex_escape(&plain(&w["display_name"])));
        let year = w["publication_year"].as_i64().unwrap_or_default();
        if year > 0 {
            f.insert("year".into(), year.to_string());
        }
        let source = plain(&w["primary_location"]["source"]["display_name"]);
        if !source.is_empty() {
            let key = if etype == "article" {
                "journal"
            } else {
                "publisher"
            };
            f.insert(key.into(), tex_escape(&source));
        }
        let doi = plain(&w["doi"]).replace("https://doi.org/", "");
        if !doi.is_empty() {
            f.insert("doi".into(), doi);
        }
        let host = plain(&w["primary_location"]["landing_page_url"]);
        if !host.is_empty() {
            f.insert("url".into(), host);
        }
        out.push(candidate("openalex", etype, f, &plain(&w["id"])));
    }
    Ok(out)
}

pub fn parse_openlibrary(text: &str, isbn: &str) -> Result<Vec<Value>, FetchError> {
    let data: Value =
        serde_json::from_str(text).map_err(|e| FetchError(format!("bad JSON: {e}")))?;
    // `jscmd=data` keys each record by the whole bibkey
    let rec = &data[format!("ISBN:{}", isbn.to_uppercase())];
    if rec.is_null() {
        return Ok(Vec::new());
    }
    let mut f = BibMap::new();
    let mut authors: Vec<String> = Vec::new();
    if let Some(arr) = rec["authors"].as_array() {
        for a in arr {
            let n = plain(&a["name"]);
            if !n.is_empty() {
                authors.push(tex_escape(&n));
            }
        }
    }
    if !authors.is_empty() {
        f.insert("author".into(), authors.join(" and "));
    }
    f.insert("title".into(), tex_escape(&plain(&rec["title"])));
    let publisher = rec["publishers"][0].as_str().unwrap_or("");
    if !publisher.is_empty() {
        f.insert("publisher".into(), tex_escape(publisher));
    }
    let year = plain(&rec["publish_date"]);
    let y: String = year.chars().take(4).collect();
    if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) {
        f.insert("year".into(), y);
    }
    f.insert("isbn".into(), isbn.to_string());
    Ok(vec![candidate("openlibrary", "book", f, isbn)])
}

/// BibTeX text (from doi.org content negotiation) → candidates.
pub fn parse_bibtex_candidates(text: &str, source: &str) -> Vec<Value> {
    let db = bibtex::parse(text);
    db.entries
        .iter()
        .map(|e| {
            let mut fields = e.as_dict();
            fields.insert("author".into(), e.get("author"));
            candidate(source, &e.etype, fields, &e.key)
        })
        .collect()
}

// ── the API ────────────────────────────────────────────────────────────────

pub fn lookup(text: &str) -> Result<Vec<Value>, FetchError> {
    let Some((kind, id)) = identify(text) else {
        return Err(FetchError("no DOI, arXiv id or ISBN found".into()));
    };
    match kind {
        "doi" => by_doi(&id),
        "arxiv" => by_arxiv(&id),
        _ => by_isbn(&id),
    }
}

pub fn by_doi(doi: &str) -> Result<Vec<Value>, FetchError> {
    let url = format!("https://api.crossref.org/works/{doi}");
    match get(&url, "application/json").and_then(|t| parse_crossref(&t)) {
        Ok(v) => Ok(v),
        Err(e) if e.0 == "not found" => {
            // not a Crossref DOI (DataCite, mEDRA…): ask doi.org for BibTeX
            let text = get(&format!("https://doi.org/{doi}"), "application/x-bibtex")?;
            let found = parse_bibtex_candidates(&text, "doi.org");
            if found.is_empty() {
                return Err(FetchError(format!("no record for DOI {doi}")));
            }
            Ok(found)
        }
        Err(e) => Err(e),
    }
}

pub fn by_arxiv(aid: &str) -> Result<Vec<Value>, FetchError> {
    let url = format!("https://export.arxiv.org/api/query?id_list={aid}");
    let text = get(&url, "application/atom+xml")?;
    let found = parse_arxiv(&text)?;
    if found.is_empty() {
        return Err(FetchError(format!("arXiv has no paper {aid}")));
    }
    Ok(found)
}

pub fn by_isbn(isbn: &str) -> Result<Vec<Value>, FetchError> {
    let url =
        format!("https://openlibrary.org/api/books?bibkeys=ISBN:{isbn}&format=json&jscmd=data");
    let text = get(&url, "application/json")?;
    let found = parse_openlibrary(&text, isbn)?;
    if found.is_empty() {
        return Err(FetchError(format!("Open Library has no book {isbn}")));
    }
    Ok(found)
}

pub fn search(source: &str, query: &str, limit: usize) -> Result<Vec<Value>, FetchError> {
    let q = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.len() < 2 {
        return Err(FetchError("type a few words to search".into()));
    }
    let limit = limit.clamp(1, 25);
    let enc: String = urlencoding(&q);
    match source {
        "crossref" => {
            let t = get(
                &format!("https://api.crossref.org/works?query.bibliographic={enc}&rows={limit}"),
                "application/json",
            )?;
            parse_crossref(&t)
        }
        "arxiv" => {
            let base = format!("https://export.arxiv.org/api/query?sortBy=relevance&max_results={limit}&search_query=");
            let phrase = q.replace('"', "");
            if let Ok(found) = get(
                &format!("{base}ti:%22{}%22", urlencoding(&phrase)),
                "application/atom+xml",
            )
            .and_then(|t| parse_arxiv(&t))
            {
                if !found.is_empty() {
                    return Ok(found);
                }
            }
            let words: Vec<&str> = phrase
                .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '-' && c != '_')
                .filter(|w| !w.is_empty() && !bibtex_stop_words().contains(&w.to_lowercase()))
                .take(10)
                .collect();
            if words.is_empty() {
                return Ok(Vec::new());
            }
            let t = get(
                &format!(
                    "{base}{}",
                    words
                        .iter()
                        .map(|w| format!("all:{}", urlencoding(w)))
                        .collect::<Vec<_>>()
                        .join("+AND+")
                ),
                "application/atom+xml",
            )?;
            parse_arxiv(&t)
        }
        "dblp" => {
            let t = get(
                &format!("https://dblp.org/search/publ/api?q={enc}&format=json&h={limit}"),
                "application/json",
            )?;
            parse_dblp(&t)
        }
        "semanticscholar" => {
            let t = get(
                &format!("https://api.semanticscholar.org/graph/v1/paper/search?query={enc}&limit={limit}&fields=title,authors,year,venue,externalIds,url"),
                "application/json",
            )?;
            parse_semanticscholar(&t)
        }
        "openalex" => {
            let t = get(
                &format!("https://api.openalex.org/works?search={enc}&per-page={limit}"),
                "application/json",
            )?;
            parse_openalex(&t)
        }
        _ => Err(FetchError(format!("{source} can't be searched"))),
    }
}

fn bibtex_stop_words() -> Vec<String> {
    // bibtex::STOP_WORDS is private; a small local copy for the arXiv fallback
    [
        "a", "an", "the", "of", "on", "in", "at", "to", "for", "and", "or", "with", "from", "by",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_kinds() {
        assert_eq!(
            identify("10.1234/abc.def").map(|(k, v)| (k, v.to_string())),
            Some(("doi".into(), "10.1234/abc.def".into()))
        );
        assert_eq!(
            identify("https://doi.org/10.1234/x-y").map(|(k, v)| (k, v.to_string())),
            Some(("doi".into(), "10.1234/x-y".into()))
        );
        assert_eq!(
            identify("2301.12345").map(|(k, v)| (k, v.to_string())),
            Some(("arxiv".into(), "2301.12345".into()))
        );
        assert_eq!(
            identify("arXiv:hep-th/9901001").map(|(k, v)| (k, v.to_string())),
            Some(("arxiv".into(), "hep-th/9901001".into()))
        );
        assert_eq!(
            identify("0-306-40615-2").map(|(k, v)| (k, v.to_string())),
            Some(("isbn".into(), "0306406152".into()))
        );
        assert!(identify("some random text").is_none());
    }

    #[test]
    fn crossref_parsing() {
        let body = r#"{"message": {"type": "journal-article", "author": [{"family": "Vaswani", "given": "Ashish"}],
            "title": ["Attention Is All You Need"], "container-title": ["NeurIPS"],
            "issued": {"date-parts": [[2017, 6]]}, "DOI": "10.1234/x", "volume": "1", "page": "12-15"}}"#;
        let out = parse_crossref(body).unwrap();
        assert_eq!(out.len(), 1);
        let c = &out[0];
        assert_eq!(c["type"], "article");
        assert_eq!(c["fields"]["author"], "Vaswani, Ashish");
        assert_eq!(c["fields"]["month"], "#jun#");
        assert_eq!(c["fields"]["pages"], "12--15");
        assert_eq!(c["doi"], "10.1234/x");
        assert_eq!(c["title"], "Attention Is All You Need");
        assert_eq!(c["year"], "2017");
    }

    #[test]
    fn arxiv_parsing() {
        let body = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom">
            <entry><id>http://arxiv.org/abs/2301.12345v1</id><title>A Paper  Title</title>
            <published>2023-01-20T00:00:00Z</published>
            <author><name>A. Author</name></author><author><name>B. Bee</name></author>
            <summary>An abstract.</summary></entry></feed>"#;
        let out = parse_arxiv(body).unwrap();
        assert_eq!(out.len(), 1);
        let c = &out[0];
        assert_eq!(c["fields"]["author"], "A. Author and B. Bee");
        assert_eq!(c["fields"]["eprint"], "2301.12345");
        assert_eq!(c["fields"]["year"], "2023");
        assert_eq!(c["title"], "A Paper Title");
        assert_eq!(c["fields"]["month"], "#jan#");
    }

    #[test]
    fn semanticscholar_search_and_openlibrary_shapes() {
        let body = r#"{"total":1,"data":[{"paperId":"x","title":"A Paper","year":2020}]}"#;
        let out = parse_semanticscholar(body).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["title"], "A Paper");
        let body = r#"{"ISBN:0306406152":{"title":"A Book"}}"#;
        let out = parse_openlibrary(body, "0306406152").unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["title"], "A Book");
    }

    #[test]
    fn dblp_parsing() {
        let body = r#"{"result": {"hits": {"hit": [{"info": {"type": "Conference and Workshop Papers",
            "title": "A Paper", "venue": "ICML", "year": "2020", "doi": "10.2/y",
            "authors": {"author": [{"text": "Ann B"}, {"text": "Carl D"}]}, "key": "conf/x"}}]}}}"#;
        let out = parse_dblp(body).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "inproceedings");
        assert_eq!(out[0]["fields"]["booktitle"], "ICML");
        assert_eq!(out[0]["fields"]["author"], "Ann B and Carl D");
    }
}
