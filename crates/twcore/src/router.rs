//! The API router: (method, path, JSON body) → response, mirroring the
//! original FastAPI routes. Paths arrive as the SPA sends them (`/api/...`).

use base64::Engine;
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use crate::projects::{is_root_source, ProjectStore};
use crate::service::{self, ConvertOptions};
use crate::store::{ArtifactStore, DOCX_MIME};
use crate::{jobs::JobStore, App};

/// The engine version reported by `/api/health` / `/api/config`. The crate
/// doesn't export a version const; keep in sync with the `tex2word` dep.
pub const ENGINE_VERSION: &str = "2.5.0";

/// The FastAPI `HTTPException` equivalent.
#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
pub struct ApiError {
    pub status: u16,
    pub detail: String,
}

impl ApiError {
    pub fn new(status: u16, detail: impl Into<String>) -> Self {
        ApiError {
            status,
            detail: detail.into(),
        }
    }
    pub fn not_found(what: &str) -> Self {
        ApiError::new(404, format!("{what} not found"))
    }
    pub fn unprocessable(detail: impl Into<String>) -> Self {
        ApiError::new(422, detail)
    }
}

/// A dispatched response: JSON (with an HTTP status) or raw bytes (file
/// serving). `dispatch` keeps HTTP semantics so both the Tauri IPC layer and
/// the twserver harness can render it faithfully.
#[derive(Debug)]
pub enum Out {
    Json(Value, u16),
    Raw {
        body: Vec<u8>,
        mime: String,
        filename: Option<String>,
        status: u16,
    },
}

impl Out {
    pub fn ok(v: Value) -> Out {
        Out::Json(v, 200)
    }
    pub fn created(v: Value) -> Out {
        Out::Json(v, 201)
    }
    pub fn no_content() -> Out {
        Out::Json(Value::Null, 204)
    }
    pub fn with_status(self, status: u16) -> Out {
        match self {
            Out::Json(v, _) => Out::Json(v, status),
            raw => raw,
        }
    }
}

/// The multipart payload the bridge sends when the SPA uploads a file (in
/// Tauri there is no FormData, so `bridge.js` packs it into JSON).
#[derive(serde::Deserialize)]
pub struct MultipartBody {
    pub filename: String,
    pub data_b64: Option<String>,
    #[serde(default)]
    pub extra: Option<Map<String, Value>>,
}

/// Dispatch one API call from the desktop IPC (or in process). There is no
/// header channel there, so a request without a token is the process session.
pub fn dispatch(app: &App, method: &str, path: &str, body: Value) -> Result<Out, ApiError> {
    dispatch_from(app, method, path, body, None, true)
}

/// Dispatch one call that arrived over HTTP: only the request's own token
/// (Authorization header, cookie or `?access_token=`) signs it in.
pub fn dispatch_with(
    app: &App,
    method: &str,
    path: &str,
    body: Value,
    token: Option<&str>,
) -> Result<Out, ApiError> {
    dispatch_from(app, method, path, body, token, false)
}

fn dispatch_from(
    app: &App,
    method: &str,
    path: &str,
    body: Value,
    token: Option<&str>,
    ipc: bool,
) -> Result<Out, ApiError> {
    let (path, query) = match path.split_once('?') {
        Some((p, q)) => (p, q),
        None => (path, ""),
    };
    let segs = split_path(path);
    if segs.first().map(String::as_str) != Some("api") {
        return Err(ApiError::not_found("path"));
    }
    route(app, method, &segs[1..], body, query, token, ipc)
}

/// The first value of `key` in a urlencoded query string.
pub fn query_get(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(percent_decode(&v.replace('+', " ")));
        }
    }
    None
}

/// Split a path into percent-decoded segments (empty segments dropped).
pub fn split_path(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn join_tail(segs: &[String]) -> String {
    segs.join("/")
}

fn store(app: &App) -> ProjectStore {
    ProjectStore::new(app.db.clone())
}

/// Match a path-segment slice against literal segment names.
fn eq_segs(s: &[String], want: &[&str]) -> bool {
    s.len() == want.len() && s.iter().zip(want).all(|(a, b)| a == b)
}

fn route(
    app: &App,
    method: &str,
    segs: &[String],
    body: Value,
    query: &str,
    token: Option<&str>,
    ipc: bool,
) -> Result<Out, ApiError> {
    // ── accounts (S4) ─────────────────────────────────────────────────────
    // Once accounts exist everything but config/health/auth requires a
    // session; role checks sit on `who` below.
    let auth_on = {
        let cfg = app.config.read();
        cfg.auth.enabled && crate::accounts::UserStore::new(app.db.clone()).count() > 0
    };
    // media/download links can't set headers — the SPA appends the session
    // token as ?access_token= (bridge withToken)
    let query_token = query_get(query, "access_token");
    let token = token.or_else(|| query_token.as_deref());
    // a token that doesn't resolve is nobody; no token is the process session
    // on the desktop only
    let who = if ipc || token.is_some() {
        app.sessions.read().resolve(&app.db, token)
    } else {
        None
    };

    if auth_on {
        let open = matches!(
            segs.first().map(String::as_str),
            Some("health" | "config" | "auth")
        );
        if !open && who.is_none() {
            return Err(ApiError::new(401, "sign in required"));
        }
        if let Some(sess) = &who {
            authorize(app, sess, segs)?;
        }
    }
    let user = who.as_ref().map(|s| s.username.as_str());
    match (method, segs) {
        ("GET", s) if eq_segs(s, &["health"]) => health(),
        ("GET", s) if eq_segs(s, &["config"]) => app_config(app),

        // ---- auth (S4) ------------------------------------------------------
        ("POST", s) if eq_segs(s, &["auth", "register"]) => {
            if !app.config.read().auth.enabled {
                return Err(ApiError::new(403, "accounts are disabled on this instance"));
            }
            let users = crate::accounts::UserStore::new(app.db.clone());
            if users.count() > 0 {
                return Err(ApiError::new(
                    403,
                    "registration is closed — ask an administrator to create your account",
                ));
            }
            let username = body.get("username").and_then(Value::as_str).unwrap_or("");
            let password = body.get("password").and_then(Value::as_str).unwrap_or("");
            let (user, _first) = users
                .create(username, password, None)
                .map_err(ApiError::unprocessable)?;
            let role = user["role"].as_str().unwrap_or("user").to_string();
            let uname = user["username"].as_str().unwrap_or("").to_string();
            let token = app.sessions.write().issue(&uname, &role);
            Ok(Out::ok(json!({ "token": token, "user": user })))
        }
        ("POST", s) if eq_segs(s, &["auth", "login"]) => {
            let username = body.get("username").and_then(Value::as_str).unwrap_or("");
            let password = body.get("password").and_then(Value::as_str).unwrap_or("");
            let users = crate::accounts::UserStore::new(app.db.clone());
            let user = users
                .verify(username, password)
                .map_err(|e| ApiError::new(401, e))?;
            let role = user["role"].as_str().unwrap_or("user").to_string();
            let uname = user["username"].as_str().unwrap_or("").to_string();
            let token = app.sessions.write().issue(&uname, &role);
            Ok(Out::ok(json!({ "token": token, "user": user })))
        }
        ("POST", s) if eq_segs(s, &["auth", "logout"]) => {
            app.sessions.write().logout(token);
            Ok(Out::no_content())
        }
        ("GET", s) if eq_segs(s, &["auth", "me"]) => match &who {
            Some(sess) => Ok(Out::ok(json!({
                "user": crate::accounts::UserStore::new(app.db.clone())
                    .get(&sess.username)
                    .unwrap_or_else(|| json!({ "username": sess.username, "role": sess.role }))
            }))),
            None => Err(ApiError::new(401, "not signed in")),
        },
        ("POST", s) if eq_segs(s, &["auth", "password"]) => {
            let Some(sess) = &who else {
                return Err(ApiError::new(401, "not signed in"));
            };
            let current = body.get("current").and_then(Value::as_str).unwrap_or("");
            let next = body
                .get("new")
                .and_then(Value::as_str)
                .or_else(|| body.get("new_password").and_then(Value::as_str))
                .unwrap_or("");
            let users = crate::accounts::UserStore::new(app.db.clone());
            users
                .verify(&sess.username, current)
                .map_err(|e| ApiError::new(403, e))?;
            users
                .set_password(&sess.username, next)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::ok(json!({ "ok": true })))
        }
        // ---- admin (S4; shapes match the shipped ui/admin-ui.js) -----------
        ("GET", s) if eq_segs(s, &["admin", "users"]) => {
            require_admin(app, &who)?;
            Ok(Out::ok(
                json!({ "users": crate::accounts::UserStore::new(app.db.clone()).list() }),
            ))
        }
        ("POST", s) if eq_segs(s, &["admin", "users"]) => {
            require_admin(app, &who)?;
            let username = body.get("username").and_then(Value::as_str).unwrap_or("");
            let password = body.get("password").and_then(Value::as_str).unwrap_or("");
            let role = body.get("role").and_then(Value::as_str);
            let (user, _) = crate::accounts::UserStore::new(app.db.clone())
                .create(username, password, role)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::created(user))
        }
        ("PATCH", s) if s.len() == 3 && s[0] == "admin" && s[1] == "users" => {
            require_admin(app, &who)?;
            let users = crate::accounts::UserStore::new(app.db.clone());
            if let Some(pw) = body.get("password").and_then(Value::as_str) {
                users
                    .set_password(&s[2], pw)
                    .map_err(ApiError::unprocessable)?;
            }
            let u = users
                .patch(
                    &s[2],
                    body.get("role").and_then(Value::as_str),
                    body.get("disabled").and_then(Value::as_bool),
                )
                .map_err(ApiError::unprocessable)?;
            if u["disabled"].as_bool() == Some(true) {
                app.sessions.write().sign_out_user(&s[2]);
            }
            Ok(Out::ok(u))
        }
        ("DELETE", s) if s.len() == 3 && s[0] == "admin" && s[1] == "users" => {
            let actor = require_admin(app, &who)?;
            let to = query_get(query, "projects").unwrap_or_else(|| "transfer".into());
            let beneficiary = actor.username.clone();
            let removed = crate::accounts::UserStore::new(app.db.clone())
                .delete(&s[2], &beneficiary, &to, &beneficiary)
                .map_err(ApiError::unprocessable)?;
            // their unsaved edits must not outlive the rows
            for pid in removed {
                app.workspace.invalidate(&pid);
            }
            app.sessions.write().sign_out_user(&s[2]);
            Ok(Out::no_content())
        }
        ("POST", s) if s.len() == 4 && s[0] == "admin" && s[1] == "users" && s[3] == "sign-out" => {
            require_admin(app, &who)?;
            app.sessions.write().sign_out_user(&s[2]);
            Ok(Out::no_content())
        }
        ("GET", s) if eq_segs(s, &["admin", "projects"]) => {
            require_admin(app, &who)?;
            Ok(Out::ok(Value::Array(store(app).list())))
        }
        ("PUT", s) if s.len() == 4 && s[0] == "admin" && s[1] == "projects" && s[3] == "owner" => {
            require_admin(app, &who)?;
            let owner = body.get("owner").and_then(Value::as_str).unwrap_or("");
            let owner = if owner.is_empty() { None } else { Some(owner) };
            let conn = app.db.conn.lock();
            let n = conn
                .execute(
                    "UPDATE projects SET owner_id = ?1 WHERE id = ?2",
                    rusqlite::params![owner, s[2]],
                )
                .map_err(|e| ApiError::new(500, e.to_string()))?;
            drop(conn);
            if n == 0 {
                return Err(ApiError::not_found("project"));
            }
            Ok(Out::ok(json!({ "id": s[2], "owner": owner })))
        }
        ("GET", s) if eq_segs(s, &["admin", "security"]) => {
            require_admin(app, &who)?;
            Ok(Out::ok(admin_security(app)))
        }

        // ---- projects ------------------------------------------------------
        ("POST", s) if eq_segs(s, &["projects"]) => create_project(app, &body, &store(app), user),
        ("GET", s) if eq_segs(s, &["projects"]) => Ok(Out::ok(Value::Array(visible_projects(
            app,
            auth_on,
            who.as_ref(),
        )))),
        ("GET", s) if s.len() == 2 && s[0] == "projects" => {
            let mut p = store(app)
                .meta(&s[1])
                .ok_or_else(|| ApiError::not_found("project"))?;
            let files = app
                .workspace
                .file_list(&s[1])
                .ok_or_else(|| ApiError::not_found("project"))?;
            p["files"] = Value::Array(files);
            Ok(Out::ok(p))
        }
        ("PATCH", s) if s.len() == 2 && s[0] == "projects" => {
            let st = store(app);
            let p = st
                .update(
                    &s[1],
                    str_field(&body, "name"),
                    str_field(&body, "main_path"),
                    bool_field(&body, "favourite"),
                    bool_field(&body, "archived"),
                )
                .map_err(|e| ApiError::new(404, e.to_string()))?;
            Ok(Out::ok(p))
        }
        ("DELETE", s) if s.len() == 2 && s[0] == "projects" => {
            // the row first: an entry reloaded in between is dropped with it
            if store(app).delete(&s[1]) {
                app.workspace.invalidate(&s[1]);
                Ok(Out::no_content())
            } else {
                Err(ApiError::not_found("project"))
            }
        }
        ("PUT", s) if s.len() == 3 && s[0] == "projects" && s[2] == "settings" => {
            let settings = body.get("settings").cloned().unwrap_or(json!({}));
            let p = store(app)
                .set_settings(&s[1], &settings)
                .map_err(|e| ApiError::new(404, e.to_string()))?;
            Ok(Out::ok(p))
        }
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "memory" => {
            let st = store(app);
            let m = st
                .get_memory(&s[1])
                .ok_or_else(|| ApiError::not_found("project"))?;
            Ok(Out::ok(json!({ "memory": m })))
        }
        ("PUT", s) if s.len() == 3 && s[0] == "projects" && s[2] == "memory" => {
            let memory = body.get("memory").and_then(Value::as_str).unwrap_or("");
            store(app)
                .set_memory(&s[1], memory)
                .map_err(|e| ApiError::new(404, e.to_string()))?;
            Ok(Out::ok(json!({ "memory": memory })))
        }
        // PUT /api/projects/{id}/files/{path...} — write-behind through the
        // working set. `snapshot:true` marks an explicit save: flush + a
        // `save` checkpoint. `base_hash` (what the client last saw) enables
        // conflict handling: stale → three-way merge from snapshot history,
        // else 409 with the library's copy; `force:true` overwrites.
        ("PUT", s) if s.len() >= 4 && s[0] == "projects" && s[2] == "files" => {
            put_file(app, &s[1], &join_tail(&s[3..]), &body)
        }
        // ---- snapshots (S3 panel API; creation routes above) ---------------
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "snapshots" => {
            if !app.workspace.exists(&s[1]) {
                return Err(ApiError::not_found("project"));
            }
            let limit = query_get(query, "limit")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(100)
                .clamp(1, 500);
            Ok(Out::ok(json!(crate::snapshot::SnapshotStore::new(
                app.db.clone()
            )
            .list(&s[1], limit))))
        }
        ("GET", s)
            if s.len() == 4 && s[0] == "projects" && s[2] == "snapshots" && s[3] == "diff" =>
        {
            snapshot_diff(app, &s[1], query)
        }
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "snapshots" => {
            let snap = crate::snapshot::SnapshotStore::new(app.db.clone())
                .get(&s[3])
                .filter(|v| v["project_id"].as_str() == Some(s[1].as_str()))
                .ok_or_else(|| ApiError::not_found("snapshot"))?;
            Ok(Out::ok(snap))
        }
        ("GET", s)
            if s.len() == 5 && s[0] == "projects" && s[2] == "snapshots" && s[4] == "file" =>
        {
            // …/snapshots/{sid}/file?path=… — resolved through the CoW chain
            let sid = s[3].clone();
            let path =
                query_get(query, "path").ok_or_else(|| ApiError::unprocessable("path required"))?;
            let st = crate::snapshot::SnapshotStore::new(app.db.clone());
            let snap = st
                .get(&sid)
                .filter(|v| v["project_id"].as_str() == Some(s[1].as_str()))
                .ok_or_else(|| ApiError::not_found("snapshot"))?;
            let _ = snap;
            let (is_binary, bytes) = st
                .resolve_file(&sid, &path)
                .ok_or_else(|| ApiError::not_found("file in snapshot"))?;
            if is_binary {
                Ok(Out::Raw {
                    body: bytes,
                    mime: guess_mime(&path, true),
                    filename: Some(path.rsplit('/').next().unwrap_or(&path).to_string()),
                    status: 200,
                })
            } else {
                Ok(Out::ok(
                    json!({ "path": path, "content": String::from_utf8_lossy(&bytes) }),
                ))
            }
        }
        ("POST", s)
            if s.len() == 5 && s[0] == "projects" && s[2] == "snapshots" && s[4] == "restore" =>
        {
            if !app.workspace.exists(&s[1]) {
                return Err(ApiError::not_found("project"));
            }
            let st = crate::snapshot::SnapshotStore::new(app.db.clone());
            let snap = st
                .get(&s[3])
                .filter(|v| v["project_id"].as_str() == Some(s[1].as_str()))
                .ok_or_else(|| ApiError::not_found("snapshot"))?;
            let _ = snap;
            let v = st
                .restore(&app.workspace, &s[3])
                .map_err(ApiError::unprocessable)?;
            Ok(Out::ok(v))
        }
        // POST /api/projects/{id}/snapshot — client-side checkpoints
        // (file/project switch, manual "Checkpoint" in the Versions panel)
        ("POST", s) if s.len() == 3 && s[0] == "projects" && s[2] == "snapshot" => {
            let kind = body.get("kind").and_then(Value::as_str).unwrap_or("manual");
            if !["switch-file", "switch-project", "manual"].contains(&kind) {
                return Err(ApiError::unprocessable(
                    "kind must be switch-file, switch-project or manual",
                ));
            }
            let note = body.get("note").and_then(Value::as_str).unwrap_or("");
            if !app.workspace.exists(&s[1]) {
                return Err(ApiError::not_found("project"));
            }
            let st = crate::snapshot::SnapshotStore::new(app.db.clone());
            let (snap, created) = st
                .create(&app.workspace, &s[1], kind, note)
                .map_err(ApiError::unprocessable)?;
            if created {
                Ok(Out::created(snap))
            } else {
                Ok(Out::ok(snap))
            }
        }
        // POST /api/projects/{id}/assets/{path...} (multipart file upload)
        ("POST", s) if s.len() >= 4 && s[0] == "projects" && s[2] == "assets" => {
            let path = join_tail(&s[3..]);
            crate::safepath::check(&path).map_err(ApiError::unprocessable)?;
            let mp =
                multipart(&body).ok_or_else(|| ApiError::new(422, "multipart file required"))?;
            let data = mp.data_b64.unwrap_or_default();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&data)
                .map_err(|e| ApiError::new(422, format!("bad upload: {e}")))?;
            if !app.workspace.write_blob(&s[1], &path, &bytes) {
                return Err(ApiError::not_found("project"));
            }
            Ok(Out::created(crate::projects::file_public(
                &path,
                true,
                bytes.len() as i64,
                &crate::db::now(),
                "",
            )))
        }
        // GET /api/projects/{id}/files/{path...}/raw
        ("GET", s)
            if s.len() >= 5
                && s[0] == "projects"
                && s[2] == "files"
                && s.last().map(|x| x.as_str()) == Some("raw") =>
        {
            let path = join_tail(&s[3..s.len() - 1]);
            let (is_binary, bytes) = app
                .workspace
                .file(&s[1], &path)
                .ok_or_else(|| ApiError::not_found("file"))?
                .ok_or_else(|| ApiError::not_found("file"))?;
            let mime = guess_mime(&path, is_binary);
            Ok(Out::Raw {
                body: bytes,
                mime,
                filename: Some(path.rsplit('/').next().unwrap_or(&path).to_string()),
                status: 200,
            })
        }
        // DELETE /api/projects/{id}/files/{path...}
        ("DELETE", s) if s.len() >= 4 && s[0] == "projects" && s[2] == "files" => {
            let path = join_tail(&s[3..]);
            match app.workspace.delete(&s[1], &path) {
                Some(true) => Ok(Out::no_content()),
                _ => Err(ApiError::not_found("file")),
            }
        }

        // ---- convert --------------------------------------------------------
        ("POST", s) if eq_segs(s, &["convert"]) => convert_source_sync_app(app, &body, user),
        ("POST", s) if eq_segs(s, &["convert", "async"]) => convert_source_async(app, &body, user),
        ("GET", s) if s.len() == 2 && s[0] == "artifacts" => {
            let st = ArtifactStore::new(app.db.clone());
            let (filename, mime, data) = st
                .get(&s[1])
                .ok_or_else(|| ApiError::not_found("artifact not found or expired"))?;
            Ok(Out::Raw {
                body: data,
                mime,
                filename: Some(filename),
                status: 200,
            })
        }
        ("GET", s) if s.len() == 2 && s[0] == "jobs" => {
            let job = JobStore::new(app.db.clone())
                .get(&s[1])
                .ok_or_else(|| ApiError::not_found("job"))?;
            Ok(Out::ok(job))
        }
        ("POST", s) if eq_segs(s, &["to-latex"]) => to_latex(&body),

        // ---- app settings (proxy, auto-save, working set) --------------------
        ("GET", s) if eq_segs(s, &["app", "settings"]) => Ok(Out::ok(app_settings_all(app))),
        ("PUT", s) if eq_segs(s, &["app", "settings"]) => {
            require_can_manage(app, &who)?;
            Ok(Out::ok(update_app_settings_all(app, &body)))
        }
        ("GET", s) if eq_segs(s, &["app", "net-test"]) => Ok(Out::ok(crate::net::net_test())),

        // ---- LLM: providers / skills / prompts / assistant / sessions -------
        ("GET", s) if eq_segs(s, &["providers"]) => {
            let mut v = crate::llmcore::ProviderStore { db: &app.db }.public_list();
            v["can_manage"] = json!(
                !auth_enforced(app) || who.as_ref().map(|s| s.role == "admin").unwrap_or(false)
            );
            Ok(Out::ok(v))
        }
        ("POST", s) if eq_segs(s, &["providers"]) => {
            require_can_manage(app, &who)?;
            let name = body
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let p = crate::llmcore::ProviderStore { db: &app.db }
                .upsert(&name, &body, true)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::created(p.public()))
        }
        ("PATCH", s) if s.len() == 2 && s[0] == "providers" => {
            require_can_manage(app, &who)?;
            let p = crate::llmcore::ProviderStore { db: &app.db }
                .upsert(&s[1], &body, false)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::ok(p.public()))
        }
        ("DELETE", s) if s.len() == 2 && s[0] == "providers" => {
            require_can_manage(app, &who)?;
            if (crate::llmcore::ProviderStore { db: &app.db }).delete(&s[1]) {
                Ok(Out::no_content())
            } else {
                Err(ApiError::not_found("provider"))
            }
        }
        ("POST", s) if s.len() == 3 && s[0] == "providers" && s[2] == "test" => {
            let p = crate::llmcore::ProviderStore { db: &app.db }
                .get(&s[1])
                .ok_or_else(|| ApiError::not_found("provider"))?;
            Ok(Out::ok(crate::llmcore::test_provider(
                &p,
                body.get("model").and_then(Value::as_str),
            )))
        }
        ("GET", s) if s.len() == 3 && s[0] == "providers" && s[2] == "remote-models" => {
            let p = crate::llmcore::ProviderStore { db: &app.db }
                .get(&s[1])
                .ok_or_else(|| ApiError::not_found("provider"))?;
            match crate::llmcore::remote_models(&p) {
                Ok(models) => Ok(Out::ok(json!({ "models": models }))),
                Err(e) => Err(ApiError::new(502, e)),
            }
        }
        ("GET", s) if eq_segs(s, &["skills"]) => Ok(Out::ok(Value::Array(
            crate::llmcore::SkillStore { db: &app.db }.list(),
        ))),
        ("POST", s) if eq_segs(s, &["skills"]) => {
            let sk = crate::llmcore::SkillStore { db: &app.db }
                .create(&body)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::created(sk))
        }
        ("PATCH", s) if s.len() == 2 && s[0] == "skills" => {
            let sk = crate::llmcore::SkillStore { db: &app.db }
                .update(&s[1], &body)
                .map_err(|e| ApiError::new(404, e))?;
            Ok(Out::ok(sk))
        }
        ("DELETE", s) if s.len() == 2 && s[0] == "skills" => {
            crate::llmcore::SkillStore { db: &app.db }
                .delete(&s[1])
                .map_err(|e| ApiError::new(404, e))?;
            Ok(Out::no_content())
        }
        ("GET", s) if eq_segs(s, &["prompts"]) => Ok(Out::ok(Value::Array(
            crate::llmcore::PromptStore { db: &app.db }.list(),
        ))),
        ("POST", s) if eq_segs(s, &["prompts"]) => {
            let pr = crate::llmcore::PromptStore { db: &app.db }
                .create(&body)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::created(pr))
        }
        ("PATCH", s) if s.len() == 2 && s[0] == "prompts" => {
            crate::llmcore::PromptStore { db: &app.db }
                .update(&s[1], &body)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::ok(json!({ "id": s[1] })))
        }
        ("DELETE", s) if s.len() == 2 && s[0] == "prompts" => {
            crate::llmcore::PromptStore { db: &app.db }
                .delete(&s[1])
                .map_err(|e| ApiError::new(404, e))?;
            Ok(Out::no_content())
        }
        ("PUT", s) if eq_segs(s, &["assistant", "defaults"]) => {
            require_can_manage(app, &who)?;
            let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
            crate::llmcore::set_default(
                &app.db,
                provider,
                body.get("model").and_then(Value::as_str),
            );
            let (p, m) = crate::llmcore::defaults(&app.db);
            Ok(Out::ok(json!({ "provider": p, "model": m })))
        }
        ("GET", s) if eq_segs(s, &["assistant", "settings"]) => {
            Ok(Out::ok(crate::llmcore::assistant_settings(&app.db)))
        }
        ("PUT", s) if eq_segs(s, &["assistant", "settings"]) => Ok(Out::ok(
            crate::llmcore::set_assistant_settings(&app.db, &body),
        )),
        ("POST", s) if eq_segs(s, &["assistant"]) => assistant_run(app, &body),
        ("POST", s) if eq_segs(s, &["assistant", "stream"]) => assistant_stream(app, &body),

        // ---- agent (P13) ------------------------------------------------------
        ("POST", s) if s.len() == 3 && s[0] == "conversations" && s[2] == "agent" => {
            let events = crate::agent::agent_turn(app, &s[1], &body)?;
            Ok(Out::ok(json!({ "__sse": events })))
        }
        // /api/conversations/{cid}/messages/{mid}/changes
        ("POST", s)
            if s.len() == 5
                && s[0] == "conversations"
                && s[2] == "messages"
                && s[4] == "changes" =>
        {
            let action = body
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("apply");
            if !["apply", "reject"].contains(&action) {
                return Err(ApiError::unprocessable("action must be apply or reject"));
            }
            let paths: Option<Vec<String>> = body.get("paths").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            });
            let r = crate::agent::apply_changes(app, &s[1], &s[3], action, paths.as_deref())?;
            Ok(Out::ok(r))
        }

        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "export.zip" => {
            project_export_zip(app, &s[1])
        }
        // ---- git version control (S15) ---------------------------------------
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "git" => {
            git_call(app, &s[1], |app, pid| crate::git::status(app, pid))
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "init" => {
            let url = body.get("remote_url").and_then(Value::as_str).unwrap_or("");
            git_call(app, &s[1], |app, pid| crate::git::init(app, pid, url))
        }
        ("PUT", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "remote" => {
            let url = body.get("url").and_then(Value::as_str).unwrap_or("");
            if url.is_empty() {
                return Err(ApiError::unprocessable("url is required"));
            }
            git_call(app, &s[1], |app, pid| crate::git::init(app, pid, url))
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "commit" => {
            let msg = body.get("message").and_then(Value::as_str).unwrap_or("");
            git_call(app, &s[1], |app, pid| crate::git::commit(app, pid, msg))
        }
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "log" => {
            let limit = query_get(query, "limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(20);
            git_call(app, &s[1], |app, pid| crate::git::log(app, pid, limit))
        }
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "blame" => {
            let path = query_get(query, "path").unwrap_or_default();
            if path.is_empty() {
                return Err(ApiError::unprocessable("path is required"));
            }
            git_call(app, &s[1], |app, pid| crate::git::blame(app, pid, &path))
        }
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "gutter" => {
            let path = query_get(query, "path").unwrap_or_default();
            if path.is_empty() {
                return Err(ApiError::unprocessable("path is required"));
            }
            git_call(app, &s[1], |app, pid| crate::git::gutter(app, pid, &path))
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "fetch" => {
            git_call(app, &s[1], |app, pid| crate::git::fetch_all(app, pid))
        }
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "branches" => {
            git_call(app, &s[1], |app, pid| crate::git::branches(app, pid))
        }
        ("POST", s)
            if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "checkout" =>
        {
            let branch = body.get("branch").and_then(Value::as_str).unwrap_or("");
            if branch.is_empty() {
                return Err(ApiError::unprocessable("branch is required"));
            }
            git_call(app, &s[1], |app, pid| {
                crate::git::checkout(app, pid, branch)
            })
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "git" && s[3] == "branch" => {
            let branch = body.get("branch").and_then(Value::as_str).unwrap_or("");
            let from = body.get("from").and_then(Value::as_str).unwrap_or("");
            if branch.is_empty() {
                return Err(ApiError::unprocessable("branch is required"));
            }
            git_call(app, &s[1], |app, pid| {
                crate::git::new_branch(app, pid, branch, from)
            })
        }
        ("POST", s)
            if s.len() == 4
                && s[0] == "projects"
                && s[2] == "git"
                && (s[3] == "push" || s[3] == "pull") =>
        {
            let what = s[3].as_str();
            git_call(app, &s[1], |app, pid| crate::git::push_pull(app, pid, what))
        }

        // ---- knowledge graphs (the LLM KG panel; app/kg_api.py) --------------
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "kg" => kg_state(app, &s[1]),
        ("GET", s) if s.len() == 4 && s[0] == "projects" && s[2] == "kg" => {
            kg_scope(app, &s[1], &s[3])
        }
        ("POST", s) if s.len() == 5 && s[0] == "projects" && s[2] == "kg" && s[4] == "build" => {
            kg_start(app, &s[1], &s[3], &body)
        }
        ("POST", s)
            if s.len() == 6
                && s[0] == "projects"
                && s[2] == "kg"
                && s[3] == "jobs"
                && s[5] == "cancel" =>
        {
            if crate::kg::runner_cancel(&s[4]) {
                Ok(Out::ok(json!({ "cancelled": s[4] })))
            } else {
                Err(ApiError::not_found("no running build with that id"))
            }
        }
        ("DELETE", s) if s.len() == 4 && s[0] == "projects" && s[2] == "kg" => {
            if !crate::kg::SCOPES.contains(&s[3].as_str()) {
                return Err(ApiError::new(
                    422,
                    format!("scope must be one of {:?}", crate::kg::SCOPES),
                ));
            }
            let deleted = crate::kg::KGStore { db: &app.db }.delete(&s[1], &s[3]);
            Ok(Out::ok(json!({ "deleted": deleted })))
        }

        // ---- sessions -------------------------------------------------------
        ("POST", s) if s.len() == 3 && s[0] == "projects" && s[2] == "conversations" => {
            if !app.workspace.exists(&s[1]) {
                return Err(ApiError::not_found("project"));
            }
            let c = crate::chat::ChatStore { db: &app.db }.create_conversation(
                &s[1],
                body.get("title").and_then(Value::as_str),
                body.get("settings"),
            );
            Ok(Out::created(c))
        }
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "conversations" => {
            let q = query_get(query, "q");
            Ok(Out::ok(Value::Array(
                crate::chat::ChatStore { db: &app.db }.conversations(&s[1], q.as_deref()),
            )))
        }
        ("GET", s) if s.len() == 2 && s[0] == "conversations" => {
            let c = crate::chat::ChatStore { db: &app.db }
                .conversation(&s[1])
                .ok_or_else(|| ApiError::not_found("conversation"))?;
            Ok(Out::ok(c))
        }
        ("PATCH", s) if s.len() == 2 && s[0] == "conversations" => {
            let c = crate::chat::ChatStore { db: &app.db }
                .update_conversation(&s[1], &body)
                .map_err(|e| ApiError::not_found(&e))?;
            Ok(Out::ok(c))
        }
        ("DELETE", s) if s.len() == 2 && s[0] == "conversations" => {
            if (crate::chat::ChatStore { db: &app.db }).delete_conversation(&s[1]) {
                Ok(Out::no_content())
            } else {
                Err(ApiError::not_found("conversation"))
            }
        }
        ("POST", s) if s.len() == 3 && s[0] == "conversations" && s[2] == "fork" => {
            let c = crate::chat::ChatStore { db: &app.db }
                .fork(
                    &s[1],
                    body.get("message_id").and_then(Value::as_str),
                    body.get("title").and_then(Value::as_str),
                    body.get("settings"),
                )
                .map_err(ApiError::unprocessable)?;
            Ok(Out::created(c))
        }
        ("POST", s) if s.len() == 3 && s[0] == "conversations" && s[2] == "select" => {
            let mid = body.get("message_id").and_then(Value::as_str).unwrap_or("");
            let c = crate::chat::ChatStore { db: &app.db }
                .select_branch(&s[1], mid)
                .map_err(ApiError::unprocessable)?;
            Ok(Out::ok(c))
        }
        ("DELETE", s) if s.len() == 4 && s[0] == "conversations" && s[2] == "messages" => {
            let chat = crate::chat::ChatStore { db: &app.db };
            if !chat.delete_message(&s[1], &s[3]) {
                return Err(ApiError::not_found("message"));
            }
            // the chat panel redraws from what is left
            Ok(Out::ok(json!({ "conversation": chat.conversation(&s[1]) })))
        }
        ("GET", s) if s.len() == 3 && s[0] == "conversations" && s[2] == "export" => {
            let md = crate::chat::ChatStore { db: &app.db }.export_markdown(&s[1]);
            Ok(Out::Raw {
                body: md.into_bytes(),
                mime: "text/markdown; charset=utf-8".into(),
                filename: Some("chat.md".into()),
                status: 200,
            })
        }
        ("POST", s) if s.len() == 3 && s[0] == "conversations" && s[2] == "message" => {
            chat_message(app, &s[1], &body)
        }
        ("POST", s)
            if s.len() == 4 && s[0] == "conversations" && s[2] == "message" && s[3] == "stream" =>
        {
            chat_message_stream(app, &s[1], &body)
        }

        // ---- bibliography ----------------------------------------------------
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "bib" => {
            let file = query_get(query, "file");
            bib_overview(app, &s[1], file.as_deref())
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "bib" && s[3] == "entries" => {
            bib_create_entry(app, &s[1], &body)
        }
        ("PUT", s) if s.len() == 5 && s[0] == "projects" && s[2] == "bib" && s[3] == "entries" => {
            bib_update_entry(app, &s[1], &s[4], &body)
        }
        ("DELETE", s)
            if s.len() == 5 && s[0] == "projects" && s[2] == "bib" && s[3] == "entries" =>
        {
            // DELETE carries no body: the .bib is named in the query
            let file = query_get(query, "file");
            bib_delete_entry(app, &s[1], &s[4], file.as_deref())
        }
        ("PUT", s)
            if s.len() == 6
                && s[0] == "projects"
                && s[2] == "bib"
                && s[3] == "entries"
                && s[5] == "source" =>
        {
            bib_update_entry_source(app, &s[1], &s[4], &body)
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "bib" && s[3] == "import" => {
            bib_import(app, &s[1], &body)
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "bib" && s[3] == "cleanup" => {
            bib_cleanup(app, &s[1], &body)
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "bib" && s[3] == "keys" => {
            bib_regenerate_keys(app, &s[1], &body)
        }
        ("POST", s) if s.len() == 4 && s[0] == "projects" && s[2] == "bib" && s[3] == "merge" => {
            bib_merge(app, &s[1], &body)
        }
        ("GET", s)
            if s.len() == 6
                && s[0] == "projects"
                && s[2] == "bib"
                && s[3] == "entries"
                && s[5] == "fetch" =>
        {
            let file = query_get(query, "file");
            bib_fetch_entry(app, &s[1], &s[4], file.as_deref())
        }
        ("GET", s) if eq_segs(s, &["bib", "sources"]) => {
            let mut sources = crate::bibfetch::sources();
            sources["prefs"] = bib_prefs(app);
            Ok(Out::ok(sources))
        }
        ("GET", s) if eq_segs(s, &["bib", "lookup"]) => {
            let q = query_get(query, "q").unwrap_or_default();
            match crate::bibfetch::lookup(&q) {
                Ok(results) => Ok(Out::ok(json!({ "query": q, "results": results }))),
                Err(e) => Err(ApiError::new(422, e.0)),
            }
        }
        ("GET", s) if eq_segs(s, &["bib", "search"]) => {
            let q = query_get(query, "q").unwrap_or_default();
            let source = query_get(query, "source").unwrap_or_else(|| "crossref".into());
            let limit = query_get(query, "limit")
                .and_then(|l| l.parse::<usize>().ok())
                .unwrap_or(10);
            // a DOI / arXiv id / ISBN typed into search is looked up directly
            let identifier = crate::bibfetch::identify(&q);
            let found = match &identifier {
                Some(_) => crate::bibfetch::lookup(&q),
                None => crate::bibfetch::search(&source, &q, limit),
            };
            match found {
                Ok(results) => {
                    let mut out = json!({ "query": q, "source": source, "results": results });
                    if let Some((kind, id)) = identifier {
                        out["identifier"] = json!({ "kind": kind, "id": id });
                    }
                    Ok(Out::ok(out))
                }
                Err(e) => Err(ApiError::new(422, e.0)),
            }
        }
        ("GET", s) if eq_segs(s, &["bib", "prefs"]) => Ok(Out::ok(bib_prefs(app))),
        ("PUT", s) if eq_segs(s, &["bib", "prefs"]) => {
            bib_put_prefs(app, &body);
            Ok(Out::ok(bib_prefs(app)))
        }

        // ---- templates ------------------------------------------------------
        ("GET", s) if eq_segs(s, &["templates"]) => templates_list(query),
        ("GET", s) if s.len() == 3 && s[0] == "templates" && s[2] == "styles" => {
            builtin_template_styles(&s[1])
        }
        ("GET", s) if s.len() == 3 && s[0] == "templates" && s[2] == "docx" => {
            builtin_template_download(&s[1])
        }
        ("POST", s) if s.len() == 3 && s[0] == "templates" && s[2] == "render" => render_pages(
            &crate::wordtemplates::template_docx(&s[1]).unwrap_or_default(),
            &body,
        ),
        ("GET", s) if s.len() == 3 && s[0] == "projects" && s[2] == "templates" => {
            project_templates(app, &s[1])
        }
        ("GET", s)
            if s.len() == 4 && s[0] == "projects" && s[2] == "templates" && s[3] == "styles" =>
        {
            let path = query_get(query, "path").unwrap_or_default();
            let (_, data) = project_template_docx(app, &s[1], &path)?;
            Ok(Out::ok(summary_value(&data)?))
        }
        ("POST", s)
            if s.len() == 4 && s[0] == "projects" && s[2] == "templates" && s[3] == "render" =>
        {
            let path = query_get(query, "path").unwrap_or_default();
            let (_, data) = project_template_docx(app, &s[1], &path)?;
            render_pages(&data, &body)
        }
        ("POST", s) if s.len() == 3 && s[0] == "projects" && s[2] == "render" => {
            project_render(app, &s[1], &body)
        }

        // ---- coverage -------------------------------------------------------
        ("GET", s) if eq_segs(s, &["coverage"]) => {
            coverage(app, &visible_projects(app, auth_on, who.as_ref()))
        }
        ("GET", s) if eq_segs(s, &["coverage.html"]) => {
            coverage_html(app, &visible_projects(app, auth_on, who.as_ref()))
        }

        // ---- import ---------------------------------------------------------
        ("POST", s) if eq_segs(s, &["markdown", "to-tex"]) => markdown_to_tex(&body),
        ("POST", s) if eq_segs(s, &["projects", "import", "markdown"]) => {
            import_markdown(app, &body, user)
        }
        ("POST", s) if eq_segs(s, &["projects", "import", "arxiv"]) => {
            import_arxiv(app, &body, user)
        }
        ("POST", s) if eq_segs(s, &["projects", "import", "archive"]) => {
            import_archive(app, &body, user)
        }

        // ---- preview --------------------------------------------------------
        ("POST", s) if eq_segs(s, &["preview"]) => preview_source(&body),

        // ---- project preview --------------------------------------------------
        // ---- project convert -------------------------------------------------
        ("POST", s) if s.len() == 3 && s[0] == "projects" && s[2] == "preview" => {
            preview_project(app, &s[1], &body)
        }
        ("POST", s) if s.len() == 3 && s[0] == "projects" && s[2] == "convert" => {
            convert_project_sync(app, &s[1], &body, user)
        }
        ("POST", s)
            if s.len() == 4 && s[0] == "projects" && s[2] == "convert" && s[3] == "async" =>
        {
            convert_project_async(app, &s[1], &body, user)
        }

        _ => Err(ApiError::not_found(&format!(
            "route {method} /{}",
            segs.join("/")
        ))),
    }
}

fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(|v| v.as_str())
}

fn bool_field(body: &Value, key: &str) -> Option<bool> {
    body.get(key).and_then(|v| v.as_bool())
}

/// Extract the bridge's multipart envelope from a JSON body, if present.
fn multipart(body: &Value) -> Option<MultipartBody> {
    let mp = body.get("__multipart")?;
    serde_json::from_value(mp.clone()).ok()
}

/// The full App Settings payload: proxy (net.rs) + auto-save + working set.
fn app_settings_all(app: &App) -> Value {
    let mut v = crate::net::app_settings(&app.db);
    let cfg = app.autosave.cfg();
    let obj = v.as_object_mut().unwrap();
    obj.insert(
        "autosave".into(),
        json!({ "enabled": cfg.enabled, "interval_sec": cfg.interval_sec }),
    );
    obj.insert(
        "workspace".into(),
        json!({ "memory_mb": app.workspace.budget_bytes() / 1024 / 1024 }),
    );
    v
}

/// Apply a partial `{proxy?, autosave?, workspace?}` update and persist each
/// slice. Auto-save changes reach the running Saver thread on its next tick.
fn update_app_settings_all(app: &App, body: &Value) -> Value {
    crate::net::update_app_settings(&app.db, body); // proxy slice (persists itself)
    if let Some(a) = body.get("autosave") {
        let cur = app.autosave.cfg();
        let cfg = crate::autosave::AutoSaveCfg {
            enabled: a
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(cur.enabled),
            interval_sec: a
                .get("interval_sec")
                .and_then(Value::as_u64)
                .unwrap_or(cur.interval_sec)
                .clamp(1, 3600),
        };
        app.autosave.set(cfg, &app.db);
    }
    if let Some(mb) = body
        .get("workspace")
        .and_then(|w| w.get("memory_mb"))
        .and_then(Value::as_u64)
    {
        let mb = mb.clamp(16, 4096) as usize;
        app.workspace.set_budget_mb(mb);
        let conn = app.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES ('workspace.memory_mb', ?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![json!(mb).to_string(), crate::db::now()],
        );
    }
    app_settings_all(app)
}

/// `PUT /api/projects/{id}/files/{path}` — write-behind write with S2
/// conflict handling. `base_hash` = what the client last saw; when stale we
/// try a three-way merge (base recovered from snapshot history) and, failing
/// that, answer 409 — the SPA then offers keep-mine / use-library (refetched
/// via the raw endpoint, so the error stays a plain `{detail}`).
fn put_file(app: &App, pid: &str, path: &str, body: &Value) -> Result<Out, ApiError> {
    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    let base_hash = body.get("base_hash").and_then(Value::as_str);
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    let want_snapshot = body
        .get("snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let path = path.trim();
    if path.is_empty() {
        return Err(ApiError::unprocessable("file path is required"));
    }
    crate::safepath::check(path).map_err(ApiError::unprocessable)?;

    if let Some(bh) = base_hash {
        if !force {
            let stale = match app.workspace.file_hash(pid, path) {
                None => return Err(ApiError::not_found("project")),
                Some(None) => false, // new file: no conflict possible
                Some(Some(cur)) => cur != bh,
            };
            if stale {
                let theirs: String = app
                    .workspace
                    .file(pid, path)
                    .ok_or_else(|| ApiError::not_found("project"))?
                    .map(|(_, b)| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let snaps = crate::snapshot::SnapshotStore::new(app.db.clone());
                let merged =
                    snaps.find_base(pid, path, bh).and_then(
                        |(_, base)| match crate::merge::merge3(
                            &String::from_utf8_lossy(&base),
                            content,
                            &theirs,
                        ) {
                            crate::merge::Merge3::Merged(m) => Some(m),
                            crate::merge::Merge3::Conflict(_) => None,
                        },
                    );
                return match merged {
                    Some(m) => {
                        app.workspace.write_text(pid, path, &m);
                        app.workspace.flush(pid);
                        let _ = snaps.create(&app.workspace, pid, "merge", path);
                        Ok(Out::ok(json!({
                            "path": path, "is_binary": false,
                            "size": m.chars().count() as i64,
                            "updated_at": crate::db::now(),
                            "content": m, "merged": true,
                            "hash": blake3::hash(m.as_bytes()).to_hex().to_string(),
                        })))
                    }
                    None => Err(ApiError::new(
                        409,
                        format!("{path} changed in the library since you opened it — choose which version to keep"),
                    )),
                };
            }
        }
    }

    if !app.workspace.write_text(pid, path, content) {
        return Err(ApiError::not_found("project"));
    }
    if want_snapshot {
        app.workspace.flush(pid);
        let _ = crate::snapshot::SnapshotStore::new(app.db.clone())
            .create(&app.workspace, pid, "save", path)
            .map_err(ApiError::unprocessable)?;
    }
    Ok(Out::ok(json!({
        "path": path, "is_binary": false,
        "size": content.chars().count() as i64,
        "updated_at": crate::db::now(),
        "content": content,
        "hash": blake3::hash(content.as_bytes()).to_hex().to_string(),
    })))
}

/// `GET /api/projects/{id}/snapshots/diff?from=&to=` — per-file before/after
/// for changed files (hash-compared; contents capped so the payload stays
/// sane). `to=head` diffs against the current working set.
fn snapshot_diff(app: &App, pid: &str, query: &str) -> Result<Out, ApiError> {
    let st = crate::snapshot::SnapshotStore::new(app.db.clone());
    let from = query_get(query, "from").ok_or_else(|| ApiError::unprocessable("from required"))?;
    let to = query_get(query, "to").ok_or_else(|| ApiError::unprocessable("to required"))?;
    let snap = st
        .get(&from)
        .filter(|v| v["project_id"].as_str() == Some(pid))
        .ok_or_else(|| ApiError::not_found("snapshot (from)"))?;
    let from_manifest = snap["manifest"].as_object().cloned().unwrap_or_default();
    let (to_manifest, tree_to): (
        serde_json::Map<String, Value>,
        std::collections::BTreeMap<String, (bool, Vec<u8>)>,
    ) = if to == "head" {
        let hashes = app
            .workspace
            .hashes(pid)
            .ok_or_else(|| ApiError::not_found("project"))?;
        let mut m = serde_json::Map::new();
        for (p, (h, _)) in &hashes {
            m.insert(p.clone(), json!(h));
        }
        let mut tree = std::collections::BTreeMap::new();
        for (p, (h, is_bin)) in &hashes {
            if let Some(v) = app.workspace.file(pid, p).unwrap_or(None) {
                let _ = h;
                tree.insert(p.clone(), v);
            }
        }
        (m, tree)
    } else {
        let s2 = st
            .get(&to)
            .filter(|v| v["project_id"].as_str() == Some(pid))
            .ok_or_else(|| ApiError::not_found("snapshot (to)"))?;
        let m = s2["manifest"].as_object().cloned().unwrap_or_default();
        let tree = st
            .resolve_tree(&to)
            .ok_or_else(|| ApiError::unprocessable("snapshot unreadable"))?;
        (m, tree)
    };
    let tree_from = st
        .resolve_tree(&from)
        .ok_or_else(|| ApiError::unprocessable("snapshot unreadable"))?;
    const MAX_FILE: usize = 512 * 1024;
    const MAX_FILES: usize = 60;
    let mut files = Vec::new();
    let mut all: Vec<&String> = from_manifest.keys().chain(to_manifest.keys()).collect();
    all.sort();
    all.dedup();
    for path in all {
        let h1 = from_manifest.get(path);
        let h2 = to_manifest.get(path);
        if h1.is_some() && h1 == h2 {
            continue;
        }
        if files.len() >= MAX_FILES {
            files.push(json!({ "path": path, "truncated": true }));
            continue;
        }
        let get = |t: &std::collections::BTreeMap<String, (bool, Vec<u8>)>| -> Option<String> {
            t.get(path).map(|(bin, b)| {
                if *bin {
                    format!("<binary, {} bytes>", b.len())
                } else if b.len() > MAX_FILE {
                    format!("<{} bytes — too large to diff>", b.len())
                } else {
                    String::from_utf8_lossy(b).into_owned()
                }
            })
        };
        files.push(json!({
            "path": path,
            "before": get(&tree_from),
            "after": get(&tree_to),
        }));
    }
    Ok(Out::ok(json!({ "from": from, "to": to, "files": files })))
}

/// Admin gate for /api/admin/* — with accounts off there is no admin at all,
/// so the console stays closed (providers are open in that mode anyway).
fn require_admin<'a>(
    app: &App,
    who: &'a Option<crate::accounts::Session>,
) -> Result<&'a crate::accounts::Session, ApiError> {
    let _ = app;
    who.as_ref()
        .filter(|s| s.role == "admin")
        .ok_or_else(|| ApiError::new(403, "only an admin can do that"))
}

/// The provider-editor gate (S4): open until accounts exist, admin-only after.
fn auth_enforced(app: &App) -> bool {
    app.config.read().auth.enabled && crate::accounts::UserStore::new(app.db.clone()).count() > 0
}

fn require_can_manage(app: &App, who: &Option<crate::accounts::Session>) -> Result<(), ApiError> {
    if !auth_enforced(app) {
        return Ok(());
    }
    match who.as_ref().filter(|s| s.role == "admin") {
        Some(_) => Ok(()),
        None => Err(ApiError::new(
            403,
            "only an admin can change provider settings",
        )),
    }
}

/// `GET /api/admin/security` — an honest snapshot of how data is stored here.
fn admin_security(app: &App) -> Value {
    let conn = app.db.conn.lock();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
    let data_keys = count("SELECT COUNT(*) FROM data_keys");
    let providers = count("SELECT COUNT(*) FROM providers");
    let files = count("SELECT COUNT(*) FROM files");
    drop(conn);
    json!({
        "algorithm": "AES-256-GCM (secretbox for provider keys; vault for content)",
        "data_keys": data_keys,
        "master_key": if std::env::var(crate::llmcore::SECRET_ENV).is_ok() {
            "TEX2WORD_SECRET_KEY environment variable".to_string()
        } else {
            "key file beside the database (secret.key, 0600)".to_string()
        },
        "secure_delete": false, // off since S1 (write-behind + snapshot history)
        "plaintext_cells": 0,
        "auth_enabled": auth_enforced(app),
        "guest_enabled": false,
        "scratch": {
            "in_memory": false,
            "path": app
                .db_path
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("workspace-cache")
                .display()
                .to_string()
        },
        "engine_tmp_in_memory": false,
        "engine_tmp": std::env::temp_dir().display().to_string(),
        "tables": [
            { "table": "files", "rows": files, "columns": ["path", "content", "data"], "plaintext": 0 },
            { "table": "providers", "rows": providers, "columns": ["api_key_enc"], "plaintext": 0 },
        ],
    })
}

/// The projects the list and the coverage dashboard show: everything for
/// admins (and without accounts), otherwise the user's own.
fn visible_projects(
    app: &App,
    auth_on: bool,
    who: Option<&crate::accounts::Session>,
) -> Vec<Value> {
    let all = store(app).list();
    if !auth_on {
        return all;
    }
    match who {
        Some(sess) if sess.role == "admin" => all,
        Some(sess) => all
            .into_iter()
            .filter(|p| p["owner"].as_str() == Some(sess.username.as_str()))
            .collect(),
        None => Vec::new(),
    }
}

/// Non-admins reach their own and unowned projects and whatever hangs off
/// those (conversations, jobs, artifacts). Anything else reads as missing.
fn authorize(app: &App, sess: &crate::accounts::Session, segs: &[String]) -> Result<(), ApiError> {
    if sess.role == "admin" {
        return Ok(());
    }
    let me = sess.username.as_str();
    let mine = |owner: Option<String>| owner.map_or(true, |o| o.is_empty() || o == me);
    let project = |pid: &str| -> Result<(), ApiError> {
        let conn = app.db.conn.lock();
        let owner: Option<Option<String>> = conn
            .query_row(
                "SELECT owner_id FROM projects WHERE id = ?1",
                rusqlite::params![pid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ApiError::new(500, e.to_string()))?;
        match owner {
            Some(owner) if mine(owner.clone()) => Ok(()),
            _ => Err(ApiError::not_found("project")),
        }
    };
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    match segs.as_slice() {
        ["projects", "import", ..] => Ok(()),
        ["projects", pid, rest @ ..] => {
            project(pid)?;
            // a build can only be cancelled through its own project
            if let ["kg", "jobs", job, "cancel"] = rest {
                let scope = JobStore::new(app.db.clone()).scope(job);
                if scope.and_then(|(p, _)| p).as_deref() != Some(*pid) {
                    return Err(ApiError::not_found("job"));
                }
            }
            Ok(())
        }
        ["conversations", cid, ..] => {
            let pid: Option<String> = {
                let conn = app.db.conn.lock();
                conn.query_row(
                    "SELECT project_id FROM conversations WHERE id = ?1",
                    rusqlite::params![cid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| ApiError::new(500, e.to_string()))?
                .flatten()
            };
            pid.map_or(Ok(()), |pid| project(&pid))
        }
        ["jobs", job] => match JobStore::new(app.db.clone()).scope(job) {
            Some((Some(pid), _)) => project(&pid),
            Some((None, owner)) if !mine(owner.clone()) => Err(ApiError::not_found("job")),
            _ => Ok(()),
        },
        ["artifacts", id] if !mine(ArtifactStore::new(app.db.clone()).owner(id)) => {
            Err(ApiError::not_found("artifact"))
        }
        _ => Ok(()),
    }
}

/// New projects belong to whoever asked for them.
fn assign_owner(app: &App, project: &mut Value, user: Option<&str>) {
    let (Some(user), Some(pid)) = (user, project["id"].as_str().map(str::to_string)) else {
        return;
    };
    let conn = app.db.conn.lock();
    let _ = conn.execute(
        "UPDATE projects SET owner_id = ?1 WHERE id = ?2",
        rusqlite::params![user, pid],
    );
    drop(conn);
    project["owner"] = json!(user);
}

fn create_project(
    app: &App,
    body: &Value,
    st: &ProjectStore,
    user: Option<&str>,
) -> Result<Out, ApiError> {
    let name = str_field(body, "name").unwrap_or("");
    let kind = str_field(body, "kind");
    let main_path = str_field(body, "main_path");
    let files = body.get("files").and_then(Value::as_object);
    let mut p = st
        .create(name, kind, main_path, files)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    if let Some(pid) = p["id"].as_str() {
        app.workspace.invalidate(pid); // bulk DB write: drop any stale entry
    }
    assign_owner(app, &mut p, user);
    Ok(Out::created(p))
}

fn health() -> Result<Out, ApiError> {
    Ok(Out::ok(
        json!({ "status": "ok", "tex2word_version": ENGINE_VERSION }),
    ))
}

fn app_config(app: &App) -> Result<Out, ApiError> {
    let mut data = app.config.read().public();
    let obj = data.as_object_mut().unwrap();
    obj.insert("providers".into(), json!([]));
    obj.insert("default_provider".into(), json!(null));
    obj.insert("default_model".into(), json!(null));
    obj.insert("tex2word_version".into(), json!(ENGINE_VERSION));
    obj.insert("app_version".into(), json!(env!("CARGO_PKG_VERSION")));
    let auth_enabled = app.config.read().auth.enabled;
    let registration = auth_enabled && crate::accounts::UserStore::new(app.db.clone()).count() == 0;
    obj.insert(
        "auth".into(),
        json!({ "enabled": auth_enabled, "guest": false, "registration": registration }),
    );
    obj.insert(
        "tools".into(),
        json!({ "tikz_editor": tikz_editor_info(app) }),
    );
    Ok(Out::ok(data))
}

/// The embedded TikZ editor probe (`app/tikzeditor.py`). The bundle is built
/// out-of-band into `ui/vendor/tikz-editor` and not committed; without it the
/// tool simply reports unavailable and the UI hides the entry point.
fn tikz_editor_info(app: &App) -> Value {
    let dir = app.static_dir.join("vendor").join("tikz-editor");
    if !dir.join("index.html").exists() {
        return json!({ "available": false, "url": null, "version": null, "ref": null, "upstream": null });
    }
    let mut info = json!({
        "available": true,
        "url": "vendor/tikz-editor/index.html",
        "upstream": "https://github.com/DominikPeters/tikz-editor",
    });
    if let Ok(build) = std::fs::read_to_string(dir.join("BUILD.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&build) {
            let obj = info.as_object_mut().unwrap();
            obj.insert(
                "version".into(),
                v.get("version").cloned().unwrap_or(Value::Null),
            );
            obj.insert("ref".into(), v.get("ref").cloned().unwrap_or(Value::Null));
        }
    }
    info
}

/// `mimetypes.guess_type` for the extensions the app actually serves.
pub fn guess_mime(path: &str, is_binary: bool) -> String {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => "image/png".into(),
        "jpg" | "jpeg" => "image/jpeg".into(),
        "gif" => "image/gif".into(),
        "webp" => "image/webp".into(),
        "bmp" => "image/bmp".into(),
        "svg" => "image/svg+xml".into(),
        "pdf" => "application/pdf".into(),
        "eps" | "ps" => "application/postscript".into(),
        "ico" => "image/x-icon".into(),
        "css" => "text/css".into(),
        "js" => "text/javascript".into(),
        "json" => "application/json".into(),
        "html" | "htm" => "text/html".into(),
        "tex" | "bib" | "sty" | "cls" | "txt" | "md" | "bbl" => "text/plain; charset=utf-8".into(),
        _ => {
            if is_binary {
                "application/octet-stream".into()
            } else {
                "text/plain; charset=utf-8".into()
            }
        }
    }
}

/// Re-exported for the file tree's MAIN badge logic: whether the given file's
/// content can stand alone as a render root.
pub fn main_is_root(content: &str) -> bool {
    is_root_source(content)
}

fn safe_filename(name: Option<&str>, default: &str) -> String {
    let mut name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string();
    if let Some(base) = name.rsplit('/').next() {
        name = base.to_string();
    }
    if !name.to_lowercase().ends_with(".docx") {
        name.push_str(".docx");
    }
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned
}

fn convert_response_with(
    app: &App,
    docx: Vec<u8>,
    filename: String,
    report: Value,
    user: Option<&str>,
) -> Out {
    let store = ArtifactStore::new(app.db.clone());
    let artifact_id = store.put(&docx, &filename, DOCX_MIME);
    if let Some(user) = user {
        store.set_owner(&artifact_id, user);
    }
    Out::ok(json!({
        "artifact_id": artifact_id,
        "filename": filename,
        "download_url": format!("/api/artifacts/{artifact_id}"),
        "report": report,
    }))
}

fn convert_source_sync_app(app: &App, body: &Value, user: Option<&str>) -> Result<Out, ApiError> {
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    let options = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let (docx, report) =
        service::convert(source, &options).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let filename = safe_filename(
        body.get("filename").and_then(Value::as_str),
        "document.docx",
    );
    Ok(convert_response_with(app, docx, filename, report, user))
}

fn convert_source_async(app: &App, body: &Value, user: Option<&str>) -> Result<Out, ApiError> {
    let opts = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let source = body
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let filename = safe_filename(
        body.get("filename").and_then(Value::as_str),
        "document.docx",
    );
    let jobs = JobStore::new(app.db.clone());
    let job = jobs.create("convert", None, &filename);
    let job_id = job["id"].as_str().unwrap().to_string();
    let db = app.db.clone();
    let worker_id = job_id.clone();
    let owner = user.map(str::to_string);
    if let Some(owner) = &owner {
        jobs.set_owner(&job_id, owner);
    }
    app.queue.submit(move || {
        let jobs = JobStore::new(db.clone());
        let store = ArtifactStore::new(db.clone());
        jobs.set_running(&worker_id);
        match service::convert(&source, &opts) {
            Ok((docx, report)) => {
                let art = store.put(&docx, &filename, DOCX_MIME);
                if let Some(owner) = &owner {
                    store.set_owner(&art, owner);
                }
                jobs.set_done(&worker_id, &art, &report);
            }
            Err(e) => jobs.set_error(&worker_id, &e.to_string()),
        }
    });
    Ok(Out::ok(json!({ "job_id": job_id, "status": "queued", "status_url": format!("/api/jobs/{job_id}") }))
        .with_status(202))
}

/// `BTreeMap<String, String>` files → the JSON map `ProjectStore::create` takes.
fn files_json(files: &std::collections::BTreeMap<String, String>) -> Map<String, Value> {
    files
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect()
}

/// `GET /api/coverage` — aggregate metrics across all projects.
fn coverage(app: &App, projects: &[Value]) -> Result<Out, ApiError> {
    let mut items: Vec<(
        String,
        BTreeMap<String, String>,
        String,
        BTreeMap<String, Vec<u8>>,
    )> = Vec::new();
    for p in projects {
        let pid = p["id"].as_str().unwrap_or("").to_string();
        let label = p["name"].as_str().unwrap_or("").to_string();
        let main = p["main_path"].as_str().unwrap_or("main.tex").to_string();
        let Some(files) = app.workspace.file_map(&pid) else {
            continue;
        };
        if !files.contains_key(&main) {
            continue;
        }
        items.push((
            label,
            files,
            main,
            app.workspace.assets_vec(&pid).unwrap_or_default(),
        ));
    }
    let refs: Vec<crate::service::CoverageItem<'_>> = items
        .iter()
        .map(
            |(label, files, main, assets)| crate::service::CoverageItem {
                label,
                files,
                main_path: main,
                assets: Some(assets),
            },
        )
        .collect();
    Ok(Out::ok(crate::service::coverage_report(&refs)))
}

/// `GET /api/coverage.html` — the engine's own dashboard page.
fn coverage_html(app: &App, projects: &[Value]) -> Result<Out, ApiError> {
    let mut items: Vec<(
        String,
        BTreeMap<String, String>,
        String,
        BTreeMap<String, Vec<u8>>,
    )> = Vec::new();
    for p in projects {
        let pid = p["id"].as_str().unwrap_or("").to_string();
        let main = p["main_path"].as_str().unwrap_or("main.tex").to_string();
        let Some(files) = app.workspace.file_map(&pid) else {
            continue;
        };
        if !files.contains_key(&main) {
            continue;
        }
        items.push((
            p["name"].as_str().unwrap_or("").to_string(),
            files,
            main,
            app.workspace.assets_vec(&pid).unwrap_or_default(),
        ));
    }
    let refs: Vec<crate::service::CoverageItem<'_>> = items
        .iter()
        .map(
            |(label, files, main, assets)| crate::service::CoverageItem {
                label,
                files,
                main_path: main,
                assets: Some(assets),
            },
        )
        .collect();
    Ok(Out::Raw {
        body: crate::service::engine_coverage_html(&refs).into_bytes(),
        mime: "text/html; charset=utf-8".into(),
        filename: None,
        status: 200,
    })
}

// ── knowledge graphs (P14) ─────────────────────────────────────────────────

/// Shared wrapper for the git routes: existence check + error shaping
/// (git's own message is the actionable one, so it goes to 422 detail).
fn git_call(
    app: &App,
    pid: &str,
    f: impl FnOnce(&App, &str) -> Result<Value, String>,
) -> Result<Out, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    f(app, pid).map(Out::ok).map_err(ApiError::unprocessable)
}

/// `GET /api/projects/{pid}/export.zip` — the project as a zip (the inverse
/// of the archive import: text files plus binary assets, one top-level
/// folder named after the project).
fn project_export_zip(app: &App, pid: &str) -> Result<Out, ApiError> {
    let Some(p) = store(app).get(pid) else {
        return Err(ApiError::not_found("project"));
    };
    let name = p["name"].as_str().unwrap_or("project").replace('/', "-");
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let assets = app.workspace.assets_vec(pid).unwrap_or_default();
    let mut buf = Vec::new();
    {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let entries: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(p, c)| (p.clone(), c.as_bytes().to_vec()))
            .chain(assets.iter().map(|(p, d)| (p.clone(), d.clone())))
            .collect();
        for (path, content) in &entries {
            if w.start_file(format!("{name}/{path}"), opts).is_err() {
                continue;
            }
            let _ = w.write_all(content);
        }
        let _ = w.finish();
    }
    Ok(Out::Raw {
        body: buf,
        mime: "application/zip".into(),
        filename: Some(format!("{name}.zip")),
        status: 200,
    })
}

/// `GET /api/projects/{pid}/kg` — every scope's stored graph (with staleness
/// and counts), the LLM status, and the project's recent build jobs.
fn kg_state(app: &App, pid: &str) -> Result<Out, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let configured = match crate::kg::resolve_llm(app) {
        Ok((p, m)) => json!({
            "configured": true,
            "provider": p.name,
            "model": m.unwrap_or_else(|| p.default_model.clone()),
        }),
        Err(reason) => json!({ "configured": false, "reason": reason }),
    };
    let store = crate::kg::KGStore { db: &app.db };
    let mut graphs = serde_json::Map::new();
    for scope in crate::kg::SCOPES {
        graphs.insert(
            scope.into(),
            match store.get(pid, scope) {
                None => Value::Null,
                Some(g) => {
                    let stale = g.get("fingerprint").and_then(Value::as_str)
                        != Some(&crate::kg::current_fingerprint(&files, scope));
                    json!({ "graph": g, "stale": stale, "counts": crate::kg::counts(&g) })
                }
            },
        );
    }
    Ok(Out::ok(json!({
        "configured": configured,
        "scopes": crate::kg::SCOPES,
        "graphs": graphs,
        "jobs": crate::kg::runner_summary(app, pid),
    })))
}

/// `GET /api/projects/{pid}/kg/{scope}` — one stored graph (compat shape).
fn kg_scope(app: &App, pid: &str, scope: &str) -> Result<Out, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    let graph = crate::kg::KGStore { db: &app.db }.get(pid, scope);
    Ok(Out::ok(json!({ "scope": scope, "graph": graph })))
}

/// `POST /api/projects/{pid}/kg/{scope}/build` — start a background build.
fn kg_start(app: &App, pid: &str, scope: &str, _body: &Value) -> Result<Out, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    if scope != "doc" {
        ensure_bib_from_bbl(app, pid); // a .bbl-only project gains its .bib
    }
    let view = crate::kg::runner_start(app, pid, scope).map_err(ApiError::unprocessable)?;
    let mut out = view;
    out["status_url"] = json!(format!("/api/jobs/{}", out["id"].as_str().unwrap_or("")));
    Ok(Out::Json(out, 202))
}

// ── assistant / chat LLM handlers ──────────────────────────────────────────

fn resolve_provider(app: &App, name: Option<&str>) -> Result<crate::llmcore::Provider, ApiError> {
    let store = crate::llmcore::ProviderStore { db: &app.db };
    let (default_name, _) = crate::llmcore::defaults(&app.db);
    let name = name
        .map(str::to_string)
        .or(default_name)
        .or_else(|| store.list().first().map(|p| p.name.clone()));
    let Some(name) = name else {
        return Err(ApiError::new(
            422,
            "no LLM provider is configured — add one in Assistant settings",
        ));
    };
    store
        .get(&name)
        .filter(|p| p.enabled)
        .ok_or_else(|| ApiError::new(422, format!("no provider named {name}")))
}

fn provider_model(app: &App, p: &crate::llmcore::Provider, model: Option<&str>) -> Option<String> {
    model
        .map(str::to_string)
        .or_else(|| {
            let (_, dm) = crate::llmcore::defaults(&app.db);
            dm.filter(|_| crate::llmcore::defaults(&app.db).0.as_deref() == Some(p.name.as_str()))
        })
        .or_else(|| {
            if p.default_model.is_empty() {
                None
            } else {
                Some(p.default_model.clone())
            }
        })
}

/// `POST /api/assistant` — one-shot fix/polish/explain/ask.
fn assistant_run(app: &App, body: &Value) -> Result<Out, ApiError> {
    let action = body.get("action").and_then(Value::as_str).unwrap_or("ask");
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    let provider = resolve_provider(app, body.get("provider").and_then(Value::as_str))?;
    let model = provider_model(app, &provider, body.get("model").and_then(Value::as_str));
    let skills = crate::llmcore::SkillStore { db: &app.db };
    let skill = body
        .get("skill")
        .and_then(Value::as_str)
        .and_then(|s| skills.resolve(s));
    let skill_body = skill
        .as_ref()
        .filter(|s| !s["builtin"].as_bool().unwrap_or(false))
        .and_then(|s| s["prompt"].as_str())
        .map(|p| {
            crate::llmcore::render_skill_body(
                p,
                source,
                body.get("instruction").and_then(Value::as_str),
                "",
                "",
                "",
            )
        });
    let prompt = crate::llmcore::build_prompt(
        action,
        source,
        body.get("instruction").and_then(Value::as_str),
        body.get("report"),
        body.get("context"),
        skill_body.as_deref(),
    )
    .map_err(ApiError::unprocessable)?;
    let is_code = skill
        .as_ref()
        .map(|s| s["is_code"].as_bool().unwrap_or(false))
        .unwrap_or(matches!(action, "fix" | "polish"));
    let reply = crate::llmcore::complete(
        &provider,
        &crate::llmcore::system_prompt(None, None),
        &[crate::llmcore::ChatMsg {
            role: "user".into(),
            content: prompt,
        }],
        4096,
        model.as_deref(),
    )
    .map_err(|e| ApiError::new(502, e))?;
    Ok(Out::ok(json!({
        "reply": reply,
        "provider": provider.name,
        "model": model.unwrap_or_default(),
        "action": action,
        "is_code": is_code,
    })))
}

/// `POST /api/assistant/stream` — the streamed variant; returns the SSE event
/// batch under `__sse` for the transport layer to frame.
fn assistant_stream(app: &App, body: &Value) -> Result<Out, ApiError> {
    let action = body.get("action").and_then(Value::as_str).unwrap_or("ask");
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    let provider = resolve_provider(app, body.get("provider").and_then(Value::as_str))?;
    let model = provider_model(app, &provider, body.get("model").and_then(Value::as_str));
    let skills = crate::llmcore::SkillStore { db: &app.db };
    let skill = body
        .get("skill")
        .and_then(Value::as_str)
        .and_then(|s| skills.resolve(s));
    let skill_body = skill
        .as_ref()
        .filter(|s| !s["builtin"].as_bool().unwrap_or(false))
        .and_then(|s| s["prompt"].as_str())
        .map(|p| {
            crate::llmcore::render_skill_body(
                p,
                source,
                body.get("instruction").and_then(Value::as_str),
                "",
                "",
                "",
            )
        });
    let prompt = crate::llmcore::build_prompt(
        action,
        source,
        body.get("instruction").and_then(Value::as_str),
        body.get("report"),
        body.get("context"),
        skill_body.as_deref(),
    )
    .map_err(ApiError::unprocessable)?;
    let (events, reply) = crate::llmcore::stream_collect(
        &provider,
        &crate::llmcore::system_prompt(None, None),
        &[crate::llmcore::ChatMsg {
            role: "user".into(),
            content: prompt,
        }],
        4096,
        model.as_deref(),
    )
    .map_err(|e| ApiError::new(502, e))?;
    let mut evs = events;
    if let Some(last) = evs.last_mut() {
        last["action"] = Value::String(action.into());
        last["provider"] = Value::String(provider.name.clone());
        last["model"] = Value::String(model.clone().unwrap_or_default());
        let _ = reply.clone();
    }
    Ok(Out::ok(json!({ "__sse": evs })))
}

/// `POST /api/conversations/{cid}/message` — a persisted chat turn.
fn chat_message(app: &App, cid: &str, body: &Value) -> Result<Out, ApiError> {
    let chat = crate::chat::ChatStore { db: &app.db };
    let Some(conv) = chat.conversation(cid) else {
        return Err(ApiError::not_found("conversation"));
    };
    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    if content.trim().is_empty() {
        return Err(ApiError::unprocessable("the message is empty"));
    }
    // fail on a missing provider before the message is stored
    let provider = resolve_provider(app, body.get("provider").and_then(Value::as_str))?;
    let model = provider_model(app, &provider, body.get("model").and_then(Value::as_str));
    let user_msg = chat.add_message(
        cid,
        "user",
        content,
        body.get("skill").and_then(Value::as_str),
        chat.tip(cid).as_deref(),
        None,
    );
    let history = chat_history(&chat, cid, &user_msg);
    let reply = crate::llmcore::complete(
        &provider,
        &crate::llmcore::system_prompt(None, None),
        &history,
        4096,
        model.as_deref(),
    )
    .map_err(|e| ApiError::new(502, e))?;
    let asst = chat.add_message(
        cid,
        "assistant",
        &reply,
        None,
        user_msg["id"].as_str(),
        None,
    );
    Ok(Out::ok(json!({
        "conversation": chat.conversation(cid).unwrap_or(conv),
        "user": user_msg,
        "assistant": asst,
        "provider": provider.name,
        "model": model.unwrap_or_default(),
    })))
}

/// `POST /api/conversations/{cid}/message/stream` — streamed chat turn.
fn chat_message_stream(app: &App, cid: &str, body: &Value) -> Result<Out, ApiError> {
    let chat = crate::chat::ChatStore { db: &app.db };
    let Some(_conv) = chat.conversation(cid) else {
        return Err(ApiError::not_found("conversation"));
    };
    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    if content.trim().is_empty() {
        return Err(ApiError::unprocessable("the message is empty"));
    }
    // fail on a missing provider before the message is stored
    let provider = resolve_provider(app, body.get("provider").and_then(Value::as_str))?;
    let model = provider_model(app, &provider, body.get("model").and_then(Value::as_str));
    let user_msg = chat.add_message(
        cid,
        "user",
        content,
        body.get("skill").and_then(Value::as_str),
        chat.tip(cid).as_deref(),
        None,
    );
    let history = chat_history(&chat, cid, &user_msg);
    let (events, reply) = crate::llmcore::stream_collect(
        &provider,
        &crate::llmcore::system_prompt(None, None),
        &history,
        4096,
        model.as_deref(),
    )
    .map_err(|e| ApiError::new(502, e))?;
    let asst = chat.add_message(
        cid,
        "assistant",
        &reply,
        None,
        user_msg["id"].as_str(),
        None,
    );
    let mut evs = events;
    if let Some(last) = evs.last_mut() {
        last["message"] = asst.clone();
        last["conversation"] = chat.conversation(cid).unwrap_or(Value::Null);
    }
    Ok(Out::ok(json!({ "__sse": evs })))
}

/// The branch ending at `tip`, as the messages to send.
fn chat_history(
    chat: &crate::chat::ChatStore,
    cid: &str,
    tip: &Value,
) -> Vec<crate::llmcore::ChatMsg> {
    chat.branch_messages(cid, tip["id"].as_str())
        .iter()
        .map(|m| crate::llmcore::ChatMsg {
            role: m["role"].as_str().unwrap_or("user").to_string(),
            content: m["content"].as_str().unwrap_or("").to_string(),
        })
        // providers reject empty messages (a failed turn leaves one)
        .filter(|m| !m.content.is_empty())
        .collect()
}

// ── bibliography helpers ───────────────────────────────────────────────────

fn bib_prefs(app: &App) -> Value {
    let row: Option<String> = {
        let conn = app.db.conn.lock();
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = 'bib.prefs'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap_or(None)
    };
    let mut p = json!({ "key_pattern": crate::bibtex::DEFAULT_KEY_PATTERN, "cite_command": "cite", "search_sources": ["crossref", "arxiv", "dblp", "semanticscholar", "openalex"] });
    if let Some(stored) = row {
        if let Ok(v) = serde_json::from_str::<Value>(&stored) {
            if let Some(obj) = v.as_object() {
                for (k, val) in obj {
                    p.as_object_mut().unwrap().insert(k.clone(), val.clone());
                }
            }
        }
    }
    p
}

fn bib_put_prefs(app: &App, body: &Value) {
    let mut p = bib_prefs(app);
    for k in ["key_pattern", "cite_command", "search_sources"] {
        if let Some(v) = body.get(k) {
            p.as_object_mut().unwrap().insert(k.into(), v.clone());
        }
    }
    let conn = app.db.conn.lock();
    let _ = conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES ('bib.prefs', ?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![p.to_string(), crate::db::now()],
    );
}

struct BibCtx {
    files: BTreeMap<String, String>,
    path: String,
    db: crate::bibtex::Database,
}

fn bib_valid_path(path: &str) -> Result<String, ApiError> {
    let path = path.trim().replace('\\', "/");
    let path = path.trim_start_matches('/');
    if !path.to_lowercase().ends_with(".bib")
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        || !crate::safepath::is_safe(path)
    {
        return Err(ApiError::new(
            422,
            "the bibliography file must be a relative path ending in .bib",
        ));
    }
    Ok(path.to_string())
}

fn bib_load(app: &App, pid: &str, file: Option<&str>, create: bool) -> Result<BibCtx, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let mut file = file.map(str::to_string);
    if file.is_none() {
        let used = crate::bibtex::bib_resources(&files);
        let bibs: Vec<String> = {
            let mut b: Vec<String> = files
                .keys()
                .filter(|p| p.to_lowercase().ends_with(".bib"))
                .cloned()
                .collect();
            b.sort();
            b
        };
        file = used.first().cloned().or_else(|| bibs.first().cloned());
        if file.is_none() {
            return Err(ApiError::not_found("this project has no .bib file yet"));
        }
    }
    let path = bib_valid_path(&file.unwrap())?;
    let text = match files.get(&path) {
        Some(t) => t.clone(),
        None => {
            if !create {
                return Err(ApiError::not_found(&format!("no file {path}")));
            }
            String::new()
        }
    };
    Ok(BibCtx {
        files,
        path,
        db: crate::bibtex::parse(&text),
    })
}

fn bib_save(app: &App, pid: &str, path: &str, text: &str) -> Result<(), ApiError> {
    if !app.workspace.write_text(pid, path, text) {
        return Err(ApiError::new(404, "project not found"));
    }
    // bib edits are explicit user actions: persist now
    app.workspace.flush(pid);
    Ok(())
}

fn bib_rename_in_tex(
    app: &App,
    pid: &str,
    files: &BTreeMap<String, String>,
    renames: &BTreeMap<String, String>,
) -> Value {
    let mut changed = serde_json::Map::new();
    for (path, src) in files {
        if !(path.to_lowercase().ends_with(".tex") || path.to_lowercase().ends_with(".ltx")) {
            continue;
        }
        // one pass, so chained and swapped keys don't run into each other
        let (new, n) = crate::bibtex::rename_citations_map(src, renames);
        if n > 0 && new != *src && bib_save(app, pid, path, &new).is_ok() {
            // the SPA loads each value into the editor as the file's new text
            changed.insert(path.clone(), Value::from(new));
        }
    }
    Value::Object(changed)
}

fn bib_entry_out(
    db: &crate::bibtex::Database,
    e: &crate::bibtex::Entry,
    cited: &BTreeMap<String, Vec<(String, u32)>>,
) -> Value {
    crate::bibtex::entry_public(e, &db.text, cited, &db.strings)
}

fn bib_all_keys(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (p, t) in files {
        if p.to_lowercase().ends_with(".bib") {
            for e in crate::bibtex::parse(t).entries {
                out.push(e.key);
            }
        }
    }
    out
}

/// If the project ships only a .bbl (arXiv-style), synthesize the .bib
/// once — idempotent: skipped the moment any .bib exists.
fn ensure_bib_from_bbl(app: &App, pid: &str) {
    if !app.workspace.exists(pid) {
        return;
    }
    if let Some(files) = app.workspace.file_map(pid) {
        if let Some((path, content)) = crate::bibtex::bib_from_bbl_if_missing(&files) {
            app.workspace.write_text(pid, &path, &content);
        }
    }
}

/// `GET /api/projects/{id}/bib` — the manager's whole view.
fn bib_overview(app: &App, pid: &str, file: Option<&str>) -> Result<Out, ApiError> {
    if !app.workspace.exists(pid) {
        return Err(ApiError::not_found("project"));
    }
    ensure_bib_from_bbl(app, pid);
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let bibs: Vec<String> = {
        let mut b: Vec<String> = files
            .keys()
            .filter(|p| p.to_lowercase().ends_with(".bib"))
            .cloned()
            .collect();
        b.sort();
        b
    };
    let used = crate::bibtex::bib_resources(&files);
    let cited = crate::bibtex::citations(&files);
    let known = bib_all_keys(&files);
    let mut out = json!({
        "files": bibs.iter().map(|p| json!({
            "path": p,
            "used": used.contains(p),
            "entries": crate::bibtex::parse(&files[p]).entries.len(),
        })).collect::<Vec<_>>(),
        "file": Value::Null,
        "entries": [],
        "strings": {},
        "problems": [],
        "duplicates": [],
        "cited": cited.iter().map(|(k, v)| (k.clone(), Value::from(v.len()))).collect::<serde_json::Map<String, Value>>(),
        "missing": cited
            .iter()
            .filter(|(k, _)| !known.contains(k))
            .map(|(k, v)| json!({ "key": k, "uses": v.iter().take(5).map(|(f, l)| json!({"file": f, "line": l})).collect::<Vec<_>>() }))
            .collect::<Vec<_>>(),
        "unused": [],
        "prefs": bib_prefs(app),
    });
    let path = match file.filter(|f: &&str| bibs.iter().any(|b| b.as_str() == *f)) {
        Some(f) => Some(f.to_string()),
        None => used.first().cloned().or_else(|| bibs.first().cloned()),
    };
    let Some(path) = path else {
        return Ok(Out::ok(out));
    };
    let db = crate::bibtex::parse(&files[&path]);
    let obj = out.as_object_mut().unwrap();
    obj.insert("file".into(), json!(path));
    obj.insert("strings".into(), json!(db.strings));
    obj.insert(
        "entries".into(),
        Value::Array(
            db.entries
                .iter()
                .map(|e| bib_entry_out(&db, e, &cited))
                .collect(),
        ),
    );
    obj.insert(
        "problems".into(),
        Value::Array(crate::bibtex::database_problems(&db)),
    );
    obj.insert(
        "duplicates".into(),
        Value::Array(crate::bibtex::find_duplicates(&db)),
    );
    obj.insert(
        "unused".into(),
        Value::Array(
            db.entries
                .iter()
                .filter(|e| !cited.contains_key(&e.key))
                .map(|e| Value::String(e.key.clone()))
                .collect(),
        ),
    );
    Ok(Out::ok(out))
}

fn bib_with_key(
    db: &crate::bibtex::Database,
    etype: &str,
    key: Option<&str>,
    fields: &BTreeMap<String, String>,
    generate: bool,
    taken: &[String],
    pattern: &str,
) -> String {
    let mut key = key.unwrap_or("").trim().to_string();
    if key.is_empty() || generate {
        let draft = crate::bibtex::Entry {
            etype: etype.to_string(),
            key: String::new(),
            fields: fields
                .iter()
                .map(|(k, v)| crate::bibtex::Field {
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
        let base = crate::bibtex::make_key(&draft, pattern);
        let taken_fn = |k: &str| taken.iter().any(|t| t == k);
        key = crate::bibtex::unique_key(&base, &taken_fn);
    }
    key
}

fn bib_fields_in(body: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = body.get("fields").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

fn bib_create_entry(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), true)?;
    let fields = bib_fields_in(body);
    let etype = body.get("type").and_then(Value::as_str).unwrap_or("misc");
    let pattern = bib_prefs(app)["key_pattern"]
        .as_str()
        .unwrap_or(crate::bibtex::DEFAULT_KEY_PATTERN)
        .to_string();
    let taken = ctx
        .db
        .entries
        .iter()
        .map(|e| e.key.clone())
        .collect::<Vec<_>>();
    let key = bib_with_key(
        &ctx.db,
        etype,
        body.get("key").and_then(Value::as_str),
        &fields,
        body.get("generate_key")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        &taken,
        &pattern,
    );
    if ctx.db.find(&key).is_some() {
        return Err(ApiError::new(
            409,
            format!("the key {key} is already in {}", ctx.path),
        ));
    }
    if !body.get("force").and_then(Value::as_bool).unwrap_or(false) {
        let duplicates: Vec<Value> = ctx
            .db
            .entries
            .iter()
            .filter_map(|e| {
                let r = crate::bibtex::is_duplicate(&fields, &e.as_dict());
                (!r.is_empty()).then(|| json!({ "key": e.key, "reason": r }))
            })
            .collect();
        if let Some(d) = duplicates.first() {
            // an object, so the SPA can name it and offer "add anyway"
            let message = format!(
                "looks like {} ({})",
                d["key"].as_str().unwrap_or_default(),
                d["reason"].as_str().unwrap_or_default()
            );
            return Ok(Out::Json(
                json!({ "detail": { "message": message, "duplicates": duplicates } }),
                409,
            ));
        }
    }
    let entry = crate::bibtex::build_entry(&ctx.db, etype, &key, &fields, None)
        .map_err(|e| ApiError::unprocessable(e.0))?;
    let text = crate::bibtex::append_entry(&ctx.db, &entry);
    bib_save(app, pid, &ctx.path, &text)?;
    let new = crate::bibtex::parse(&text);
    let e = new.find(&key);
    Ok(Out::created(json!({
        "file": ctx.path, "key": key, "content": text,
        "entry": e.map(|e| bib_entry_out(&new, e, &BTreeMap::new())).unwrap_or(Value::Null),
    })))
}

fn bib_update_entry(app: &App, pid: &str, key: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), false)?;
    let Some(old) = ctx.db.find(key) else {
        return Err(ApiError::not_found(&format!(
            "no entry {key} in {}",
            ctx.path
        )));
    };
    let fields = bib_fields_in(body);
    let etype = body.get("type").and_then(Value::as_str).unwrap_or("misc");
    let pattern = bib_prefs(app)["key_pattern"]
        .as_str()
        .unwrap_or(crate::bibtex::DEFAULT_KEY_PATTERN)
        .to_string();
    let generate = body
        .get("generate_key")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let wants_new = generate
        || body
            .get("key")
            .and_then(Value::as_str)
            .map(|k| !k.is_empty())
            .unwrap_or(false);
    let taken: Vec<String> = ctx
        .db
        .entries
        .iter()
        .filter(|e| e.key != old.key)
        .map(|e| e.key.clone())
        .collect();
    let new_key = if wants_new {
        bib_with_key(
            &ctx.db,
            etype,
            body.get("key").and_then(Value::as_str),
            &fields,
            generate,
            &taken,
            &pattern,
        )
    } else {
        old.key.clone()
    };
    if new_key != old.key {
        if let Some(other) = ctx.db.find(&new_key) {
            if other.key != old.key {
                return Err(ApiError::new(
                    409,
                    format!("the key {new_key} is already in {}", ctx.path),
                ));
            }
        }
    }
    let entry = crate::bibtex::build_entry(&ctx.db, etype, &new_key, &fields, Some(old))
        .map_err(|e| ApiError::unprocessable(e.0))?;
    let text = crate::bibtex::replace_entry(&ctx.db, &old.key, &entry)
        .map_err(|e| ApiError::unprocessable(e.0))?;
    bib_save(app, pid, &ctx.path, &text)?;
    let mut renames = BTreeMap::new();
    if new_key != old.key
        && body
            .get("rename_citations")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    {
        renames.insert(old.key.clone(), new_key.clone());
    }
    let changed = bib_rename_in_tex(app, pid, &ctx.files, &renames);
    let new = crate::bibtex::parse(&text);
    let e = new.find(&new_key);
    Ok(Out::ok(json!({
        "file": ctx.path, "key": new_key, "content": text,
        "entry": e.map(|e| bib_entry_out(&new, e, &BTreeMap::new())).unwrap_or(Value::Null),
        "changed_files": changed,
    })))
}

fn bib_delete_entry(app: &App, pid: &str, key: &str, file: Option<&str>) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, file, false)?;
    let text = crate::bibtex::delete_entry(&ctx.db, key).map_err(|e| ApiError::new(404, e.0))?;
    bib_save(app, pid, &ctx.path, &text)?;
    Ok(Out::ok(json!({ "file": ctx.path, "content": text })))
}

fn bib_update_entry_source(app: &App, pid: &str, key: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), false)?;
    let Some(old) = ctx.db.find(key) else {
        return Err(ApiError::not_found(&format!(
            "no entry {key} in {}",
            ctx.path
        )));
    };
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    let one = crate::bibtex::parse(source);
    if let Some((line, msg)) = one.errors.first() {
        return Err(ApiError::unprocessable(format!("line {line}: {msg}")));
    }
    if one.entries.len() != 1 {
        return Err(ApiError::unprocessable(
            "the source must hold exactly one entry",
        ));
    }
    let e = &one.entries[0];
    if e.key != old.key {
        if let Some(other) = ctx.db.find(&e.key) {
            if other.key != old.key {
                return Err(ApiError::new(
                    409,
                    format!("the key {} is already in {}", e.key, ctx.path),
                ));
            }
        }
    }
    let text = format!(
        "{}{}{}",
        &ctx.db.text[..old.start],
        &source[e.start..e.end],
        &ctx.db.text[old.end..]
    );
    bib_save(app, pid, &ctx.path, &text)?;
    let mut renames = BTreeMap::new();
    if e.key != old.key
        && body
            .get("rename_citations")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    {
        renames.insert(old.key.clone(), e.key.clone());
    }
    let changed = bib_rename_in_tex(app, pid, &ctx.files, &renames);
    let new = crate::bibtex::parse(&text);
    let out_e = new.find(&e.key);
    Ok(Out::ok(json!({
        "file": ctx.path, "key": e.key, "content": text,
        "entry": out_e.map(|x| bib_entry_out(&new, x, &BTreeMap::new())).unwrap_or(Value::Null),
        "changed_files": changed,
    })))
}

fn bib_import(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), true)?;
    let mut incoming: Vec<(String, String, BTreeMap<String, String>)> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    if let Some(text) = body.get("text").and_then(Value::as_str) {
        let src = crate::bibtex::parse(text);
        errors = src
            .errors
            .iter()
            .map(|(l, m)| json!({ "line": l, "message": m }))
            .collect();
        for e in &src.entries {
            let mut vals = BTreeMap::new();
            for f in &e.fields {
                let v = if f.name == "month" {
                    f.value.clone()
                } else {
                    crate::bibtex::resolve(&f.value, &src.strings)
                };
                vals.insert(f.name.clone(), v);
            }
            incoming.push((e.etype.clone(), e.key.clone(), vals));
        }
    }
    if let Some(cands) = body.get("candidates").and_then(Value::as_array) {
        for c in cands.iter().take(200) {
            let mut vals = BTreeMap::new();
            if let Some(fields) = c.get("fields").and_then(Value::as_object) {
                for (k, v) in fields {
                    if let Some(s) = v.as_str() {
                        if !s.is_empty() {
                            vals.insert(k.to_lowercase(), s.to_string());
                        }
                    }
                }
            }
            incoming.push((
                c.get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("misc")
                    .to_string(),
                c.get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                vals,
            ));
        }
    }
    if incoming.is_empty() && errors.is_empty() {
        return Err(ApiError::unprocessable("nothing to import"));
    }
    let duplicates_mode = body
        .get("duplicates")
        .and_then(Value::as_str)
        .unwrap_or("skip");
    let mut added: Vec<String> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    // `(key, fields)` of the file's entries, then of those added by this import
    let mut existing: Vec<(String, BTreeMap<String, String>)> = ctx
        .db
        .entries
        .iter()
        .map(|e| (e.key.clone(), e.as_dict()))
        .collect();
    let mut keys = ctx
        .db
        .entries
        .iter()
        .map(|e| e.key.clone())
        .collect::<Vec<String>>();
    let mut text = ctx.db.text.clone();
    let pattern = bib_prefs(app)["key_pattern"]
        .as_str()
        .unwrap_or(crate::bibtex::DEFAULT_KEY_PATTERN)
        .to_string();
    for (etype, key, vals) in incoming {
        let dup = existing.iter().find_map(|(key, ex)| {
            let r = crate::bibtex::is_duplicate(&vals, ex);
            (!r.is_empty()).then(|| (key.clone(), r))
        });
        if let Some((dup_key, reason)) = dup {
            if duplicates_mode != "add" {
                skipped.push(json!({
                    "key": key,
                    "title": crate::bibtex::latex_to_text(vals.get("title").map(|s| s.as_str()).unwrap_or("")),
                    "duplicate_of": dup_key,
                    "reason": reason,
                }));
                continue;
            }
        }
        let draft = crate::bibtex::Entry {
            etype: etype.clone(),
            key: key.clone(),
            fields: vals
                .iter()
                .map(|(k, v)| crate::bibtex::Field {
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
        let key_ok = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_:./+-".contains(c));
        let base = if key_ok {
            key.clone()
        } else {
            crate::bibtex::make_key(&draft, &pattern)
        };
        let taken_fn = |k: &str| keys.iter().any(|t| t == k);
        let k = crate::bibtex::unique_key(&base, &taken_fn);
        let cur = crate::bibtex::parse(&text);
        match crate::bibtex::build_entry(&cur, &etype, &k, &vals, None) {
            Ok(entry) => {
                text = crate::bibtex::append_entry(&cur, &entry);
                keys.push(k.clone());
                existing.push((k.clone(), vals));
                added.push(k);
            }
            Err(e) => errors.push(json!({ "line": 0, "message": format!("{}: {}", if key.is_empty() { vals.get("title").map(|t| t.chars().take(40).collect::<String>()).unwrap_or_default() } else { key.clone() }, e.0) })),
        }
    }
    if !added.is_empty() {
        bib_save(app, pid, &ctx.path, &text)?;
    }
    Ok(Out::ok(
        json!({ "file": ctx.path, "added": added, "skipped": skipped, "errors": errors, "content": text }),
    ))
}

fn bib_cleanup(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), false)?;
    let actions: Vec<String> = body
        .get("actions")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| {
            crate::bibtex::CLEANUPS
                .iter()
                .map(|(k, _)| k.to_string())
                .collect()
        });
    let valid: Vec<&str> = crate::bibtex::CLEANUPS.iter().map(|(k, _)| *k).collect();
    let bad: Vec<&String> = actions
        .iter()
        .filter(|a| !valid.contains(&a.as_str()))
        .collect();
    if !bad.is_empty() {
        return Err(ApiError::unprocessable(format!(
            "unknown cleanup: {}",
            bad.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let want_keys: Option<Vec<String>> = body.get("keys").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    });
    let mut changed: Vec<String> = Vec::new();
    let mut text = ctx.db.text.clone();
    for e in &ctx.db.entries {
        if let Some(wk) = &want_keys {
            if !wk.contains(&e.key) {
                continue;
            }
        }
        let cur = crate::bibtex::parse(&text);
        let Some(ce) = cur.find(&e.key) else { continue };
        let vals = crate::bibtex::cleanup_values(ce, &actions);
        if vals == ce.as_dict() {
            continue;
        }
        if let Ok(ne) = crate::bibtex::build_entry(&cur, &ce.etype, &ce.key, &vals, Some(ce)) {
            if let Ok(t) = crate::bibtex::replace_entry(&cur, &ce.key, &ne) {
                text = t;
                changed.push(e.key.clone());
            }
        }
    }
    if !changed.is_empty() {
        bib_save(app, pid, &ctx.path, &text)?;
    }
    Ok(Out::ok(
        json!({ "file": ctx.path, "changed": changed, "content": text }),
    ))
}

fn bib_regenerate_keys(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), false)?;
    let pattern = body
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            bib_prefs(app)["key_pattern"]
                .as_str()
                .unwrap_or(crate::bibtex::DEFAULT_KEY_PATTERN)
                .to_string()
        });
    let want_keys: Option<Vec<String>> = body.get("keys").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    });
    let is_target = |e: &crate::bibtex::Entry| {
        want_keys
            .as_ref()
            .map(|w| w.contains(&e.key))
            .unwrap_or(true)
    };
    let mut taken: Vec<String> = ctx
        .db
        .entries
        .iter()
        .filter(|e| !is_target(e))
        .map(|e| e.key.clone())
        .collect();
    // by entry position, not key: duplicate keys stay distinct entries
    let mut new_keys = BTreeMap::new();
    let mut renames = BTreeMap::new();
    let mut cite_renames = BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    for (i, e) in ctx.db.entries.iter().enumerate() {
        // `\cite{k}` means the first entry keyed `k`
        let first = seen.insert(e.key.as_str());
        if !is_target(e) {
            continue;
        }
        let base = crate::bibtex::make_key(e, &pattern);
        let taken_fn = |k: &str| taken.iter().any(|t| t.eq_ignore_ascii_case(k));
        let nk = crate::bibtex::unique_key(&base, &taken_fn);
        if !crate::bibtex::valid_key(&nk) {
            return Err(ApiError::unprocessable(format!(
                "the pattern gives the key '{nk}', which may only use letters, digits and _ : . / + -"
            )));
        }
        taken.push(nk.clone());
        if nk != e.key {
            renames.entry(e.key.clone()).or_insert_with(|| nk.clone());
            if first && !e.key.is_empty() {
                cite_renames.insert(e.key.clone(), nk.clone());
            }
            new_keys.insert(i, nk);
        }
    }
    if body
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(Out::ok(
            json!({ "file": ctx.path, "renamed": renames, "pattern": pattern }),
        ));
    }
    let text = crate::bibtex::rekey_entries(&ctx.db, &new_keys);
    if !new_keys.is_empty() {
        bib_save(app, pid, &ctx.path, &text)?;
    }
    let changed = if cite_renames.is_empty()
        || !body
            .get("rename_citations")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    {
        json!({})
    } else {
        bib_rename_in_tex(app, pid, &ctx.files, &cite_renames)
    };
    Ok(Out::ok(
        json!({ "file": ctx.path, "renamed": renames, "content": text, "changed_files": changed }),
    ))
}

fn bib_merge(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, body.get("file").and_then(Value::as_str), false)?;
    let keep_key = body.get("keep").and_then(Value::as_str).unwrap_or("");
    let Some(keep) = ctx.db.find(keep_key) else {
        return Err(ApiError::not_found(&format!("no entry {keep_key}")));
    };
    let remove: Vec<String> = body
        .get("remove")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut others = Vec::new();
    for k in remove.iter().filter(|k| k.as_str() != keep_key) {
        match ctx.db.find(k) {
            Some(o) => others.push(o.key.clone()),
            None => return Err(ApiError::not_found("an entry to merge is missing")),
        }
    }
    let mut vals = keep.as_dict();
    let mut conflicts: Vec<String> = Vec::new();
    for k in &others {
        if let Some(o) = ctx.db.find(k) {
            let (v, c) = crate::bibtex::merge_values(&vals, &o.as_dict());
            vals = v;
            conflicts.extend(c);
        }
    }
    if let Some(f) = body.get("fields").and_then(Value::as_object) {
        vals = f
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect();
    }
    let ne = crate::bibtex::build_entry(&ctx.db, &keep.etype, &keep.key, &vals, Some(keep))
        .map_err(|e| ApiError::unprocessable(e.0))?;
    let mut text = crate::bibtex::replace_entry(&ctx.db, &keep.key, &ne)
        .map_err(|e| ApiError::unprocessable(e.0))?;
    for k in &others {
        let cur = crate::bibtex::parse(&text);
        if let Ok(t) = crate::bibtex::delete_entry(&cur, k) {
            text = t;
        }
    }
    bib_save(app, pid, &ctx.path, &text)?;
    let mut renames = BTreeMap::new();
    for k in &others {
        renames.insert(k.clone(), keep.key.clone());
    }
    let changed = bib_rename_in_tex(app, pid, &ctx.files, &renames);
    let mut unique_conflicts: Vec<String> = conflicts.clone();
    unique_conflicts.sort();
    unique_conflicts.dedup();
    Ok(Out::ok(
        json!({ "file": ctx.path, "content": text, "conflicts": unique_conflicts, "changed_files": changed }),
    ))
}

/// `GET /api/projects/{id}/bib/entries/{key}/fetch` — field-by-field diff with
/// the online record.
fn bib_fetch_entry(app: &App, pid: &str, key: &str, file: Option<&str>) -> Result<Out, ApiError> {
    let ctx = bib_load(app, pid, file, false)?;
    let Some(e) = ctx.db.find(key) else {
        return Err(ApiError::not_found(&format!("no entry {key}")));
    };
    let doi = crate::bibtex::clean_doi(&e.get("doi"));
    let ax = crate::bibtex::arxiv_id(e);
    let isbn: String = e
        .get("isbn")
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'x' | 'X'))
        .collect();
    let found = if !doi.is_empty() {
        crate::bibfetch::by_doi(&doi)
    } else if !ax.is_empty() {
        crate::bibfetch::by_arxiv(&ax)
    } else if !isbn.is_empty() {
        crate::bibfetch::by_isbn(&isbn)
    } else {
        return Err(ApiError::new(
            422,
            "the entry has no DOI, arXiv id or ISBN to look up",
        ));
    };
    let items = found.map_err(|er| ApiError::new(502, er.0))?;
    let Some(first) = items.first() else {
        return Err(ApiError::new(404, "no online record found"));
    };
    Ok(Out::ok(bib_fetch_diff(e, first)))
}

/// The fetch panel's shape: the online candidate and the fields it would
/// change (`current` as in the file, `fetched` from the record).
fn bib_fetch_diff(e: &crate::bibtex::Entry, online: &Value) -> Value {
    let mut diff: Vec<Value> = Vec::new();
    for (k, v) in online["fields"].as_object().into_iter().flatten() {
        let current = e.get(k);
        let fetched = v.as_str().unwrap_or("");
        if fetched.trim().is_empty() || current.trim() == fetched.trim() {
            continue;
        }
        diff.push(json!({ "field": k, "current": current, "fetched": fetched }));
    }
    json!({
        "key": e.key,
        "candidate": online,
        "type": online["type"],
        "current_type": e.etype,
        "diff": diff,
    })
}

fn summary_value(data: &[u8]) -> Result<Value, ApiError> {
    crate::wordtemplates::styles_summary(data).map_err(|e| ApiError::new(422, e.to_string()))
}

fn templates_list(query: &str) -> Result<Out, ApiError> {
    let mut items = crate::wordtemplates::list_builtins();
    if query_get(query, "summaries").as_deref() == Some("true") {
        for t in items.iter_mut() {
            let id = t["id"].as_str().unwrap_or_default().to_string();
            if let Ok(data) = crate::wordtemplates::template_docx(&id) {
                if let Ok(sum) = crate::wordtemplates::styles_summary(&data) {
                    t.as_object_mut().unwrap().insert("summary".into(), sum);
                }
            }
        }
    }
    Ok(Out::ok(json!({
        "templates": items,
        "render": crate::pagerender::available(),
        "styles": crate::wordtemplates::ENGINE_STYLES
            .iter()
            .map(|s| json!({ "id": s, "label": crate::wordtemplates::style_label(s) }))
            .collect::<Vec<_>>(),
    })))
}

fn builtin_template_styles(tid: &str) -> Result<Out, ApiError> {
    let data =
        crate::wordtemplates::template_docx(tid).map_err(|e| ApiError::new(404, e.to_string()))?;
    Ok(Out::ok(summary_value(&data)?))
}

fn builtin_template_download(tid: &str) -> Result<Out, ApiError> {
    let data =
        crate::wordtemplates::template_docx(tid).map_err(|e| ApiError::new(404, e.to_string()))?;
    let name = if tid == crate::wordtemplates::DEFAULT_ID {
        "tex2word-default".to_string()
    } else {
        let spec = crate::wordtemplates::builtin_by_id(tid)
            .ok_or_else(|| ApiError::not_found("template"))?;
        let cleaned: String = spec
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        cleaned.trim_matches('-').to_string()
    };
    Ok(Out::Raw {
        body: data,
        mime: crate::store::DOCX_MIME.into(),
        filename: Some(format!(
            "{}-template.docx",
            if name.is_empty() {
                tid.to_string()
            } else {
                name
            }
        )),
        status: 200,
    })
}

fn render_pages(data: &[u8], body: &Value) -> Result<Out, ApiError> {
    let max_pages = body
        .get("max_pages")
        .and_then(Value::as_i64)
        .unwrap_or(2)
        .clamp(1, crate::pagerender::MAX_PAGES);
    match crate::pagerender::render(data, max_pages, 72, 90) {
        Ok(v) => Ok(Out::ok(v)),
        Err(e) => {
            let code = if !crate::pagerender::available() {
                501
            } else {
                502
            };
            Err(ApiError::new(code, e.to_string()))
        }
    }
}

/// `Ok((path, docx bytes))` for a project's own `.docx` template.
fn project_template_docx(app: &App, pid: &str, path: &str) -> Result<(String, Vec<u8>), ApiError> {
    let found = app
        .workspace
        .file(pid, path)
        .ok_or_else(|| ApiError::not_found("template"))?
        .filter(|(is_binary, _)| *is_binary)
        .ok_or_else(|| ApiError::not_found("template"))?;
    Ok((path.to_string(), found.1))
}

fn project_templates(app: &App, pid: &str) -> Result<Out, ApiError> {
    let files = app
        .workspace
        .file_list(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let mut out: Vec<Value> = Vec::new();
    for f in &files {
        let path = f["path"].as_str().unwrap_or_default();
        if f["is_binary"].as_bool().unwrap_or(false) && path.to_lowercase().ends_with(".docx") {
            let mut item = json!({
                "path": path,
                "name": path.rsplit('/').next().unwrap_or(path).trim_end_matches(".docx"),
            });
            if let Some((true, data)) = app.workspace.file(pid, path).flatten() {
                match crate::wordtemplates::styles_summary(&data) {
                    Ok(s) => {
                        let normal = &s["styles"]["Normal"];
                        let obj = item.as_object_mut().unwrap();
                        obj.insert("page".into(), s["page"]["size"].clone());
                        obj.insert("font".into(), normal["font"].clone());
                        obj.insert("size".into(), normal["size"].clone());
                        obj.insert(
                            "warnings".into(),
                            Value::from(s["warnings"].as_array().map(|w| w.len()).unwrap_or(0)),
                        );
                    }
                    Err(_) => {
                        item.as_object_mut()
                            .unwrap()
                            .insert("error".into(), json!("not a readable Word file"));
                    }
                }
            }
            out.push(item);
        }
    }
    out.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(Out::ok(Value::Array(out)))
}

/// `POST /api/projects/{id}/render` — the converted document as page images.
fn project_render(app: &App, pid: &str, body: &Value) -> Result<Out, ApiError> {
    let project = store(app)
        .meta(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let options = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    app.workspace.flush(pid);
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let main_path = project["main_path"]
        .as_str()
        .unwrap_or("main.tex")
        .to_string();
    let main = effective_main(
        &files,
        &main_path,
        body.get("main_path").and_then(Value::as_str),
    );
    let assets = app.workspace.assets_vec(pid).unwrap_or_default();
    let max_pages = body
        .get("max_pages")
        .and_then(Value::as_i64)
        .unwrap_or(3)
        .clamp(1, crate::pagerender::MAX_PAGES);
    let (docx, _report) = crate::service::convert_project(&files, &main, &options, &assets)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    match crate::pagerender::render(&docx, max_pages, 72, 90) {
        Ok(v) => Ok(Out::ok(v)),
        Err(e) => {
            let code = if !crate::pagerender::available() {
                501
            } else {
                502
            };
            Err(ApiError::new(code, e.to_string()))
        }
    }
}

/// `POST /api/markdown/to-tex` — the Markdown file-import preview.
fn markdown_to_tex(body: &Value) -> Result<Out, ApiError> {
    let markdown = body.get("markdown").and_then(Value::as_str).unwrap_or("");
    if markdown.trim().is_empty() {
        return Err(ApiError::unprocessable("markdown is empty"));
    }
    let title = body.get("title").and_then(Value::as_str);
    Ok(Out::ok(
        json!({ "latex": crate::ingest::markdown_to_latex(markdown, title) }),
    ))
}

fn import_limits(app: &App) -> (u64, u64) {
    let cfg = app.config.read();
    (
        cfg.imports.max_archive_bytes(),
        cfg.imports.max_archive_files,
    )
}

fn store_assets(app: &App, project_id: &str, assets: &std::collections::BTreeMap<String, Vec<u8>>) {
    if assets.is_empty() {
        return;
    }
    let st = ProjectStore::new(app.db.clone());
    for (path, blob) in assets {
        let _ = st.put_binary(project_id, path, blob);
    }
    // bulk DB write: any cached entry for this project is now stale
    app.workspace.invalidate(project_id);
}

/// Map an ingest error to the upstream HTTP semantics.
fn ingest_err(e: &(dyn std::error::Error + 'static)) -> ApiError {
    if let Some(too_large) = e.downcast_ref::<crate::ingest::IngestTooLarge>() {
        return ApiError::new(413, too_large.0.clone());
    }
    if let Some(ing) = e.downcast_ref::<crate::ingest::IngestError>() {
        // bad id is the caller's fault (422); a download/unpack failure is 502
        let code = if ing.0.contains("valid arXiv id") {
            422
        } else {
            502
        };
        return ApiError::new(code, ing.0.clone());
    }
    ApiError::unprocessable(e.to_string())
}

/// `POST /api/projects/import/markdown` — markdown → LaTeX project.
fn import_markdown(app: &App, body: &Value, user: Option<&str>) -> Result<Out, ApiError> {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let markdown = body.get("markdown").and_then(Value::as_str).unwrap_or("");
    let files = crate::ingest::from_markdown(name, markdown)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let st = ProjectStore::new(app.db.clone());
    let mut project = st
        .create(
            name,
            Some("markdown"),
            Some("main.tex"),
            Some(&files_json(&files)),
        )
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    assign_owner(app, &mut project, user);
    Ok(Out::created(project))
}

/// `POST /api/projects/import/arxiv` — fetch + unpack an arXiv source bundle.
fn import_arxiv(app: &App, body: &Value, user: Option<&str>) -> Result<Out, ApiError> {
    let arxiv_id = body.get("arxiv_id").and_then(Value::as_str).unwrap_or("");
    let (max_bytes, max_files) = import_limits(app);
    let (norm, files, assets, main) = crate::ingest::from_arxiv(arxiv_id, max_bytes, max_files)
        .map_err(|e| ingest_err(e.as_ref()))?;
    let st = ProjectStore::new(app.db.clone());
    let project = st
        .create(
            &format!("arXiv:{norm}"),
            Some("arxiv"),
            Some(&main),
            Some(&files_json(&files)),
        )
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mut project = project;
    assign_owner(app, &mut project, user);
    let pid = project["id"].as_str().unwrap().to_string();
    store_assets(app, &pid, &assets);
    Ok(Out::created(st.get(&pid).unwrap_or(project)))
}

/// `POST /api/projects/import/archive` — uploaded `.zip`/`.tar(.gz)`.
fn import_archive(app: &App, body: &Value, user: Option<&str>) -> Result<Out, ApiError> {
    let mp = multipart(body).ok_or_else(|| ApiError::new(422, "multipart file required"))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(mp.data_b64.as_deref().unwrap_or_default())
        .map_err(|e| ApiError::new(422, format!("bad upload: {e}")))?;
    let (max_bytes, max_files) = import_limits(app);
    let name = mp
        .extra
        .as_ref()
        .and_then(|e| e.get("name"))
        .and_then(Value::as_str);
    let (proj_name, files, assets, main) =
        crate::ingest::from_archive(name, &mp.filename, &bytes, max_bytes, max_files)
            .map_err(|e| ingest_err(e.as_ref()))?;
    let st = ProjectStore::new(app.db.clone());
    let project = st
        .create(
            &proj_name,
            Some("tex"),
            Some(&main),
            Some(&files_json(&files)),
        )
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mut project = project;
    assign_owner(app, &mut project, user);
    let pid = project["id"].as_str().unwrap().to_string();
    store_assets(app, &pid, &assets);
    Ok(Out::created(st.get(&pid).unwrap_or(project)))
}

/// `POST /api/preview` — single-source preview (no session, no source map).
fn preview_source(body: &Value) -> Result<Out, ApiError> {
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    let options = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    service::check_source(source).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    // an empty directory, not the process's own, for `\input` to resolve in
    let base = service::ScratchDir::new("tw-preview-");
    let base = base.path().display().to_string();
    let (mut doc, mut report) = match tex2word_frontend::parser::parse_document(source, &base, None)
    {
        Ok((mut d, mut r)) => {
            tex2word_ir::crossref::resolve_crossrefs(&mut d, &mut r);
            (d, r)
        }
        Err(e) => return Err(ApiError::unprocessable(format!("conversion failed: {e}"))),
    };
    if source.trim().is_empty() {
        return Err(ApiError::unprocessable("source is empty"));
    }
    let _ = &mut doc;
    let mut data =
        crate::preview::render_document(&doc, options.number_by_section, None, None, None, None);
    data.as_object_mut()
        .unwrap()
        .insert("report".into(), service::report_to_dict(&report));
    Ok(Out::ok(data))
}

fn percent_encode_path(p: &str) -> String {
    let mut out = String::new();
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `POST /api/projects/{id}/preview` — the live preview engine.
fn preview_project(app: &App, project_id: &str, body: &Value) -> Result<Out, ApiError> {
    let st = ProjectStore::new(app.db.clone());
    let project = st
        .meta(project_id)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let options = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let files = app
        .workspace
        .file_map(project_id)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let main_path = project["main_path"]
        .as_str()
        .unwrap_or("main.tex")
        .to_string();
    let main = effective_main(
        &files,
        &main_path,
        body.get("main_path").and_then(Value::as_str),
    );
    if !files.contains_key(&main) {
        return Err(ApiError::unprocessable(format!(
            "main file '{main}' is not in the project"
        )));
    }
    service::check_project_sources(&files, &BTreeMap::new(), &main)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("full");
    let base_rev = body.get("base_rev").and_then(Value::as_u64);
    let csl = options
        .csl
        .clone()
        .filter(|c| files.contains_key(c) && c.to_lowercase().ends_with(".csl"))
        .unwrap_or_default();
    let pid = project_id.to_string();
    let desktop = app.is_desktop();
    let asset = move |p: &str| -> String {
        let path = format!("/api/projects/{pid}/files/{}/raw", percent_encode_path(p));
        if desktop {
            // the Tauri webview has no HTTP origin; twasset:// routes to dispatch
            format!("twasset://localhost{path}")
        } else {
            path
        }
    };
    let assets = app.workspace.assets(project_id).unwrap_or_default();
    let fig_html = move |f: &tex2word_ir::Figure| -> Option<String> {
        crate::figures::figure_html(f, &assets, None, 150)
    };
    let mut data = crate::livepreview::shared_engine()
        .render(
            (project_id.to_string(), main.clone(), csl),
            &files,
            options.number_by_section,
            mode,
            base_rev,
            Some(&asset),
            Some(&fig_html),
            Some(&app.workspace),
        )
        .map_err(ApiError::unprocessable)?;
    data.as_object_mut()
        .unwrap()
        .insert("main_path".into(), json!(main));
    Ok(Out::ok(data))
}

/// The document root for a render/convert — `_effective_main`.
pub fn effective_main(
    files: &std::collections::BTreeMap<String, String>,
    main_path: &str,
    override_path: Option<&str>,
) -> String {
    if let Some(ov) = override_path {
        if let Some(content) = files.get(ov) {
            if is_root_source(content) {
                return ov.to_string();
            }
            if let Some(root) = including_root(files, ov, Some(main_path)) {
                return root;
            }
        }
    }
    main_path.to_string()
}

/// A root file whose `\input` graph reaches `target` (`prefer` first).
fn including_root(
    files: &std::collections::BTreeMap<String, String>,
    target: &str,
    prefer: Option<&str>,
) -> Option<String> {
    let mut roots: Vec<&String> = files
        .iter()
        .filter(|(p, t)| p.ends_with(".tex") && is_root_source(t))
        .map(|(p, _)| p)
        .collect();
    roots.sort_by_key(|p| {
        let not_preferred = prefer.map(|pr| p.as_str() != pr).unwrap_or(true);
        (not_preferred, p.to_string())
    });
    for r in roots {
        if input_reaches(files, r, target, 20) {
            return Some(r.clone());
        }
    }
    None
}

/// Does `start`'s `\input`/`\include` graph reach `target` within `depth`?
fn input_reaches(
    files: &std::collections::BTreeMap<String, String>,
    start: &str,
    target: &str,
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    let Some(text) = files.get(start) else {
        return false;
    };
    for name in input_targets(text) {
        let mut cand = name.clone();
        if !files.contains_key(&cand) {
            cand.push_str(".tex");
        }
        if cand == target {
            return true;
        }
        if input_reaches(files, &cand, target, depth - 1) {
            return true;
        }
    }
    false
}

/// Extract `\input{..}` / `\include{..}` argument names.
fn input_targets(text: &str) -> Vec<String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 7 < bytes.len() {
        if bytes[i] == '\\' && (bytes[i + 1] == 'i') {
            let word: String = bytes[i + 1..(i + 8).min(bytes.len())].iter().collect();
            let is_input = word.starts_with("input") && !word.starts_with("inputenc");
            let is_include = word.starts_with("include") && !word.starts_with("includegraphics");
            if is_input || is_include {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphabetic()) {
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == '{' {
                    let mut k = j + 1;
                    let mut name = String::new();
                    while k < bytes.len() && bytes[k] != '}' {
                        name.push(bytes[k]);
                        k += 1;
                    }
                    if !name.trim().is_empty() {
                        out.push(name.trim().to_string());
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn convert_project_common(
    app: &App,
    project_id: &str,
    body: &Value,
) -> Result<
    (
        std::collections::BTreeMap<String, String>,
        std::collections::BTreeMap<String, Vec<u8>>,
        String,
        ConvertOptions,
        String,
    ),
    ApiError,
> {
    let st = ProjectStore::new(app.db.clone());
    let project = st
        .meta(project_id)
        .ok_or_else(|| ApiError::not_found("project"))?;
    // compile is a durability trigger: checkpoint the working set, and the
    // compile itself records a milestone snapshot (S2)
    app.workspace.flush(project_id);
    let _ = crate::snapshot::SnapshotStore::new(app.db.clone())
        .create(&app.workspace, project_id, "compile", "")
        .map_err(ApiError::unprocessable)?;
    let options = ConvertOptions::from_payload(body.get("options"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let files = app
        .workspace
        .file_map(project_id)
        .ok_or_else(|| ApiError::not_found("project"))?;
    let main_path = project["main_path"]
        .as_str()
        .unwrap_or("main.tex")
        .to_string();
    let main = effective_main(
        &files,
        &main_path,
        body.get("main_path").and_then(Value::as_str),
    );
    let assets = app.workspace.assets_vec(project_id).unwrap_or_default();
    let filename = safe_filename(
        body.get("filename")
            .and_then(Value::as_str)
            .or_else(|| project["name"].as_str()),
        "document.docx",
    );
    Ok((files, assets, main, options, filename))
}

fn convert_project_sync(
    app: &App,
    project_id: &str,
    body: &Value,
    user: Option<&str>,
) -> Result<Out, ApiError> {
    let (files, assets, main, options, filename) = convert_project_common(app, project_id, body)?;
    let (docx, report) = service::convert_project(&files, &main, &options, &assets)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    Ok(convert_response_with(app, docx, filename, report, user))
}

fn convert_project_async(
    app: &App,
    project_id: &str,
    body: &Value,
    user: Option<&str>,
) -> Result<Out, ApiError> {
    let (files, assets, main, options, filename) = convert_project_common(app, project_id, body)?;
    let jobs = JobStore::new(app.db.clone());
    let job = jobs.create("convert_project", Some(project_id), &filename);
    let job_id = job["id"].as_str().unwrap().to_string();
    let db = app.db.clone();
    let worker_id = job_id.clone();
    let owner = user.map(str::to_string);
    if let Some(owner) = &owner {
        jobs.set_owner(&job_id, owner);
    }
    app.queue.submit(move || {
        let jobs = JobStore::new(db.clone());
        let store = ArtifactStore::new(db.clone());
        jobs.set_running(&worker_id);
        match service::convert_project(&files, &main, &options, &assets) {
            Ok((docx, report)) => {
                let art = store.put(&docx, &filename, DOCX_MIME);
                if let Some(owner) = &owner {
                    store.set_owner(&art, owner);
                }
                jobs.set_done(&worker_id, &art, &report);
            }
            Err(e) => jobs.set_error(&worker_id, &e.to_string()),
        }
    });
    Ok(Out::ok(json!({ "job_id": job_id, "status": "queued", "status_url": format!("/api/jobs/{job_id}") }))
        .with_status(202))
}

/// `POST /api/to-latex` — multipart docx upload → `{latex}`.
fn to_latex(body: &Value) -> Result<Out, ApiError> {
    let mp = multipart(body).ok_or_else(|| ApiError::new(422, "multipart file required"))?;
    let data = mp.data_b64.unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .map_err(|e| ApiError::new(422, format!("bad upload: {e}")))?;
    let latex =
        service::recover_latex(&bytes).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    Ok(Out::ok(json!({ "latex": latex })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_snapshots_stale_puts_merge_or_conflict() {
        let app = crate::App::test_app();
        let mut files = serde_json::Map::new();
        files.insert("main.tex".to_string(), json!("a\nb\nc\n"));
        let p = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "p", "files": files }),
        )
        .unwrap();
        let Out::Json(p, _) = p else { panic!() };
        let pid = p["id"].as_str().unwrap().to_string();

        let file_hash = |app: &crate::App| -> String {
            let d = dispatch(app, "GET", &format!("/api/projects/{pid}"), Value::Null).unwrap();
            let Out::Json(d, _) = d else { panic!() };
            d["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == "main.tex")
                .unwrap()["hash"]
                .as_str()
                .unwrap()
                .to_string()
        };

        // explicit save → flush + a `save` snapshot. Like the SPA, the
        // client's base becomes the response hash (which the snapshot holds).
        let h0 = file_hash(&app);
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "a\nb2\nc\n", "snapshot": true, "base_hash": h0 }),
        )
        .unwrap();
        let Out::Json(r, _) = r else { panic!() };
        assert!(r["hash"].is_string());
        let client_base = r["hash"].as_str().unwrap().to_string();
        {
            let conn = app.db.conn.lock();
            let saves: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM snapshots WHERE project_id = ?1 AND kind = 'save'",
                    rusqlite::params![pid],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(saves, 1, "explicit save created a snapshot");
        }

        // another writer changes line 2 under us (normal write, base matches)
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "a\nb2x\nc\n", "base_hash": client_base }),
        )
        .unwrap();
        let Out::Json(_, _) = r else { panic!() };

        // stale disjoint edit → auto-merge: base (from snapshot history) is
        // "a\nb2\nc\n", ours changes line 1, theirs changed line 2
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "a1\nb2\nc\n", "base_hash": client_base }),
        )
        .unwrap();
        let Out::Json(r, _) = r else { panic!() };
        assert_eq!(r["merged"], true, "disjoint stale edits auto-merge: {r}");
        assert_eq!(r["content"], "a1\nb2x\nc\n");

        // stale OVERLAPPING edit → 409: the merged state is snapshotted
        // ('merge'), another writer changes line 1, then we also change
        // line 1 from the same base
        let merged_base = file_hash(&app);
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "aZ\nb2x\nc\n", "base_hash": merged_base }),
        )
        .unwrap();
        let Out::Json(_, _) = r else { panic!() };
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "a1X\nb2x\nc\n", "base_hash": merged_base }),
        );
        assert_eq!(
            r.unwrap_err().status,
            409,
            "both sides changed line 1 → chooser"
        );

        // force resolves it
        let r = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "mine!\n", "base_hash": merged_base, "force": true }),
        )
        .unwrap();
        let Out::Json(r, _) = r else { panic!() };
        assert_eq!(r["content"], "mine!\n");
    }

    #[test]
    fn snapshot_route_dedups_and_restricts_kinds() {
        let app = crate::App::test_app();
        let mut files = serde_json::Map::new();
        files.insert("main.tex".to_string(), json!("x"));
        let p = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "p", "files": files }),
        )
        .unwrap();
        let Out::Json(p, _) = p else { panic!() };
        let pid = p["id"].as_str().unwrap().to_string();
        let path = format!("/api/projects/{pid}/snapshot");

        let a = dispatch(
            &app,
            "POST",
            &path,
            json!({ "kind": "switch-file", "note": "main.tex" }),
        )
        .unwrap();
        let b = dispatch(
            &app,
            "POST",
            &path,
            json!({ "kind": "switch-file", "note": "main.tex" }),
        )
        .unwrap();
        let (Out::Json(a, sa), Out::Json(b, sb)) = (a, b) else {
            panic!()
        };
        assert_eq!(sa, 201);
        assert_eq!(sb, 200, "unchanged → deduped");
        assert_eq!(a["id"], b["id"]);

        assert_eq!(
            dispatch(&app, "POST", &path, json!({ "kind": "compile" }))
                .unwrap_err()
                .status,
            422
        );
    }

    #[test]
    fn snapshot_panel_api_list_diff_restore() {
        let app = crate::App::test_app();
        let mut files = serde_json::Map::new();
        files.insert("main.tex".to_string(), json!("v1\nline2\n"));
        let p = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "p", "files": files }),
        )
        .unwrap();
        let Out::Json(p, _) = p else { panic!() };
        let pid = p["id"].as_str().unwrap().to_string();

        // v1 snapshot (manual), then edit + save snapshot (v2)
        let s1 = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/snapshot"),
            json!({ "kind": "manual" }),
        )
        .unwrap();
        let Out::Json(s1, _) = s1 else { panic!() };
        dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "v2\nline2-changed\n", "snapshot": true }),
        )
        .unwrap();
        let s2 = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/snapshot"),
            json!({ "kind": "manual" }),
        )
        .unwrap();
        let Out::Json(s2, _) = s2 else { panic!() };

        // list: newest first, changed counts present
        let l = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/snapshots?limit=10"),
            Value::Null,
        )
        .unwrap();
        let Out::Json(l, _) = l else { panic!() };
        let arr = l.as_array().unwrap();
        // manual(v1), save(v2), manual(v2 again — milestones never dedup)
        assert_eq!(arr.len(), 3, "{l}");
        assert_eq!(arr[0]["id"], s2["id"]);
        assert_eq!(arr[1]["kind"], "save");
        assert_eq!(arr[2]["id"], s1["id"]);
        assert_eq!(
            arr[1]["changed"].as_i64(),
            Some(1),
            "the save changed one file"
        );
        assert_eq!(
            arr[0]["changed"].as_i64(),
            Some(0),
            "the trailing manual changed nothing"
        );

        // diff parent → s2: main.tex before/after
        let d = dispatch(
            &app,
            "GET",
            &format!(
                "/api/projects/{pid}/snapshots/diff?from={}&to={}",
                s1["id"].as_str().unwrap(),
                s2["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .unwrap();
        let Out::Json(d, _) = d else { panic!() };
        assert_eq!(d["files"].as_array().unwrap().len(), 1);
        assert_eq!(d["files"][0]["path"], "main.tex");
        assert_eq!(d["files"][0]["before"], "v1\nline2\n");
        assert_eq!(d["files"][0]["after"], "v2\nline2-changed\n");

        // diff vs head: unchanged since s2 → no files
        let d = dispatch(
            &app,
            "GET",
            &format!(
                "/api/projects/{pid}/snapshots/diff?from={}&to=head",
                s2["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .unwrap();
        let Out::Json(d, _) = d else { panic!() };
        assert_eq!(d["files"].as_array().unwrap().len(), 0);

        // file content resolved at s1 (CoW root)
        let f = dispatch(
            &app,
            "GET",
            &format!(
                "/api/projects/{pid}/snapshots/{}/file?path=main.tex",
                s1["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .unwrap();
        let Out::Json(f, _) = f else { panic!() };
        assert_eq!(f["content"], "v1\nline2\n");

        // restore s1: workspace + DB back to v1, restore snapshot recorded
        let r = dispatch(
            &app,
            "POST",
            &format!(
                "/api/projects/{pid}/snapshots/{}/restore",
                s1["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .unwrap();
        let Out::Json(r, _) = r else { panic!() };
        assert_eq!(r["kind"], "restore");
        let fm = app.workspace.file_map(&pid).unwrap();
        assert_eq!(fm.get("main.tex").unwrap(), "v1\nline2\n");
        let st = crate::projects::ProjectStore::new(app.db.clone());
        assert_eq!(st.file_map(&pid).get("main.tex").unwrap(), "v1\nline2\n");
    }

    /// An App with accounts on (test_app runs auth-disabled).
    fn auth_app() -> std::sync::Arc<crate::App> {
        let dir = std::env::temp_dir().join(format!("twcore-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::App::new(dir.join("t.db"), dir, crate::config::Config::default())
    }

    #[test]
    fn git_routes_end_to_end() {
        let app = crate::App::test_app();
        let pid = store(&app).create("Git Route", None, None, None).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        // unconfigured status
        let Out::Json(v, _) = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/git"),
            Value::Null,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(v["configured"], false);
        // init + commit + status + log + blame + gutter
        dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/git/init"),
            json!({ "remote_url": "" }),
        )
        .unwrap();
        app.workspace.write_text(&pid, "main.tex", "one\ntwo\n");
        dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/git/commit"),
            json!({ "message": "c1" }),
        )
        .unwrap();
        let Out::Json(st, _) = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/git"),
            Value::Null,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(st["dirty"], 0);
        assert_eq!(st["head"]["message"], "c1");
        let Out::Json(bl, _) = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/git/blame?path=main.tex"),
            Value::Null,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(bl["lines"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn project_export_zip_roundtrip() {
        let app = crate::App::test_app();
        let st = store(&app);
        let pid = st.create("Zip Demo", None, None, None).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        app.workspace.write_text(&pid, "main.tex", "hello zip");
        app.workspace.write_blob(&pid, "fig.png", &[1, 2, 3, 4]);
        let Out::Raw {
            body,
            mime,
            filename,
            status,
        } = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/export.zip"),
            serde_json::Value::Null,
        )
        .unwrap()
        else {
            panic!("expected raw");
        };
        assert_eq!(status, 200);
        assert_eq!(mime, "application/zip");
        assert_eq!(filename.unwrap(), "Zip Demo.zip");
        assert!(body.starts_with(b"PK"), "zip magic");
        // unzip and check both members made it
        let r = zip::ZipArchive::new(std::io::Cursor::new(&body)).unwrap();
        let names: Vec<String> = r.file_names().map(str::to_string).collect();
        assert!(
            names.contains(&"Zip Demo/main.tex".to_string()),
            "{names:?}"
        );
        assert!(names.contains(&"Zip Demo/fig.png".to_string()), "{names:?}");
        // unknown project -> 404
        assert_eq!(
            dispatch(
                &app,
                "GET",
                "/api/projects/nope/export.zip",
                serde_json::Value::Null
            )
            .unwrap_err()
            .status,
            404
        );
    }

    #[test]
    fn register_login_guard_roles_and_ownership() {
        let app = auth_app();
        // guest-era project exists before the first account
        let mut files = serde_json::Map::new();
        files.insert("main.tex".to_string(), json!("x"));
        let p0 = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "guest era", "files": files }),
        )
        .unwrap();
        let Out::Json(p0, _) = p0 else { panic!() };

        // pre-registration: config open, registration advertised
        let cfg = dispatch(&app, "GET", "/api/config", Value::Null).unwrap();
        let Out::Json(cfg, _) = cfg else { panic!() };
        assert_eq!(cfg["auth"]["registration"], true);

        // register (first user → admin, claims the guest-era project)
        let r = dispatch(
            &app,
            "POST",
            "/api/auth/register",
            json!({ "username": "owner", "password": "password123" }),
        )
        .unwrap();
        let Out::Json(r, _) = r else { panic!() };
        assert_eq!(r["user"]["role"], "admin");
        let token = r["token"].as_str().unwrap().to_string();

        // registration is closed now
        let r = dispatch(
            &app,
            "POST",
            "/api/auth/register",
            json!({ "username": "other", "password": "password123" }),
        );
        assert_eq!(r.unwrap_err().status, 403);

        // the guard: without a session everything but open routes 401s
        app.sessions.write().logout(None);
        let r = dispatch(&app, "GET", "/api/projects", Value::Null);
        assert_eq!(r.unwrap_err().status, 401);
        // with the token (header-style) it works, and the project was claimed
        let l = dispatch_with(&app, "GET", "/api/projects", Value::Null, Some(&token)).unwrap();
        let Out::Json(l, _) = l else { panic!() };
        assert_eq!(l.as_array().unwrap().len(), 1);
        assert_eq!(l[0]["owner"], "owner");

        // me + password change round-trip
        let me = dispatch_with(&app, "GET", "/api/auth/me", Value::Null, Some(&token)).unwrap();
        let Out::Json(me, _) = me else { panic!() };
        assert_eq!(me["user"]["username"], "owner");
        dispatch_with(
            &app,
            "POST",
            "/api/auth/password",
            json!({ "current": "password123", "new": "newpassword456" }),
            Some(&token),
        )
        .unwrap();
        let bad = dispatch(
            &app,
            "POST",
            "/api/auth/login",
            json!({ "username": "owner", "password": "password123" }),
        );
        assert_eq!(bad.unwrap_err().status, 401);
        let ok = dispatch(
            &app,
            "POST",
            "/api/auth/login",
            json!({ "username": "owner", "password": "newpassword456" }),
        )
        .unwrap();
        let Out::Json(ok, _) = ok else { panic!() };

        // provider gating: can_manage for the admin, false for a regular user
        let prov = dispatch(&app, "GET", "/api/providers", Value::Null).unwrap();
        let Out::Json(prov, _) = prov else { panic!() };
        assert_eq!(
            prov["can_manage"], true,
            "admin (process session) can manage"
        );
        dispatch(
            &app,
            "POST",
            "/api/admin/users",
            json!({ "username": "writer", "password": "password123", "role": "user" }),
        )
        .unwrap();
        app.sessions.write().logout(None); // drop the admin session
        dispatch(
            &app,
            "POST",
            "/api/auth/login",
            json!({ "username": "writer", "password": "password123" }),
        )
        .unwrap();
        let prov = dispatch(&app, "GET", "/api/providers", Value::Null).unwrap();
        let Out::Json(prov, _) = prov else { panic!() };
        assert_eq!(prov["can_manage"], false, "regular user is read-only");
        let r = dispatch(
            &app,
            "POST",
            "/api/providers",
            json!({ "name": "x", "type": "openai", "api_base": "https://x.invalid/v1" }),
        );
        assert_eq!(r.unwrap_err().status, 403, "user cannot create providers");
        // ownership: the writer's list is empty (the guest-era project belongs to owner)
        let l = dispatch(&app, "GET", "/api/projects", Value::Null).unwrap();
        let Out::Json(l, _) = l else { panic!() };
        assert_eq!(l.as_array().unwrap().len(), 0);
        // and admin routes are closed to the regular user
        let r = dispatch(&app, "GET", "/api/admin/users", Value::Null);
        assert_eq!(r.unwrap_err().status, 403);
        let _ = p0;
    }

    #[test]
    fn health_and_config() {
        let app = crate::App::test_app();
        let h = dispatch(&app, "GET", "/api/health", Value::Null).unwrap();
        let Out::Json(h, _) = h else { panic!() };
        assert_eq!(h["status"], "ok");
        assert_eq!(h["tex2word_version"], ENGINE_VERSION);

        let c = dispatch(&app, "GET", "/api/config", Value::Null).unwrap();
        let Out::Json(c, _) = c else { panic!() };
        assert_eq!(c["auth"]["enabled"], false);
        assert_eq!(c["tools"]["tikz_editor"]["available"], false);
        assert_eq!(c["import"]["max_archive_mb"], 100);
    }

    #[test]
    fn unknown_route_is_404() {
        let app = crate::App::test_app();
        let e = dispatch(&app, "POST", "/api/nope", Value::Null).unwrap_err();
        assert_eq!(e.status, 404);
    }

    #[test]
    fn project_routes_end_to_end() {
        let app = crate::App::test_app();
        let created = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "demo", "files": { "main.tex": "\\documentclass{article}" } }),
        )
        .unwrap();
        let Out::Json(created, status) = created else {
            panic!()
        };
        assert_eq!(status, 201);
        let pid = created["id"].as_str().unwrap().to_string();

        let listed = dispatch(&app, "GET", "/api/projects", Value::Null).unwrap();
        let Out::Json(listed, _) = listed else {
            panic!()
        };
        assert_eq!(listed.as_array().unwrap().len(), 1);

        // put a file with a nested path (percent-encoded chars, real slashes)
        let put = dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/chapters/one%20intro.tex"),
            json!({ "content": "hi" }),
        )
        .unwrap();
        let Out::Json(put, _) = put else { panic!() };
        assert_eq!(put["path"], "chapters/one intro.tex");

        // raw serving (text)
        let raw = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/files/chapters/one%20intro.tex/raw"),
            Value::Null,
        )
        .unwrap();
        let Out::Raw { body, mime, .. } = raw else {
            panic!()
        };
        assert_eq!(body, b"hi");
        assert!(mime.starts_with("text/plain"));

        // binary asset upload via the bridge's multipart envelope
        let b64 = base64::engine::general_purpose::STANDARD.encode([9, 9, 9]);
        let up = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/assets/figs/dot.png"),
            json!({ "__multipart": { "filename": "dot.png", "data_b64": b64 } }),
        )
        .unwrap();
        let Out::Json(up, status) = up else { panic!() };
        assert_eq!(status, 201);
        assert_eq!(up["is_binary"], true);

        let rawpng = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/files/figs/dot.png/raw"),
            Value::Null,
        )
        .unwrap();
        let Out::Raw { body, mime, .. } = rawpng else {
            panic!()
        };
        assert_eq!(body, vec![9, 9, 9]);
        assert_eq!(mime, "image/png");

        // delete project → 204, gone
        let del = dispatch(&app, "DELETE", &format!("/api/projects/{pid}"), Value::Null).unwrap();
        assert!(matches!(del, Out::Json(_, 204)));
        let e = dispatch(&app, "GET", &format!("/api/projects/{pid}"), Value::Null).unwrap_err();
        assert_eq!(e.status, 404);
    }

    #[test]
    fn convert_routes_end_to_end() {
        let app = crate::App::test_app();
        // project with two files
        let Out::Json(created, _) = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "conv", "files": {
                "main.tex": "\\documentclass{article}\\begin{document}\\input{ch1}\\end{document}",
                "ch1.tex": "Chapter \\$x^2$." } }),
        )
        .unwrap() else {
            panic!()
        };
        let pid = created["id"].as_str().unwrap().to_string();

        // sync project convert
        let res = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/convert"),
            json!({}),
        )
        .unwrap();
        let Out::Json(res, _) = res else { panic!() };
        assert!(res["artifact_id"].as_str().is_some());
        assert_eq!(res["filename"], "conv.docx");
        assert_eq!(res["report"]["coverage"], 1.0);
        let url = res["download_url"].as_str().unwrap().to_string();

        // artifact download
        let art = dispatch(&app, "GET", &url, Value::Null).unwrap();
        let Out::Raw { body, mime, .. } = art else {
            panic!()
        };
        assert_eq!(&body[..2], b"PK");
        assert!(mime.starts_with("application/vnd"));

        // async project convert → job completes
        let started = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/convert/async"),
            json!({}),
        )
        .unwrap();
        let Out::Json(started, status) = started else {
            panic!()
        };
        assert_eq!(status, 202);
        let job_url = started["status_url"].as_str().unwrap().to_string();
        let mut job = Value::Null;
        for _ in 0..100 {
            let Out::Json(j, _) = dispatch(&app, "GET", &job_url, Value::Null).unwrap() else {
                unreachable!()
            };
            if j["status"] == "done" || j["status"] == "error" {
                job = j;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(job["status"], "done", "async job result: {job}");
        assert!(job["download_url"].as_str().is_some());

        // single-source convert + to-latex round-trip
        let single = dispatch(
            &app,
            "POST",
            "/api/convert",
            json!({ "source": "\\documentclass{article}\\begin{document}$a+b$\\end{document}", "filename": "s" }),
        )
        .unwrap();
        let Out::Json(single, _) = single else {
            panic!()
        };
        assert_eq!(single["filename"], "s.docx");
        let docx_url = single["download_url"].as_str().unwrap().to_string();
        let Out::Raw { body, .. } = dispatch(&app, "GET", &docx_url, Value::Null).unwrap() else {
            panic!()
        };

        let b64 = base64::engine::general_purpose::STANDARD.encode(body);
        let tex = dispatch(
            &app,
            "POST",
            "/api/to-latex",
            json!({ "__multipart": { "filename": "s.docx", "data_b64": b64 } }),
        )
        .unwrap();
        let Out::Json(tex, _) = tex else { panic!() };
        assert!(tex["latex"].as_str().unwrap().contains("a+b"));
    }

    #[test]
    fn preview_routes() {
        let app = crate::App::test_app();
        // single source
        let res = dispatch(
            &app,
            "POST",
            "/api/preview",
            json!({ "source": "\\documentclass{article}\\begin{document}Hello $x_1$\\end{document}" }),
        )
        .unwrap();
        let Out::Json(res, _) = res else { panic!() };
        assert!(res["html"].as_str().unwrap().contains("Hello"));
        assert!(res["html"].as_str().unwrap().contains("<math"));
        assert!(res["statistics"]["words"].as_i64().unwrap() >= 1);

        // project preview via the engine (twice: delta protocol)
        let created = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "pv", "files": { "main.tex":
                "\\documentclass{article}\\begin{document}\\section{One}\nText A.\n\nText B.\n\\end{document}" } }),
        )
        .unwrap();
        let Out::Json(created, _) = created else {
            panic!()
        };
        let pid = created["id"].as_str().unwrap().to_string();
        let p1 = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/preview"),
            json!({}),
        )
        .unwrap();
        let Out::Json(p1, _) = p1 else { panic!() };
        assert!(p1["html"].as_str().unwrap().contains("Text A"), "{p1}");
        assert!(
            p1["html"].as_str().unwrap().contains("data-src="),
            "sync anchors"
        );
        assert_eq!(p1["rev"], 1);
        assert_eq!(p1["mode"], "full");
        assert_eq!(p1["source_map"]["files"][0], "main.tex");
        assert!(p1["outline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["text"] == "One"));

        // edit a file, ask with base_rev → delta (html null, some segments null)
        dispatch(
            &app,
            "PUT",
            &format!("/api/projects/{pid}/files/main.tex"),
            json!({ "content": "\\documentclass{article}\\begin{document}\\section{One}\nText A.\n\nText B edited.\n\\end{document}" }),
        )
        .unwrap();
        let p2 = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/preview"),
            json!({ "base_rev": 1 }),
        )
        .unwrap();
        let Out::Json(p2, _) = p2 else { panic!() };
        assert_eq!(p2["rev"], 2);
        assert!(p2["html"].is_null());
        let segs = p2["segments"].as_array().unwrap();
        assert!(segs.iter().any(|s| s[1].is_null()));
        assert!(segs.iter().any(|s| !s[1].is_null()));
    }

    #[test]
    fn import_routes() {
        let app = crate::App::test_app();
        // markdown project import
        let md = "# Intro\n\nText with $x_i$ and **bold**.\n\n- a\n- b\n";
        let res = dispatch(
            &app,
            "POST",
            "/api/projects/import/markdown",
            json!({ "name": "mdtest", "markdown": md }),
        )
        .unwrap();
        let Out::Json(res, status) = res else {
            panic!()
        };
        assert_eq!(status, 201);
        assert_eq!(res["kind"], "markdown");
        assert_eq!(res["file_count"], 2);
        let files = res["files"].as_array().unwrap();
        let main = files.iter().find(|f| f["path"] == "main.tex").unwrap();
        assert!(main["content"]
            .as_str()
            .unwrap()
            .contains("\\section{Intro}"));
        assert!(main["content"].as_str().unwrap().contains("$x_i$"));

        // markdown to-tex
        let tex = dispatch(
            &app,
            "POST",
            "/api/markdown/to-tex",
            json!({ "markdown": "# H\n\nbody $m$", "title": "T" }),
        )
        .unwrap();
        let Out::Json(tex, _) = tex else { panic!() };
        assert!(tex["latex"].as_str().unwrap().contains("\\title{T}"));

        // empty markdown → 422
        let e = dispatch(
            &app,
            "POST",
            "/api/projects/import/markdown",
            json!({ "name": "x", "markdown": "  " }),
        )
        .unwrap_err();
        assert_eq!(e.status, 422);

        // archive import (zip) via multipart envelope
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            w.start_file("proj/main.tex", opts).unwrap();
            w.write_all(b"\\documentclass{article}\\begin{document}z\\end{document}")
                .unwrap();
            w.start_file("proj/logo.png", opts).unwrap();
            w.write_all(&[9, 9]).unwrap();
            w.finish().unwrap();
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(buf.get_ref());
        let res = dispatch(
            &app,
            "POST",
            "/api/projects/import/archive",
            json!({ "__multipart": { "filename": "proj.zip", "data_b64": b64 } }),
        )
        .unwrap();
        let Out::Json(res, status) = res else {
            panic!()
        };
        assert_eq!(status, 201);
        assert_eq!(res["kind"], "tex");
        assert_eq!(res["file_count"], 2);
        assert_eq!(res["name"], "proj");
    }

    #[test]
    fn bib_key_renames_return_text_and_keep_entries_apart() {
        let app = App::test_app();
        let pid = store(&app).create("Keys", None, None, None).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let bib = "@misc{Smith2020a, author={Smith, A}, year={2020}, title={One}}\n\
                   @misc{Smith2020, author={Smith, A}, year={2020}, title={Two}}\n";
        app.workspace.write_text(&pid, "refs.bib", bib);
        app.workspace
            .write_text(&pid, "main.tex", "\\cite{Smith2020a} \\cite{Smith2020}");
        let url = format!("/api/projects/{pid}/bib/keys");
        let err = dispatch(&app, "POST", &url, json!({ "pattern": "[auth] [year]" })).unwrap_err();
        assert_eq!(err.status, 422);
        let Out::Json(v, 200) =
            dispatch(&app, "POST", &url, json!({ "pattern": "[auth][year]" })).unwrap()
        else {
            panic!()
        };
        // the two entries swap their suffixes; the citations follow
        assert_eq!(
            v["changed_files"]["main.tex"],
            "\\cite{Smith2020} \\cite{Smith2020a}"
        );
        let files = app.workspace.file_map(&pid).unwrap();
        assert_eq!(files["main.tex"], "\\cite{Smith2020} \\cite{Smith2020a}");
        let out = &files["refs.bib"];
        assert!(out.starts_with("@misc{Smith2020, "), "{out}");
        assert!(out.contains("\n@misc{Smith2020a, "), "{out}");
    }

    #[test]
    fn bib_sources_match_what_the_references_manager_reads() {
        let app = App::test_app();
        let Out::Json(v, _) = dispatch(&app, "GET", "/api/bib/sources", Value::Null).unwrap()
        else {
            panic!()
        };
        assert_eq!(v["online"], true);
        assert!(v["sources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"].is_string() && s["search"].is_boolean() && s["enabled"] == true));
        assert!(v["types"]["article"]["required"].is_array());
        assert!(v["cleanups"].is_object());
        assert!(v["scholar"]["url"].as_str().unwrap().contains("{q}"));
        assert!(v["cite_commands"].is_array() && v["key_tokens"].is_array());
        assert!(v["prefs"]["key_pattern"].is_string());
        let e = crate::bibtex::parse("@misc{k, title={Old}}");
        let out = bib_fetch_diff(
            &e.entries[0],
            &json!({ "type": "article", "fields": { "title": "New" } }),
        );
        assert_eq!(out["diff"][0]["current"], "Old");
        assert_eq!(out["diff"][0]["fetched"], "New");
    }

    #[test]
    fn bib_routes_end_to_end() {
        let app = crate::App::test_app();
        let created = dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "bibp", "files": {
                "main.tex": "\\documentclass{article}\\begin{document}See \\cite{vaswani2017}.\\bibliography{refs}\\end{document}",
                "refs.bib": "@article{vaswani2017,\n  author = {Ashish Vaswani},\n  title = {Attention Is All You Need},\n  journal = {NIPS},\n  year = {2017},\n  pages = {1-2},\n}" } }),
        )
        .unwrap();
        let Out::Json(created, _) = created else {
            panic!()
        };
        let pid = created["id"].as_str().unwrap().to_string();

        // overview: file detected + used, cited counts, cleanup hint problems
        let ov = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/bib"),
            Value::Null,
        )
        .unwrap();
        let Out::Json(ov, _) = ov else { panic!() };
        assert_eq!(ov["file"], "refs.bib");
        assert_eq!(ov["files"][0]["used"], true);
        assert_eq!(ov["cited"]["vaswani2017"], 1);
        assert_eq!(ov["entries"].as_array().unwrap().len(), 1);
        let codes: Vec<&str> = ov["entries"][0]["problems"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["code"].as_str().unwrap())
            .collect();
        assert!(codes.contains(&"page_range"), "{codes:?}");

        // create (duplicate title → 409; force → 201)
        let mut fields = serde_json::Map::new();
        fields.insert("title".into(), json!("Attention Is All You Need"));
        fields.insert("author".into(), json!("Someone Else"));
        fields.insert("year".into(), json!("2017"));
        let e = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/bib/entries"),
            json!({ "file": "refs.bib", "type": "article", "fields": fields }),
        )
        .unwrap();
        let Out::Json(body, status) = e else { panic!() };
        assert_eq!(status, 409);
        assert_eq!(body["detail"]["duplicates"][0]["key"], "vaswani2017");
        assert_eq!(body["detail"]["duplicates"][0]["reason"], "same title");
        let added = dispatch(
            &app, "POST", &format!("/api/projects/{pid}/bib/entries"),
            json!({ "file": "refs.bib", "type": "article", "force": true, "generate_key": true,
                    "fields": { "title": "A Second Paper", "author": "Bee, Carl", "year": "2020" } }),
        ).unwrap();
        let Out::Json(added, _) = added else { panic!() };
        let new_key = added["key"].as_str().unwrap().to_string();
        assert_eq!(new_key, "Bee2020"); // [auth][year]

        // rename via keys regen with rename_citations
        let ren = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/bib/keys"),
            json!({ "file": "refs.bib", "pattern": "[authetal][year]", "rename_citations": true }),
        )
        .unwrap();
        let Out::Json(ren, _) = ren else { panic!() };
        let renames = ren["renamed"].as_object().unwrap();
        assert!(
            renames.contains_key("vaswani2017"),
            "{:?}",
            renames.keys().collect::<Vec<_>>()
        );
        // the .tex cite followed
        let files = dispatch(&app, "GET", &format!("/api/projects/{pid}"), Value::Null).unwrap();
        let Out::Json(files, _) = files else { panic!() };
        let main = files["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "main.tex")
            .unwrap();
        assert!(
            main["content"].as_str().unwrap().contains("Vaswani2017"),
            "{}",
            main["content"]
        );

        // cleanup
        let cl = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/bib/cleanup"),
            json!({ "file": "refs.bib", "actions": ["pages"] }),
        )
        .unwrap();
        let Out::Json(cl, _) = cl else { panic!() };
        assert!(cl["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k.as_str().unwrap().starts_with("Vaswani")));
        assert!(cl["content"].as_str().unwrap().contains("1--2"));

        // merge: fold the duplicate into the original
        let mg = dispatch(
            &app,
            "POST",
            &format!("/api/projects/{pid}/bib/merge"),
            json!({ "file": "refs.bib", "keep": "Vaswani2017", "remove": [new_key] }),
        )
        .unwrap();
        let Out::Json(mg, _) = mg else { panic!() };
        let ov2 = dispatch(
            &app,
            "GET",
            &format!("/api/projects/{pid}/bib"),
            Value::Null,
        )
        .unwrap();
        let Out::Json(ov2, _) = ov2 else { panic!() };
        assert_eq!(ov2["entries"].as_array().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    fn json_of(out: Out) -> Value {
        match out {
            Out::Json(v, _) => v,
            Out::Raw { .. } => panic!("expected JSON"),
        }
    }

    /// An HTTP call signed in with `token`.
    fn http(
        app: &App,
        token: &str,
        method: &str,
        path: &str,
        body: Value,
    ) -> Result<Value, ApiError> {
        dispatch_with(app, method, path, body, Some(token)).map(json_of)
    }

    /// An app with accounts: the tokens of admin `alice` and user `bob`
    /// (who logged in last).
    fn accounts_app() -> (std::sync::Arc<App>, String, String) {
        let app = App::test_app();
        app.config.write().auth.enabled = true;
        let login = |path: &str, name: &str| {
            let body = json!({ "username": name, "password": "password123" });
            json_of(dispatch(&app, "POST", path, body).unwrap())
        };
        let alice = login("/api/auth/register", "alice")["token"]
            .as_str()
            .unwrap()
            .to_string();
        let body = json!({ "username": "bob", "password": "password123" });
        http(&app, &alice, "POST", "/api/admin/users", body).unwrap();
        let bob = login("/api/auth/login", "bob")["token"]
            .as_str()
            .unwrap()
            .to_string();
        (app, alice, bob)
    }

    fn new_project(app: &App, token: &str) -> String {
        let body = json!({ "name": "p", "files": { "main.tex": "secret" } });
        let p = http(app, token, "POST", "/api/projects", body).unwrap();
        p["id"].as_str().unwrap().to_string()
    }

    fn content(app: &App, token: &str, pid: &str) -> String {
        let p = http(
            app,
            token,
            "GET",
            &format!("/api/projects/{pid}"),
            Value::Null,
        )
        .unwrap();
        p["files"][0]["content"].as_str().unwrap().to_string()
    }

    #[test]
    fn write_routes_refuse_paths_outside_the_project() {
        let app = App::test_app();
        let body = json!({ "name": "p", "files": { "main.tex": "x" } });
        let p = json_of(dispatch(&app, "POST", "/api/projects", body).unwrap());
        let pid = p["id"].as_str().unwrap();
        for bad in ["%2Ftmp%2Fx.tex", "%2E%2E%2Fx.tex", ".git%2Fconfig"] {
            let url = format!("/api/projects/{pid}/files/{bad}");
            let err = dispatch(&app, "PUT", &url, json!({ "content": "x" })).unwrap_err();
            assert_eq!(err.status, 422, "{bad}");
            let url = format!("/api/projects/{pid}/assets/{bad}");
            let mp = json!({ "__multipart": { "filename": "x", "data_b64": "eA==" } });
            assert_eq!(dispatch(&app, "POST", &url, mp).unwrap_err().status, 422);
        }
        let body = json!({ "name": "q", "files": { "../x.tex": "x" } });
        assert_eq!(
            dispatch(&app, "POST", "/api/projects", body)
                .unwrap_err()
                .status,
            422
        );
    }

    #[test]
    fn deleting_a_traversing_id_removes_nothing() {
        let app = App::test_app();
        let victim = std::env::temp_dir().join(format!("tw-victim-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&victim).unwrap();
        let id = victim.display().to_string().replace('/', "%2F");
        let url = format!("/api/projects/{id}");
        let err = dispatch(&app, "DELETE", &url, Value::Null).unwrap_err();
        assert_eq!(err.status, 404);
        assert!(victim.exists());
        let _ = std::fs::remove_dir_all(victim);
    }

    #[test]
    fn previews_and_conversions_cannot_read_outside_the_project() {
        let app = App::test_app();
        let source =
            "\\documentclass{article}\\begin{document}\\input{/etc/hostname}\\end{document}";
        for url in ["/api/preview", "/api/convert"] {
            let err = dispatch(&app, "POST", url, json!({ "source": source })).unwrap_err();
            assert!(err.detail.contains("illegal file path"), "{url}: {err}");
        }
        let body = json!({ "name": "p", "files": { "main.tex": source } });
        let p = json_of(dispatch(&app, "POST", "/api/projects", body).unwrap());
        let pid = p["id"].as_str().unwrap();
        for tail in ["preview", "convert"] {
            let url = format!("/api/projects/{pid}/{tail}");
            let err = dispatch(&app, "POST", &url, json!({})).unwrap_err();
            assert!(err.detail.contains("illegal file path"), "{tail}: {err}");
        }
    }

    #[test]
    fn deleting_a_message_returns_the_conversation_the_ui_redraws() {
        let app = App::test_app();
        let body = json!({ "name": "p", "files": { "main.tex": "x" } });
        let p = json_of(dispatch(&app, "POST", "/api/projects", body).unwrap());
        let url = format!("/api/projects/{}/conversations", p["id"].as_str().unwrap());
        let conv = json_of(dispatch(&app, "POST", &url, json!({})).unwrap());
        let cid = conv["id"].as_str().unwrap();
        let chat = crate::chat::ChatStore { db: &app.db };
        let msg = chat.add_message(cid, "user", "hi", None, None, None);
        let mid = msg["id"].as_str().unwrap();
        let url = format!("/api/conversations/{cid}/messages/{mid}");
        let out = json_of(dispatch(&app, "DELETE", &url, Value::Null).unwrap());
        assert_eq!(out["conversation"]["id"], conv["id"]);
        assert_eq!(out["conversation"]["messages"], json!([]));
    }

    #[test]
    fn http_needs_its_own_valid_token() {
        let (app, _alice, bob) = accounts_app();
        let me = "/api/auth/me";
        for token in [None, Some("garbage")] {
            for url in [me, "/api/projects"] {
                let err = dispatch_with(&app, "GET", url, Value::Null, token).unwrap_err();
                assert_eq!(err.status, 401, "{url} {token:?}");
            }
        }
        assert!(http(&app, &bob, "GET", me, Value::Null).is_ok());
        let url = format!("{me}?access_token={bob}");
        assert!(dispatch_with(&app, "GET", &url, Value::Null, None).is_ok());
        // the desktop has no header channel: the last login is the session
        assert!(dispatch(&app, "GET", me, Value::Null).is_ok());
        let url = format!("{me}?access_token=garbage");
        assert_eq!(
            dispatch(&app, "GET", &url, Value::Null).unwrap_err().status,
            401
        );
    }

    #[test]
    fn new_and_imported_projects_belong_to_the_requester() {
        let (app, alice, bob) = accounts_app();
        // alice acts although bob logged in last
        let pid = new_project(&app, &alice);
        assert_eq!(store(&app).meta(&pid).unwrap()["owner"], "alice");

        let body = json!({ "name": "imp", "markdown": "# hi" });
        let p = http(&app, &bob, "POST", "/api/projects/import/markdown", body).unwrap();
        assert_eq!(p["owner"], "bob");

        let mut zip = Vec::new();
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip));
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("main.tex", opts).unwrap();
            w.write_all(b"\\documentclass{article}").unwrap();
            w.finish().unwrap();
        }
        let data = base64::engine::general_purpose::STANDARD.encode(zip);
        let body = json!({ "__multipart": { "filename": "a.zip", "data_b64": data } });
        let p = http(&app, &bob, "POST", "/api/projects/import/archive", body).unwrap();
        assert_eq!(p["owner"], "bob");

        let list = http(&app, &bob, "GET", "/api/projects", Value::Null).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 2);
    }

    #[test]
    fn accounts_only_reach_their_own_and_unowned_things() {
        let (app, alice, bob) = accounts_app();
        let pid = new_project(&app, &alice);
        let url = format!("/api/projects/{pid}");
        let conv = http(
            &app,
            &alice,
            "POST",
            &format!("{url}/conversations"),
            json!({}),
        )
        .unwrap();
        let cid = conv["id"].as_str().unwrap();
        let job = http(
            &app,
            &alice,
            "POST",
            &format!("{url}/convert/async"),
            json!({}),
        )
        .unwrap();
        let source =
            json!({ "source": "\\documentclass{article}\\begin{document}a\\end{document}" });
        let art = http(&app, &alice, "POST", "/api/convert", source.clone()).unwrap();
        let own_job = http(&app, &alice, "POST", "/api/convert/async", source).unwrap();

        let theirs = [
            ("GET", url.clone()),
            ("DELETE", url.clone()),
            ("GET", format!("{url}/files/main.tex/raw")),
            ("PUT", format!("{url}/files/main.tex")),
            ("GET", format!("/api/conversations/{cid}")),
            ("GET", format!("/api/conversations/{cid}/export")),
            (
                "GET",
                format!("/api/jobs/{}", job["job_id"].as_str().unwrap()),
            ),
            (
                "GET",
                format!("/api/jobs/{}", own_job["job_id"].as_str().unwrap()),
            ),
            (
                "GET",
                format!("/api/artifacts/{}", art["artifact_id"].as_str().unwrap()),
            ),
        ];
        for (method, path) in &theirs {
            let err = dispatch_with(&app, method, path, json!({}), Some(&bob)).unwrap_err();
            assert_eq!(err.status, 404, "{method} {path}");
        }
        for (method, path) in theirs.iter().filter(|(m, _)| *m == "GET") {
            assert!(
                dispatch_with(&app, method, path, json!({}), Some(&alice)).is_ok(),
                "{method} {path}"
            );
        }
        let report = http(&app, &bob, "GET", "/api/coverage", Value::Null).unwrap();
        assert!(report["rows"].as_array().unwrap().is_empty());
        let settings = json!({ "proxy": { "enabled": false } });
        let err = http(&app, &bob, "PUT", "/api/app/settings", settings).unwrap_err();
        assert_eq!(err.status, 403);

        // admins reach everything; a project without an owner stays reachable
        let bobs = new_project(&app, &bob);
        assert_eq!(content(&app, &alice, &bobs), "secret");
        let owner = format!("/api/admin/projects/{pid}/owner");
        http(&app, &alice, "PUT", &owner, json!({ "owner": null })).unwrap();
        assert_eq!(content(&app, &bob, &pid), "secret");
    }

    #[test]
    fn reassigning_an_owner_keeps_unsaved_edits() {
        let (app, alice, bob) = accounts_app();
        let pid = new_project(&app, &alice);
        let file = format!("/api/projects/{pid}/files/main.tex");
        http(&app, &alice, "PUT", &file, json!({ "content": "unsaved" })).unwrap();
        let owner = format!("/api/admin/projects/{pid}/owner");
        http(&app, &alice, "PUT", &owner, json!({ "owner": "bob" })).unwrap();
        assert_eq!(content(&app, &bob, &pid), "unsaved");
    }

    #[test]
    fn deleting_a_user_with_unsaved_edits_leaves_the_flush_working() {
        let (app, alice, bob) = accounts_app();
        let (theirs, mine) = (new_project(&app, &bob), new_project(&app, &alice));
        for (token, pid) in [(&bob, &theirs), (&alice, &mine)] {
            let file = format!("/api/projects/{pid}/files/main.tex");
            http(&app, token, "PUT", &file, json!({ "content": "edit" })).unwrap();
        }
        let url = "/api/admin/users/bob?projects=delete";
        http(&app, &alice, "DELETE", url, Value::Null).unwrap();
        app.workspace.flush_all();
        assert!(!app.workspace.exists(&theirs));
        assert!(app.workspace.dirty_projects().is_empty());
        assert_eq!(content(&app, &alice, &mine), "edit");
    }
}
