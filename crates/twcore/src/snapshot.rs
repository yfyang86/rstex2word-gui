//! Snapshot history — the edit trace (Sprints/S2). Every snapshot carries a
//! full manifest (`path → hash`) but file *content* only for hashes that
//! differ from its parent's manifest (copy-on-write), so 5-minute auto
//! checkpoints cost a row per changed file. Resolution walks the parent
//! chain. Kinds that mark user milestones (`save`, `compile`, `export`,
//! `manual`, `merge`, `restore`) are never pruned; `auto` and `switch-*`
//! checkpoints are capped at [`KEEP_CHECKPOINTS`] per project, oldest first.

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::db::{new_id, now, Database};
use crate::workspace::Workspace;

pub const KEEP_CHECKPOINTS: i64 = 150;
const MILESTONES: [&str; 6] = ["save", "compile", "export", "manual", "merge", "restore"];

pub struct SnapshotStore {
    pub db: Arc<Database>,
}

struct HeadRow {
    id: String,
    manifest: BTreeMap<String, String>,
}

impl SnapshotStore {
    pub fn new(db: Arc<Database>) -> SnapshotStore {
        SnapshotStore { db }
    }

    fn head_row(&self, conn: &Connection, pid: &str) -> Option<HeadRow> {
        let (id, manifest): (String, String) = conn
            .query_row(
                "SELECT id, manifest FROM snapshots WHERE project_id = ?1 \
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                params![pid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None)?;
        Some(HeadRow {
            id,
            manifest: parse_manifest(&manifest),
        })
    }

    /// Create a snapshot of the workspace's current state. Returns
    /// `(snapshot JSON, created?)` — an identical manifest is a no-op that
    /// returns the existing head (`created == false`).
    pub fn create(
        &self,
        ws: &Workspace,
        pid: &str,
        kind: &str,
        note: &str,
    ) -> Result<(Value, bool), String> {
        let hashes = ws
            .hashes(pid)
            .ok_or_else(|| "project not found".to_string())?;
        if hashes.is_empty() {
            return Err("project has no files".into());
        }
        let parent = {
            let conn = self.db.conn.lock();
            self.head_row(&conn, pid)
        };
        // dedup: checkpoints (auto / switch-*) with an unchanged manifest
        // return the head as-is; milestones (save / compile / …) are always
        // recorded — "compiled this state" is itself the event worth keeping
        let dedupable = matches!(kind, "auto" | "switch-file" | "switch-project");
        let manifest_same = parent.as_ref().map_or(false, |h| {
            h.manifest.len() == hashes.len()
                && h.manifest
                    .iter()
                    .all(|(p, hsh)| hashes.get(p).map(|(hsh2, _)| hsh2 == hsh).unwrap_or(false))
        });
        if manifest_same && !dedupable {
            // milestone on unchanged content: a full-CoW row (all contents
            // NULL against the parent) — cheap, and it keeps the event visible
        }
        if manifest_same && dedupable {
            let (_, _, created, pnote, _): (String, String, String, String, String) = {
                let conn = self.db.conn.lock();
                conn.query_row(
                    "SELECT id, kind, created_at, note, manifest FROM snapshots WHERE id = ?1",
                    params![parent.as_ref().unwrap().id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .unwrap_or(None)
                .ok_or("head vanished")?
            };
            return Ok((
                json!({ "id": parent.as_ref().unwrap().id, "kind": kind, "note": note, "created": false, "created_at": created, "deduped": true, "manifest_len": hashes.len() }),
                false,
            ));
        }
        let sid = new_id();
        let ts = now();
        let parents = parent
            .as_ref()
            .map(|h| vec![h.id.clone()])
            .unwrap_or_default();
        let mut manifest_obj = Map::new();
        for (path, (hash, _)) in &hashes {
            manifest_obj.insert(path.clone(), json!(hash));
        }
        let manifest = Value::Object(manifest_obj).to_string();
        {
            let conn = self.db.conn.lock();
            conn.execute(
                "INSERT INTO snapshots (id, project_id, kind, parents, note, manifest, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![sid, pid, kind, serde_json::to_string(&parents).unwrap(), note, manifest, ts],
            )
            .map_err(|e| e.to_string())?;
            // copy-on-write payload: only files whose hash differs from parent
            for (path, (hash, is_binary)) in &hashes {
                let unchanged = parent
                    .as_ref()
                    .and_then(|h| h.manifest.get(path))
                    .map(|h| h == hash)
                    .unwrap_or(false);
                if unchanged {
                    conn.execute(
                        "INSERT INTO snapshot_files (snapshot_id, path, hash, content, data, is_binary) \
                         VALUES (?1, ?2, ?3, NULL, NULL, ?4)",
                        params![sid, path, hash, *is_binary as i64],
                    )
                    .map_err(|e| e.to_string())?;
                    continue;
                }
                let Some((file_binary, bytes)) = ws.file(pid, path).unwrap_or(None) else {
                    // vanished between capture and read: manifest keeps the hash
                    continue;
                };
                if file_binary {
                    conn.execute(
                        "INSERT INTO snapshot_files (snapshot_id, path, hash, content, data, is_binary) \
                         VALUES (?1, ?2, ?3, NULL, ?4, 1)",
                        params![sid, path, hash, bytes],
                    )
                    .map_err(|e| e.to_string())?;
                } else {
                    let text = String::from_utf8(bytes).map_err(|_| "file is not UTF-8")?;
                    conn.execute(
                        "INSERT INTO snapshot_files (snapshot_id, path, hash, content, data, is_binary) \
                         VALUES (?1, ?2, ?3, ?4, NULL, 0)",
                        params![sid, path, hash, text],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        self.prune(pid);
        Ok((
            json!({ "id": sid, "kind": kind, "note": note, "created": true, "created_at": ts, "parents": parents, "manifest_len": hashes.len() }),
            true,
        ))
    }

    /// Newest-first list with per-snapshot change counts (manifest vs its
    /// first parent).
    pub fn list(&self, pid: &str, limit: i64) -> Vec<Value> {
        let conn = self.db.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, parents, note, manifest, created_at FROM snapshots \
                 WHERE project_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
            )
            .unwrap();
        let rows: Vec<(String, String, String, String, String, String)> = stmt
            .query_map(params![pid, limit], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        let mut out = Vec::new();
        let mut prev: Option<BTreeMap<String, String>> = None;
        for (id, kind, parents, note, manifest, created_at) in rows {
            let cur = parse_manifest(&manifest);
            // `prev` is the NEXT-NEWER snapshot (list is newest-first), i.e.
            // this row's child; for changed counts we want vs its parent —
            // compute child-vs-this below by walking backwards afterwards.
            let _ = prev;
            out.push(json!({
                "id": id,
                "kind": kind,
                "parents": serde_json::from_str::<Value>(&parents).unwrap_or(json!([])),
                "note": note,
                "manifest_len": cur.len(),
                "created_at": created_at,
            }));
            prev = Some(cur);
        }
        // second pass: changed counts need parent manifests — fetch per row
        for item in out.iter_mut() {
            let sid = item["id"].as_str().unwrap();
            let parent_id: Option<String> = {
                let parents = item["parents"].as_array().cloned().unwrap_or_default();
                parents.first().and_then(|p| p.as_str().map(str::to_string))
            };
            let changed = match parent_id {
                Some(pid2) => {
                    let pm: Option<String> = conn
                        .query_row(
                            "SELECT manifest FROM snapshots WHERE id = ?1",
                            params![pid2],
                            |r| r.get(0),
                        )
                        .optional()
                        .unwrap_or(None);
                    let own: String = conn
                        .query_row(
                            "SELECT manifest FROM snapshots WHERE id = ?1",
                            params![sid],
                            |r| r.get(0),
                        )
                        .unwrap_or_default();
                    let own = parse_manifest(&own);
                    match pm {
                        Some(p) => diff_count(&parse_manifest(&p), &own),
                        None => own.len() as i64,
                    }
                }
                None => {
                    let own: String = conn
                        .query_row(
                            "SELECT manifest FROM snapshots WHERE id = ?1",
                            params![sid],
                            |r| r.get(0),
                        )
                        .unwrap_or_default();
                    parse_manifest(&own).len() as i64
                }
            };
            item.as_object_mut()
                .unwrap()
                .insert("changed".into(), json!(changed));
        }
        out
    }

    /// One snapshot's metadata + manifest.
    pub fn get(&self, sid: &str) -> Option<Value> {
        let conn = self.db.conn.lock();
        let (id, pid, kind, parents, note, manifest, created_at): (
            String,
            String,
            String,
            String,
            String,
            String,
            String,
        ) = conn
            .query_row(
                "SELECT id, project_id, kind, parents, note, manifest, created_at \
                 FROM snapshots WHERE id = ?1",
                params![sid],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .unwrap_or(None)?;
        Some(json!({
            "id": id, "project_id": pid, "kind": kind,
            "parents": serde_json::from_str::<Value>(&parents).unwrap_or(json!([])),
            "note": note,
            "manifest": serde_json::from_str::<Value>(&manifest).unwrap_or(json!({})),
            "created_at": created_at,
        }))
    }

    /// Resolve a file's content at a snapshot by walking the parent chain
    /// until a row carries it (copy-on-write read).
    pub fn resolve_file(&self, sid: &str, path: &str) -> Option<(bool, Vec<u8>)> {
        let conn = self.db.conn.lock();
        let mut current = sid.to_string();
        for _ in 0..64 {
            // content is TEXT, data is BLOB — typing content as Vec<u8> would
            // make rusqlite reject the row (silently, via optional())
            let row: Option<(Option<String>, Option<Vec<u8>>, i64, String)> = conn
                .query_row(
                    "SELECT content, data, is_binary, parents FROM snapshot_files f \
                     JOIN snapshots s ON s.id = f.snapshot_id WHERE f.snapshot_id = ?1 AND f.path = ?2",
                    params![current, path],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .unwrap_or(None);
            let (content, data, is_bin, parents) = match row {
                // no row: the manifest is complete per snapshot — the file
                // simply does not exist at this point in history
                None => return None,
                Some(v) => v,
            };
            if is_bin != 0 {
                if let Some(blob) = data {
                    return Some((true, blob));
                }
            } else if let Some(text) = content {
                return Some((false, text.into_bytes()));
            }
            // copy-on-write hole: the content lives in an ancestor
            let next: Option<String> = serde_json::from_str::<Value>(&parents)
                .ok()
                .and_then(|p| p.as_array().cloned())
                .and_then(|a| a.first().cloned())
                .and_then(|v| v.as_str().map(str::to_string));
            current = next?;
        }
        None
    }

    /// The full tree at a snapshot: path → (is_binary, bytes).
    pub fn resolve_tree(&self, sid: &str) -> Option<BTreeMap<String, (bool, Vec<u8>)>> {
        let meta = self.get(sid)?;
        let manifest = meta["manifest"].as_object()?;
        let mut out = BTreeMap::new();
        for path in manifest.keys() {
            // absent from the manifest but present in an ancestor is impossible
            // (manifests are complete), so a None here means a binary hole
            if let Some(v) = self.resolve_file(sid, path) {
                out.insert(path.clone(), v);
            }
        }
        Some(out)
    }

    /// Restore a snapshot into the working set (replaces the project's files)
    /// and flush. Returns the new `restore` snapshot.
    pub fn restore(&self, ws: &Workspace, sid: &str) -> Result<Value, String> {
        let meta = self.get(sid).ok_or("snapshot not found")?;
        let pid = meta["project_id"]
            .as_str()
            .ok_or("corrupt snapshot")?
            .to_string();
        let tree = self.resolve_tree(sid).ok_or("snapshot not readable")?;
        // figure the current tree to know what to delete
        let current: Vec<String> = ws
            .hashes(&pid)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for path in current {
            if !tree.contains_key(&path) {
                ws.delete(&pid, &path);
            }
        }
        for (path, (is_binary, bytes)) in &tree {
            if *is_binary {
                ws.write_blob(&pid, path, bytes);
            } else {
                let text = std::str::from_utf8(bytes).map_err(|_| "file is not UTF-8")?;
                ws.write_text(&pid, path, text);
            }
        }
        ws.flush(&pid);
        self.create(ws, &pid, "restore", sid).map(|(v, _)| v)
    }

    /// Delete auto/switch checkpoints beyond [`KEEP_CHECKPOINTS`]; milestones
    /// are never pruned.
    fn prune(&self, pid: &str) {
        let conn = self.db.conn.lock();
        let milestones: Vec<String> = MILESTONES.iter().map(|s| s.to_string()).collect();
        let mut stmt = conn
            .prepare(
                "SELECT id, kind FROM snapshots WHERE project_id = ?1 \
                 AND kind NOT IN (SELECT value FROM json_each(?2)) \
                 ORDER BY created_at DESC, rowid DESC",
            )
            .unwrap();
        let rows: Vec<(String, String)> = stmt
            .query_map(
                params![pid, serde_json::to_string(&milestones).unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        if rows.len() as i64 <= KEEP_CHECKPOINTS {
            return;
        }
        for (id, _) in rows.into_iter().skip(KEEP_CHECKPOINTS as usize) {
            let _ = conn.execute(
                "DELETE FROM snapshot_files WHERE snapshot_id = ?1",
                params![id],
            );
            let _ = conn.execute("DELETE FROM snapshots WHERE id = ?1", params![id]);
        }
    }

    /// Most recent snapshot whose manifest holds `path` at `hash` — the
    /// three-way merge base for a stale `base_hash` (see merge.rs).
    pub fn find_base(&self, pid: &str, path: &str, hash: &str) -> Option<(bool, Vec<u8>)> {
        let conn = self.db.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id FROM snapshots WHERE project_id = ?1 \
                 ORDER BY created_at DESC, rowid DESC LIMIT 64",
            )
            .ok()?;
        let ids: Vec<String> = stmt
            .query_map(params![pid], |r| r.get(0))
            .ok()?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        for sid in ids {
            let h: Option<String> = conn
                .query_row(
                    "SELECT hash FROM snapshot_files WHERE snapshot_id = ?1 AND path = ?2",
                    params![sid, path],
                    |r| r.get(0),
                )
                .optional()
                .unwrap_or(None);
            if h.as_deref() == Some(hash) {
                drop(conn);
                return self.resolve_file(&sid, path);
            }
        }
        None
    }
}

fn parse_manifest(s: &str) -> BTreeMap<String, String> {
    serde_json::from_str::<Value>(s)
        .ok()
        .and_then(|v| {
            v.as_object().map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn diff_count(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> i64 {
    let mut n = 0i64;
    for (k, v) in b {
        if a.get(k) != Some(v) {
            n += 1;
        }
    }
    for k in a.keys() {
        if !b.contains_key(k) {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::App;

    fn setup() -> (Arc<App>, Workspace, SnapshotStore, String) {
        let app = App::test_app();
        let files = serde_json::Map::new();
        let p = crate::projects::ProjectStore::new(app.db.clone())
            .create("demo", None, None, Some(&files))
            .unwrap();
        let pid = p["id"].as_str().unwrap().to_string();
        let root = std::env::temp_dir().join(format!("tw-snap-{}", uuid::Uuid::new_v4()));
        let ws = Workspace::new(app.db.clone(), root);
        let st = SnapshotStore::new(app.db.clone());
        ws.write_text(&pid, "main.tex", "v1 line1\nv1 line2\n");
        ws.write_blob(&pid, "logo.png", &[1, 2, 3]);
        (app, ws, st, pid)
    }

    #[test]
    fn cow_chain_dedup_and_resolve() {
        let (_app, ws, st, pid) = setup();
        let (s1, created1) = st.create(&ws, &pid, "save", "").unwrap();
        assert!(created1);
        // no change → dedup
        let (s2, created2) = st.create(&ws, &pid, "auto", "").unwrap();
        assert!(!created2 && s1["id"] == s2["id"]);

        // change one text file + add another
        ws.write_text(&pid, "main.tex", "v2 line1\nv1 line2\n");
        ws.write_text(&pid, "ch/intro.tex", "intro v1");
        let (s3, _) = st.create(&ws, &pid, "save", "").unwrap();
        assert!(s3["created"].as_bool().unwrap_or(false));

        // CoW: s3 stores content only for the changed/new files
        let stored: i64 = {
            let conn = _app.db.conn.lock();
            conn.query_row(
                "SELECT COUNT(*) FROM snapshot_files WHERE snapshot_id = ?1 AND content IS NOT NULL",
                params![s3["id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(stored, 2, "changed main.tex + new intro only");

        // resolution at each point
        let (bin, bytes) = st
            .resolve_file(s1["id"].as_str().unwrap(), "main.tex")
            .unwrap();
        assert!(!bin && String::from_utf8(bytes).unwrap().starts_with("v1 line1"));
        let v3 = st
            .resolve_file(s3["id"].as_str().unwrap(), "main.tex")
            .unwrap();
        assert!(String::from_utf8(v3.1).unwrap().starts_with("v2 line1"));
        // binary via CoW (stored in s1, linked from s3)
        let blob = st
            .resolve_file(s3["id"].as_str().unwrap(), "logo.png")
            .unwrap();
        assert_eq!(blob, (true, vec![1, 2, 3]));
        // a file absent at s1
        assert!(st
            .resolve_file(s1["id"].as_str().unwrap(), "ch/intro.tex")
            .is_none());
    }

    #[test]
    fn restore_replaces_tree() {
        let (_app, ws, st, pid) = setup();
        let (s1, _) = st.create(&ws, &pid, "save", "").unwrap();
        ws.write_text(&pid, "main.tex", "totally different");
        ws.write_text(&pid, "extra.tex", "extra");
        let r = st.restore(&ws, s1["id"].as_str().unwrap()).unwrap();
        assert_eq!(r["kind"], "restore");
        let fm = ws.file_map(&pid).unwrap();
        assert_eq!(fm.get("main.tex").unwrap(), "v1 line1\nv1 line2\n");
        assert!(
            fm.get("extra.tex").is_none(),
            "restore deletes files absent in the snapshot"
        );
        // and in the DB (restore flushes)
        let st2 = crate::projects::ProjectStore::new(_app.db.clone());
        assert_eq!(
            st2.file_map(&pid).get("main.tex").unwrap(),
            "v1 line1\nv1 line2\n"
        );
    }

    #[test]
    fn prune_keeps_milestones_and_caps_checkpoints() {
        let (_app, ws, st, pid) = setup();
        let (milestone, _) = st.create(&ws, &pid, "save", "keep me").unwrap();
        for i in 0..(KEEP_CHECKPOINTS + 20) {
            ws.write_text(&pid, "tick.tex", &format!("t{i}"));
            st.create(&ws, &pid, "auto", "").unwrap();
        }
        let conn = _app.db.conn.lock();
        let autos: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE project_id = ?1 AND kind = 'auto'",
                params![pid],
                |r| r.get(0),
            )
            .unwrap();
        let saved: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE project_id = ?1 AND kind = 'save'",
                params![pid],
                |r| r.get(0),
            )
            .unwrap();
        let milestone_alive: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE id = ?1",
                params![milestone["id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(autos, KEEP_CHECKPOINTS);
        assert_eq!(saved, 1);
        assert_eq!(milestone_alive, 1);
    }

    #[test]
    fn find_base_from_history() {
        let (_app, ws, st, pid) = setup();
        ws.write_text(&pid, "main.tex", "base content\nsecond\n");
        let (s1, _) = st.create(&ws, &pid, "save", "").unwrap();
        let hash = {
            let conn = _app.db.conn.lock();
            conn.query_row(
                "SELECT hash FROM snapshot_files WHERE snapshot_id = ?1 AND path = 'main.tex'",
                params![s1["id"].as_str().unwrap()],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        ws.write_text(&pid, "main.tex", "diverged");
        st.create(&ws, &pid, "save", "").unwrap();
        let base = st.find_base(&pid, "main.tex", &hash).unwrap();
        assert!(String::from_utf8(base.1)
            .unwrap()
            .starts_with("base content"));
    }
}
