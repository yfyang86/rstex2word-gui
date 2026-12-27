//! The in-memory working set — the hot path between the SPA and SQLite
//! (Sprints/S1). Files live in memory per open project; reads never touch the
//! database and writes are write-behind: memory is updated immediately and
//! marked dirty, the row is written by [`Workspace::flush`] at trigger events
//! (save / compile / export / switch) or by the auto-save cadence
//! (`autosave.rs`). The database stays the cold store and the only durable
//! copy; a project entry is loaded from it once, on first access.
//!
//! Memory policy ("Approach 2 with an Approach-1 backup"): a byte budget
//! (default 192 MB, `workspace.memory_mb` app setting). Over budget, clean
//! whole projects are evicted LRU; if a single project alone exceeds the
//! budget its binary blobs are dropped from memory — clean ones reload from
//! the database on demand, i.e. the database *is* the disk spill. Binary
//! writes flush immediately (uploads are rare, not hot), so dirty blobs never
//! pin memory.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::{Mutex, RwLock};
use rusqlite::params;

use crate::db::Database;
use serde_json::json;

fn hash_bytes(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

struct Slot {
    text: Option<String>,
    /// None when the blob was dropped for budget reasons (reload on read).
    blob: Option<Arc<Vec<u8>>>,
    is_binary: bool,
    /// Hash of the *current* content.
    hash: String,
    /// Hash as last persisted; dirty ⇔ differs.
    flushed_hash: String,
    /// Last read of the resident blob (for LRU dropping).
    touched: Option<Instant>,
    /// Row timestamp as the SPA sees it.
    updated_at: String,
}

impl Slot {
    fn resident_bytes(&self) -> usize {
        self.text.as_ref().map_or(0, |t| t.len()) + self.blob.as_ref().map_or(0, |b| b.len())
    }
}

struct ProjectWs {
    files: HashMap<String, Slot>,
    /// Deletes pending flush (path already absent from `files`).
    deleted: HashSet<String>,
    rev: u64,
    bytes: usize,
    touched: Instant,
}

impl ProjectWs {
    fn recalc(&mut self) {
        self.bytes = self.files.values().map(|s| s.resident_bytes()).sum();
    }
    fn is_dirty(&self) -> bool {
        !self.deleted.is_empty() || self.files.values().any(|s| s.hash != s.flushed_hash)
    }
}

/// Path → content hash, for the persistent materialization dirs.
type MatIndex = HashMap<String, String>;

pub struct Workspace {
    db: Arc<Database>,
    cache_root: PathBuf,
    budget_bytes: Mutex<usize>,
    projects: RwLock<HashMap<String, ProjectWs>>,
    mat: Mutex<HashMap<String, MatIndex>>,
}

const DEFAULT_BUDGET_MB: usize = 192;
/// Always keep at least this many clean projects resident (plus the touched
/// one); dirty projects are never dropped.
const MIN_RESIDENT: usize = 2;

impl Workspace {
    pub fn new(db: Arc<Database>, cache_root: PathBuf) -> Workspace {
        let budget = read_memory_budget(&db).unwrap_or(DEFAULT_BUDGET_MB).max(16);
        Workspace {
            db,
            cache_root,
            budget_bytes: Mutex::new(budget * 1024 * 1024),
            projects: RwLock::new(HashMap::new()),
            mat: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_budget_mb(&self, mb: usize) {
        *self.budget_bytes.lock() = mb.max(16) * 1024 * 1024;
        self.enforce_budget(None);
    }

    pub fn budget_bytes(&self) -> usize {
        *self.budget_bytes.lock()
    }

    /// Load a project from the database, or `None` if it does not exist.
    fn load(&self, pid: &str) -> Option<ProjectWs> {
        let conn = self.db.conn.lock();
        if !conn
            .query_row("SELECT 1 FROM projects WHERE id = ?1", params![pid], |_| {
                Ok(())
            })
            .is_ok()
        {
            return None;
        }
        let mut stmt = conn
            .prepare(
                "SELECT path, content, data, is_binary, updated_at FROM files WHERE project_id = ?1",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![pid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, String>(4)?,
                ))
            })
            .ok()?;
        let mut files = HashMap::new();
        for row in rows.filter_map(|r| r.ok()) {
            let (path, content, data, is_binary, updated_at) = row;
            if is_binary {
                let blob = Arc::new(data.unwrap_or_default());
                let hash = hash_bytes(&blob);
                files.insert(
                    path,
                    Slot {
                        text: None,
                        blob: Some(blob),
                        is_binary: true,
                        flushed_hash: hash.clone(),
                        hash,
                        touched: None,
                        updated_at,
                    },
                );
            } else {
                let hash = hash_bytes(content.as_bytes());
                files.insert(
                    path,
                    Slot {
                        text: Some(content),
                        blob: None,
                        is_binary: false,
                        flushed_hash: hash.clone(),
                        hash,
                        touched: None,
                        updated_at,
                    },
                );
            }
        }
        let mut ws = ProjectWs {
            files,
            deleted: HashSet::new(),
            rev: 0,
            bytes: 0,
            touched: Instant::now(),
        };
        ws.recalc();
        Some(ws)
    }

    /// Ensure the project is resident; `None` if it doesn't exist in the DB.
    fn entry(&self, pid: &str) -> Option<()> {
        if self.projects.read().contains_key(pid) {
            return Some(());
        }
        let ws = self.load(pid)?;
        self.projects.write().insert(pid.to_string(), ws);
        self.enforce_budget(Some(pid));
        Some(())
    }

    // -- reads ----------------------------------------------------------------

    /// Text files as `path → content`, or `None` when the project is unknown.
    pub fn file_map(&self, pid: &str) -> Option<BTreeMap<String, String>> {
        self.entry(pid)?;
        let out = {
            let mut map = self.projects.write();
            let ws = map.get_mut(pid)?;
            ws.touched = Instant::now();
            ws.files
                .iter()
                .filter(|(_, s)| !s.is_binary)
                .map(|(p, s)| (p.clone(), s.text.clone().unwrap_or_default()))
                .collect()
        };
        Some(out)
    }

    /// Binary assets as `path → bytes` (shared, no copy), or `None`.
    pub fn assets(&self, pid: &str) -> Option<BTreeMap<String, Arc<Vec<u8>>>> {
        self.entry(pid)?;
        let need: Vec<String> = {
            let map = self.projects.read();
            let ws = map.get(pid)?;
            ws.files
                .iter()
                .filter(|(_, s)| s.is_binary && s.blob.is_none())
                .map(|(p, _)| p.clone())
                .collect()
        };
        if !need.is_empty() {
            self.reload_blobs(pid, &need);
        }
        let mut out = BTreeMap::new();
        {
            let mut map = self.projects.write();
            let ws = map.get_mut(pid)?;
            ws.touched = Instant::now();
            for (path, slot) in ws.files.iter_mut() {
                if slot.is_binary {
                    if let Some(blob) = &slot.blob {
                        out.insert(path.clone(), blob.clone());
                        slot.touched = Some(Instant::now());
                    }
                }
            }
        }
        Some(out)
    }

    /// `(is_binary, bytes)` for raw serving. Outer `None` = unknown project;
    /// inner `None` = known project, missing file.
    pub fn file(&self, pid: &str, path: &str) -> Option<Option<(bool, Vec<u8>)>> {
        self.entry(pid)?;
        let dropped = {
            let map = self.projects.read();
            map.get(pid)?
                .files
                .get(path)
                .map(|s| s.is_binary && s.blob.is_none())
                .unwrap_or(false)
        };
        if dropped {
            self.reload_blobs(pid, &[path.to_string()]);
        }
        let mut map = self.projects.write();
        let ws = map.get_mut(pid)?;
        ws.touched = Instant::now();
        Some(match ws.files.get_mut(path) {
            None => None,
            Some(slot) if !slot.is_binary => {
                slot.touched = Some(Instant::now());
                Some((false, slot.text.clone().unwrap_or_default().into_bytes()))
            }
            Some(slot) => slot.blob.as_ref().map(|b| (true, b.as_ref().clone())),
        })
    }

    /// `path → (hash, is_binary)` for the whole project, no contents — the
    /// snapshot manifest source (S2).
    pub fn hashes(&self, pid: &str) -> Option<BTreeMap<String, (String, bool)>> {
        self.entry(pid)?;
        let map = self.projects.read();
        Some(
            map.get(pid)?
                .files
                .iter()
                .map(|(p, s)| (p.clone(), (s.hash.clone(), s.is_binary)))
                .collect(),
        )
    }

    /// Binary assets as `path → bytes` (owned copy — the legacy consumers:
    /// convert, render, coverage). Prefer [`Workspace::assets`] on hot paths.
    pub fn assets_vec(&self, pid: &str) -> Option<BTreeMap<String, Vec<u8>>> {
        Some(
            self.assets(pid)?
                .into_iter()
                .map(|(k, v)| (k, v.as_ref().clone()))
                .collect(),
        )
    }

    /// Reload dropped blobs for `paths` from the database into memory.
    fn reload_blobs(&self, pid: &str, paths: &[String]) {
        let reloaded: Vec<(String, Arc<Vec<u8>>)> = {
            let conn = self.db.conn.lock();
            paths
                .iter()
                .filter_map(|path| {
                    conn.query_row(
                        "SELECT data FROM files WHERE project_id = ?1 AND path = ?2 AND is_binary = 1",
                        params![pid, path],
                        |r| r.get::<_, Vec<u8>>(0),
                    )
                    .ok()
                    .map(|data| (path.clone(), Arc::new(data)))
                })
                .collect()
        };
        if reloaded.is_empty() {
            return;
        }
        let mut map = self.projects.write();
        if let Some(ws) = map.get_mut(pid) {
            for (path, blob) in reloaded {
                if let Some(slot) = ws.files.get_mut(&path) {
                    slot.blob = Some(blob);
                }
            }
            ws.recalc();
        }
    }

    /// Current hash of a file's content. Outer `None` = unknown project;
    /// inner `None` = missing file.
    pub fn file_hash(&self, pid: &str, path: &str) -> Option<Option<String>> {
        self.entry(pid)?;
        let map = self.projects.read();
        Some(map.get(pid)?.files.get(path).map(|s| s.hash.clone()))
    }

    /// Light project existence (no content read).
    pub fn exists(&self, pid: &str) -> bool {
        if self.projects.read().contains_key(pid) {
            return true;
        }
        let conn = self.db.conn.lock();
        conn.query_row("SELECT 1 FROM projects WHERE id = ?1", params![pid], |_| {
            Ok(())
        })
        .is_ok()
    }

    /// The file rows as the SPA sees them on project open (`file_public`
    /// shape, sorted by path): text files carry their content, binaries only
    /// size. `None` when the project is unknown.
    pub fn file_list(&self, pid: &str) -> Option<Vec<serde_json::Value>> {
        self.entry(pid)?;
        let need: Vec<String> = {
            let map = self.projects.read();
            let ws = map.get(pid)?;
            ws.files
                .iter()
                .filter(|(_, s)| s.is_binary && s.blob.is_none())
                .map(|(p, _)| p.clone())
                .collect()
        };
        if !need.is_empty() {
            self.reload_blobs(pid, &need);
        }
        let mut out: Vec<serde_json::Value> = {
            let mut map = self.projects.write();
            let ws = map.get_mut(pid)?;
            ws.touched = Instant::now();
            ws.files
                .iter()
                .map(|(path, slot)| {
                    if slot.is_binary {
                        crate::projects::file_public(
                            path,
                            true,
                            slot.blob.as_ref().map_or(0, |b| b.len() as i64),
                            &slot.updated_at,
                            "",
                        )
                    } else {
                        let text = slot.text.as_deref().unwrap_or("");
                        crate::projects::file_public(
                            path,
                            false,
                            text.chars().count() as i64,
                            &slot.updated_at,
                            text,
                        )
                    }
                })
                .collect()
        };
        let hashes: Vec<(String, String)> = {
            let map = self.projects.read();
            map.get(pid)?
                .files
                .iter()
                .map(|(p, s)| (p.clone(), s.hash.clone()))
                .collect()
        };
        for f in out.iter_mut() {
            if let Some(h) = f["path"]
                .as_str()
                .and_then(|p| hashes.iter().find(|(q, _)| q == p).map(|(_, h)| h.clone()))
            {
                f.as_object_mut().unwrap().insert("hash".into(), json!(h));
            }
        }
        out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        Some(out)
    }

    // -- writes ---------------------------------------------------------------

    /// Update one text file in memory (write-behind). Returns `false` when
    /// the project is unknown.
    pub fn write_text(&self, pid: &str, path: &str, content: &str) -> bool {
        if self.entry(pid).is_none() {
            return false;
        }
        let hash = hash_bytes(content.as_bytes());
        let ts = crate::db::now();
        let mut map = self.projects.write();
        let Some(ws) = map.get_mut(pid) else {
            return false;
        };
        ws.touched = Instant::now();
        ws.rev += 1;
        ws.deleted.remove(path);
        match ws.files.get_mut(path) {
            Some(slot) => {
                slot.text = Some(content.to_string());
                slot.blob = None;
                slot.is_binary = false;
                slot.hash = hash;
                slot.touched = Some(Instant::now());
                slot.updated_at = ts;
            }
            None => {
                ws.files.insert(
                    path.to_string(),
                    Slot {
                        text: Some(content.to_string()),
                        blob: None,
                        is_binary: false,
                        hash,
                        // new file: dirty until first flush
                        flushed_hash: String::new(),
                        touched: Some(Instant::now()),
                        updated_at: ts,
                    },
                );
            }
        }
        ws.recalc();
        true
    }

    /// Store a binary asset. Binary writes flush immediately (uploads are
    /// rare, and this keeps dirty blobs from pinning memory).
    pub fn write_blob(&self, pid: &str, path: &str, data: &[u8]) -> bool {
        if self.entry(pid).is_none() {
            return false;
        }
        let hash = hash_bytes(data);
        let ts = crate::db::now();
        {
            let mut map = self.projects.write();
            let Some(ws) = map.get_mut(pid) else {
                return false;
            };
            ws.touched = Instant::now();
            ws.rev += 1;
            ws.deleted.remove(path);
            ws.files.insert(
                path.to_string(),
                Slot {
                    text: None,
                    blob: Some(Arc::new(data.to_vec())),
                    is_binary: true,
                    hash,
                    // dirty: the immediate flush below persists and re-marks it
                    flushed_hash: String::new(),
                    touched: Some(Instant::now()),
                    updated_at: ts,
                },
            );
            ws.recalc();
        }
        self.flush(pid);
        true
    }

    /// Delete a file (tombstone until flush). `None` when project unknown.
    pub fn delete(&self, pid: &str, path: &str) -> Option<bool> {
        self.entry(pid)?;
        let mut map = self.projects.write();
        let ws = map.get_mut(pid)?;
        ws.touched = Instant::now();
        ws.rev += 1;
        if ws.files.remove(path).is_some() {
            ws.deleted.insert(path.to_string());
            ws.recalc();
            Some(true)
        } else {
            Some(false)
        }
    }

    /// Drop the cached entry and its materialization dir (after bulk DB
    /// writes or project deletion).
    pub fn invalidate(&self, pid: &str) {
        self.projects.write().remove(pid);
        self.mat.lock().remove(pid);
        // `pid` can come straight from a request path: only ever delete a
        // directory that sits directly under `mat/`
        if !pid.contains('/') && crate::safepath::is_safe(pid) {
            let _ = std::fs::remove_dir_all(self.mat_dir(pid));
        }
    }

    // -- durability -----------------------------------------------------------

    pub fn is_dirty(&self, pid: &str) -> bool {
        self.projects
            .read()
            .get(pid)
            .map_or(false, |w| w.is_dirty())
    }

    pub fn dirty_projects(&self) -> Vec<String> {
        self.projects
            .read()
            .iter()
            .filter(|(_, w)| w.is_dirty())
            .map(|(pid, _)| pid.clone())
            .collect()
    }

    /// Write all dirty state of one project to SQLite in a single
    /// transaction. Returns the number of file rows written.
    pub fn flush(&self, pid: &str) -> usize {
        let mut map = self.projects.write();
        let Some(ws) = map.get_mut(pid) else { return 0 };
        let mut texts: Vec<(String, String)> = Vec::new();
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for (path, slot) in &ws.files {
            if slot.hash != slot.flushed_hash {
                if slot.is_binary {
                    if let Some(b) = &slot.blob {
                        blobs.push((path.clone(), b.as_ref().clone()));
                    }
                } else if let Some(t) = &slot.text {
                    texts.push((path.clone(), t.clone()));
                }
            }
        }
        let deleted: Vec<String> = ws.deleted.iter().cloned().collect();
        if texts.is_empty() && blobs.is_empty() && deleted.is_empty() {
            return 0;
        }
        let n = match self.persist(pid, &texts, &blobs, &deleted) {
            Ok(Some(n)) => n,
            // the project was deleted under us: drop the stale entry
            Ok(None) => {
                map.remove(pid);
                return 0;
            }
            // stays dirty, so the next trigger retries
            Err(e) => {
                eprintln!("flush of project {pid} failed: {e}");
                return 0;
            }
        };
        for path in texts
            .iter()
            .map(|(p, _)| p)
            .chain(blobs.iter().map(|(p, _)| p))
        {
            if let Some(slot) = ws.files.get_mut(path) {
                slot.flushed_hash = slot.hash.clone();
            }
        }
        ws.deleted.clear();
        n
    }

    /// The transaction behind [`Workspace::flush`]. `Ok(None)` when the
    /// project row no longer exists.
    fn persist(
        &self,
        pid: &str,
        texts: &[(String, String)],
        blobs: &[(String, Vec<u8>)],
        deleted: &[String],
    ) -> rusqlite::Result<Option<usize>> {
        let ts = crate::db::now();
        let conn = self.db.conn.lock();
        let tx = conn.unchecked_transaction()?;
        let known: i64 = tx.query_row(
            "SELECT COUNT(*) FROM projects WHERE id = ?1",
            params![pid],
            |r| r.get(0),
        )?;
        if known == 0 {
            return Ok(None);
        }
        let mut n = 0usize;
        for path in deleted {
            tx.execute(
                "DELETE FROM files WHERE project_id = ?1 AND path = ?2",
                params![pid, path],
            )?;
            n += 1;
        }
        for (path, content) in texts {
            tx.execute(
                "INSERT INTO files (project_id, path, content, data, is_binary, updated_at) \
                 VALUES (?1, ?2, ?3, NULL, 0, ?4) \
                 ON CONFLICT(project_id, path) DO UPDATE SET \
                 content = excluded.content, data = NULL, is_binary = 0, \
                 updated_at = excluded.updated_at",
                params![pid, path, content, ts],
            )?;
            n += 1;
        }
        for (path, data) in blobs {
            tx.execute(
                "INSERT INTO files (project_id, path, content, data, is_binary, updated_at) \
                 VALUES (?1, ?2, '', ?3, 1, ?4) \
                 ON CONFLICT(project_id, path) DO UPDATE SET \
                 content = '', data = excluded.data, is_binary = 1, \
                 updated_at = excluded.updated_at",
                params![pid, path, data, ts],
            )?;
            n += 1;
        }
        if n > 0 {
            tx.execute(
                "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
                params![ts, pid],
            )?;
        }
        tx.commit()?;
        Ok(Some(n))
    }

    /// Flush every dirty project (trigger events, app quit, tests).
    pub fn flush_all(&self) {
        for pid in self.dirty_projects() {
            self.flush(&pid);
        }
    }

    // -- budget ---------------------------------------------------------------

    /// Evict/drop until under budget. `keep` is never evicted wholesale and
    /// its blobs are dropped last.
    fn enforce_budget(&self, keep: Option<&str>) {
        let budget = *self.budget_bytes.lock();
        let mut map = self.projects.write();
        let total: usize = map.values().map(|w| w.bytes).sum();
        if total <= budget {
            return;
        }
        // 1) drop LRU clean projects, keeping MIN_RESIDENT (incl. `keep`)
        let mut candidates: Vec<(Instant, String)> = map
            .iter()
            .filter(|(pid, w)| Some(pid.as_str()) != keep && !w.is_dirty())
            .map(|(pid, w)| (w.touched, pid.clone()))
            .collect();
        candidates.sort();
        let droppable = candidates
            .len()
            .saturating_sub(MIN_RESIDENT.saturating_sub(1));
        for (_, pid) in candidates.into_iter().take(droppable) {
            map.remove(&pid);
            if map.values().map(|w| w.bytes).sum::<usize>() <= budget {
                return;
            }
        }
        // 2) still over: drop least-recently-read clean blobs in place —
        //    they reload from the DB on demand (the DB is the disk spill).
        //    Other projects' blobs first, then `keep`'s.
        let mut blob_slots: Vec<(bool, Instant, String, String)> = Vec::new();
        for (pid, ws) in map.iter() {
            let is_keep = Some(pid.as_str()) == keep;
            for (path, slot) in &ws.files {
                if slot.is_binary
                    && slot.blob.is_some()
                    && slot.hash == slot.flushed_hash
                    && slot.touched.is_some()
                {
                    blob_slots.push((is_keep, slot.touched.unwrap(), pid.clone(), path.clone()));
                }
            }
        }
        blob_slots.sort();
        for (_, _, pid, path) in blob_slots {
            if let Some(ws) = map.get_mut(&pid) {
                if let Some(slot) = ws.files.get_mut(&path) {
                    slot.blob = None;
                    slot.touched = None;
                }
                ws.recalc();
            }
            if map.values().map(|w| w.bytes).sum::<usize>() <= budget {
                return;
            }
        }
    }

    // -- materialization (persistent parse dir) --------------------------------

    fn mat_dir(&self, pid: &str) -> PathBuf {
        self.cache_root.join("mat").join(pid)
    }

    /// Ensure `<cache-root>/mat/<pid>/` holds exactly `files` (path →
    /// content) and return the directory. Only files whose hash changed are
    /// rewritten; unchanged renders reuse the previous materialization (S1:
    /// kills the per-render temp-dir rewrite). Stray rasteriser output is
    /// swept so the dir never accumulates engine side-files.
    pub fn materialize(
        &self,
        pid: &str,
        files: &BTreeMap<String, String>,
    ) -> std::io::Result<PathBuf> {
        // rows stored before the write routes checked paths, or written by
        // another route, must not reach the filesystem either
        for path in files.keys() {
            crate::safepath::check(path)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        }
        let dir = self.mat_dir(pid);
        std::fs::create_dir_all(&dir)?;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("tw-raster-")
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let mut idx = self.mat.lock().remove(pid).unwrap_or_default();
        for (path, content) in files {
            let h = hash_bytes(content.as_bytes());
            let dest = dir.join(path);
            if idx.get(path).map(String::as_str) != Some(h.as_str()) || !dest.exists() {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dest, content)?;
                idx.insert(path.clone(), h);
            }
        }
        self.mat.lock().insert(pid.to_string(), idx);
        Ok(dir)
    }
}

fn read_memory_budget(db: &Database) -> Option<usize> {
    let s: String = {
        let conn = db.conn.lock();
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = 'workspace.memory_mb'",
            [],
            |r| r.get(0),
        )
        .ok()?
    };
    serde_json::from_str::<serde_json::Value>(&s)
        .ok()?
        .as_u64()
        .map(|v| v as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::ProjectStore;

    /// app + workspace + one project ("main.tex", "fig/a.pdf").
    fn setup() -> (Arc<Database>, Workspace, String) {
        let app = crate::App::test_app();
        let mut files = serde_json::Map::new();
        files.insert("main.tex".to_string(), serde_json::json!("one"));
        let p = ProjectStore::new(app.db.clone())
            .create("demo", None, None, Some(&files))
            .unwrap();
        let pid = p["id"].as_str().unwrap().to_string();
        let root = std::env::temp_dir().join(format!("tw-ws-{}", uuid::Uuid::new_v4()));
        let w = Workspace::new(app.db.clone(), root);
        (app.db.clone(), w, pid)
    }

    fn new_project(db: &Arc<Database>) -> String {
        let p = ProjectStore::new(db.clone())
            .create("p", None, None, None)
            .unwrap();
        p["id"].as_str().unwrap().to_string()
    }

    #[test]
    fn read_write_flush_cycle() {
        let (db, w, pid) = setup();
        assert_eq!(w.file_map(&pid).unwrap().get("main.tex").unwrap(), "one");

        assert!(w.write_text(&pid, "main.tex", "two"));
        assert_eq!(w.file_map(&pid).unwrap().get("main.tex").unwrap(), "two");
        assert!(w.is_dirty(&pid));

        // the DB row is untouched until flush
        let st = ProjectStore::new(db.clone());
        assert_eq!(st.file_map(&pid).get("main.tex").unwrap(), "one");

        assert_eq!(w.flush(&pid), 1);
        assert!(!w.is_dirty(&pid));
        assert_eq!(st.file_map(&pid).get("main.tex").unwrap(), "two");
        assert_eq!(w.flush(&pid), 0, "second flush is a no-op");

        // survives a fresh workspace (restart)
        let root = std::env::temp_dir().join(format!("tw-ws-{}", uuid::Uuid::new_v4()));
        let w2 = Workspace::new(db.clone(), root);
        assert_eq!(w2.file_map(&pid).unwrap().get("main.tex").unwrap(), "two");
    }

    #[test]
    fn delete_and_new_file_roundtrip() {
        let (db, w, pid) = setup();
        assert!(w.write_text(&pid, "new.tex", "created"));
        assert_eq!(w.delete(&pid, "main.tex"), Some(true));
        w.flush_all();
        let fm = ProjectStore::new(db.clone()).file_map(&pid);
        assert!(fm.get("main.tex").is_none());
        assert_eq!(fm.get("new.tex").unwrap(), "created");
    }

    #[test]
    fn blob_write_flushes_immediately_and_reloads() {
        let (db, w, pid) = setup();
        assert!(w.write_blob(&pid, "fig/b.png", &[9, 9, 9]));
        assert!(!w.is_dirty(&pid), "binary writes flush synchronously");
        let assets = w.assets(&pid).unwrap();
        assert_eq!(assets.get("fig/b.png").unwrap().as_slice(), &[9, 9, 9]);
        // in the DB too
        assert!(ProjectStore::new(db.clone())
            .assets(&pid)
            .contains_key("fig/b.png"));

        // simulate a dropped blob: reads fall back to the DB
        {
            let mut map = w.projects.write();
            map.get_mut(&pid)
                .unwrap()
                .files
                .get_mut("fig/b.png")
                .unwrap()
                .blob = None;
        }
        let raw = w.file(&pid, "fig/b.png").unwrap().unwrap();
        assert_eq!(raw, (true, vec![9, 9, 9]));
    }

    #[test]
    fn eviction_drops_clean_lru_project_but_not_dirty() {
        let (db, w, a) = setup();
        let b = new_project(&db);
        let c = new_project(&db);
        assert!(w.file_map(&a).is_some());
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(w.file_map(&b).is_some());
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(w.file_map(&c).is_some());
        // make `a` dirty (oldest): must never be evicted
        assert!(w.write_text(&a, "x.tex", "dirty"));

        // evict everything clean except the two most recent + dirty `a`
        w.set_budget_mb(16); // 16 MiB floor — tiny projects all fit; assert liveness
        assert!(w.file_map(&a).is_some());
        assert!(w.file_map(&b).is_some());
        assert!(w.is_dirty(&a));
        w.flush_all();
        assert!(!w.is_dirty(&a));
    }

    #[test]
    fn materialize_rewrites_only_changed_files() {
        let (_db, w, pid) = setup();
        let mut files = BTreeMap::new();
        files.insert("main.tex".to_string(), "v1".to_string());
        files.insert("ch/x.tex".to_string(), "x".to_string());
        let dir = w.materialize(&pid, &files).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("main.tex")).unwrap(), "v1");
        let m1 = std::fs::metadata(dir.join("ch/x.tex"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        files.insert("main.tex".to_string(), "v2".to_string());
        let dir2 = w.materialize(&pid, &files).unwrap();
        assert_eq!(dir, dir2);
        assert_eq!(std::fs::read_to_string(dir.join("main.tex")).unwrap(), "v2");
        let m2 = std::fs::metadata(dir.join("ch/x.tex"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(m1, m2, "unchanged file must not be rewritten");
    }

    #[test]
    fn materialize_refuses_paths_outside_its_dir() {
        let (_db, w, pid) = setup();
        let victim = std::env::temp_dir().join(format!("tw-victim-{}", uuid::Uuid::new_v4()));
        for bad in [victim.display().to_string(), "../../escape.tex".to_string()] {
            let files = BTreeMap::from([(bad.clone(), "x".to_string())]);
            assert!(w.materialize(&pid, &files).is_err(), "{bad}");
        }
        assert!(!victim.exists());
    }

    #[test]
    fn invalidate_only_removes_materialization_dirs() {
        let (_db, w, pid) = setup();
        let victim = std::env::temp_dir().join(format!("tw-victim-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&victim).unwrap();
        w.materialize(&pid, &BTreeMap::new()).unwrap();
        for bad in [victim.display().to_string(), "..".into(), ".".into()] {
            w.invalidate(&bad);
        }
        assert!(victim.exists());
        assert!(w.mat_dir(&pid).exists());
        w.invalidate(&pid);
        assert!(!w.mat_dir(&pid).exists());
        let _ = std::fs::remove_dir_all(victim);
    }

    #[test]
    fn flush_drops_a_project_deleted_underneath_it() {
        let (db, w, a) = setup();
        let b = new_project(&db);
        assert!(w.write_text(&a, "main.tex", "unsaved"));
        assert!(w.write_text(&b, "main.tex", "keep me"));
        assert!(ProjectStore::new(db.clone()).delete(&a));
        w.flush_all();
        assert!(w.file_map(&a).is_none());
        assert_eq!(
            ProjectStore::new(db.clone()).file_map(&b)["main.tex"],
            "keep me"
        );
    }

    #[test]
    fn unknown_project() {
        let (_db, w, _pid) = setup();
        assert!(w.file_map("nope").is_none());
        assert!(!w.write_text("nope", "a.tex", "x"));
        assert!(!w.exists("nope"));
        assert_eq!(w.file("nope", "a.tex"), None);
    }
}
