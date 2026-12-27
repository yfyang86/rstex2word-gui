//! App-level network settings: the proxy every outbound HTTP client uses
//! (LLM providers, bibliography lookups, arXiv imports), persisted in
//! app_settings and live-updatable from the Settings panel.

use std::sync::RwLock;
use std::time::Duration;

use serde_json::{json, Value};

use crate::db::Database;

#[derive(Debug, Clone, Default)]
pub struct ProxyConfig {
    pub enabled: bool,
    /// e.g. "http://127.0.0.1:7897"
    pub url: String,
}

static PROXY: RwLock<Option<ProxyConfig>> = RwLock::new(None);

pub fn proxy() -> ProxyConfig {
    {
        let g = PROXY.read().unwrap();
        if let Some(p) = g.as_ref() {
            return p.clone();
        }
    }
    // not loaded yet: nothing configured (env HTTP(S)_PROXY still applies —
    // reqwest reads it automatically)
    ProxyConfig::default()
}

fn normalize(url: &str) -> String {
    let u = url.trim().to_string();
    if u.is_empty() || u.contains("://") {
        u
    } else {
        format!("http://{u}")
    }
}

/// Set the runtime proxy (no persistence — the route layer persists too).
pub fn set_proxy(cfg: ProxyConfig) {
    *PROXY.write().unwrap() = Some(cfg);
}

/// Load from app_settings (falling back to no proxy).
pub fn load(db: &Database) -> ProxyConfig {
    use rusqlite::OptionalExtension;
    let stored: Option<String> = {
        let conn = db.conn.lock();
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = 'net.proxy'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None)
    };
    let cfg = stored
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map(|v| ProxyConfig {
            enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            url: v
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .unwrap_or_default();
    set_proxy(cfg.clone());
    cfg
}

pub fn save(db: &Database, cfg: &ProxyConfig) {
    let conn = db.conn.lock();
    let v = json!({ "enabled": cfg.enabled, "url": cfg.url });
    let _ = conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES ('net.proxy', ?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![v.to_string(), crate::db::now()],
    );
}

/// The shared client factory: applies the configured proxy on top of the
/// environment (reqwest honors HTTP(S)_PROXY unless overridden).
pub fn http_client(timeout: Duration) -> reqwest::blocking::Client {
    let mut builder = reqwest::blocking::Client::builder()
        .user_agent("tex2word-web/0.1 (https://github.com/yfyang86)")
        .timeout(timeout);
    let p = proxy();
    if p.enabled && !p.url.trim().is_empty() {
        if let Ok(proxy) = reqwest::Proxy::all(&normalize(&p.url)) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build().unwrap_or_default()
}

/// The settings payload the panel reads/writes.
pub fn app_settings(db: &Database) -> Value {
    let p = load(db);
    json!({ "proxy": { "enabled": p.enabled, "url": p.url } })
}

/// Apply + persist; `body` is a partial {proxy: {enabled?, url?}}.
pub fn update_app_settings(db: &Database, body: &Value) -> Value {
    let mut cur = load(db);
    if let Some(p) = body.get("proxy") {
        if let Some(e) = p.get("enabled").and_then(Value::as_bool) {
            cur.enabled = e;
        }
        if let Some(u) = p.get("url").and_then(Value::as_str) {
            cur.url = u.trim().to_string();
        }
    }
    set_proxy(cur.clone());
    save(db, &cur);
    json!({ "proxy": { "enabled": cur.enabled, "url": cur.url } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_client() {
        let db = Database::open_memory();
        let cfg = load(&db);
        assert!(!cfg.enabled && cfg.url.is_empty());
        // set a proxy like the panel does
        let out = update_app_settings(
            &db,
            &json!({ "proxy": { "enabled": true, "url": "127.0.0.1:7897" } }),
        );
        assert_eq!(out["proxy"]["enabled"], true);
        assert_eq!(out["proxy"]["url"], "127.0.0.1:7897");
        // runtime + persisted
        let p = proxy();
        assert!(p.enabled && p.url == "127.0.0.1:7897");
        let again = load(&db);
        assert!(again.enabled && again.url == "127.0.0.1:7897");
        // the client factory builds fine with the proxy armed
        let _ = http_client(Duration::from_secs(1));
        // partial update keeps the other field
        let out = update_app_settings(&db, &json!({ "proxy": { "enabled": false } }));
        assert_eq!(out["proxy"]["enabled"], false);
        assert_eq!(out["proxy"]["url"], "127.0.0.1:7897");
    }

    #[test]
    fn scheme_normalization() {
        assert_eq!(normalize("127.0.0.1:7897"), "http://127.0.0.1:7897");
        assert_eq!(normalize("http://127.0.0.1:7897"), "http://127.0.0.1:7897");
        assert_eq!(normalize("socks5://x:1080"), "socks5://x:1080");
        assert_eq!(normalize(""), "");
    }
}

/// `GET /api/app/net-test` — one tiny outbound request through the configured
/// client stack (proxy applied), for the Settings panel's Test button.
pub fn net_test() -> Value {
    let t0 = std::time::Instant::now();
    let client = http_client(Duration::from_secs(15));
    let host = "export.arxiv.org";
    match client
        .get("https://export.arxiv.org/api/query?id_list=2301.12345&max_results=1")
        .header("Accept", "application/atom+xml")
        .send()
    {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            let ok = status.is_success() && body.contains("<entry");
            json!({
                "ok": ok,
                "host": host,
                "status": status.as_u16(),
                "ms": t0.elapsed().as_millis() as u64,
                "error": if ok { Value::Null } else { Value::String(format!("arXiv answered HTTP {}", status.as_u16())) },
            })
        }
        Err(e) => json!({
            "ok": false, "host": host,
            "status": 0,
            "ms": t0.elapsed().as_millis() as u64,
            "error": e.to_string(),
        }),
    }
}
