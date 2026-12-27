//! Project + file CRUD over SQLite — a port of `app/projects.py` (without the
//! vault layer; see PLAN.md P15). JSON shapes (`summary()`/`detail()`/
//! `public()`) are kept identical so the SPA works unchanged.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::db::{new_id, now, Database};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProjectError(pub String);

const KINDS: [&str; 3] = ["arxiv", "markdown", "tex"]; // sorted, as in the Python message

pub struct ProjectStore {
    pub db: std::sync::Arc<Database>,
}

/// One file row as the SPA sees it (`ProjectFile.public()`).
pub fn file_public(
    path: &str,
    is_binary: bool,
    size: i64,
    updated_at: &str,
    content: &str,
) -> Value {
    let mut data = json!({
        "path": path,
        "is_binary": is_binary,
        "size": size,
        "updated_at": updated_at,
    });
    if !is_binary {
        data.as_object_mut()
            .unwrap()
            .insert("content".into(), json!(content));
    }
    data
}

struct ProjectRow {
    id: String,
    name: String,
    kind: String,
    main_path: String,
    settings: String,
    memory: String,
    owner_id: Option<String>,
    favourite: bool,
    archived: bool,
    created_at: String,
    updated_at: String,
    file_count: i64,
}

impl ProjectRow {
    fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "owner": self.owner_id,
            "kind": self.kind,
            "main_path": self.main_path,
            "file_count": self.file_count,
            "favourite": self.favourite,
            "archived": self.archived,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }

    fn detail(&self, files: Vec<Value>) -> Value {
        let mut d = self.summary();
        let obj = d.as_object_mut().unwrap();
        obj.insert("settings".into(), parse_json_or(&self.settings, json!({})));
        obj.insert("memory".into(), json!(self.memory));
        obj.insert("files".into(), Value::Array(files));
        d
    }
}

fn parse_json_or(s: &str, fallback: Value) -> Value {
    serde_json::from_str(s).unwrap_or(fallback)
}

fn row_to_project(r: &rusqlite::Row) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        id: r.get("id")?,
        name: r.get("name")?,
        kind: r.get("kind")?,
        main_path: r.get("main_path")?,
        settings: r.get("settings")?,
        memory: r.get("memory")?,
        owner_id: r.get("owner_id")?,
        favourite: r.get::<_, i64>("favourite")? != 0,
        archived: r.get::<_, i64>("archived")? != 0,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        file_count: r.get("file_count")?,
    })
}

const PROJECT_SELECT: &str = "SELECT p.*, \
     (SELECT COUNT(*) FROM files f WHERE f.project_id = p.id) AS file_count \
     FROM projects p ";

impl ProjectStore {
    pub fn new(db: std::sync::Arc<Database>) -> ProjectStore {
        ProjectStore { db }
    }

    fn conn(&self) -> std::sync::Arc<parking_lot::Mutex<Connection>> {
        self.db.conn.clone()
    }

    fn exists(&self, conn: &Connection, pid: &str) -> bool {
        conn.query_row("SELECT 1 FROM projects WHERE id = ?1", params![pid], |_| {
            Ok(())
        })
        .optional()
        .unwrap_or(None)
        .is_some()
    }

    // -- projects ------------------------------------------------------------

    pub fn create(
        &self,
        name: &str,
        kind: Option<&str>,
        main_path: Option<&str>,
        files: Option<&Map<String, Value>>,
    ) -> Result<Value, ProjectError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ProjectError("project name is required".into()));
        }
        let kind = kind.unwrap_or("tex");
        if !KINDS.contains(&kind) {
            return Err(ProjectError(format!("kind must be one of {:?}", KINDS)));
        }
        let main_path = main_path.unwrap_or("main.tex");
        // checked before the project row exists, so a refusal leaves nothing
        for path in files.into_iter().flat_map(|f| f.keys()) {
            crate::safepath::check(path).map_err(ProjectError)?;
        }
        let pid = new_id();
        let ts = now();
        let conn = self.conn();
        let c = conn.lock();
        c.execute(
            "INSERT INTO projects (id, name, kind, main_path, settings, memory, owner_id, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, '{}', '', NULL, ?5, ?5)",
            params![pid, name, kind, main_path, ts],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        if let Some(files) = files {
            for (path, content) in files {
                let content = content.as_str().unwrap_or("");
                c.execute(
                    "INSERT INTO files (project_id, path, content, updated_at) VALUES (?1, ?2, ?3, ?4)",
                    params![pid, path, content, ts],
                )
                .map_err(|e| ProjectError(e.to_string()))?;
            }
        }
        drop(c);
        self.get(&pid)
            .ok_or_else(|| ProjectError("insert failed".into()))
    }

    pub fn list(&self) -> Vec<Value> {
        let conn = self.conn();
        let c = conn.lock();
        let mut stmt = c
            .prepare(&format!("{PROJECT_SELECT} ORDER BY p.updated_at DESC"))
            .unwrap();
        let rows = stmt
            .query_map([], row_to_project)
            .unwrap()
            .filter_map(|r| r.ok())
            .map(|p| p.summary())
            .collect::<Vec<_>>();
        rows
    }

    pub fn get(&self, pid: &str) -> Option<Value> {
        let conn = self.conn();
        let c = conn.lock();
        let row = c
            .prepare(&format!("{PROJECT_SELECT} WHERE p.id = ?1"))
            .unwrap()
            .query_row(params![pid], row_to_project)
            .optional()
            .unwrap_or(None)?;
        let mut stmt = c
            .prepare(
                "SELECT path, content, is_binary, updated_at, length(data) AS dlen \
                 FROM files WHERE project_id = ?1",
            )
            .unwrap();
        let files = stmt
            .query_map(params![pid], |r| {
                let path: String = r.get("path")?;
                let is_binary = r.get::<_, i64>("is_binary")? != 0;
                let updated: String = r.get("updated_at")?;
                let dlen: Option<i64> = r.get("dlen")?;
                if is_binary {
                    Ok(file_public(&path, true, dlen.unwrap_or(0), &updated, ""))
                } else {
                    let content: String = r.get("content")?;
                    let size = content.chars().count() as i64;
                    Ok(file_public(&path, false, size, &updated, &content))
                }
            })
            .unwrap()
            .filter_map(|r| r.ok())
            .collect::<Vec<_>>();
        let mut files = files;
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        Some(row.detail(files))
    }

    /// The project detail without file contents (the light existence+meta
    /// read routes use instead of `get`'s full-content JSON).
    pub fn meta(&self, pid: &str) -> Option<Value> {
        let conn = self.conn();
        let c = conn.lock();
        let row = c
            .prepare(&format!("{PROJECT_SELECT} WHERE p.id = ?1"))
            .unwrap()
            .query_row(params![pid], row_to_project)
            .optional()
            .unwrap_or(None)?;
        Some(row.detail(Vec::new()))
    }

    pub fn update(
        &self,
        pid: &str,
        name: Option<&str>,
        main_path: Option<&str>,
        favourite: Option<bool>,
        archived: Option<bool>,
    ) -> Result<Value, ProjectError> {
        let conn = self.conn();
        let c = conn.lock();
        if !self.exists(&c, pid) {
            return Err(ProjectError("project not found".into()));
        }
        let mut sets: Vec<String> = Vec::new();
        let mut vals: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(name) = name {
            if name.trim().is_empty() {
                return Err(ProjectError("project name cannot be empty".into()));
            }
            sets.push("name = ?".into());
            vals.push(Box::new(name.trim().to_string()));
        }
        if let Some(mp) = main_path {
            sets.push("main_path = ?".into());
            vals.push(Box::new(mp.to_string()));
        }
        if let Some(f) = favourite {
            sets.push("favourite = ?".into());
            vals.push(Box::new(if f { 1i64 } else { 0i64 }));
        }
        if let Some(a) = archived {
            sets.push("archived = ?".into());
            vals.push(Box::new(if a { 1i64 } else { 0i64 }));
        }
        if !sets.is_empty() {
            sets.push("updated_at = ?".into());
            vals.push(Box::new(now()));
            vals.push(Box::new(pid.to_string()));
            let sql = format!("UPDATE projects SET {} WHERE id = ?", sets.join(", "));
            let refs: Vec<&dyn rusqlite::ToSql> = vals.iter().map(|v| v.as_ref()).collect();
            c.execute(&sql, refs.as_slice())
                .map_err(|e| ProjectError(e.to_string()))?;
        }
        drop(c);
        self.get(pid)
            .ok_or_else(|| ProjectError("project not found".into()))
    }

    pub fn delete(&self, pid: &str) -> bool {
        let conn = self.conn();
        let c = conn.lock();
        c.execute("DELETE FROM projects WHERE id = ?1", params![pid])
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    pub fn set_settings(&self, pid: &str, settings: &Value) -> Result<Value, ProjectError> {
        let conn = self.conn();
        let c = conn.lock();
        if !self.exists(&c, pid) {
            return Err(ProjectError("project not found".into()));
        }
        c.execute(
            "UPDATE projects SET settings = ?1, updated_at = ?2 WHERE id = ?3",
            params![settings.to_string(), now(), pid],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        drop(c);
        self.get(pid)
            .ok_or_else(|| ProjectError("project not found".into()))
    }

    pub fn get_memory(&self, pid: &str) -> Option<String> {
        let conn = self.conn();
        let c = conn.lock();
        c.query_row(
            "SELECT memory FROM projects WHERE id = ?1",
            params![pid],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .unwrap_or(None)
        .flatten()
    }

    pub fn set_memory(&self, pid: &str, memory: &str) -> Result<(), ProjectError> {
        let conn = self.conn();
        let c = conn.lock();
        if !self.exists(&c, pid) {
            return Err(ProjectError("project not found".into()));
        }
        c.execute(
            "UPDATE projects SET memory = ?1 WHERE id = ?2",
            params![memory, pid],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        Ok(())
    }

    // -- files ---------------------------------------------------------------

    pub fn put_file(&self, pid: &str, path: &str, content: &str) -> Result<Value, ProjectError> {
        let path = path.trim();
        if path.is_empty() {
            return Err(ProjectError("file path is required".into()));
        }
        crate::safepath::check(path).map_err(ProjectError)?;
        let ts = now();
        let conn = self.conn();
        let c = conn.lock();
        if !self.exists(&c, pid) {
            return Err(ProjectError("project not found".into()));
        }
        c.execute(
            "INSERT INTO files (project_id, path, content, data, is_binary, updated_at) \
             VALUES (?1, ?2, ?3, NULL, 0, ?4) \
             ON CONFLICT(project_id, path) DO UPDATE SET \
             content = excluded.content, data = NULL, is_binary = 0, \
             updated_at = excluded.updated_at",
            params![pid, path, content, ts],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        c.execute(
            "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
            params![ts, pid],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        drop(c);
        Ok(file_public(
            path,
            false,
            content.chars().count() as i64,
            &ts,
            content,
        ))
    }

    pub fn put_binary(&self, pid: &str, path: &str, data: &[u8]) -> Result<Value, ProjectError> {
        let path = path.trim();
        if path.is_empty() {
            return Err(ProjectError("file path is required".into()));
        }
        crate::safepath::check(path).map_err(ProjectError)?;
        let ts = now();
        let conn = self.conn();
        let c = conn.lock();
        if !self.exists(&c, pid) {
            return Err(ProjectError("project not found".into()));
        }
        c.execute(
            "INSERT INTO files (project_id, path, content, data, is_binary, updated_at) \
             VALUES (?1, ?2, '', ?3, 1, ?4) \
             ON CONFLICT(project_id, path) DO UPDATE SET \
             content = '', data = excluded.data, is_binary = 1, \
             updated_at = excluded.updated_at",
            params![pid, path, data, ts],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        c.execute(
            "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
            params![ts, pid],
        )
        .map_err(|e| ProjectError(e.to_string()))?;
        drop(c);
        Ok(file_public(path, true, data.len() as i64, &ts, ""))
    }

    /// All binary files as `path → bytes` (for converters).
    pub fn assets(&self, pid: &str) -> std::collections::BTreeMap<String, Vec<u8>> {
        let conn = self.conn();
        let c = conn.lock();
        let mut stmt = c
            .prepare("SELECT path, data FROM files WHERE project_id = ?1 AND is_binary = 1")
            .unwrap();
        let mut out = std::collections::BTreeMap::new();
        let rows = stmt
            .query_map(params![pid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
            })
            .unwrap();
        for row in rows.filter_map(|r| r.ok()) {
            if let Some(data) = row.1 {
                out.insert(row.0, data);
            }
        }
        out
    }

    /// Text files as `path → content` (binary assets excluded).
    pub fn file_map(&self, pid: &str) -> std::collections::BTreeMap<String, String> {
        let conn = self.conn();
        let c = conn.lock();
        let mut stmt = c
            .prepare("SELECT path, content FROM files WHERE project_id = ?1 AND is_binary = 0")
            .unwrap();
        let mut out = std::collections::BTreeMap::new();
        let rows = stmt
            .query_map(params![pid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .unwrap();
        for row in rows.filter_map(|r| r.ok()) {
            out.insert(row.0, row.1);
        }
        out
    }

    /// `(is_binary, bytes)` for raw serving, or `None` if missing.
    pub fn file_bytes(&self, pid: &str, path: &str) -> Option<(bool, Vec<u8>)> {
        let conn = self.conn();
        let c = conn.lock();
        let row = c
            .query_row(
                "SELECT content, data, is_binary FROM files WHERE project_id = ?1 AND path = ?2",
                params![pid, path],
                |r| {
                    Ok((
                        r.get::<_, i64>("is_binary")? != 0,
                        r.get::<_, Option<Vec<u8>>>("data")?,
                        r.get::<_, String>("content")?,
                    ))
                },
            )
            .optional()
            .unwrap_or(None)?;
        if row.0 {
            Some((true, row.1.unwrap_or_default()))
        } else {
            Some((false, row.2.into_bytes()))
        }
    }

    pub fn delete_file(&self, pid: &str, path: &str) -> bool {
        let conn = self.conn();
        let c = conn.lock();
        let n = c
            .execute(
                "DELETE FROM files WHERE project_id = ?1 AND path = ?2",
                params![pid, path],
            )
            .unwrap_or(0);
        if n > 0 {
            let _ = c.execute(
                "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
                params![now(), pid],
            );
        }
        n > 0
    }
}

/// Strip `%` comments the way the engine does (`_COMMENT_RE`): a `%` not
/// preceded by a backslash eats to end of line plus following blank prefix.
pub fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == '%' && (i == 0 || bytes[i - 1] != '\\') {
            // skip to end of line (inclusive), plus leading blank of next line
            while i < bytes.len() && bytes[i] != '\n' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1; // the newline
                while i < bytes.len() && (bytes[i] == ' ' || bytes[i] == '\t') {
                    i += 1;
                }
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Whether a file can render on its own (`\documentclass` / `\begin{document}`
/// outside comments) — `sourcemap.is_root_source`.
pub fn is_root_source(text: &str) -> bool {
    let code = strip_comments(text);
    code.contains("\\documentclass") || code.contains("\\begin{document}")
}

/// Choose the main `.tex` among imported files — `ingest.pick_main`.
pub fn pick_main(files: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let tex: Vec<&String> = files
        .keys()
        .filter(|p| p.to_lowercase().ends_with(".tex"))
        .collect();
    if tex.is_empty() {
        return None;
    }
    let with_class: Vec<&str> = tex
        .iter()
        .map(|p| p.as_str())
        .filter(|p| files[*p].contains("\\documentclass"))
        .collect();
    let pool: Vec<&str> = if with_class.is_empty() {
        tex.iter().map(|p| p.as_str()).collect()
    } else {
        with_class
    };
    for preferred in ["main.tex", "ms.tex", "paper.tex"] {
        // the whole file name: `diagrams.tex` is not `ms.tex`
        let hit = pool
            .iter()
            .filter(|p| {
                p.rsplit('/')
                    .next()
                    .unwrap_or(p)
                    .eq_ignore_ascii_case(preferred)
            })
            .min_by_key(|p| (p.matches('/').count(), **p));
        if let Some(p) = hit {
            return Some((*p).to_string());
        }
    }
    pool.iter()
        .map(|p| (p.matches('/').count(), *p))
        .min()
        .map(|(_, p)| p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> ProjectStore {
        ProjectStore::new(std::sync::Arc::new(Database::open_memory()))
    }

    #[test]
    fn project_lifecycle() {
        let s = store();
        let mut files = Map::new();
        files.insert("main.tex".to_string(), json!("\\documentclass{article}"));
        let p = s.create("demo", None, None, Some(&files)).unwrap();
        assert_eq!(p["name"], "demo");
        assert_eq!(p["kind"], "tex");
        assert_eq!(p["file_count"], 1);
        assert_eq!(p["files"][0]["path"], "main.tex");
        assert_eq!(p["files"][0]["content"], "\\documentclass{article}");

        let listed = s.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], p["id"]);

        let p2 = s
            .update(
                &p["id"].as_str().unwrap(),
                Some("renamed"),
                None,
                Some(true),
                None,
            )
            .unwrap();
        assert_eq!(p2["name"], "renamed");
        assert_eq!(p2["favourite"], true);

        assert!(s.delete(&p["id"].as_str().unwrap()));
        assert!(s.list().is_empty());
    }

    #[test]
    fn file_crud_and_binary_assets() {
        let s = store();
        let p = s.create("p", None, None, None).unwrap();
        let pid = p["id"].as_str().unwrap().to_string();

        let f = s.put_file(&pid, "chapters/intro.tex", "hello").unwrap();
        assert_eq!(f["content"], "hello");
        assert_eq!(f["is_binary"], false);

        let b = s.put_binary(&pid, "figs/a.png", &[1, 2, 3]).unwrap();
        assert_eq!(b["is_binary"], true);
        assert_eq!(b["size"], 3);
        assert!(b.get("content").is_none());

        let (is_bin, bytes) = s.file_bytes(&pid, "figs/a.png").unwrap();
        assert!(is_bin && bytes == vec![1, 2, 3]);
        let (is_bin2, bytes2) = s.file_bytes(&pid, "chapters/intro.tex").unwrap();
        assert!(!is_bin2 && bytes2 == b"hello");

        let assets = s.assets(&pid);
        assert_eq!(assets.len(), 1);
        let fm = s.file_map(&pid);
        assert_eq!(fm.len(), 1);

        assert!(s.delete_file(&pid, "chapters/intro.tex"));
        assert!(s.file_bytes(&pid, "chapters/intro.tex").is_none());
    }

    #[test]
    fn create_validation() {
        let s = store();
        assert_eq!(
            s.create("  ", None, None, None).unwrap_err().0,
            "project name is required"
        );
        assert_eq!(
            s.create("x", Some("bogus"), None, None).unwrap_err().0,
            "kind must be one of [\"arxiv\", \"markdown\", \"tex\"]"
        );
    }

    #[test]
    fn unsafe_paths_are_refused() {
        let s = store();
        let mut files = Map::new();
        files.insert("../x.tex".to_string(), json!("x"));
        assert!(s.create("p", None, None, Some(&files)).is_err());
        assert!(s.list().is_empty(), "no half-created project");
        let p = s.create("p", None, None, None).unwrap();
        let pid = p["id"].as_str().unwrap();
        assert!(s.put_file(pid, "/etc/passwd", "x").is_err());
        assert!(s.put_binary(pid, ".git/config", b"x").is_err());
    }

    #[test]
    fn main_detection_uses_whole_file_names() {
        let mut files = std::collections::BTreeMap::new();
        files.insert("article.tex".to_string(), "\\documentclass{article}".into());
        files.insert(
            "figs/diagrams.tex".to_string(),
            "\\documentclass{standalone}".into(),
        );
        assert_eq!(pick_main(&files).unwrap(), "article.tex");
    }

    #[test]
    fn main_detection() {
        assert!(is_root_source(
            "% \\documentclass\n\\begin{document}x\\end{document}"
        ));
        assert!(!is_root_source("\\section{nope}")); // \\begin{document} absent
        let mut files = std::collections::BTreeMap::new();
        files.insert("dir/ch1.tex".to_string(), "chapter".into());
        files.insert("ms.tex".to_string(), "\\documentclass{article}".into());
        files.insert(
            "dir/deep/a.tex".to_string(),
            "\\documentclass{article}".into(),
        );
        assert_eq!(pick_main(&files).unwrap(), "ms.tex");
    }
}
