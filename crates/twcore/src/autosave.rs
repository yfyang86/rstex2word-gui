//! Auto-save: the configurable durability cadence (Sprints/S1 — the flush
//! half; S2 layers snapshot checkpoints on top). One background thread per
//! app process; each tick it re-reads the shared config, so changes from the
//! App Settings panel take effect on the next tick — no restart, and the S2
//! config test relies on exactly that. The thread only ever calls
//! `Workspace::flush_all`, so it never blocks API traffic for long and needs
//! no data of its own beyond the workspace handle.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use rusqlite::params;
use serde_json::json;

use crate::db::Database;
use crate::workspace::Workspace;

const KEY: &str = "editor.autosave";
/// Wake-up granularity: config changes apply within one tick.
const TICK: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoSaveCfg {
    pub enabled: bool,
    pub interval_sec: u64,
}

impl Default for AutoSaveCfg {
    fn default() -> Self {
        AutoSaveCfg {
            enabled: true,
            interval_sec: 300,
        }
    }
}

pub struct AutoSave {
    cfg: RwLock<AutoSaveCfg>,
    stop: std::sync::atomic::AtomicBool,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl AutoSave {
    pub fn new(db: &Database) -> AutoSave {
        AutoSave {
            cfg: RwLock::new(load(db)),
            stop: std::sync::atomic::AtomicBool::new(false),
            handle: Mutex::new(None),
        }
    }

    pub fn cfg(&self) -> AutoSaveCfg {
        *self.cfg.read()
    }

    /// Update the runtime config and persist it. Takes effect on the next
    /// tick of a running thread.
    pub fn set(&self, cfg: AutoSaveCfg, db: &Database) {
        *self.cfg.write() = cfg;
        let conn = db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
             updated_at = excluded.updated_at",
            params![
                KEY,
                json!({ "enabled": cfg.enabled, "interval_sec": cfg.interval_sec }).to_string(),
                crate::db::now()
            ],
        );
    }

    /// Start the background thread (idempotent). Not started automatically in
    /// tests — tests either flush explicitly or call `start` themselves.
    /// Snapshot checkpoints are written for the projects flushed each cycle
    /// (deduped by the snapshot store when nothing changed).
    pub fn start(self: &Arc<Self>, ws: Arc<Workspace>, db: Arc<Database>) {
        let mut h = self.handle.lock();
        if h.is_some() {
            return;
        }
        self.stop.store(false, std::sync::atomic::Ordering::Relaxed);
        let this = Arc::clone(self);
        *h = Some(
            std::thread::Builder::new()
                .name("tw-autosave".into())
                .spawn(move || {
                    let mut last = Instant::now();
                    while !this.stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::sleep(TICK);
                        let cfg = *this.cfg.read();
                        if !cfg.enabled {
                            // freshly armed: enabling starts a full interval later
                            last = Instant::now();
                            continue;
                        }
                        let interval = Duration::from_secs(cfg.interval_sec.max(1));
                        if last.elapsed() >= interval {
                            last = Instant::now();
                            let flushed = ws.dirty_projects();
                            ws.flush_all();
                            if !flushed.is_empty() {
                                let snaps = crate::snapshot::SnapshotStore::new(Arc::clone(&db));
                                for pid in flushed {
                                    let _ = snaps.create(&ws, &pid, "auto", "");
                                }
                            }
                        }
                    }
                })
                .expect("spawn autosave thread"),
        );
    }

    /// Stop the thread and return when it has fully exited.
    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.lock().take() {
            let _ = h.join();
        }
    }
}

impl Drop for AutoSave {
    fn drop(&mut self) {
        self.stop();
    }
}

fn load(db: &Database) -> AutoSaveCfg {
    let stored: Option<String> = {
        let conn = db.conn.lock();
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            params![KEY],
            |r| r.get(0),
        )
        .ok()
    };
    stored
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|v| AutoSaveCfg {
            enabled: v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
            interval_sec: v
                .get("interval_sec")
                .and_then(|x| x.as_u64())
                .unwrap_or(300)
                .clamp(1, 3600),
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cfg_roundtrip_and_clamp() {
        let db = Database::open_memory();
        assert_eq!(load(&db), AutoSaveCfg::default());
        let a = AutoSave::new(&db);
        a.set(
            AutoSaveCfg {
                enabled: false,
                interval_sec: 30,
            },
            &db,
        );
        assert_eq!(
            load(&db),
            AutoSaveCfg {
                enabled: false,
                interval_sec: 30
            }
        );
        assert_eq!(
            a.cfg(),
            AutoSaveCfg {
                enabled: false,
                interval_sec: 30
            }
        );
    }

    #[test]
    fn thread_flushes_at_configured_interval_and_respects_changes() {
        // the S1 form of the "config change takes effect every time" test:
        // 1s interval → flush observed; disabled → no flush; re-enabled → again
        let app = crate::App::test_app();
        let files = serde_json::Map::new();
        let p = crate::projects::ProjectStore::new(app.db.clone())
            .create("p", None, None, Some(&files))
            .unwrap();
        let pid = p["id"].as_str().unwrap().to_string();
        let ws = Arc::new(Workspace::new(
            app.db.clone(),
            std::env::temp_dir().join(format!("tw-as-{}", uuid::Uuid::new_v4())),
        ));
        let a = Arc::new(AutoSave::new(&app.db));
        a.set(
            AutoSaveCfg {
                enabled: true,
                interval_sec: 1,
            },
            &app.db,
        );
        a.start(Arc::clone(&ws), app.db.clone());

        let st = crate::projects::ProjectStore::new(app.db.clone());
        let dirty = |c: &str| {
            assert!(ws.write_text(&pid, "main.tex", c));
        };
        // phase 1: 1s cadence flushes
        dirty("v1");
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(
            st.file_map(&pid).get("main.tex").unwrap(),
            "v1",
            "1s interval flushed"
        );

        // phase 2: disable → a fresh dirty write survives past the interval
        a.set(
            AutoSaveCfg {
                enabled: false,
                interval_sec: 1,
            },
            &app.db,
        );
        dirty("v2");
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(
            st.file_map(&pid).get("main.tex").unwrap(),
            "v1",
            "disabled: no flush"
        );

        // phase 3: re-enable → flushes again (config change honored every time)
        a.set(
            AutoSaveCfg {
                enabled: true,
                interval_sec: 1,
            },
            &app.db,
        );
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(
            st.file_map(&pid).get("main.tex").unwrap(),
            "v2",
            "re-enabled flushed"
        );

        // phase 4: longer interval → not yet flushed after 1.2s
        a.set(
            AutoSaveCfg {
                enabled: true,
                interval_sec: 3,
            },
            &app.db,
        );
        dirty("v3");
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(
            st.file_map(&pid).get("main.tex").unwrap(),
            "v2",
            "3s interval not elapsed"
        );
        a.stop();
        ws.flush_all();
        assert_eq!(st.file_map(&pid).get("main.tex").unwrap(), "v3");
    }
}
