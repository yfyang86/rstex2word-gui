//! twcore — the Tex Word Studio backend as a plain library.
//!
//! Everything the SPA talks to lives behind [`dispatch`], a transport-agnostic
//! router with the same (method, path, body) surface as the original FastAPI
//! app. The Tauri shell and the `twserver` HTTP harness both call it, which
//! keeps the UI byte-compatible across desktop and test-harness boots.

pub mod accounts;
pub mod agent;
pub mod autosave;
pub mod bibfetch;
pub mod bibtex;
pub mod chat;
pub mod config;
pub mod db;
pub mod diffutil;
pub mod figures;
pub mod git;
pub mod ingest;
pub mod jobs;
pub mod kg;
pub mod livepreview;
pub mod llmcore;
pub mod merge;
pub mod net;
pub mod pagerender;
pub mod pathenv;
pub mod preview;
pub mod projects;
pub mod router;
pub mod safepath;
pub mod service;
pub mod snapshot;
pub mod sourcemap;
pub mod store;
pub mod vault;
pub mod wordtemplates;
pub mod workspace;

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::Value;

pub use db::Database;
pub use router::{dispatch, dispatch_with, ApiError, Out};

/// Shared application state: one per running app.
pub struct App {
    /// SQLite database file (projects, files, artifacts, jobs, chats, …).
    pub db_path: PathBuf,
    /// The SPA's static directory (for bundle probes like the TikZ editor).
    pub static_dir: PathBuf,
    /// The open database (tables created on open).
    pub db: Arc<Database>,
    /// Background work (conversions, KG builds).
    pub queue: Arc<jobs::JobQueue>,
    /// True inside the Tauri webview (asset URLs use the twasset:// protocol).
    desktop: std::sync::atomic::AtomicBool,
    pub config: RwLock<config::Config>,
    /// The in-memory working set — hot reads/writes live here; SQLite is the
    /// cold store (Sprints/S1).
    pub workspace: std::sync::Arc<workspace::Workspace>,
    /// The auto-save cadence (configurable from App Settings).
    pub autosave: std::sync::Arc<autosave::AutoSave>,
    /// Login sessions (Sprints/S4): the process session + issued tokens.
    pub sessions: RwLock<accounts::Sessions>,
}

impl App {
    pub fn is_desktop(&self) -> bool {
        self.desktop.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Mark this state as running inside the desktop shell.
    pub fn set_desktop(&self, on: bool) {
        self.desktop.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn new(db_path: PathBuf, static_dir: PathBuf, config: config::Config) -> Arc<Self> {
        let db = Arc::new(Database::open(&db_path).expect("open database"));
        let cache_root = db_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("workspace-cache");
        let _ = std::fs::create_dir_all(&cache_root);
        // provider-key master key lives beside the database (not the shared
        // temp dir), migrating the old temp-dir key if this is an upgrade
        llmcore::set_key_path(
            &cache_root
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("secret.key"),
        );
        let workspace = Arc::new(workspace::Workspace::new(db.clone(), cache_root));
        let autosave = Arc::new(autosave::AutoSave::new(&db));
        Arc::new(App {
            db_path,
            static_dir,
            db,
            queue: Arc::new(jobs::JobQueue::new(2)),
            desktop: std::sync::atomic::AtomicBool::new(false),
            config: RwLock::new(config),
            workspace,
            autosave,
            sessions: RwLock::new(accounts::Sessions::default()),
        })
    }

    /// A state for tests: temp DB, auth disabled (the pre-S4 suites predate
    /// accounts; auth flows get their own tests).
    pub fn test_app() -> Arc<App> {
        let dir = std::env::temp_dir().join(format!("twcore-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = config::Config::default();
        config.auth = config::AuthCfg::disabled();
        App::new(dir.join("test.db"), dir, config)
    }
}

/// Result envelope used by the Tauri command layer: the SPA's `api()` gets
/// `{ok, data}` or `{ok:false, status, detail}` — mirroring HTTP semantics
/// without an actual transport. Raw responses (file serving) come back as
/// `{data_b64, mime, filename}` which `bridge.js` knows how to save.
#[derive(serde::Serialize)]
pub struct IpcResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// a message, or a structured body (a duplicate entry's matches)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl IpcResult {
    pub fn err(e: &ApiError) -> Self {
        IpcResult {
            ok: false,
            data: None,
            status: Some(e.status),
            detail: Some(Value::String(e.detail.clone())),
        }
    }
}

/// Convenience wrapper for the Tauri command.
pub fn ipc_call(app: &App, method: &str, path: &str, body: Value) -> IpcResult {
    ipc_result(dispatch(app, method, path, body))
}

fn ipc_result(result: Result<Out, ApiError>) -> IpcResult {
    match result {
        // an error reply with a JSON body fails here as it does over HTTP
        Ok(Out::Json(v, status)) if status >= 400 => IpcResult {
            ok: false,
            data: None,
            status: Some(status),
            detail: v.get("detail").cloned(),
        },
        Ok(out) => {
            let data = match out {
                Out::Json(v, _) => v,
                Out::Raw {
                    body,
                    mime,
                    filename,
                    ..
                } => {
                    use base64::Engine;
                    serde_json::json!({
                        "data_b64": base64::engine::general_purpose::STANDARD.encode(body),
                        "mime": mime,
                        "filename": filename,
                    })
                }
            };
            IpcResult {
                ok: true,
                data: Some(data),
                status: None,
                detail: None,
            }
        }
        Err(e) => IpcResult::err(&e),
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;

    #[test]
    fn an_error_status_is_not_a_success() {
        let body = serde_json::json!({ "detail": { "message": "duplicate entry" } });
        let r = ipc_result(Ok(Out::Json(body, 409)));
        assert!(!r.ok);
        assert_eq!(r.status, Some(409));
        assert_eq!(r.detail.unwrap()["message"], "duplicate entry");
        assert!(ipc_result(Ok(Out::Json(Value::Null, 204))).ok);
    }
}
