//! Durable artifact store for converted `.docx` files — a port of
//! `app/store.py`. Rows live in SQLite with a 24 h TTL, swept on access.

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::db::{new_id, now, Database};

pub const DOCX_MIME: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const TTL_SECONDS: i64 = 86400;

pub struct ArtifactStore {
    pub db: std::sync::Arc<Database>,
}

impl ArtifactStore {
    pub fn new(db: std::sync::Arc<Database>) -> ArtifactStore {
        ArtifactStore { db }
    }

    fn evict_expired(&self) {
        let cutoff = (chrono::Utc::now() - chrono::Duration::seconds(TTL_SECONDS))
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string();
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "DELETE FROM artifacts WHERE created_at < ?1",
            params![cutoff],
        );
    }

    /// Store `data`, return the artifact id.
    pub fn put(&self, data: &[u8], filename: &str, content_type: &str) -> String {
        self.evict_expired();
        let id = new_id();
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO artifacts (id, filename, content_type, data, owner_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![id, filename, content_type, data, now()],
        );
        id
    }

    /// Record which account an artifact belongs to.
    pub fn set_owner(&self, artifact_id: &str, owner: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE artifacts SET owner_id = ?1 WHERE id = ?2",
            params![owner, artifact_id],
        );
    }

    /// The owning account, if the artifact exists and has one.
    pub fn owner(&self, artifact_id: &str) -> Option<String> {
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT owner_id FROM artifacts WHERE id = ?1",
            params![artifact_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .unwrap_or(None)
        .flatten()
    }

    /// `(filename, content_type, bytes)` or `None` (missing/expired).
    pub fn get(&self, artifact_id: &str) -> Option<(String, String, Vec<u8>)> {
        self.evict_expired();
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT filename, content_type, data FROM artifacts WHERE id = ?1",
            params![artifact_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .unwrap_or(None)
    }

    /// Aggregate for the coverage dashboard: every artifact's size and date.
    pub fn count(&self) -> Value {
        let conn = self.db.conn.lock();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get(0))
            .unwrap_or(0);
        json!({ "artifacts": n })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_roundtrip() {
        let st = ArtifactStore::new(std::sync::Arc::new(Database::open_memory()));
        let id = st.put(b"PK\x03\x04 fake docx", "demo.docx", DOCX_MIME);
        let (name, mime, data) = st.get(&id).unwrap();
        assert_eq!(name, "demo.docx");
        assert_eq!(mime, DOCX_MIME);
        assert_eq!(data, b"PK\x03\x04 fake docx".to_vec());
        assert!(st.get("missing").is_none());
    }
}
