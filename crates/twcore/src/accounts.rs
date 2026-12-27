//! User accounts (Sprints/S4) — the standalone app's registration and roles
//! so an admin can configure LLM providers. The **first** account is forced
//! to `admin` and claims every project/job/artifact created in the earlier
//! guest/single-user era; afterwards only admins create users.
//!
//! Sessions are honest for a desktop app: one active session per process
//! (`Sessions::current`, set by login) plus an in-memory token map so extra
//! tabs keep working. The Tauri IPC carries no headers, so the App session is
//! the authority there; `twserver` additionally resolves `Authorization:
//! Bearer` tokens. This is UX/data separation, not a boundary against a
//! local attacker — the database and keys live in the user's app-data.

use std::collections::HashMap;
use std::sync::Arc;

use argon2::password_hash::{
    rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::Argon2;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::db::{new_id, now, Database};

/// Argon2id with local-app parameters: 8 MiB, 1 pass — a real slow KDF
/// against offline guessing, but ~50× faster than the crate default so
/// debug builds (and the test suite) stay snappy. The hash string records
/// its parameters, so existing hashes verify regardless.
fn argon() -> Argon2<'static> {
    let params = argon2::Params::new(8 * 1024, 1, 1, None).expect("valid argon2 params");
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    argon()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

fn valid_username(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 32
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub username: String,
    pub role: String,
}

/// Per-process session state.
#[derive(Default)]
pub struct Sessions {
    /// The desktop has no header channel: the last successful login is the
    /// active session (login overwrites, sign-out clears).
    pub current: Option<Session>,
    /// token → username (extra tabs / the HTTP harness).
    pub tokens: HashMap<String, String>,
}

impl Sessions {
    pub fn issue(&mut self, username: &str, role: &str) -> String {
        let token = new_id();
        self.tokens.insert(token.clone(), username.to_string());
        self.current = Some(Session {
            username: username.to_string(),
            role: role.to_string(),
        });
        token
    }

    pub fn logout(&mut self, token: Option<&str>) {
        if let Some(t) = token {
            self.tokens.remove(t);
        }
        self.current = None;
    }

    /// Force every token of `username` out (admin sign-out / disable/delete).
    pub fn sign_out_user(&mut self, username: &str) {
        self.tokens.retain(|_, u| u != username);
        if self.current.as_ref().map(|s| s.username.as_str()) == Some(username) {
            self.current = None;
        }
    }

    /// Resolve a session from the request token, or without one the process
    /// session (an unknown token is nobody, never the process session);
    /// re-checks the account still exists and is enabled.
    pub fn resolve(&self, db: &Database, token: Option<&str>) -> Option<Session> {
        let username = match token {
            Some(t) => self.tokens.get(t)?.clone(),
            None => self.current.as_ref().map(|s| s.username.clone())?,
        };
        UserStore { db: db_arc(db) }
            .get(&username)
            .filter(|u| u["disabled"].as_bool() != Some(true))
            .map(|u| Session {
                username,
                role: u["role"].as_str().unwrap_or("user").to_string(),
            })
    }
}

/// `&Database` → `Arc<Database>` for UserStore (the connection itself is
/// already shared; this is the same pattern as `agent::shallow_db`).
fn db_arc(db: &Database) -> Arc<Database> {
    Arc::new(Database {
        conn: db.conn.clone(),
    })
}

pub struct UserStore {
    pub db: Arc<Database>,
}

impl UserStore {
    pub fn new(db: Arc<Database>) -> UserStore {
        UserStore { db }
    }

    pub fn count(&self) -> i64 {
        let conn = self.db.conn.lock();
        conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .unwrap_or(0)
    }

    fn row_public(r: &rusqlite::Row) -> rusqlite::Result<Value> {
        Ok(json!({
            "username": r.get::<_, String>("username")?,
            "role": r.get::<_, String>("role")?,
            "disabled": r.get::<_, i64>("disabled")? != 0,
            "created_at": r.get::<_, String>("created_at")?,
        }))
    }

    pub fn get(&self, username: &str) -> Option<Value> {
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT username, role, disabled, created_at FROM users WHERE username = ?1",
            params![username],
            Self::row_public,
        )
        .optional()
        .unwrap_or(None)
    }

    pub fn list(&self) -> Vec<Value> {
        let conn = self.db.conn.lock();
        let mut stmt = conn
            .prepare("SELECT username, role, disabled, created_at FROM users ORDER BY created_at")
            .unwrap();
        stmt.query_map([], Self::row_public)
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
    }

    /// Verify credentials (disabled accounts never verify). Returns the
    /// public user row.
    pub fn verify(&self, username: &str, password: &str) -> Result<Value, String> {
        let (hash, disabled): (String, bool) = {
            let conn = self.db.conn.lock();
            conn.query_row(
                "SELECT pass_hash, disabled FROM users WHERE username = ?1",
                params![username],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .unwrap_or(None)
            .ok_or_else(|| "unknown username or wrong password".to_string())?
        };
        if disabled {
            return Err("this account is disabled".into());
        }
        if !verify_password(password, &hash) {
            return Err("unknown username or wrong password".into());
        }
        self.get(username).ok_or_else(|| "account vanished".into())
    }

    /// Create a user. With an empty table the role is forced to `admin` and
    /// every existing project/job/artifact is claimed (the guest-era data
    /// belongs to the person creating the first account).
    pub fn create(
        &self,
        username: &str,
        password: &str,
        role: Option<&str>,
    ) -> Result<(Value, bool), String> {
        let username = username.trim();
        if !valid_username(username) {
            return Err("username must be 1–32 characters (letters, digits, . _ -)".into());
        }
        if password.len() < 8 {
            return Err("password must be at least 8 characters".into());
        }
        let hash = hash_password(password)?;
        let first = self.count() == 0;
        let role = if first {
            "admin"
        } else {
            role.unwrap_or("user")
        };
        if !["admin", "user"].contains(&role) {
            return Err("role must be admin or user".into());
        }
        let conn = self.db.conn.lock();
        conn.execute(
            "INSERT INTO users (username, pass_hash, role, disabled, created_at) VALUES (?1, ?2, ?3, 0, ?4)",
            params![username, hash, role, now()],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                "that username is taken".to_string()
            } else {
                e.to_string()
            }
        })?;
        if first {
            for table in ["projects", "jobs", "artifacts"] {
                let _ = conn.execute(
                    &format!("UPDATE {table} SET owner_id = ?1 WHERE owner_id IS NULL"),
                    params![username],
                );
            }
        }
        drop(conn);
        Ok((self.get(username).ok_or("account vanished")?, first))
    }

    pub fn set_password(&self, username: &str, password: &str) -> Result<(), String> {
        if password.len() < 8 {
            return Err("password must be at least 8 characters".into());
        }
        let hash = hash_password(password)?;
        let conn = self.db.conn.lock();
        let n = conn
            .execute(
                "UPDATE users SET pass_hash = ?1 WHERE username = ?2",
                params![hash, username],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unknown user".into());
        }
        Ok(())
    }

    fn enabled_admins(&self, conn: &rusqlite::Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    /// Role / enabled changes; the last enabled admin can never be demoted
    /// or disabled.
    /// Read one row with the caller's lock held (no nested `get()` — the
    /// connection mutex is not reentrant).
    fn get_locked(conn: &rusqlite::Connection, username: &str) -> Option<Value> {
        conn.query_row(
            "SELECT username, role, disabled, created_at FROM users WHERE username = ?1",
            params![username],
            Self::row_public,
        )
        .optional()
        .unwrap_or(None)
    }

    pub fn patch(
        &self,
        username: &str,
        role: Option<&str>,
        disabled: Option<bool>,
    ) -> Result<Value, String> {
        let conn = self.db.conn.lock();
        let existing = Self::get_locked(&conn, username).ok_or("unknown user")?;
        if let Some(r) = role {
            if !["admin", "user"].contains(&r) {
                return Err("role must be admin or user".into());
            }
        }
        let was_admin = existing["role"] == "admin" && existing["disabled"] != true;
        let will_admin = role
            .map(|r| r == "admin")
            .unwrap_or(existing["role"] == "admin");
        let will_disabled = disabled.unwrap_or(existing["disabled"].as_bool().unwrap_or(false));
        if was_admin && (will_disabled || !will_admin) && self.enabled_admins(&conn) <= 1 {
            return Err("the last admin cannot be demoted or disabled".into());
        }
        let role = role.unwrap_or(existing["role"].as_str().unwrap_or("user"));
        conn.execute(
            "UPDATE users SET role = ?1, disabled = ?2 WHERE username = ?3",
            params![role, will_disabled as i64, username],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get(username).ok_or("unknown user".into())
    }

    /// Delete a user. `projects_to`: "transfer" moves their projects to
    /// `beneficiary`, "delete" removes them. The last admin cannot be
    /// deleted; nobody can delete themselves. Returns the ids of the removed
    /// projects, which the caller must drop from the working set.
    pub fn delete(
        &self,
        username: &str,
        actor: &str,
        projects_to: &str,
        beneficiary: &str,
    ) -> Result<Vec<String>, String> {
        if username == actor {
            return Err("you cannot delete your own account".into());
        }
        let conn = self.db.conn.lock();
        let existing = Self::get_locked(&conn, username).ok_or("unknown user")?;
        if existing["role"] == "admin"
            && existing["disabled"] != true
            && self.enabled_admins(&conn) <= 1
        {
            return Err("the last admin cannot be deleted".into());
        }
        let mut removed: Vec<String> = Vec::new();
        match projects_to {
            "delete" => {
                let mut stmt = conn
                    .prepare("SELECT id FROM projects WHERE owner_id = ?1")
                    .map_err(|e| e.to_string())?;
                removed = stmt
                    .query_map(params![username], |r| r.get(0))
                    .map_err(|e| e.to_string())?
                    .filter_map(|r| r.ok())
                    .collect();
                let _ = conn.execute(
                    "DELETE FROM projects WHERE owner_id = ?1",
                    params![username],
                );
            }
            _ => {
                let _ = conn.execute(
                    "UPDATE projects SET owner_id = ?1 WHERE owner_id = ?2",
                    params![beneficiary, username],
                );
            }
        }
        let n = conn
            .execute("DELETE FROM users WHERE username = ?1", params![username])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unknown user".into());
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Arc<Database> {
        Arc::new(Database::open_memory())
    }

    #[test]
    fn password_hash_roundtrip() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$argon2"));
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn first_user_is_admin_and_claims_data() {
        let db = store();
        let st = UserStore::new(db.clone());
        db.conn.lock().execute(
            "INSERT INTO projects (id, name, kind, main_path, settings, memory, owner_id, created_at, updated_at) \
             VALUES ('p1', 'guest era', 'tex', 'main.tex', '{}', '', NULL, 't', 't')",
            [],
        )
        .unwrap();
        let (u, first) = st.create("alice", "password123", Some("user")).unwrap();
        assert!(first, "first creation is flagged");
        assert_eq!(u["role"], "admin", "first user is forced admin");
        let owner: String = db
            .conn
            .lock()
            .query_row("SELECT owner_id FROM projects WHERE id = 'p1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(owner, "alice");

        // second user is a regular user and claims nothing
        let (u2, first2) = st.create("bob", "password123", None).unwrap();
        assert!(!first2);
        assert_eq!(u2["role"], "user");
    }

    #[test]
    fn verify_rejects_disabled_and_bad_passwords() {
        let db = store();
        let st = UserStore::new(db.clone());
        st.create("alice", "password123", None).unwrap(); // first → admin
        st.create("bob", "password123", None).unwrap();
        assert!(st.verify("bob", "password123").is_ok());
        assert!(st.verify("bob", "nope").is_err());
        st.patch("bob", None, Some(true)).unwrap();
        let err = st.verify("bob", "password123").unwrap_err();
        assert!(err.contains("disabled"));
    }

    #[test]
    fn last_admin_protection_and_self_delete() {
        let db = store();
        let st = UserStore::new(db.clone());
        st.create("admin1", "password123", None).unwrap();
        st.create("user1", "password123", None).unwrap();
        assert!(st
            .patch("admin1", Some("user"), None)
            .unwrap_err()
            .contains("last admin"));
        assert!(st
            .patch("admin1", None, Some(true))
            .unwrap_err()
            .contains("last admin"));
        assert!(st
            .delete("admin1", "admin1", "transfer", "admin1")
            .unwrap_err()
            .contains("own account"));
        st.create("admin2", "password123", Some("admin")).unwrap();
        assert!(st.patch("admin1", Some("user"), None).is_ok());
        assert!(st.delete("user1", "admin1", "transfer", "admin1").is_ok());
    }

    #[test]
    fn sessions_issue_resolve_logout() {
        let db = store();
        let st = UserStore::new(db.clone());
        st.create("alice", "password123", None).unwrap();
        let mut s = Sessions::default();
        let t1 = s.issue("alice", "admin");
        let t2 = s.issue("alice", "admin"); // second tab
        assert_eq!(s.resolve(&db, Some(&t1)).unwrap().username, "alice");
        assert_eq!(s.resolve(&db, Some(&t2)).unwrap().username, "alice");
        // token dead after logout; no session left
        s.logout(Some(&t1));
        assert!(s.resolve(&db, Some(&t1)).is_none());
        s.sign_out_user("alice");
        assert!(s.resolve(&db, Some(&t2)).is_none());
        assert!(s.current.is_none());
        // disabled accounts don't resolve even with a live token
        st.create("bob", "password123", None).unwrap();
        let t3 = s.issue("bob", "user");
        st.patch("bob", None, Some(true)).unwrap();
        assert!(s.resolve(&db, Some(&t3)).is_none());
    }
}
