//! twserver — the browser test harness. Serves the SPA from `ui/` and routes
//! `/api/*` into `twcore::dispatch`, so the original Playwright e2e suite can
//! drive the ported backend without Tauri.
//!
//! Usage: `twserver [--db PATH] [--static DIR] [--port N]`
//!
//! The API only answers this origin: requests from other web pages, or for a
//! host name that isn't loopback, are refused.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use serde_json::{json, Value};
use tower_http::services::ServeDir;

use twcore::{App, Out};

#[tokio::main]
async fn main() {
    twcore::pathenv::augment();
    let mut db = None;
    let mut static_dir = None;
    let mut port: u16 = 8000;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--db" => db = Some(PathBuf::from(args.next().expect("--db PATH"))),
            "--static" => static_dir = Some(PathBuf::from(args.next().expect("--static DIR"))),
            "--port" => port = args.next().expect("--port N").parse().expect("port number"),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let cwd = std::env::current_dir().unwrap();
    let static_dir = static_dir.unwrap_or_else(|| cwd.join("ui"));
    let db_path = db
        .or_else(|| std::env::var("TEX2WORD_DB").ok().map(PathBuf::from))
        .unwrap_or_else(|| cwd.join("twserver.db"));
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let config = twcore::config::Config::load(&cwd.join("config.toml"));
    let app = App::new(db_path, static_dir, config);
    let _ = twcore::net::load(&app.db);
    app.autosave.start(app.workspace.clone(), app.db.clone());

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let app_handle = app.clone();
    let router = Router::new()
        .route("/api/{*rest}", any(api_handler))
        .route("/healthz", get(|| async { "ok" }))
        .fallback_service(ServeDir::new(app.static_dir.clone()))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    eprintln!("twserver on http://{}", listener.local_addr().unwrap());
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap();
    // durability on shutdown: stop the cadence thread, flush the working set
    app_handle.autosave.stop();
    app_handle.workspace.flush_all();
}

async fn api_handler(State(app): State<Arc<App>>, req: axum::http::Request<Body>) -> Response {
    if !same_origin(req.headers()) {
        let detail = json!({ "detail": "cross-origin requests are refused" });
        return (StatusCode::FORBIDDEN, Json(detail)).into_response();
    }
    let method = req.method().as_str().to_string();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // still percent-encoded: the router decodes each segment itself, once
    let path = format!("{}{}", req.uri().path(), query);
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let token = request_token(req.headers(), &query);
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = body_from_bytes(&method, &content_type, &bytes);
    // the backend does blocking IO (SQLite, LLM requests) — keep it off the
    // async reactor
    let app2 = app.clone();
    let method2 = method.clone();
    let path2 = path.clone();
    let result = tokio::task::spawn_blocking(move || {
        twcore::dispatch_with(&app2, &method2, &path2, body, token.as_deref())
    })
    .await
    .unwrap_or_else(|e| {
        Err(twcore::ApiError {
            status: 500,
            detail: format!("internal: {e}"),
        })
    });
    let cookie = result
        .as_ref()
        .ok()
        .and_then(|out| session_cookie(&path, out));
    let mut response = match result {
        Ok(Out::Json(v, status)) if v.get("__sse").is_some() => {
            let events = v["__sse"].as_array().cloned().unwrap_or_default();
            let mut sse = String::new();
            for e in events {
                sse.push_str(&format!("data: {}\n\n", e));
            }
            Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::from(sse))
                .unwrap()
        }
        Ok(out) => render(out),
        Err(e) => {
            let status =
                StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (status, Json(json!({ "detail": e.detail }))).into_response()
        }
    };
    if let Some(hv) = cookie.and_then(|c| header::HeaderValue::from_str(&c).ok()) {
        response.headers_mut().insert(header::SET_COOKIE, hv);
    }
    response
}

const SESSION_COOKIE: &str = "tw_session";

fn header_str(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The request is for a loopback name (so a rebound DNS name gets nothing)
/// and, when a browser says where it comes from, from this very origin.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(host) = header_str(headers, header::HOST) else {
        return false;
    };
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    if !["127.0.0.1", "localhost", "::1"]
        .iter()
        .any(|l| name.eq_ignore_ascii_case(l))
    {
        return false;
    }
    if headers.contains_key(header::ORIGIN) {
        let from = header_str(headers, header::ORIGIN).and_then(|o| {
            o.strip_prefix("http://")
                .or_else(|| o.strip_prefix("https://"))
        });
        if !from.is_some_and(|f| f.eq_ignore_ascii_case(host)) {
            return false;
        }
    }
    matches!(
        header_str(headers, "sec-fetch-site"),
        None | Some("same-origin" | "none")
    )
}

/// The session token of a request. The Authorization header wins, then
/// `?access_token=` (which the router reads itself), then the login cookie,
/// which covers the uploads and links that can't set a header.
fn request_token(headers: &HeaderMap, query: &str) -> Option<String> {
    if let Some(t) =
        header_str(headers, header::AUTHORIZATION).and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(t.to_string());
    }
    let in_query = query
        .trim_start_matches('?')
        .split('&')
        .any(|p| p.starts_with("access_token="));
    if in_query {
        return None;
    }
    header_str(headers, header::COOKIE)?
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_string())
}

/// `Set-Cookie` for a successful login, registration or logout.
fn session_cookie(path: &str, out: &Out) -> Option<String> {
    let attrs = "HttpOnly; SameSite=Strict; Path=/";
    match (path, out) {
        ("/api/auth/login" | "/api/auth/register", Out::Json(v, _)) => {
            let token = v["token"].as_str()?;
            Some(format!("{SESSION_COOKIE}={token}; {attrs}"))
        }
        ("/api/auth/logout", _) => Some(format!("{SESSION_COOKIE}=; Max-Age=0; {attrs}")),
        _ => None,
    }
}

/// JSON bodies pass through; multipart uploads are unpacked into the same
/// `__multipart` envelope the Tauri bridge sends, so `dispatch` sees one shape.
fn body_from_bytes(method: &str, content_type: &str, bytes: &[u8]) -> Value {
    if method == "GET" || method == "DELETE" || bytes.is_empty() {
        return Value::Null;
    }
    if content_type.starts_with("multipart/form-data") {
        let boundary = content_type
            .split(';')
            .find_map(|p| p.trim().strip_prefix("boundary="))
            .unwrap_or("")
            .trim_matches('"');
        if let Some(mp) = parse_multipart(bytes, boundary) {
            return json!({ "__multipart": mp });
        }
        return Value::Null;
    }
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

/// Minimal multipart/form-data reader: the first file part, as the SPA only
/// ever uploads a single `file` field (assets and archive imports).
fn parse_multipart(bytes: &[u8], boundary: &str) -> Option<Value> {
    use base64::Engine;
    let delim = format!("--{boundary}");
    let text_end = bytes.len();
    let mut pos = 0usize;
    let find = |from: usize, needle: &[u8]| -> Option<usize> {
        bytes[from..text_end]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let first = find(pos, delim.as_bytes())?;
    pos = first + delim.len();
    while pos < text_end {
        // at a boundary: either `--` (end) or CRLF then part headers
        if bytes[pos..].starts_with(b"--") {
            break;
        }
        while pos < text_end && (bytes[pos] == b'\r' || bytes[pos] == b'\n') {
            pos += 1;
        }
        let hdr_end = find(pos, b"\r\n\r\n")?;
        let headers = String::from_utf8_lossy(&bytes[pos..hdr_end]).to_string();
        let body_start = hdr_end + 4;
        let next = find(body_start, delim.as_bytes()).unwrap_or(text_end);
        // trim the trailing CRLF that belongs to the boundary
        let mut body_end = next;
        if body_end >= 2 && &bytes[body_end - 2..body_end] == b"\r\n" {
            body_end -= 2;
        }
        let filename = headers
            .lines()
            .find(|l| l.to_lowercase().starts_with("content-disposition"))
            .and_then(|l| {
                l.split(';').find_map(|p| {
                    let p = p.trim();
                    p.strip_prefix("filename=")
                        .map(|f| f.trim_matches('"').to_string())
                })
            })
            .unwrap_or_default();
        let data = bytes[body_start..body_end].to_vec();
        return Some(json!({
            "filename": filename,
            "data_b64": base64::engine::general_purpose::STANDARD.encode(data),
        }));
    }
    None
}

fn render(out: Out) -> Response {
    match out {
        Out::Json(_, 204) => StatusCode::NO_CONTENT.into_response(),
        Out::Json(v, status) => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            (code, Json(v)).into_response()
        }
        Out::Raw {
            body,
            mime,
            filename,
            status,
        } => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let mut resp = Response::new(Body::from(body));
            *resp.status_mut() = code;
            if let Ok(hv) = header::HeaderValue::from_str(&mime) {
                resp.headers_mut().insert(header::CONTENT_TYPE, hv);
            }
            if let Some(name) = filename {
                if let Ok(hv) = header::HeaderValue::from_str(&format!(
                    "inline; filename=\"{}\"",
                    name.replace('"', "")
                )) {
                    resp.headers_mut()
                        .insert(HeaderName::from_static("content-disposition"), hv);
                }
            }
            resp
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (HeaderName::from_static(k), v.parse().unwrap()))
            .collect()
    }

    #[test]
    fn only_this_origin_is_answered() {
        let host = ("host", "127.0.0.1:8000");
        assert!(same_origin(&headers(&[host])));
        assert!(same_origin(&headers(&[("host", "[::1]:8000")])));
        assert!(same_origin(&headers(&[
            host,
            ("origin", "http://127.0.0.1:8000"),
            ("sec-fetch-site", "same-origin"),
        ])));
        for bad in [
            &[][..],
            &[("host", "evil.example:8000")][..],
            &[host, ("origin", "http://evil.example")][..],
            &[host, ("origin", "http://127.0.0.1:9999")][..],
            &[host, ("origin", "null")][..],
            &[host, ("sec-fetch-site", "cross-site")][..],
            &[host, ("sec-fetch-site", "same-site")][..],
        ] {
            assert!(!same_origin(&headers(bad)), "{bad:?}");
        }
    }

    #[test]
    fn the_header_beats_the_query_which_beats_the_cookie() {
        let both = headers(&[
            ("authorization", "Bearer h"),
            ("cookie", "a=1; tw_session=c"),
        ]);
        assert_eq!(request_token(&both, "").as_deref(), Some("h"));
        let cookie = headers(&[("cookie", "a=1; tw_session=c")]);
        assert_eq!(request_token(&cookie, "").as_deref(), Some("c"));
        assert_eq!(request_token(&cookie, "?x=1&access_token=q"), None);
        assert_eq!(request_token(&HeaderMap::new(), ""), None);
    }

    #[test]
    fn login_sets_the_cookie_and_logout_clears_it() {
        let ok = Out::Json(json!({ "token": "t" }), 200);
        let set = session_cookie("/api/auth/login", &ok).unwrap();
        assert!(set.starts_with("tw_session=t;") && set.contains("SameSite=Strict"));
        let clear = session_cookie("/api/auth/logout", &ok).unwrap();
        assert!(clear.contains("Max-Age=0"));
        assert_eq!(session_cookie("/api/projects", &ok), None);
    }
}
