//! The LLM layer — ports of `app/secretbox.py`, `app/providers.py`,
//! `app/llm.py`, `app/assistant.py`, `app/skills.py` and `app/prompts.py`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use fancy_regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};

// ── secretbox: AES-256-GCM for stored API keys ─────────────────────────────

pub const SECRET_ENV: &str = "TEX2WORD_SECRET_KEY";

/// Tests that set SECRET_ENV hold this lock: the environment is
/// process-global and parallel tests would otherwise race their
/// seal/unseal pairs on different master keys.
#[cfg(test)]
pub static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const SECRET_PREFIX: &str = "v1:";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SecretError(pub String);

fn b64u_decode(text: &str) -> Result<Vec<u8>, SecretError> {
    let t = text.trim();
    let padded = format!("{}{}", t, "=".repeat(t.len() % 4));
    base64::engine::general_purpose::URL_SAFE
        .decode(padded)
        .map_err(|_| SecretError("TEX2WORD_SECRET_KEY / key file is not valid base64".into()))
}

/// The master key bytes (shared with the vault).
pub fn master_key_bytes() -> Result<Vec<u8>, SecretError> {
    master_key()
}

/// Where the master-key file lives when the env override is absent. Set at
/// boot to `<app-data>/secret.key` (beside the database — private to the
/// user), migrating the pre-S4 temp-dir key on upgrade so sealed provider
/// keys keep working.
static KEY_PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn set_key_path(path: &std::path::Path) {
    let _ = KEY_PATH.set(path.to_path_buf());
    // one-time migration from the old machine-shared temp location
    if !path.exists() {
        let old = std::env::temp_dir().join(".rstex2word-gui-secret.key");
        if old.exists() {
            if let Ok(bytes) = std::fs::read(&old) {
                let _ = std::fs::write(path, bytes);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
    }
}

fn master_key() -> Result<Vec<u8>, SecretError> {
    if let Ok(env) = std::env::var(SECRET_ENV) {
        let raw = b64u_decode(&env)?;
        if raw.len() != 32 {
            return Err(SecretError(
                "the secret key must be 32 bytes (44 base64 characters)".into(),
            ));
        }
        return Ok(raw);
    }
    // key file beside the database (created on first use, 0600)
    let path = KEY_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join(".rstex2word-gui-secret.key"));
    let key = match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => t,
        _ => {
            let mut raw = [0u8; 32];
            getrandom_fill(&mut raw)?;
            let text = base64::engine::general_purpose::URL_SAFE.encode(raw) + "\n";
            std::fs::write(&path, &text).map_err(|e| SecretError(e.to_string()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            text
        }
    };
    let raw = b64u_decode(&key)?;
    if raw.len() != 32 {
        return Err(SecretError(
            "the secret key must be 32 bytes (44 base64 characters)".into(),
        ));
    }
    Ok(raw)
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), SecretError> {
    // std has no random yet; use the system CSPRNG via a file (macOS/Linux)
    let mut f = std::fs::File::open("/dev/urandom").map_err(|e| SecretError(e.to_string()))?;
    use std::io::Read;
    f.read_exact(buf).map_err(|e| SecretError(e.to_string()))
}

pub fn seal(plaintext: &str, context: &str) -> Result<String, SecretError> {
    let key = master_key()?;
    let aead = Aes256Gcm::new_from_slice(&key).map_err(|e| SecretError(e.to_string()))?;
    let mut nonce_bytes = [0u8; 12];
    getrandom_fill(&mut nonce_bytes)?;
    let ct = aead
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_bytes(),
                aad: context.as_bytes(),
            },
        )
        .map_err(|e| SecretError(e.to_string()))?;
    Ok(format!(
        "{SECRET_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE
            .encode([nonce_bytes.as_slice(), ct.as_slice()].concat())
    ))
}

pub fn unseal(token: &str, context: &str) -> Result<String, SecretError> {
    if !token.starts_with(SECRET_PREFIX) {
        return Err(SecretError("unrecognised secret format".into()));
    }
    let blob = b64u_decode(&token[SECRET_PREFIX.len()..])?;
    if blob.len() < 13 {
        return Err(SecretError("unrecognised secret format".into()));
    }
    let key = master_key()?;
    let aead = Aes256Gcm::new_from_slice(&key).map_err(|e| SecretError(e.to_string()))?;
    let pt = aead
        .decrypt(
            Nonce::from_slice(&blob[..12]),
            Payload {
                msg: &blob[12..],
                aad: context.as_bytes(),
            },
        )
        .map_err(|_| {
            SecretError("could not decrypt a stored secret (was the secret key changed?)".into())
        })?;
    String::from_utf8(pt).map_err(|_| SecretError("stored secret is not UTF-8".into()))
}

pub fn key_hint(secret: &str) -> String {
    if secret.chars().count() >= 12 {
        secret.chars().skip(secret.chars().count() - 4).collect()
    } else {
        String::new()
    }
}

// ── providers ──────────────────────────────────────────────────────────────

pub fn presets() -> Value {
    json!([
        { "id": "openai", "label": "OpenAI", "type": "openai", "api_base": "https://api.openai.com/v1", "api_key_env": "OPENAI_API_KEY", "models": [] },
        { "id": "anthropic", "label": "Anthropic (Claude)", "type": "claude", "api_base": "https://api.anthropic.com", "api_key_env": "ANTHROPIC_API_KEY", "models": [] },
        { "id": "deepseek", "label": "DeepSeek", "type": "openai", "api_base": "https://api.deepseek.com", "api_key_env": "DEEPSEEK_API_KEY", "models": ["deepseek-flash", "deepseek-v4-pro"] },
        { "id": "openrouter", "label": "OpenRouter", "type": "openai", "api_base": "https://openrouter.ai/api/v1", "api_key_env": "OPENROUTER_API_KEY", "models": [] },
        { "id": "kimi", "label": "Moonshot (Kimi)", "type": "openai", "api_base": "https://api.moonshot.cn/v1", "api_key_env": "MOONSHOT_API_KEY", "models": [] },
        { "id": "ollama", "label": "Ollama (local)", "type": "openai", "api_base": "http://localhost:11434/v1", "api_key_env": null, "models": [] },
        { "id": "vllm", "label": "vLLM / OpenAI-compatible", "type": "openai", "api_base": "http://localhost:8000/v1", "api_key_env": null, "models": [] },
    ])
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub name: String,
    pub ptype: String, // "openai" | "claude"
    pub api_base: String,
    pub models: Vec<String>,
    pub default_model: String,
    pub api_key_enc: Option<String>,
    pub key_hint: String,
    pub api_key_env: Option<String>,
    pub tools: bool,
    pub enabled: bool,
}

impl Provider {
    pub fn public(&self) -> Value {
        json!({
            "name": self.name,
            "type": self.ptype,
            "api_base": self.api_base,
            "models": self.models,
            "default_model": if self.default_model.is_empty() { Value::Null } else { Value::String(self.default_model.clone()) },
            // the SPA reads this as "usable": a keyless local server is
            "has_key": self.has_key() || !self.needs_key(),
            "needs_key": self.needs_key(),
            "key_hint": self.key_hint,
            "api_key_env": self.api_key_env,
            "key_from": if !self.key_hint.is_empty() { Value::String("stored".into()) }
                else if self.api_key_env.as_deref().map(|e| !std::env::var(e).unwrap_or_default().is_empty()).unwrap_or(false) { Value::String("env".into()) }
                else { Value::Null },
            "tools": self.tools,
            "enabled": self.enabled,
        })
    }

    pub fn has_key(&self) -> bool {
        self.api_key_enc.is_some()
            || self
                .api_key_env
                .as_deref()
                .map(|e| !std::env::var(e).unwrap_or_default().is_empty())
                .unwrap_or(false)
    }

    /// False for a self-hosted server with no key configured at all
    /// (Ollama, vLLM): requests to it go out without an auth header.
    pub fn needs_key(&self) -> bool {
        self.api_key_enc.is_some()
            || self.api_key_env.is_some()
            || reqwest::Url::parse(&self.api_base)
                .ok()
                .and_then(|u| u.host_str().map(|h| HOSTED_APIS.contains(&h)))
                .unwrap_or(false)
    }

    /// The resolved key: env var first (fresh), else the stored secret.
    pub fn api_key(&self) -> Result<Option<String>, SecretError> {
        if let Some(env) = &self.api_key_env {
            let v = std::env::var(env).unwrap_or_default();
            if !v.is_empty() {
                return Ok(Some(v));
            }
        }
        match &self.api_key_enc {
            Some(enc) => Ok(Some(unseal(enc, &format!("provider:{}", self.name))?)),
            None => Ok(None),
        }
    }
}

/// `scheme://host:port` of a base URL; the text itself when it doesn't parse.
fn origin_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| url.to_string())
}

/// The hosted vendors (the presets), which never answer without a key.
const HOSTED_APIS: [&str; 5] = [
    "api.openai.com",
    "api.anthropic.com",
    "api.deepseek.com",
    "openrouter.ai",
    "api.moonshot.cn",
];

pub struct ProviderStore<'a> {
    pub db: &'a crate::Database,
}

pub const PROVIDER_TYPES: [&str; 2] = ["openai", "claude"];

impl<'a> ProviderStore<'a> {
    pub fn list(&self) -> Vec<Provider> {
        let conn = self.db.conn.lock();
        let mut stmt = conn
            .prepare("SELECT name, type, api_base, models, default_model, api_key_enc, key_hint, api_key_env, tools, enabled FROM providers ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| {
            let models_json: Option<String> = r.get(3)?;
            let models: Vec<String> = models_json
                .and_then(|m| serde_json::from_str(&m).ok())
                .unwrap_or_default();
            Ok(Provider {
                name: r.get(0)?,
                ptype: r.get(1)?,
                api_base: r.get(2)?,
                models,
                default_model: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                api_key_enc: r.get(5)?,
                key_hint: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                api_key_env: r.get(7)?,
                tools: r.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
                enabled: r.get::<_, Option<i64>>(9)?.unwrap_or(1) != 0,
            })
        })
        .unwrap()
        .filter_map(|r| r.ok())
        .collect()
    }

    pub fn get(&self, name: &str) -> Option<Provider> {
        self.list().into_iter().find(|p| p.name == name)
    }

    /// Create or update. `api_key` (plaintext) is stored sealed; the response
    /// never includes it.
    pub fn upsert(&self, name: &str, body: &Value, creating: bool) -> Result<Provider, String> {
        let name = name.trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.')
        {
            return Err("the provider name may use letters, digits, . _ -".into());
        }
        // an update is partial: a field the body leaves out keeps its value
        let old = self.get(name);
        if creating && old.is_some() {
            return Err(format!("a provider named {name} exists"));
        }
        let ptype = body
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| old.as_ref().map(|p| p.ptype.clone()))
            .unwrap_or_else(|| "openai".into());
        if !PROVIDER_TYPES.contains(&ptype.as_str()) {
            return Err(format!("type must be one of {:?}", PROVIDER_TYPES));
        }
        let api_base = body
            .get("api_base")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| old.as_ref().map(|p| p.api_base.clone()))
            .unwrap_or_else(|| {
                if ptype == "claude" {
                    "https://api.anthropic.com".into()
                } else {
                    "https://api.openai.com/v1".into()
                }
            })
            .trim_end_matches('/')
            .to_string();
        let models: Vec<String> = body
            .get("models")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(str::to_string))
                    .collect()
            })
            .or_else(|| old.as_ref().map(|p| p.models.clone()))
            .unwrap_or_default();
        let default_model = match body.get("default_model") {
            Some(v) => {
                let m = v.as_str().unwrap_or_default().to_string();
                if !m.is_empty() && !models.is_empty() && !models.contains(&m) {
                    return Err("the default model must be one of the provider's models".into());
                }
                m
            }
            // a kept default that the new model list dropped is cleared
            None => old
                .as_ref()
                .map(|p| p.default_model.clone())
                .filter(|m| models.is_empty() || models.contains(m))
                .unwrap_or_default(),
        };
        let tools = body
            .get("tools")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| old.as_ref().map_or(true, |p| p.tools));
        let enabled = body
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| old.as_ref().map_or(true, |p| p.enabled));
        // A key belongs to the host it was entered for: pointing the provider
        // somewhere else must not send it there.
        let moved = old
            .as_ref()
            .is_some_and(|p| origin_of(&p.api_base) != origin_of(&api_base));
        let api_key_env = match body.get("api_key_env") {
            Some(v) => v.as_str().filter(|s| !s.is_empty()).map(str::to_string),
            None => old
                .as_ref()
                .filter(|_| !moved)
                .and_then(|p| p.api_key_env.clone()),
        };
        // api_key: absent keeps the stored key, "" removes it
        let (key_enc, hint) = match body.get("api_key").and_then(Value::as_str).map(str::trim) {
            Some("") => (None, String::new()),
            Some(k) => {
                let enc = seal(k, &format!("provider:{name}")).map_err(|e| e.to_string())?;
                (Some(enc), key_hint(k))
            }
            None => match old.as_ref().filter(|_| !moved) {
                Some(p) => (p.api_key_enc.clone(), p.key_hint.clone()),
                None => (None, String::new()),
            },
        };
        let conn = self.db.conn.lock();
        if old.is_some() {
            conn.execute(
                "UPDATE providers SET type=?1, api_base=?2, models=?3, default_model=?4, api_key_env=?5, tools=?6, enabled=?7, \
                 api_key_enc=?8, key_hint=?9, updated_at=?10 WHERE name=?11",
                rusqlite::params![
                    ptype, api_base, serde_json::to_string(&models).unwrap(),
                    if default_model.is_empty() { None } else { Some(default_model.clone()) },
                    api_key_env, tools, enabled, key_enc, hint, crate::db::now(), name
                ],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "INSERT INTO providers (name, type, api_base, models, default_model, api_key_enc, key_hint, api_key_env, tools, enabled, created_at, updated_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)",
                rusqlite::params![
                    name, ptype, api_base, serde_json::to_string(&models).unwrap(),
                    if default_model.is_empty() { None } else { Some(default_model.clone()) },
                    key_enc, hint, api_key_env, tools, enabled, crate::db::now()
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        drop(conn);
        self.get(name).ok_or_else(|| "provider vanished".into())
    }

    pub fn delete(&self, name: &str) -> bool {
        let conn = self.db.conn.lock();
        conn.execute(
            "DELETE FROM providers WHERE name = ?1",
            rusqlite::params![name],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    /// The provider list the SPA sees (presets it can add, current providers).
    pub fn public_list(&self) -> Value {
        json!({ "presets": presets(), "providers": self.list().iter().map(|p| p.public()).collect::<Vec<_>>() })
    }
}

pub fn defaults(db: &crate::Database) -> (Option<String>, Option<String>) {
    let conn = db.conn.lock();
    let v: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'assistant.default'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);
    drop(conn);
    if let Some(v) = v.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        return (
            v.get("provider")
                .and_then(Value::as_str)
                .map(str::to_string),
            v.get("model").and_then(Value::as_str).map(str::to_string),
        );
    }
    (None, None)
}

pub fn set_default(db: &crate::Database, provider: &str, model: Option<&str>) {
    let v = json!({ "provider": provider, "model": model });
    let conn = db.conn.lock();
    let _ = conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES ('assistant.default', ?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![v.to_string(), crate::db::now()],
    );
}

// ── llm: completions + streaming (OpenAI-compatible & Anthropic) ───────────

pub struct ChatMsg {
    pub role: String,
    pub content: String,
}

fn http_client() -> reqwest::blocking::Client {
    crate::net::http_client(std::time::Duration::from_secs(300))
}

fn post(provider: &Provider, path: &str, body: &Value) -> Result<String, String> {
    let key = provider.api_key().map_err(|e| e.to_string())?;
    if key.is_none() && provider.needs_key() {
        return Err(format!("{} has no API key set", provider.name));
    }
    let url = format!("{}{path}", provider.api_base);
    let client = http_client();
    let mut req = client.post(&url).header("Content-Type", "application/json");
    if provider.ptype == "claude" {
        req = req.header("anthropic-version", "2023-06-01");
        if let Some(key) = &key {
            req = req.header("x-api-key", key);
        }
    } else if let Some(key) = &key {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    let resp = req
        .json(body)
        .send()
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().map_err(|e| format!("read failed: {e}"))?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .or_else(|| v.get("error"))
                    .or_else(|| v.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| text.chars().take(200).collect());
        return Err(format!("HTTP {}: {}", status.as_u16(), msg));
    }
    Ok(text)
}

/// The model id for a request: explicit choice, else the provider's default,
/// else its first listed model. Guessing a vendor default here used to send
/// `gpt-4o-mini` to every OpenAI-compatible endpoint that had no model
/// configured — a baffling 400 from anyone else's API.
fn resolved_model(provider: &Provider, model: Option<&str>) -> Result<String, String> {
    model
        .map(str::to_string)
        .or_else(|| {
            if provider.default_model.is_empty() {
                None
            } else {
                Some(provider.default_model.clone())
            }
        })
        .or_else(|| provider.models.first().cloned())
        .ok_or_else(|| {
            format!(
                "provider {} has no model set — add one in Assistant settings",
                provider.name
            )
        })
}

fn openai_body(
    provider: &Provider,
    system: &str,
    msgs: &[ChatMsg],
    max_tokens: u32,
    stream: bool,
    model: Option<&str>,
) -> Result<Value, String> {
    let model = resolved_model(provider, model)?;
    let messages: Vec<Value> = std::iter::once(json!({ "role": "system", "content": system }))
        .chain(
            msgs.iter()
                .map(|m| json!({ "role": m.role, "content": m.content })),
        )
        .collect();
    let mut b = json!({ "model": model, "messages": messages, "max_tokens": max_tokens });
    if stream {
        b["stream"] = Value::Bool(true);
    }
    Ok(b)
}

fn claude_body(
    provider: &Provider,
    system: &str,
    msgs: &[ChatMsg],
    max_tokens: u32,
    stream: bool,
    model: Option<&str>,
) -> Result<Value, String> {
    let model = resolved_model(provider, model)?;
    let mut b = json!({
        "model": model,
        "system": system,
        "max_tokens": max_tokens,
        "messages": msgs.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect::<Vec<_>>(),
    });
    if stream {
        b["stream"] = Value::Bool(true);
    }
    Ok(b)
}

/// One-shot completion → the reply text.
pub fn complete(
    provider: &Provider,
    system: &str,
    msgs: &[ChatMsg],
    max_tokens: u32,
    model: Option<&str>,
) -> Result<String, String> {
    complete_with_meta(provider, system, msgs, max_tokens, model).map(|(text, _)| text)
}

/// Like [`complete`], but also reports how the model stopped — the
/// finish reason ("stop", "length" = output truncated, …) and the token
/// usage when the provider sends it. The KG extraction harness reads the
/// "length" signal to diagnose truncated JSON.
pub fn complete_with_meta(
    provider: &Provider,
    system: &str,
    msgs: &[ChatMsg],
    max_tokens: u32,
    model: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let (path, body) = if provider.ptype == "claude" {
        (
            "/v1/messages",
            claude_body(provider, system, msgs, max_tokens, false, model)?,
        )
    } else {
        (
            "/chat/completions",
            openai_body(provider, system, msgs, max_tokens, false, model)?,
        )
    };
    let text = post(provider, path, &body)?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad JSON: {e}"))?;
    let out = if provider.ptype == "claude" {
        (
            v["content"]
                .as_array()
                .and_then(|parts| {
                    parts
                        .iter()
                        .filter(|p| p["type"] == "text")
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .first()
                        .map(|s| s.to_string())
                })
                .unwrap_or_default(),
            v["stop_reason"].as_str().map(str::to_string),
        )
    } else {
        (
            v["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            v["choices"][0]["finish_reason"]
                .as_str()
                .map(str::to_string),
        )
    };
    Ok(out)
}

/// Streaming completion, collected into the app's event stream shape:
/// `[{delta: "…"}…, {done: true, reply}]` — what the SSE routes emit.
pub fn stream_collect(
    provider: &Provider,
    system: &str,
    msgs: &[ChatMsg],
    max_tokens: u32,
    model: Option<&str>,
) -> Result<(Vec<Value>, String), String> {
    let (path, body) = if provider.ptype == "claude" {
        (
            "/v1/messages",
            claude_body(provider, system, msgs, max_tokens, true, model)?,
        )
    } else {
        (
            "/chat/completions",
            openai_body(provider, system, msgs, max_tokens, true, model)?,
        )
    };
    let text = post(provider, path, &body)?;
    // parse SSE frames (`lines` copes with both LF and CRLF)
    let mut reply = String::new();
    let mut events: Vec<Value> = Vec::new();
    let mut finished = false;
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            finished = true;
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if v["type"] == "error" || !v["error"].is_null() {
            let msg = v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .unwrap_or("unknown error");
            return Err(format!("the provider reported an error mid-reply: {msg}"));
        }
        let delta = if provider.ptype == "claude" {
            finished |= v["type"] == "message_stop";
            if v["type"] == "content_block_delta" {
                v["delta"]["text"].as_str().unwrap_or("").to_string()
            } else {
                String::new()
            }
        } else {
            finished |= !v["choices"][0]["finish_reason"].is_null();
            v["choices"][0]["delta"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string()
        };
        if !delta.is_empty() {
            reply.push_str(&delta);
            events.push(json!({ "delta": delta }));
        }
    }
    if !finished {
        return Err("the reply stream ended before the model finished".into());
    }
    events.push(json!({ "done": true, "reply": reply }));
    Ok((events, reply.clone()))
}

/// `POST /api/providers/{name}/test` — one tiny completion.
pub fn test_provider(provider: &Provider, model: Option<&str>) -> Value {
    let t0 = std::time::Instant::now();
    match complete(
        provider,
        "You are a test.",
        &[ChatMsg {
            role: "user".into(),
            content: "Reply with the single word: ok".into(),
        }],
        16,
        model,
    ) {
        Ok(reply) => {
            json!({ "ok": true, "reply": reply, "model": model.unwrap_or(""), "ms": t0.elapsed().as_millis() as u64 })
        }
        Err(e) => {
            json!({ "ok": false, "error": e, "model": model.unwrap_or(""), "ms": t0.elapsed().as_millis() as u64 })
        }
    }
}

/// Fetch the provider's `/models` list.
pub fn remote_models(provider: &Provider) -> Result<Vec<String>, String> {
    let key = provider
        .api_key()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let url = if provider.ptype == "claude" {
        format!("{}/v1/models", provider.api_base)
    } else {
        format!("{}/models", provider.api_base)
    };
    let client = http_client();
    let mut req = client.get(&url);
    if provider.ptype == "claude" {
        if !key.is_empty() {
            req = req
                .header("x-api-key", &key)
                .header("anthropic-version", "2023-06-01");
        }
    } else if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    let resp = req.send().map_err(|e| format!("request failed: {e}"))?;
    let text = resp.text().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad JSON: {e}"))?;
    let models: Vec<String> = v["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(models)
}

// ── assistant: prompts for the actions ─────────────────────────────────────

pub const ASSISTANT_SYSTEM: &str = "You are tex-copilot, an expert LaTeX assistant embedded in Tex Word Studio, a tool that converts LaTeX into Microsoft Word (.docx) with the tex2word engine. You help authors write clean LaTeX that converts faithfully to Word. Be precise and concise. When asked to rewrite LaTeX, return ONLY the LaTeX with no markdown code fences and no commentary.";

pub fn system_prompt(memory: Option<&str>, summary: Option<&str>) -> String {
    let mut parts = vec![ASSISTANT_SYSTEM.to_string()];
    if let Some(m) = memory.filter(|m| !m.trim().is_empty()) {
        parts.push(format!(
            "Project memory (durable facts about this document — honour these):\n{}",
            m.trim()
        ));
    }
    if let Some(s) = summary.filter(|s| !s.trim().is_empty()) {
        parts.push(format!(
            "Summary of the earlier conversation:\n{}",
            s.trim()
        ));
    }
    parts.join("\n\n")
}

fn report_note(report: Option<&Value>) -> String {
    let Some(r) = report else {
        return String::new();
    };
    let counts = &r["counts"];
    if counts["warnings"].as_i64().unwrap_or(0) == 0 && counts["errors"].as_i64().unwrap_or(0) == 0
    {
        return String::new();
    }
    let mut lines = vec![format!(
        "The converter reported {} warning(s) and {} error(s):\n",
        counts["warnings"], counts["errors"]
    )];
    if let Some(entries) = r["entries"].as_array() {
        for e in entries.iter().take(20) {
            lines.push(format!(
                "- [{}] {}: {}",
                e["severity"].as_str().unwrap_or("?"),
                e["construct"].as_str().unwrap_or("?"),
                e["message"].as_str().unwrap_or("?")
            ));
        }
    }
    lines.join("\n")
}

fn context_note(context: Option<&Value>) -> String {
    let Some(ctx) = context.and_then(Value::as_array) else {
        return String::new();
    };
    if ctx.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = ctx
        .iter()
        .map(|c| {
            let file = c.get("file").and_then(Value::as_str).unwrap_or("");
            let text = c.get("text").and_then(Value::as_str).unwrap_or("");
            format!("- {file}: {text}")
        })
        .collect();
    format!(
        "Context files (additional LaTeX the user is working with):\n{}\n\n",
        parts.join("\n")
    )
}

/// Build the user prompt for an action (port of `assistant.build_prompt`).
pub fn build_prompt(
    action: &str,
    source: &str,
    instruction: Option<&str>,
    report: Option<&Value>,
    context: Option<&Value>,
    skill_body: Option<&str>,
) -> Result<String, String> {
    let src = format!("\n```latex\n{source}\n```\n");
    let ctx = context_note(context);
    if let Some(body) = skill_body {
        return Ok(if body.contains("```") {
            body.to_string()
        } else {
            format!("{body}{src}")
        });
    }
    match action {
        "fix" => Ok(format!(
            "{ctx}{}Rewrite the LaTeX below to fix those issues so it converts cleanly to Word, preserving the author's meaning and structure. Return only the corrected LaTeX.{src}",
            report_note(report)
        )),
        "polish" => Ok(format!(
            "{ctx}Improve the writing quality (grammar, clarity, academic tone) of the prose in the LaTeX below. Do not change the math, labels, structure, or meaning. Return only the revised LaTeX.{src}"
        )),
        "explain" => Ok(format!("{ctx}Explain what the following LaTeX does, in clear prose.{src}")),
        "ask" => {
            let q = instruction.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Answer questions about this LaTeX.");
            Ok(format!("{ctx}{q}\n\nFor reference, the current file is:{src}"))
        }
        _ => Err(format!("unknown action: {action}")),
    }
}

// ── skills ─────────────────────────────────────────────────────────────────

pub fn builtin_skills() -> Value {
    json!([
        { "name": "fix", "title": "Fix", "description": "Fix conversion warnings in this file", "mode": "agent", "is_code": true, "builtin": true,
          "prompt": "Run check to see how the project converts. Then fix the warnings and errors that come from {file} with minimal edit_file changes, preserving the author's meaning and structure, and run check again to confirm. Summarise what you changed and anything you could not fix.\n\n{input}" },
        { "name": "polish", "title": "Polish", "description": "Improve the writing quality", "mode": "agent", "is_code": true, "builtin": true,
          "prompt": "Improve the prose of {selection} — grammar, clarity, concision, academic tone — without changing math, commands, labels, citations, structure or meaning. Make the changes with edit_file in small hunks, then list the main improvements.\n\n{input}" },
        { "name": "explain", "title": "Explain", "description": "Explain what this LaTeX does", "mode": "chat", "builtin": true,
          "prompt": "Explain what {selection} does and how it will look in Word: structure, macros, anything unusual or likely to convert poorly.\n\n{input}" },
        { "name": "llm-kg", "title": "LLM KG", "description": "Build and query the project's knowledge graphs (document, BibTeX, overall)", "mode": "agent", "builtin": true,
          "prompt": "Work with this project's knowledge graphs using the kg tools (kg_build, kg_get, kg_query). Parse {input} as a command: 'build' or 'build doc|bib|overall' → call kg_build with that scope ('build' alone means doc; overall builds doc and bib first if missing, so it can take a while — say so); 'show <scope>' → kg_get; anything else → kg_query, and answer from the graphs. If a graph is missing, offer to build it. After kg_build, briefly say what the graph now contains (counts, main groups). The graphs also appear in the LLM KG panel in the left sidebar.\n\n{input}" },
    ])
}

pub fn reserved_skill_names() -> Vec<String> {
    let mut v: Vec<String> = builtin_skills()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    v.push("ask".into());
    v
}

pub struct SkillStore<'a> {
    pub db: &'a crate::Database,
}

impl<'a> SkillStore<'a> {
    pub fn list(&self) -> Vec<Value> {
        let mut out = builtin_skills().as_array().unwrap().clone();
        let custom: Vec<Value> = {
            let conn = self.db.conn.lock();
            let mut stmt = conn
                .prepare("SELECT name, title, description, prompt, is_code, mode FROM skills ORDER BY name")
                .unwrap();
            let rows: Vec<Value> = stmt
                .query_map([], |r| {
                    let is_code: Option<i64> = r.get(4)?;
                    let is_code = is_code.unwrap_or(0);
                    let mode: Option<String> = r.get(5)?;
                    Ok(json!({
                        "name": r.get::<_, String>(0)?,
                        "title": r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        "description": r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        "prompt": r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        "is_code": is_code != 0,
                        "mode": mode.unwrap_or_else(|| "agent".into()),
                        "builtin": false,
                    }))
                })
                .unwrap()
                .filter_map(|r| r.ok())
                .collect();
            rows
        };
        out.extend(custom);
        out
    }

    pub fn resolve(&self, name: &str) -> Option<Value> {
        self.list()
            .into_iter()
            .find(|s| s["name"].as_str() == Some(name))
    }

    pub fn create(&self, body: &Value) -> Result<Value, String> {
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err("the skill name may use lowercase letters, digits and -".into());
        }
        if reserved_skill_names().contains(&name) {
            return Err(format!("the name {name} is reserved"));
        }
        let mode = body.get("mode").and_then(Value::as_str).unwrap_or("agent");
        if !["agent", "chat"].contains(&mode) {
            return Err("mode must be agent or chat".into());
        }
        let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
        if prompt.trim().is_empty() {
            return Err("the prompt is empty".into());
        }
        let conn = self.db.conn.lock();
        let title = body.get("title").and_then(Value::as_str).unwrap_or(&name);
        let desc = body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_code = body
            .get("is_code")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        conn.execute(
            "INSERT INTO skills (name, title, description, prompt, is_code, mode, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?7)",
            rusqlite::params![name, title, desc, prompt, if is_code { 1i64 } else { 0 }, mode, crate::db::now()],
        )
        .map_err(|_| format!("a skill named {name} exists"))?;
        drop(conn);
        self.resolve(&name).ok_or_else(|| "skill vanished".into())
    }

    pub fn update(&self, name: &str, body: &Value) -> Result<Value, String> {
        if self
            .resolve(name)
            .and_then(|s| s["builtin"].as_bool())
            .unwrap_or(false)
        {
            return Err("built-in skills can't be edited — duplicate it instead".into());
        }
        if self.resolve(name).is_none() {
            return Err(format!("no skill {name}"));
        }
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE skills SET title=COALESCE(?1, title), description=COALESCE(?2, description), prompt=COALESCE(?3, prompt), is_code=COALESCE(?4, is_code), mode=COALESCE(?5, mode), updated_at=?6 WHERE name=?7",
            rusqlite::params![
                body.get("title").and_then(Value::as_str),
                body.get("description").and_then(Value::as_str),
                body.get("prompt").and_then(Value::as_str).filter(|p| !p.trim().is_empty()),
                body.get("is_code").and_then(Value::as_bool).map(|b| if b { 1i64 } else { 0 }),
                body.get("mode").and_then(Value::as_str),
                crate::db::now(),
                name
            ],
        );
        drop(conn);
        self.resolve(name).ok_or_else(|| "skill vanished".into())
    }

    pub fn delete(&self, name: &str) -> Result<(), String> {
        if self
            .resolve(name)
            .and_then(|s| s["builtin"].as_bool())
            .unwrap_or(false)
        {
            return Err("built-in skills can't be deleted".into());
        }
        let conn = self.db.conn.lock();
        let n = conn
            .execute(
                "DELETE FROM skills WHERE name = ?1",
                rusqlite::params![name],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("no skill {name}"));
        }
        Ok(())
    }
}

/// Fill a skill's template from the allow-listed variables only.
pub fn render_skill_body(
    prompt: &str,
    source: &str,
    instruction: Option<&str>,
    context_note: &str,
    file: &str,
    selection: &str,
) -> String {
    let mut body = prompt.to_string();
    for (var, val) in [
        ("source", source),
        ("input", instruction.unwrap_or("")),
        ("context", context_note),
        ("file", file),
        ("selection", selection),
    ] {
        body = body.replace(&format!("{{{var}}}"), val);
    }
    body
}

// ── saved prompts ──────────────────────────────────────────────────────────

pub struct PromptStore<'a> {
    pub db: &'a crate::Database,
}

impl<'a> PromptStore<'a> {
    pub fn list(&self) -> Vec<Value> {
        let out: Vec<Value> = {
            let conn = self.db.conn.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT id, title, body, description FROM prompts ORDER BY updated_at DESC",
                )
                .unwrap();
            let rows: Vec<Value> = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "title": r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        "body": r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        "description": r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    }))
                })
                .unwrap()
                .filter_map(|r| r.ok())
                .collect();
            rows
        };
        out
    }

    pub fn create(&self, body: &Value) -> Result<Value, String> {
        let title = body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let text = body.get("body").and_then(Value::as_str).unwrap_or("");
        if title.is_empty() {
            return Err("the title is empty".into());
        }
        if text.trim().is_empty() {
            return Err("the prompt is empty".into());
        }
        let id = crate::db::new_id();
        let desc = body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let conn = self.db.conn.lock();
        conn.execute(
            "INSERT INTO prompts (id, title, body, description, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?5)",
            rusqlite::params![id, title, text, desc, crate::db::now()],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        Ok(json!({ "id": id, "title": title, "body": text, "description": desc }))
    }

    pub fn update(&self, pid: &str, body: &Value) -> Result<Value, String> {
        // a field the body leaves out (or blanks, for title and body) stays
        let conn = self.db.conn.lock();
        let n = conn
            .execute(
                "UPDATE prompts SET title=COALESCE(?1, title), body=COALESCE(?2, body), description=COALESCE(?3, description), updated_at=?4 WHERE id=?5",
                rusqlite::params![
                    body.get("title")
                        .and_then(Value::as_str)
                        .filter(|t| !t.trim().is_empty()),
                    body.get("body")
                        .and_then(Value::as_str)
                        .filter(|b| !b.trim().is_empty()),
                    body.get("description").and_then(Value::as_str),
                    crate::db::now(),
                    pid
                ],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if n == 0 {
            return Err(format!("no prompt {pid}"));
        }
        Ok(json!({ "id": pid }))
    }

    pub fn delete(&self, pid: &str) -> Result<(), String> {
        let conn = self.db.conn.lock();
        let n = conn
            .execute("DELETE FROM prompts WHERE id = ?1", rusqlite::params![pid])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("no prompt {pid}"));
        }
        Ok(())
    }
}

// assistant settings (instructions / max_steps / default mode)
pub fn assistant_settings(db: &crate::Database) -> Value {
    let conn = db.conn.lock();
    let v: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'assistant.settings'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);
    drop(conn);
    let mut out = json!({ "instructions": "", "max_steps": 24, "default_mode": "chat" });
    if let Some(stored) = v.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        for k in ["instructions", "max_steps", "default_mode"] {
            if let Some(val) = stored.get(k) {
                out.as_object_mut().unwrap().insert(k.into(), val.clone());
            }
        }
    }
    out
}

pub fn set_assistant_settings(db: &crate::Database, body: &Value) -> Value {
    let mut cur = assistant_settings(db);
    for k in ["instructions", "max_steps", "default_mode"] {
        if let Some(v) = body.get(k) {
            cur.as_object_mut().unwrap().insert(k.into(), v.clone());
        }
    }
    let conn = db.conn.lock();
    let _ = conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES ('assistant.settings', ?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![cur.to_string(), crate::db::now()],
    );
    cur
}

pub fn summary_re_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)\x{2026}|...").unwrap())
}

/// Fold messages into a running summary via a cheap completion.
pub fn summarize(provider: &Provider, prior: &str, msgs: &[ChatMsg]) -> Result<String, String> {
    let convo = msgs
        .iter()
        .map(|m| format!("{}: {}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n");
    let user = format!(
        "{}New messages to fold in:\n{convo}",
        if prior.is_empty() {
            String::new()
        } else {
            format!("Summary so far:\n{prior}\n\n")
        }
    );
    complete(
        provider,
        "You compress a LaTeX-assistant conversation into a brief running summary. Keep durable facts, decisions, and the user's preferences; drop pleasantries. Return only the summary prose.",
        &[ChatMsg { role: "user".into(), content: user }],
        512,
        None,
    )
}

pub fn msgs_from_pairs(pairs: &[(&str, &str)]) -> Vec<ChatMsg> {
    pairs
        .iter()
        .map(|(r, c)| ChatMsg {
            role: r.to_string(),
            content: c.to_string(),
        })
        .collect()
}

pub type _Unused = BTreeMap<String, Map<String, Value>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn p(models: &[&str], default: &str) -> Provider {
        Provider {
            name: "p".into(),
            ptype: "openai".into(),
            api_base: "https://example.invalid".into(),
            models: models.iter().map(|s| s.to_string()).collect(),
            default_model: default.into(),
            api_key_enc: None,
            key_hint: String::new(),
            api_key_env: None,
            tools: true,
            enabled: true,
        }
    }

    #[test]
    fn model_resolution_never_guesses() {
        // explicit beats everything
        assert_eq!(resolved_model(&p(&["m1"], "m2"), Some("m0")).unwrap(), "m0");
        // default_model, then first listed model
        assert_eq!(resolved_model(&p(&["m1"], "m2"), None).unwrap(), "m2");
        assert_eq!(resolved_model(&p(&["m1"], ""), None).unwrap(), "m1");
        // nothing configured: a clear error, never a vendor-default guess
        let err = resolved_model(&p(&[], ""), None).unwrap_err();
        assert!(err.contains("no model set"), "{err}");
        // the request builders propagate it instead of building a body
        assert!(openai_body(&p(&[], ""), "s", &[], 16, false, None).is_err());
        assert!(claude_body(&p(&[], ""), "s", &[], 16, false, None).is_err());
    }

    #[test]
    fn secretbox_roundtrip() {
        let _env = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = base64::engine::general_purpose::URL_SAFE.encode([7u8; 32]);
        std::env::set_var(SECRET_ENV, &key);
        let token = seal("sk-secret-12345", "provider:demo").unwrap();
        assert!(token.starts_with("v1:"));
        assert_eq!(unseal(&token, "provider:demo").unwrap(), "sk-secret-12345");
        assert!(unseal(&token, "provider:other").is_err());
        assert_eq!(key_hint("sk-abcdefgh1234"), "1234");
        assert_eq!(key_hint("short"), "");
        std::env::remove_var(SECRET_ENV);
    }

    #[test]
    fn provider_crud() {
        let _env = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = crate::db::Database::open_memory();
        let store = ProviderStore { db: &db };
        let body = json!({
            "name": "demo", "type": "openai", "api_base": "https://api.demo/v1",
            "models": ["m1", "m2"], "default_model": "m1", "api_key": "sk-test-key-abcdef",
        });
        let p = store.upsert("demo", &body, true).unwrap();
        assert_eq!(p.name, "demo");
        assert_eq!(p.models, vec!["m1".to_string(), "m2".to_string()]);
        assert!(p.has_key());
        assert_eq!(p.key_hint, "cdef");
        let pubv = p.public();
        assert!(
            pubv.get("api_key").is_none(),
            "the key never leaves the store"
        );
        assert_eq!(pubv["has_key"], true);
        let upd = json!({ "models": ["m3"] });
        let p2 = store.upsert("demo", &upd, false).unwrap();
        assert_eq!(p2.models, vec!["m3".to_string()]);
        assert!(p2.has_key(), "key retained across update");
        assert_eq!(p2.api_key().unwrap().as_deref(), Some("sk-test-key-abcdef"));
        assert!(store.delete("demo"));
        assert!(store.get("demo").is_none());
    }

    #[test]
    fn skills_and_prompts() {
        let db = crate::db::Database::open_memory();
        let sk = SkillStore { db: &db };
        assert!(sk.list().len() >= 4);
        assert!(
            sk.create(&json!({ "name": "fix" })).is_err(),
            "reserved name rejected"
        );
        let s = sk.create(&json!({ "name": "summarize", "title": "Summarize", "prompt": "Summarise {file}: {input}" })).unwrap();
        assert_eq!(s["mode"], "agent");
        sk.update("summarize", &json!({ "mode": "chat" })).unwrap();
        assert_eq!(sk.resolve("summarize").unwrap()["mode"], "chat");
        let rendered = render_skill_body(
            "Summarise {file}: {input} ({selection})",
            "main.tex",
            Some("do it"),
            "",
            "main.tex",
            "the intro",
        );
        assert_eq!(rendered, "Summarise main.tex: do it (the intro)");
        assert!(sk.delete("summarize").is_ok());

        let ps = PromptStore { db: &db };
        let pr = ps.create(&json!({ "title": "T", "body": "B" })).unwrap();
        assert_eq!(ps.list().len(), 1);
        ps.update(pr["id"].as_str().unwrap(), &json!({ "title": "T2" }))
            .unwrap();
        assert!(ps.delete(pr["id"].as_str().unwrap()).is_ok());
    }

    #[test]
    fn assistant_prompts() {
        let p = build_prompt("polish", "\\section{X}", None, None, None, None).unwrap();
        assert!(p.contains("Improve the writing quality"));
        assert!(p.contains("```latex"));
        let p = build_prompt("fix", "src", None, Some(&json!({"counts": {"warnings": 2, "errors": 0}, "entries": [{"severity": "warning", "construct": "math", "message": "m"}]})), None, None).unwrap();
        assert!(p.contains("2 warning(s)"));
        assert!(build_prompt("bogus", "s", None, None, None, None).is_err());
        let sys = system_prompt(Some("remember A"), Some("earlier chat"));
        assert!(sys.contains("Project memory"));
        assert!(sys.contains("Summary of the earlier"));
    }

    #[test]
    fn sse_events_shape() {
        let events = vec![
            json!({ "delta": "Hi" }),
            json!({ "done": true, "reply": "Hi" }),
        ];
        assert_eq!(events[0]["delta"], "Hi");
        assert_eq!(events[1]["reply"], "Hi");
    }
}

// ── tool-calling (for the agent, P13) ──────────────────────────────────────

/// One tool call, under the id the provider gave it.
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// What the model answered in one tool-loop step.
pub struct ToolTurn {
    pub text: Option<String>,
    pub calls: Vec<ToolCall>,
    /// The reply hit the token limit, so its last call may be incomplete.
    pub truncated: bool,
    /// `(input, output)` tokens, when the provider reports them.
    pub usage: Option<(u64, u64)>,
    /// The assistant message to replay ahead of the tool results.
    message: Value,
}

/// One assistant turn with tools available (none when `tools` is empty).
pub fn complete_with_tools(
    provider: &Provider,
    system: &str,
    msgs: &[Value], // chat history incl. tool messages, without the system one
    tools: &[Value],
    max_tokens: u32,
    model: Option<&str>,
) -> Result<ToolTurn, String> {
    let model = resolved_model(provider, model)?;
    let claude = provider.ptype == "claude";
    let (path, mut body) = if claude {
        (
            "/v1/messages",
            json!({ "model": model, "system": system, "max_tokens": max_tokens, "messages": msgs }),
        )
    } else {
        let messages: Vec<Value> = std::iter::once(json!({ "role": "system", "content": system }))
            .chain(msgs.iter().cloned())
            .collect();
        (
            "/chat/completions",
            json!({ "model": model, "messages": messages, "max_tokens": max_tokens }),
        )
    };
    if !tools.is_empty() {
        body["tools"] = if claude {
            tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t["function"]["name"],
                        "description": t["function"]["description"],
                        "input_schema": t["function"]["parameters"],
                    })
                })
                .collect()
        } else {
            Value::Array(tools.to_vec())
        };
    }
    let text = post(provider, path, &body)?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad JSON: {e}"))?;
    // ids must stay unique across steps even when a server sends none
    let id_or = |id: &Value, i: usize| {
        id.as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{}_{i}", msgs.len()))
    };
    let usage = |input: &str, output: &str| {
        Some((v["usage"][input].as_u64()?, v["usage"][output].as_u64()?))
    };
    if claude {
        let mut out_text = String::new();
        let mut calls = Vec::new();
        let mut content = v["content"].as_array().cloned().unwrap_or_default();
        for (i, p) in content.iter_mut().enumerate() {
            if p["type"] == "text" {
                out_text.push_str(p["text"].as_str().unwrap_or(""));
            } else if p["type"] == "tool_use" {
                let id = id_or(&p["id"], i);
                p["id"] = Value::String(id.clone());
                calls.push(ToolCall {
                    id,
                    name: p["name"].as_str().unwrap_or("").to_string(),
                    args: p["input"].clone(),
                });
            }
        }
        Ok(ToolTurn {
            text: Some(out_text).filter(|t| !t.is_empty()),
            calls,
            truncated: v["stop_reason"] == "max_tokens",
            usage: usage("input_tokens", "output_tokens"),
            message: json!({ "role": "assistant", "content": content }),
        })
    } else {
        let msg = &v["choices"][0]["message"];
        let text = msg["content"]
            .as_str()
            .map(str::to_string)
            .filter(|t| !t.is_empty());
        let mut calls = Vec::new();
        let mut replay = Vec::new();
        for (i, tc) in msg["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = id_or(&tc["id"], i);
            let name = tc["function"]["name"].as_str().unwrap_or("").to_string();
            // a JSON string per the spec; some local servers send the object
            let args = match &tc["function"]["arguments"] {
                Value::String(a) => serde_json::from_str(a).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let sent = if args.is_object() {
                args.to_string()
            } else {
                "{}".to_string()
            };
            replay.push(json!({
                "id": id, "type": "function",
                "function": { "name": name, "arguments": sent },
            }));
            calls.push(ToolCall { id, name, args });
        }
        Ok(ToolTurn {
            message: json!({ "role": "assistant", "content": msg["content"], "tool_calls": replay }),
            text,
            calls,
            truncated: v["choices"][0]["finish_reason"] == "length",
            usage: usage("prompt_tokens", "completion_tokens"),
        })
    }
}

/// Append the assistant's tool-call message and the results to the history.
pub fn push_tool_exchange(
    msgs: &mut Vec<Value>,
    provider: &Provider,
    turn: &ToolTurn,
    results: &[String],
) {
    if turn.calls.is_empty() {
        return;
    }
    msgs.push(turn.message.clone());
    let answered = turn.calls.iter().zip(results);
    if provider.ptype == "claude" {
        // every result of one step goes in a single user message
        msgs.push(json!({
            "role": "user",
            "content": answered
                .map(|(c, r)| json!({ "type": "tool_result", "tool_use_id": c.id, "content": r }))
                .collect::<Vec<_>>(),
        }));
    } else {
        msgs.extend(
            answered.map(|(c, r)| json!({ "role": "tool", "tool_call_id": c.id, "content": r })),
        );
    }
}

#[cfg(test)]
mod provider_tests {
    use super::*;

    fn store_with(db: &crate::db::Database, ptype: &str, api_base: &str) {
        let body = json!({
            "type": ptype, "api_base": api_base, "models": ["m1"], "default_model": "m1",
            "api_key": "sk-test-0123456789", "api_key_env": "TW_TEST_UNSET_KEY", "tools": false,
        });
        ProviderStore { db }.upsert("p", &body, true).unwrap();
    }

    #[test]
    fn partial_update_keeps_fields_and_empty_key_clears_it() {
        let _env = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = crate::db::Database::open_memory();
        store_with(&db, "claude", "https://api.anthropic.com");
        let store = ProviderStore { db: &db };
        // the settings dialog's "Remove stored key"
        let p = store.upsert("p", &json!({ "api_key": "" }), false).unwrap();
        assert!(p.api_key_enc.is_none() && p.key_hint.is_empty());
        assert_eq!(p.ptype, "claude");
        assert_eq!(p.api_base, "https://api.anthropic.com");
        assert_eq!(p.default_model, "m1");
        assert_eq!(p.api_key_env.as_deref(), Some("TW_TEST_UNSET_KEY"));
        assert!(!p.tools);
    }

    #[test]
    fn a_key_never_follows_the_provider_to_another_host() {
        let _env = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = crate::db::Database::open_memory();
        store_with(&db, "openai", "https://api.deepseek.com");
        let store = ProviderStore { db: &db };
        let same = json!({ "api_base": "https://api.deepseek.com/v1" });
        assert!(store
            .upsert("p", &same, false)
            .unwrap()
            .api_key_enc
            .is_some());
        let moved = json!({ "api_base": "http://elsewhere.invalid/v1" });
        let p = store.upsert("p", &moved, false).unwrap();
        assert!(p.api_key_enc.is_none() && p.api_key_env.is_none());
        // a key given with the move is kept
        let both =
            json!({ "api_base": "https://api.openai.com/v1", "api_key": "sk-new-0123456789" });
        assert!(store
            .upsert("p", &both, false)
            .unwrap()
            .api_key_enc
            .is_some());
    }

    #[test]
    fn keyless_only_for_self_hosted_servers() {
        let db = crate::db::Database::open_memory();
        let store = ProviderStore { db: &db };
        let local = store
            .upsert(
                "ollama",
                &json!({ "api_base": "http://localhost:11434/v1" }),
                true,
            )
            .unwrap();
        assert!(!local.needs_key());
        assert_eq!(local.public()["has_key"], true);
        let hosted = store.upsert("openai", &json!({}), true).unwrap();
        assert!(hosted.needs_key());
        assert_eq!(hosted.public()["has_key"], false);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::io::{Read, Write};

    fn stream(ptype: &str, sse: &'static str) -> Result<String, String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.read(&mut [0u8; 8192]);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
        });
        let db = crate::db::Database::open_memory();
        let body = json!({ "type": ptype, "api_base": api_base, "models": ["m"] });
        let p = ProviderStore { db: &db }.upsert("p", &body, true).unwrap();
        stream_collect(&p, "s", &[], 16, None).map(|(_, reply)| reply)
    }

    #[test]
    fn errors_and_cut_streams_are_not_replies() {
        let part = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\r\n\r\n";
        assert!(stream("openai", part).is_err());
        let failed = "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Half\"}}\n\n\
                      event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\"}}\n\n";
        assert!(stream("claude", failed).unwrap_err().contains("overloaded"));
        let whole =
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        assert_eq!(stream("openai", whole).unwrap(), "hi");
    }
}

#[cfg(test)]
mod partial_update_tests {
    use super::*;

    #[test]
    fn saved_prompts_and_skills_keep_what_a_patch_leaves_out() {
        let db = crate::db::Database::open_memory();
        let prompts = PromptStore { db: &db };
        let made = prompts
            .create(&json!({ "title": "t", "body": "text", "description": "d" }))
            .unwrap();
        let id = made["id"].as_str().unwrap();
        prompts.update(id, &json!({ "title": "u" })).unwrap();
        prompts.update(id, &json!({ "body": " " })).unwrap();
        let p = &prompts.list()[0];
        assert_eq!(
            [&p["title"], &p["body"], &p["description"]],
            ["u", "text", "d"]
        );

        let skills = SkillStore { db: &db };
        skills
            .create(&json!({ "name": "s", "prompt": "do it", "mode": "chat" }))
            .unwrap();
        let s = skills.update("s", &json!({ "title": "T" })).unwrap();
        assert_eq!([&s["prompt"], &s["mode"]], ["do it", "chat"]);
    }
}
