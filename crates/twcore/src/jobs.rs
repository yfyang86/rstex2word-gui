//! Async conversion jobs — a port of `app/jobs.py`. State lives in the
//! `jobs` table (durable across restarts; an interrupted `running` row stays
//! `running`, like upstream); work runs on a small thread pool.

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::db::{new_id, now, Database};

pub const JOB_STATUSES: [&str; 5] = ["queued", "running", "done", "error", "cancelled"];

pub struct JobStore {
    pub db: std::sync::Arc<Database>,
}

impl JobStore {
    pub fn new(db: std::sync::Arc<Database>) -> JobStore {
        JobStore { db }
    }

    pub fn create(&self, kind: &str, project_id: Option<&str>, filename: &str) -> Value {
        let id = new_id();
        let ts = now();
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO jobs (id, kind, project_id, status, filename, artifact_id, report, error, owner_id, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'queued', ?4, NULL, NULL, NULL, NULL, ?5, ?5)",
            params![id, kind, project_id, filename, ts],
        );
        drop(conn);
        self.get(&id).unwrap()
    }

    /// Record which account started a job.
    pub fn set_owner(&self, job_id: &str, owner: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE jobs SET owner_id = ?1 WHERE id = ?2",
            params![owner, job_id],
        );
    }

    /// `(project_id, owner_id)` of a job, for access checks.
    pub fn scope(&self, job_id: &str) -> Option<(Option<String>, Option<String>)> {
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT project_id, owner_id FROM jobs WHERE id = ?1",
            params![job_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None)
    }

    /// The job dict the SPA polls (`Job.public()`).
    pub fn get(&self, job_id: &str) -> Option<Value> {
        let conn = self.db.conn.lock();
        let row = conn
            .query_row(
                "SELECT id, kind, project_id, status, filename, artifact_id, report, error, created_at, updated_at \
                 FROM jobs WHERE id = ?1",
                params![job_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, String>(9)?,
                    ))
                },
            )
            .optional()
            .unwrap_or(None)?;
        let (
            id,
            kind,
            project_id,
            status,
            filename,
            artifact_id,
            report,
            error,
            created_at,
            updated_at,
        ) = row;
        let mut out = json!({
            "id": id,
            "kind": kind,
            "project_id": project_id,
            "status": status,
            "filename": filename.unwrap_or_default(),
            "created_at": created_at,
            "updated_at": updated_at,
        });
        let obj = out.as_object_mut().unwrap();
        if status == "done" {
            let art = artifact_id.clone().unwrap_or_default();
            obj.insert("artifact_id".into(), json!(artifact_id));
            obj.insert(
                "download_url".into(),
                json!(format!("/api/artifacts/{art}")),
            );
            if let Some(rep) = report {
                obj.insert(
                    "report".into(),
                    serde_json::from_str(&rep).unwrap_or(Value::Null),
                );
            }
        } else if status == "error" {
            obj.insert("error".into(), json!(error.unwrap_or_default()));
        }
        Some(out)
    }

    fn set_status(&self, job_id: &str, status: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE jobs SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status, now(), job_id],
        );
    }

    pub fn set_running(&self, job_id: &str) {
        self.set_status(job_id, "running");
    }

    pub fn set_done(&self, job_id: &str, artifact_id: &str, report: &Value) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE jobs SET status = 'done', artifact_id = ?1, report = ?2, error = NULL, updated_at = ?3 WHERE id = ?4",
            params![artifact_id, report.to_string(), now(), job_id],
        );
    }

    pub fn set_error(&self, job_id: &str, message: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE jobs SET status = 'error', error = ?1, updated_at = ?2 WHERE id = ?3",
            params![message, now(), job_id],
        );
    }

    pub fn set_cancelled(&self, job_id: &str, message: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE jobs SET status = 'cancelled', error = ?1, updated_at = ?2 WHERE id = ?3",
            params![message, now(), job_id],
        );
    }

    /// Recent jobs of a project (for panel display).
    pub fn list_for_project(&self, project_id: &str, limit: usize) -> Vec<Value> {
        let ids: Vec<String> = {
            let c = self.db.conn.lock();
            let mut stmt = c
                .prepare(
                    "SELECT id FROM jobs WHERE project_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
                )
                .unwrap();
            stmt.query_map(params![project_id, limit as i64], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        ids.iter().filter_map(|i| self.get(i)).collect()
    }
}

/// A tiny fixed worker pool (upstream: `ThreadPoolExecutor(max_workers=2)`).
pub struct JobQueue {
    tx: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send + 'static>>,
}

impl JobQueue {
    pub fn new(workers: usize) -> JobQueue {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
        let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
        for _ in 0..workers.max(1) {
            let rx = rx.clone();
            std::thread::spawn(move || loop {
                let job = { rx.lock().unwrap().recv() };
                match job {
                    Ok(f) => f(),
                    Err(_) => break, // sender dropped: shut down
                }
            });
        }
        JobQueue { tx }
    }

    pub fn submit(&self, f: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Box::new(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_lifecycle() {
        let db = std::sync::Arc::new(Database::open_memory());
        let js = JobStore::new(db);
        let job = js.create("convert", Some("p1"), "demo.docx");
        let id = job["id"].as_str().unwrap().to_string();
        assert_eq!(job["status"], "queued");
        assert!(job.get("download_url").is_none());

        js.set_running(&id);
        assert_eq!(js.get(&id).unwrap()["status"], "running");

        js.set_done(&id, "art1", &json!({ "coverage": 1.0 }));
        let done = js.get(&id).unwrap();
        assert_eq!(done["status"], "done");
        assert_eq!(done["download_url"], "/api/artifacts/art1");
        assert_eq!(done["report"]["coverage"], 1.0);

        let j2 = js.create("convert", Some("p1"), "x.docx");
        js.set_error(&j2["id"].as_str().unwrap(), "boom");
        let err = js.get(j2["id"].as_str().unwrap()).unwrap();
        assert_eq!(err["status"], "error");
        assert_eq!(err["error"], "boom");
    }

    #[test]
    fn queue_runs_jobs() {
        let q = JobQueue::new(2);
        let (tx, rx) = std::sync::mpsc::channel();
        q.submit(move || tx.send(42u8).unwrap());
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            42
        );
    }
}
