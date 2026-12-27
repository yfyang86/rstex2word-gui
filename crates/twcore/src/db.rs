//! SQLite bootstrap — same schema as the upstream app (`app/db.py`).
//! Desktop phase 1 stores plaintext; the vault (P15) adds the same
//! envelope-encryption format on top without schema changes.

use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;

pub struct Database {
    pub conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(path: &Path) -> rusqlite::Result<Database> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "OFF")?;
        // WAL + NORMAL: commits don't fsync (the OS flushes the WAL); the
        // write-behind working set (workspace.rs) makes durability an
        // explicit, trigger-time decision anyway.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Database {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_memory() -> Database {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        Database {
            conn: Arc::new(Mutex::new(conn)),
        }
    }
}

/// `CREATE TABLE IF NOT EXISTS` for every table the app uses. Column names and
/// types match `app/db.py` `_SCHEMA` (plus its idempotent migrations applied).
pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'tex',
    main_path TEXT NOT NULL DEFAULT 'main.tex',
    settings TEXT NOT NULL DEFAULT '{}',
    memory TEXT NOT NULL DEFAULT '',
    owner_id TEXT,
    favourite INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS files (
    project_id TEXT NOT NULL,
    path TEXT NOT NULL,
    content TEXT NOT NULL DEFAULT '',
    data BLOB,
    is_binary INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, path),
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS skills (
    name TEXT PRIMARY KEY,
    title TEXT,
    description TEXT,
    prompt TEXT,
    is_code INTEGER DEFAULT 0,
    mode TEXT,
    created_at TEXT,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    title TEXT DEFAULT 'New chat',
    summary TEXT DEFAULT '',
    summary_upto INTEGER DEFAULT 0,
    summary_anchor TEXT,
    head_id TEXT,
    settings TEXT,
    pinned INTEGER DEFAULT 0,
    forked_from TEXT,
    created_at TEXT,
    updated_at TEXT,
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT,
    role TEXT,
    content TEXT,
    skill TEXT,
    meta TEXT,
    parent_id TEXT,
    created_at TEXT,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS messages_by_parent ON messages(conversation_id, parent_id);
CREATE TABLE IF NOT EXISTS data_keys (
    scope TEXT PRIMARY KEY,
    wrapped TEXT NOT NULL,
    created_at TEXT DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS providers (
    name TEXT PRIMARY KEY,
    type TEXT,
    api_base TEXT,
    models TEXT,
    default_model TEXT,
    api_key_enc TEXT,
    key_hint TEXT DEFAULT '',
    api_key_env TEXT,
    tools INTEGER,
    enabled INTEGER DEFAULT 1,
    created_at TEXT,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS prompts (
    id TEXT PRIMARY KEY,
    title TEXT,
    body TEXT,
    description TEXT,
    created_at TEXT,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    data BLOB NOT NULL,
    owner_id TEXT,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    project_id TEXT,
    status TEXT DEFAULT 'queued',
    filename TEXT DEFAULT '',
    artifact_id TEXT,
    report TEXT,
    error TEXT,
    owner_id TEXT,
    created_at TEXT,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS kg_graphs (
    project_id TEXT,
    scope TEXT,
    data TEXT,
    updated_at TEXT,
    PRIMARY KEY (project_id, scope),
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS users (
    username TEXT PRIMARY KEY,
    pass_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user',
    disabled INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS snapshots (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- save|compile|export|switch-file|switch-project|auto|manual|merge|restore
    parents TEXT NOT NULL DEFAULT '[]',
    note TEXT NOT NULL DEFAULT '',
    -- {path: content-hash} at snapshot time (full manifest every snapshot)
    manifest TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS snapshots_by_project
    ON snapshots(project_id, created_at DESC);
CREATE TABLE IF NOT EXISTS snapshot_files (
    snapshot_id TEXT NOT NULL,
    path TEXT NOT NULL,
    hash TEXT NOT NULL,
    -- copy-on-write: NULL when the hash matches the parent's manifest
    content TEXT,
    data BLOB,
    is_binary INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (snapshot_id, path)
);
"#;

/// UTC timestamp in the Python `isoformat(timespec="seconds")` shape.
pub fn now() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// Fresh uuid4 hex, like `uuid.uuid4().hex`.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
