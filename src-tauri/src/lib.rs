//! The Tauri shell: a thin adapter between the webview's `bridge.js` and
//! `twcore`. All app logic lives in the `twcore` crate; this file only owns
//! the window, the IPC surface and desktop integration (dialogs, data dir).

use base64::Engine;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};
use twcore::{App, IpcResult};

/// The single IPC surface. Async + `spawn_blocking` so the (blocking) twcore
/// dispatch never runs on the UI thread — sync commands run on main and every
/// keystroke-preview used to serialize behind it.
#[tauri::command]
async fn api(
    app: State<'_, Arc<App>>,
    method: String,
    path: String,
    body: serde_json::Value,
) -> Result<IpcResult, String> {
    let app = app.inner().clone();
    tauri::async_runtime::spawn_blocking(move || twcore::ipc_call(&app, &method, &path, body))
        .await
        .map_err(|e| format!("ipc task failed: {e}"))
}

/// Save a base64 payload through the native save dialog. Returns the chosen
/// path, or null when the user cancelled.
#[tauri::command]
async fn save_data_b64(
    handle: AppHandle,
    data_b64: String,
    filename: String,
) -> Result<Option<String>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data_b64)
        .map_err(|e| format!("bad base64: {e}"))?;
    save_bytes_dialog(&handle, &filename, &bytes).await
}

/// Save a `data:` URL (preview PNGs etc.).
#[tauri::command]
async fn save_data_url(
    handle: AppHandle,
    data_url: String,
    filename: String,
) -> Result<Option<String>, String> {
    let (meta, b64) = data_url
        .split_once(',')
        .ok_or_else(|| "not a data URL".to_string())?;
    let bytes = if meta.contains(";base64") {
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("bad base64: {e}"))?
    } else {
        percent_decode(b64)
    };
    save_bytes_dialog(&handle, &filename, &bytes).await
}

async fn save_bytes_dialog(
    handle: &AppHandle,
    filename: &str,
    bytes: &[u8],
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    handle
        .dialog()
        .file()
        .set_file_name(filename)
        .add_filter("File", &[&ext])
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|e| e.to_string())? else {
        return Ok(None); // cancelled
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

fn percent_decode(s: &str) -> Vec<u8> {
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
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Finder/Dock launches don't inherit the shell PATH; figure tools
    // (xelatex, pdftoppm, gs) live outside the launchd default. Must precede
    // the first figure request — availability is cached per process.
    twcore::pathenv::augment();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|handle| {
            let dir = handle.path().app_data_dir().expect("app data dir");
            std::fs::create_dir_all(&dir).expect("create app data dir");
            let config = twcore::config::Config::load(&dir.join("config.toml"));
            let static_dir = {
                // dev: <repo>/ui next to the binary's target dir;
                // packaged: the bundled Resources/ui (standalone/build.sh
                // copies the TikZ editor bundle there — it may be the only
                // thing in it, the SPA itself is embedded in the binary);
                // last resort: a copy in app-data
                let candidates = [
                    std::env::current_dir()
                        .map(|c| c.join("ui"))
                        .unwrap_or_default(),
                    handle
                        .path()
                        .resource_dir()
                        .map(|r| r.join("ui"))
                        .unwrap_or_default(),
                    dir.join("ui"),
                ];
                candidates
                    .into_iter()
                    .find(|d| {
                        d.join("index.html").exists()
                            || d.join("vendor/tikz-editor/index.html").exists()
                    })
                    .unwrap_or_else(|| dir.join("ui"))
            };
            let db = std::env::var("TEX2WORD_DB")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| dir.join("tex2word.db"));
            let app = App::new(db, static_dir, config);
            app.set_desktop(true);
            let _ = twcore::net::load(&app.db);
            app.autosave.start(app.workspace.clone(), app.db.clone());
            handle.manage(app);
            Ok(())
        })
        .register_uri_scheme_protocol("twasset", |ctx, request| {
            // twasset://localhost/api/projects/{id}/files/{path}/raw → dispatch
            let app = ctx.app_handle().state::<std::sync::Arc<App>>();
            let path = request.uri().path().to_string();
            let out = twcore::ipc_call(&app, "GET", &path, serde_json::Value::Null);
            use tauri::http::{HeaderValue, Response};
            if out.ok {
                let data = out.data.unwrap_or(serde_json::Value::Null);
                if let Some(b64) = data.get("data_b64").and_then(|v| v.as_str()) {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .unwrap_or_default();
                    let mime = data
                        .get("mime")
                        .and_then(|v| v.as_str())
                        .unwrap_or("application/octet-stream")
                        .to_string();
                    let mut resp = Response::new(bytes);
                    if let Ok(hv) = HeaderValue::from_str(&mime) {
                        resp.headers_mut().insert("Content-Type", hv);
                    }
                    return resp;
                }
                let body = serde_json::to_vec(&data).unwrap_or_default();
                let mut resp = Response::new(body);
                resp.headers_mut()
                    .insert("Content-Type", HeaderValue::from_static("application/json"));
                return resp;
            }
            let detail = match out.detail {
                Some(serde_json::Value::String(s)) => s,
                Some(other) => other.to_string(),
                None => "not found".into(),
            };
            let status = out.status.unwrap_or(404);
            Response::builder()
                .status(status as u16)
                .body(detail.into_bytes())
                .unwrap()
        })
        .invoke_handler(tauri::generate_handler![api, save_data_b64, save_data_url])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            // durability on quit: flush the working set before exit so the
            // DB matches what the user last saw. Cmd+Q and the macOS Quit
            // menu item only deliver `Exit`, never `ExitRequested`, and the
            // process ends without running destructors.
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                if let Some(state) = app.try_state::<std::sync::Arc<App>>() {
                    state.autosave.stop();
                    state.workspace.flush_all();
                }
            }
        });
}
