//! Per-project Git version control — init, status, commit, log, blame,
//! remotes (local path or URL) with push/pull.
//!
//! Each project owns a real git repository at `<app-data>/git/<pid>/` (a
//! normal worktree, outside the workspace cache so LRU eviction can never
//! touch history). Every operation first syncs the project's current file
//! set into the repo (text files; binaries too), then shells out to the
//! `git` CLI — `GIT_TERMINAL_PROMPT=0` so nothing hangs on credentials,
//! and the app's configured proxy (net.rs) exported as git's http proxy.
//! The Versions panel (snapshots) stays the built-in history; git adds the
//! collaborative, cross-machine layer on top.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::App;

/// One lock per project: a status poll must not re-sync the worktree while a
/// pull or checkout in it still has to be read back.
fn repo_lock(pid: &str) -> Arc<Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let mut locks = LOCKS.get_or_init(Default::default).lock();
    locks.entry(pid.to_string()).or_default().clone()
}

/// Repository contents come from a remote: never let them create symlinks or
/// name a program for git to run.
const SAFE_CONFIG: [&str; 4] = ["-c", "core.symlinks=false", "-c", "core.fsmonitor=false"];

/// The per-project repo directory, or None when git isn't usable.
pub fn repo_dir(app: &App, pid: &str) -> Option<PathBuf> {
    // db lives at <app-data>/tex2word.db; repos sit beside it
    let root = app.db_path.parent()?.join("git").join(pid);
    Some(root)
}

fn git_env() -> Vec<(String, String)> {
    let mut env = vec![
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        ("GIT_AUTHOR_NAME".to_string(), "Tex Word Studio".to_string()),
        (
            "GIT_AUTHOR_EMAIL".to_string(),
            "studio@localhost".to_string(),
        ),
        (
            "GIT_COMMITTER_NAME".to_string(),
            "Tex Word Studio".to_string(),
        ),
        (
            "GIT_COMMITTER_EMAIL".to_string(),
            "studio@localhost".to_string(),
        ),
    ];
    let p = crate::net::proxy();
    if p.enabled && !p.url.is_empty() {
        let url = if p.url.contains("://") {
            p.url.clone()
        } else {
            format!("http://{}", p.url)
        };
        env.push(("http_proxy".into(), url.clone()));
        env.push(("https_proxy".into(), url));
    }
    env
}

/// stdout only — for extracting field values where stderr noise on
/// legitimate "no such thing" cases must not leak in.
fn run_git_out(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(SAFE_CONFIG)
        .args(args)
        .envs(git_env())
        .output()
        .map_err(|e| format!("git failed to start: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(bool, String), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(SAFE_CONFIG)
        .args(args)
        .envs(git_env())
        .output()
        .map_err(|e| format!("git failed to start: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text.trim().to_string()))
}

/// The files `sync_worktree` put in the repo: path → (is_binary, bytes).
type Synced = BTreeMap<String, (bool, Vec<u8>)>;

/// Copy the project's current file set into the repo dir (text + binary),
/// removing files that no longer exist in the project.
fn sync_worktree(app: &App, pid: &str, dir: &Path) -> Result<Synced, String> {
    let files = app
        .workspace
        .file_map(pid)
        .ok_or_else(|| "project not found".to_string())?;
    let assets = app.workspace.assets_vec(pid).unwrap_or_default();
    let synced: Synced = files
        .into_iter()
        .map(|(p, t)| (p, (false, t.into_bytes())))
        .chain(assets.into_iter().map(|(p, d)| (p, (true, d))))
        // nothing may be written outside the repo, or into `.git`
        .filter(|(p, _)| crate::safepath::is_safe(p))
        .collect();
    // drop files the project no longer has (but never touch .git) first, so
    // a file that became a directory, or the reverse, is out of the way
    let keep: HashSet<&str> = synced.keys().map(String::as_str).collect();
    prune_extra(dir, dir, &keep)?;
    for (path, (_, bytes)) in &synced {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(target, bytes).map_err(|e| e.to_string())?;
    }
    Ok(synced)
}

/// Visit every file of the worktree as `(relative path, is a symlink, path)`.
/// Symlinks are not followed.
fn walk_worktree(
    root: &Path,
    dir: &Path,
    visit: &mut dyn FnMut(String, bool, &Path),
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    for e in entries.flatten() {
        let path = e.path();
        if dir == root && e.file_name() == ".git" {
            continue;
        }
        let kind = e.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            walk_worktree(root, &path, visit)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            visit(rel, kind.is_symlink(), &path);
        }
    }
    Ok(())
}

fn prune_extra(root: &Path, dir: &Path, keep: &HashSet<&str>) -> Result<(), String> {
    walk_worktree(root, dir, &mut |rel, is_link, path| {
        // a link left by an older checkout would redirect the next write
        if is_link || !keep.contains(rel.as_str()) {
            let _ = std::fs::remove_file(path);
            let mut parent = path.parent();
            while let Some(p) = parent.filter(|p| *p != root) {
                if std::fs::remove_dir(p).is_err() {
                    break; // not empty
                }
                parent = p.parent();
            }
        }
    })
}

/// Bring what git changed in the worktree back into the project, returning the
/// `(written, deleted)` paths. Without this the next sync would undo it.
fn import_worktree(
    app: &App,
    pid: &str,
    dir: &Path,
    synced: &Synced,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut found = Vec::new();
    walk_worktree(dir, dir, &mut |rel, is_link, path| {
        if !is_link && crate::safepath::is_safe(&rel) {
            found.push((rel, path.to_path_buf()));
        }
    })?;
    let present: HashSet<&str> = found.iter().map(|(rel, _)| rel.as_str()).collect();
    // deletions first, so a directory can take a file's place
    let mut deleted = Vec::new();
    for path in synced.keys().filter(|p| !present.contains(p.as_str())) {
        app.workspace.delete(pid, path);
        deleted.push(path.clone());
    }
    let mut written = Vec::new();
    for (rel, path) in &found {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let old = synced.get(rel);
        if old.is_some_and(|(_, b)| *b == bytes) {
            continue;
        }
        let was_binary = old.is_some_and(|(binary, _)| *binary);
        match std::str::from_utf8(&bytes) {
            Ok(text) if !was_binary && !bytes.contains(&0) => {
                app.workspace.write_text(pid, rel, text);
            }
            _ => {
                app.workspace.write_blob(pid, rel, &bytes);
            }
        }
        written.push(rel.clone());
    }
    app.workspace.flush(pid);
    Ok((written, deleted))
}

/// Keep what git is about to overwrite recoverable from the Versions panel.
fn checkpoint(app: &App, pid: &str, note: &str) -> Result<(), String> {
    if app.workspace.hashes(pid).is_some_and(|h| !h.is_empty()) {
        crate::snapshot::SnapshotStore::new(app.db.clone()).create(
            &app.workspace,
            pid,
            "manual",
            note,
        )?;
    }
    Ok(())
}

/// A friendly provider name from the remote URL: "GitHub", "GitLab",
/// "Bitbucket", "Gitee", the bare hostname for anything else, or
/// "Local" when there is no remote.
pub fn provider_name(remote: &str) -> String {
    if remote.is_empty() {
        return "Local".into();
    }
    let host = remote
        .split("://")
        .nth(1)
        .unwrap_or(remote)
        .split('/')
        .next()
        .unwrap_or("");
    let host = host.split(':').next().unwrap_or(host); // ssh host:path
    let host = host.rsplit('@').next().unwrap_or(host); // strip user@
    match host {
        "github.com" => "GitHub".into(),
        "gitlab.com" => "GitLab".into(),
        "bitbucket.org" => "Bitbucket".into(),
        "gitee.com" => "Gitee".into(),
        "" => "Local".into(),
        h => h.to_string(),
    }
}

/// All local branches with the current marker: [{name, current, upstream}].
pub fn branches(app: &App, pid: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Ok(json!({ "branches": [], "provider": "Local" }));
    }
    // keep remote-tracking refs fresh so ahead/behind and remote branches
    // are accurate (silent — a fetch failure shouldn't block the list)
    let _ = run_git(&dir, &["fetch", "--all"]);
    let (ok, out) = run_git(
        &dir,
        &[
            "for-each-ref",
            "--format=%(refname:short)\x1f%(HEAD)\x1f%(upstream:short)",
            "refs/heads/",
        ],
    )?;
    if !ok {
        return Err(out);
    }
    let list: Vec<Value> = out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut p = l.split('\x1f');
            json!({
                "name": p.next().unwrap_or(""),
                "current": p.next().unwrap_or("") == "*",
                "upstream": p.next().unwrap_or(""),
            })
        })
        .collect();
    let remote = run_git_out(&dir, &["remote", "get-url", "origin"]).unwrap_or_default();
    Ok(json!({ "branches": list, "provider": provider_name(&remote), "remote": remote }))
}

/// `git checkout` a local branch (after syncing the worktree so nothing
/// is lost).
pub fn checkout(app: &App, pid: &str, branch: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Err("git is not configured for this project".into());
    }
    // refuse empty, path-y or option-like names
    if branch.is_empty() || branch.contains("..") || branch.starts_with(['/', '-']) {
        return Err("invalid branch name".into());
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    checkpoint(app, pid, &format!("before git checkout {branch}"))?;
    let synced = sync_worktree(app, pid, &dir)?;
    let (ok, out) = run_git(&dir, &["checkout", branch, "--"])?;
    if !ok {
        return Err(out);
    }
    let (changed, deleted) = import_worktree(app, pid, &dir, &synced)?;
    Ok(json!({ "ok": true, "branch": branch, "changed": changed, "deleted": deleted }))
}

/// `git checkout -b` — create and switch.
pub fn new_branch(app: &App, pid: &str, branch: &str, from: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Err("git is not configured for this project".into());
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    if branch.is_empty()
        || branch.contains("..")
        || branch.starts_with(['/', '-'])
        || branch.contains(' ')
    {
        return Err("invalid branch name".into());
    }
    let (ok, out) = run_git(&dir, &["checkout", "-b", branch])?;
    if !ok {
        return Err(out);
    }
    Ok(json!({ "ok": true, "branch": branch }))
}

pub fn is_configured(app: &App, pid: &str) -> bool {
    repo_dir(app, pid)
        .map(|d| d.join(".git").exists())
        .unwrap_or(false)
}

/// `git init` (idempotent) and optionally point origin at a local path or
/// URL. An empty url only initialises.
pub fn init(app: &App, pid: &str, remote_url: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if !dir.join(".git").exists() {
        let (ok, out) = run_git(&dir, &["init", "-b", "main"])?;
        if !ok {
            return Err(out);
        }
    }
    let mut note = String::new();
    if !remote_url.is_empty() {
        let (ok, _) = run_git(&dir, &["remote", "set-url", "origin", remote_url])?;
        if !ok {
            let (ok2, out2) = run_git(&dir, &["remote", "add", "origin", remote_url])?;
            if !ok2 {
                return Err(out2);
            }
        }
        note = format!("origin → {remote_url}");
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    Ok(json!({ "configured": true, "note": note }))
}

/// Branch, remote, ahead/behind, per-file status, HEAD commit.
pub fn status(app: &App, pid: &str) -> Result<Value, String> {
    let Some(dir) = repo_dir(app, pid) else {
        return Err("no app-data dir".into());
    };
    if !dir.join(".git").exists() {
        return Ok(json!({ "configured": false }));
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    // symbolic-ref works on unborn branches (no commits yet)
    let branch = run_git_out(&dir, &["symbolic-ref", "--short", "HEAD"])
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let remote = run_git_out(&dir, &["remote", "get-url", "origin"]).unwrap_or_default();
    let (ok, head) = run_git(
        &dir,
        &["log", "-1", "--pretty=format:%h\x1f%s\x1f%an\x1f%aI"],
    )?;
    let head = if ok && !head.is_empty() {
        let mut p = head.split('\x1f');
        let (rev, msg) = (p.next().unwrap_or(""), p.next().unwrap_or(""));
        let (author, date) = (p.next().unwrap_or(""), p.next().unwrap_or(""));
        json!({ "rev": rev, "message": msg, "author": author, "date": date })
    } else {
        Value::Null
    };
    let (ok, porcelain) = run_git(&dir, &["status", "--porcelain"])?;
    let files: Vec<Value> = if ok {
        porcelain
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let code = l.get(..2).unwrap_or("  ").trim().to_string();
                let path = l
                    .get(3..)
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .to_string();
                json!({ "path": path, "status": code })
            })
            .collect()
    } else {
        Vec::new()
    };
    let (ahead, behind) = ahead_behind(&dir);
    Ok(json!({
        "configured": true, "branch": branch, "remote": remote,
        "ahead": ahead, "behind": behind,
        "dirty": files.len(), "files": files, "head": head,
    }))
}

fn ahead_behind(dir: &Path) -> (i64, i64) {
    let (ok, out) = match run_git(
        dir,
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    ) {
        Ok(v) => v,
        Err(_) => return (0, 0),
    };
    if !ok {
        return (0, 0);
    }
    let mut it = out.split_whitespace();
    let a = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let b = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    (a, b)
}

/// Stage everything and commit; snapshot semantics (empty message allowed).
pub fn commit(app: &App, pid: &str, message: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Err("git is not configured for this project".into());
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    let (ok, out) = run_git(&dir, &["add", "-A"])?;
    if !ok {
        return Err(out);
    }
    let msg = if message.trim().is_empty() {
        "update".to_string()
    } else {
        message.trim().to_string()
    };
    let (ok, out) = run_git(&dir, &["commit", "-m", &msg])?;
    if !ok {
        // "nothing to commit" is a fine answer, not an error
        if out.contains("nothing to commit") {
            return Ok(json!({ "committed": false, "note": "nothing to commit" }));
        }
        return Err(out);
    }
    let (_, rev) = run_git(&dir, &["rev-parse", "--short", "HEAD"])?;
    Ok(json!({ "committed": true, "rev": rev, "message": msg }))
}

/// `git log` as [{rev, message, author, date}] (newest first, capped).
pub fn log(app: &App, pid: &str, limit: usize) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Ok(json!({ "commits": [] }));
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    let (ok, out) = run_git(
        &dir,
        &[
            "log",
            &format!("-{}", limit.max(1)),
            "--pretty=format:%h\x1f%s\x1f%an\x1f%aI",
        ],
    )?;
    if !ok {
        return Err(out);
    }
    let commits: Vec<Value> = out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut p = l.split('\x1f');
            json!({
                "rev": p.next().unwrap_or(""),
                "message": p.next().unwrap_or(""),
                "author": p.next().unwrap_or(""),
                "date": p.next().unwrap_or(""),
            })
        })
        .collect();
    Ok(json!({ "commits": commits }))
}

/// Per-line blame for one file: [{line, rev, author, date, summary}].
/// `git blame --porcelain` emits a metadata block per new commit and bare
/// header lines for repeats; one pass caches per-rev metadata as headers
/// arrive and resolves content lines against it.
pub fn blame(app: &App, pid: &str, path: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Err("git is not configured for this project".into());
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    if !crate::safepath::is_safe(path) || !dir.join(path).exists() {
        return Ok(json!({ "lines": [] }));
    }
    let (ok, out) = run_git(&dir, &["blame", "--porcelain", "--", path])?;
    if !ok {
        return Err(out);
    }
    let mut meta: BTreeMap<String, Value> = BTreeMap::new();
    let mut cur = String::new();
    let mut author = String::new();
    let mut date = String::new();
    let mut summary = String::new();
    let mut lines_out: Vec<Value> = Vec::new();
    let mut lineno = 0usize;
    // repeat headers carry no metadata block — an empty-field flush would
    // overwrite the commit's real data, so only flush what we learned
    let flush =
        |meta: &mut BTreeMap<String, Value>, cur: &str, author: &str, date: &str, summary: &str| {
            if cur.is_empty() || (author.is_empty() && summary.is_empty() && date.is_empty()) {
                return;
            }
            let e = meta
                .entry(cur.to_string())
                .or_insert(json!({ "author": "", "date": "", "summary": "" }));
            if !author.is_empty() {
                e["author"] = json!(author);
            }
            if !date.is_empty() {
                e["date"] = json!(date);
            }
            if !summary.is_empty() {
                e["summary"] = json!(summary);
            }
        };
    for raw in out.lines() {
        if let Some(_content) = raw.strip_prefix('\t') {
            lineno += 1;
            // repeats carry no metadata block: fall back to what we cached;
            // first appearances resolve from the pending fields directly
            let m = meta
                .get(&cur)
                .cloned()
                .unwrap_or_else(|| json!({ "author": author, "date": date, "summary": summary }));
            lines_out.push(json!({
                "line": lineno, "rev": cur,
                "author": m["author"], "date": m["date"], "summary": m["summary"],
            }));
            continue;
        }
        let first = raw.split(' ').next().unwrap_or("");
        let is_header = first.len() >= 7
            && first.chars().all(|c| c.is_ascii_hexdigit())
            && raw.split(' ').count() >= 3;
        if is_header {
            flush(&mut meta, &cur, &author, &date, &summary);
            cur = first.to_string();
            author.clear();
            date.clear();
            summary.clear();
            continue;
        }
        if let Some(v) = raw.strip_prefix("author ") {
            author = v.to_string();
        } else if let Some(v) = raw.strip_prefix("author-time ") {
            if let Ok(secs) = v.trim().parse::<i64>() {
                date = chrono::DateTime::from_timestamp(secs, 0)
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
            }
        } else if let Some(v) = raw.strip_prefix("summary ") {
            summary = v.to_string();
        }
    }
    flush(&mut meta, &cur, &author, &date, &summary);
    Ok(json!({ "lines": lines_out }))
}

/// Gutter indicators for the editor: added / modified line numbers of one
/// file vs HEAD (`git diff -U0`).
pub fn gutter(app: &App, pid: &str, path: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Ok(json!({ "added": [], "modified": [] }));
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    sync_worktree(app, pid, &dir)?;
    let (ok, out) = run_git(&dir, &["diff", "-U0", "HEAD", "--", path])?;
    if !ok {
        return Err(out);
    }
    let mut added: Vec<i64> = Vec::new();
    let mut modified: Vec<i64> = Vec::new();
    for line in out.lines() {
        let Some(rest) = line.strip_prefix("@@ ") else {
            continue;
        };
        // "@@ -a,b +c,d @@ …" — b==0 means pure addition, otherwise the new
        // lines are modifications
        let mut it = rest.split_whitespace();
        let old = it.next().unwrap_or("");
        let new = it.next().unwrap_or("");
        let parse = |spec: &str| -> (i64, i64) {
            let body = spec.trim_start_matches(['-', '+']);
            let mut p = body.split(',');
            let start: i64 = p.next().unwrap_or("0").parse().unwrap_or(0);
            let count: i64 = p.next().unwrap_or("1").parse().unwrap_or(1);
            (start, count)
        };
        let (_, old_count) = parse(old);
        let (new_start, new_count) = parse(new);
        for l in 0..new_count.max(0) {
            let n = new_start + l;
            if n > 0 {
                if old_count == 0 {
                    added.push(n);
                } else {
                    modified.push(n);
                }
            }
        }
    }
    Ok(json!({ "added": added, "modified": modified }))
}

/// `git fetch --all` — update remote-tracking branches without merging.
/// Called by the panel's refresh button so ahead/behind stays current.
pub fn fetch_all(app: &App, pid: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Ok(json!({ "ok": false, "note": "not configured" }));
    }
    let (ok, out) = run_git(&dir, &["fetch", "--all"])?;
    if !ok {
        return Err(out);
    }
    Ok(json!({ "ok": true, "output": out }))
}

/// push / pull against origin (any auth lives in the URL or the user's git
/// setup; the app's proxy is exported).
pub fn push_pull(app: &App, pid: &str, what: &str) -> Result<Value, String> {
    let dir = repo_dir(app, pid).ok_or("no app-data dir")?;
    if !dir.join(".git").exists() {
        return Err("git is not configured for this project".into());
    }
    let lock = repo_lock(pid);
    let _guard = lock.lock();
    if what == "push" {
        sync_worktree(app, pid, &dir)?;
        let (ok, out) = run_git(&dir, &["push", "-u", "origin", "HEAD"])?;
        if !ok {
            return Err(out);
        }
        return Ok(json!({ "ok": true, "output": out }));
    }
    checkpoint(app, pid, "before git pull")?;
    let synced = sync_worktree(app, pid, &dir)?;
    let (ok, out) = run_git(
        &dir,
        &["pull", "--no-rebase", "--no-edit", "origin", "HEAD"],
    )?;
    if !ok {
        // a half-done merge would later be committed with the remote's side
        // silently dropped
        if dir.join(".git").join("MERGE_HEAD").exists() {
            let _ = run_git(&dir, &["merge", "--abort"]);
            return Err(format!(
                "pull stopped on a merge conflict; nothing was changed\n{out}"
            ));
        }
        return Err(out);
    }
    let (changed, deleted) = import_worktree(app, pid, &dir, &synced)?;
    Ok(json!({ "ok": true, "output": out, "changed": changed, "deleted": deleted }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proj(app: &App, name: &str) -> String {
        crate::projects::ProjectStore::new(app.db.clone())
            .create(name, None, None, None)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn init_commit_log_blame_gutter_roundtrip() {
        let app = crate::App::test_app();
        let pid = proj(&app, "git-demo");
        // not configured yet
        assert_eq!(status(&app, &pid).unwrap()["configured"], false);
        // init (no remote)
        assert!(init(&app, &pid, "").unwrap()["configured"] == true);
        // nothing to commit on an empty repo
        assert_eq!(commit(&app, &pid, "").unwrap()["committed"], false);
        // add a file with two lines from two commits -> blame distinguishes
        app.workspace.write_text(&pid, "main.tex", "alpha\n");
        let c1 = commit(&app, &pid, "first line").unwrap();
        assert_eq!(c1["committed"], true);
        app.workspace
            .write_text(&pid, "main.tex", "alpha\nbeta\ngamma\ndelta\n");
        let c2 = commit(&app, &pid, "second line").unwrap();
        assert_eq!(c2["committed"], true);
        assert_ne!(c1["rev"], c2["rev"]);

        let st = status(&app, &pid).unwrap();
        assert_eq!(st["configured"], true);
        assert_eq!(st["dirty"], 0, "{}", st);
        assert_eq!(st["branch"], "main");
        assert_eq!(st["head"]["message"], "second line");

        let log = log(&app, &pid, 10).unwrap();
        let commits = log["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0]["message"], "second line");

        let bl = blame(&app, &pid, "main.tex").unwrap();
        let lines = bl["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 4);
        assert_ne!(lines[0]["rev"], lines[3]["rev"], "two different commits");
        assert_eq!(lines[3]["summary"], "second line");
        // repeat headers in porcelain must not blank later lines' metadata
        for l in lines {
            assert!(!l["author"].as_str().unwrap().is_empty(), "{l}");
            assert!(!l["summary"].as_str().unwrap().is_empty(), "{l}");
        }

        // gutter: a fresh edit marks the new line
        app.workspace
            .write_text(&pid, "main.tex", "alpha\nbeta\ngamma\ndelta\nepsilon\n");
        let g = gutter(&app, &pid, "main.tex").unwrap();
        assert!(g["added"].as_array().unwrap().contains(&json!(5)), "{g}");
        assert!(g["modified"].as_array().unwrap().is_empty(), "{g}");
    }

    #[test]
    fn branches_provider_and_checkout() {
        let app = crate::App::test_app();
        let pid = proj(&app, "git-branches");
        init(&app, &pid, "https://github.com/yifan/paper.git").unwrap();
        app.workspace.write_text(&pid, "main.tex", "hello\n");
        commit(&app, &pid, "on main").unwrap();
        // branches: one, current, github provider
        let b = branches(&app, &pid).unwrap();
        assert_eq!(b["provider"], "GitHub");
        assert_eq!(b["branches"].as_array().unwrap().len(), 1);
        assert_eq!(b["branches"][0]["name"], "main");
        assert_eq!(b["branches"][0]["current"], true);
        // new branch + switch back
        new_branch(&app, &pid, "draft", "").unwrap();
        let b2 = branches(&app, &pid).unwrap();
        assert_eq!(b2["branches"].as_array().unwrap().len(), 2);
        assert!(b2["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "draft" && x["current"] == true));
        checkout(&app, &pid, "main").unwrap();
        let b3 = branches(&app, &pid).unwrap();
        assert!(b3["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "main" && x["current"] == true));
        // provider from a local path
        assert_eq!(provider_name("/tmp/some/repo.git"), "Local");
        assert_eq!(provider_name(""), "Local");
        assert_eq!(
            provider_name("git@gitlab.example.com:g/x.git"),
            "gitlab.example.com"
        );
    }

    #[test]
    fn local_remote_roundtrip() {
        // two repos: origin (bare) + the project repo pushes to it
        let app = crate::App::test_app();
        let pid = proj(&app, "git-remote");
        let tmp = std::env::temp_dir().join(format!("twcore-git-{}", uuid::Uuid::new_v4()));
        let origin = tmp.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        let (ok, out) = run_git(&origin, &["init", "--bare", "-b", "main"]).unwrap();
        assert!(ok, "{out}");

        init(&app, &pid, origin.to_str().unwrap()).unwrap();
        app.workspace.write_text(&pid, "main.tex", "hello\n");
        commit(&app, &pid, "to origin").unwrap();
        let pushed = push_pull(&app, &pid, "push").unwrap();
        assert_eq!(pushed["ok"], true, "{pushed}");
        // a second project pulls that work
        let pid2 = proj(&app, "git-remote-2");
        init(&app, &pid2, origin.to_str().unwrap()).unwrap();
        let pulled = push_pull(&app, &pid2, "pull").unwrap();
        assert_eq!(pulled["ok"], true, "{pulled}");
        assert_eq!(
            app.workspace.file_map(&pid2).unwrap()["main.tex"],
            "hello\n"
        );
        let log2 = log(&app, &pid2, 5).unwrap();
        assert_eq!(log2["commits"][0]["message"], "to origin");
        // the pulled file survives the next sync + push
        app.workspace.write_text(&pid2, "extra.tex", "from two\n");
        commit(&app, &pid2, "second").unwrap();
        push_pull(&app, &pid2, "push").unwrap();
        let pulled = push_pull(&app, &pid, "pull").unwrap();
        assert_eq!(pulled["changed"], json!(["extra.tex"]), "{pulled}");
        let files = app.workspace.file_map(&pid).unwrap();
        assert_eq!(files["main.tex"], "hello\n");
        assert_eq!(files["extra.tex"], "from two\n");

        // a conflicting pull changes nothing and leaves no half-done merge
        app.workspace.write_text(&pid2, "main.tex", "theirs\n");
        commit(&app, &pid2, "theirs").unwrap();
        push_pull(&app, &pid2, "push").unwrap();
        app.workspace.write_text(&pid, "main.tex", "ours\n");
        commit(&app, &pid, "ours").unwrap();
        let err = push_pull(&app, &pid, "pull").unwrap_err();
        assert!(err.contains("merge conflict"), "{err}");
        assert_eq!(app.workspace.file_map(&pid).unwrap()["main.tex"], "ours\n");
        assert!(!repo_dir(&app, &pid)
            .unwrap()
            .join(".git/MERGE_HEAD")
            .exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn checkout_updates_the_project() {
        let app = crate::App::test_app();
        let pid = proj(&app, "git-switch");
        init(&app, &pid, "").unwrap();
        app.workspace.write_text(&pid, "main.tex", "on main\n");
        commit(&app, &pid, "main").unwrap();
        new_branch(&app, &pid, "draft", "").unwrap();
        app.workspace.write_text(&pid, "main.tex", "on draft\n");
        app.workspace.write_text(&pid, "ch/new.tex", "draft only\n");
        app.workspace.write_blob(&pid, "fig.png", &[0, 159, 1]);
        commit(&app, &pid, "draft").unwrap();

        checkout(&app, &pid, "main").unwrap();
        let files = app.workspace.file_map(&pid).unwrap();
        assert_eq!(files["main.tex"], "on main\n");
        assert!(!files.contains_key("ch/new.tex"));
        checkout(&app, &pid, "draft").unwrap();
        assert_eq!(
            app.workspace.file_map(&pid).unwrap()["ch/new.tex"],
            "draft only\n"
        );
        assert_eq!(
            app.workspace.file(&pid, "fig.png").unwrap(),
            Some((true, vec![0, 159, 1]))
        );
        assert!(checkout(&app, &pid, "--orphan=x").is_err());
    }

    #[test]
    fn sync_never_writes_outside_the_worktree_or_into_git() {
        let app = crate::App::test_app();
        let pid = proj(&app, "git-paths");
        init(&app, &pid, "").unwrap();
        let victim = std::env::temp_dir().join(format!("tw-git-{}", uuid::Uuid::new_v4()));
        app.workspace
            .write_text(&pid, victim.to_str().unwrap(), "x");
        app.workspace.write_text(&pid, ".git/config", "[broken");
        app.workspace.write_text(&pid, "ok.tex", "fine");
        commit(&app, &pid, "c").unwrap();
        assert!(!victim.exists());
        assert!(repo_dir(&app, &pid).unwrap().join("ok.tex").exists());
        assert_eq!(status(&app, &pid).unwrap()["configured"], true);
    }
}
