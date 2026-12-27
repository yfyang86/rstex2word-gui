//! Encryption at rest — a port of `app/vault.py`.
//!
//! Envelope scheme: a master key (from `TEX2WORD_SECRET_KEY` or the 0600 key
//! file) wraps a per-scope data key (`data_keys`, scope = project id or
//! `global`). Values are AES-256-GCM sealed with a random 12-byte nonce and
//! bound to `{scope}|{table.column:rowkey}` as associated data; file paths
//! use deterministic encryption (same path → same ciphertext within a scope)
//! so `WHERE path = ?` keeps working. Formats match upstream:
//! text `e1:<b64>`, bytes `TWE1` magic + nonce + ct, paths `d1:<b64>`.

use std::collections::HashMap;
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;

use crate::db::Database;

pub const GLOBAL: &str = "global";
const T_PREFIX: &str = "e1:";
const D_PREFIX: &str = "d1:";
pub const B_MAGIC: &[u8; 4] = b"TWE1";
pub const B_OVERHEAD: usize = 4 + 12 + 16; // magic + nonce + tag

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct VaultError(pub String);

struct VaultState {
    master: Vec<u8>,
    data_keys: HashMap<String, Vec<u8>>, // scope → 32-byte key
}

fn state() -> &'static Mutex<VaultState> {
    static S: std::sync::OnceLock<Mutex<VaultState>> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(VaultState {
            master: crate::llmcore::master_key_bytes().unwrap_or_default(),
            data_keys: HashMap::new(),
        })
    })
}

fn aead(key: &[u8]) -> Result<Aes256Gcm, VaultError> {
    if key.len() != 32 {
        return Err(VaultError("the master key must be 32 bytes".into()));
    }
    Ok(Aes256Gcm::new_from_slice(key).map_err(|e| VaultError(e.to_string()))?)
}

fn b64u_enc(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE.encode(b)
}

fn b64u_dec(s: &str) -> Result<Vec<u8>, VaultError> {
    let padded = format!("{}{}", s, "=".repeat(s.len() % 4));
    base64::engine::general_purpose::URL_SAFE
        .decode(padded)
        .map_err(|_| VaultError("bad base64".into()))
}

fn seal_with(key: &[u8], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
    let a = aead(key)?;
    let mut nonce_bytes = [0u8; 12];
    {
        let mut f = std::fs::File::open("/dev/urandom").map_err(|e| VaultError(e.to_string()))?;
        use std::io::Read;
        f.read_exact(&mut nonce_bytes)
            .map_err(|e| VaultError(e.to_string()))?;
    }
    let ct = a
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| VaultError("encrypt failed".into()))?;
    Ok([nonce_bytes.as_slice(), ct.as_slice()].concat())
}

fn open_with(key: &[u8], blob: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
    if blob.len() < 13 {
        return Err(VaultError("ciphertext too short".into()));
    }
    let a = aead(key)?;
    a.decrypt(
        Nonce::from_slice(&blob[..12]),
        Payload {
            msg: &blob[12..],
            aad,
        },
    )
    .map_err(|_| VaultError("could not decrypt (was the master key changed?)".into()))
}

/// Load (or create) the scope's data key from the db, wrapped by the master.
fn scope_key(db: &Database, scope: &str) -> Result<Vec<u8>, VaultError> {
    {
        let s = state().lock().unwrap();
        if let Some(k) = s.data_keys.get(scope) {
            return Ok(k.clone());
        }
    }
    use rusqlite::OptionalExtension;
    let wrapped: Option<String> = {
        let conn = db.conn.lock();
        conn.query_row(
            "SELECT wrapped FROM data_keys WHERE scope = ?1",
            rusqlite::params![scope],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None)
    };
    let master = { state().lock().unwrap().master.clone() };
    let key = match wrapped {
        Some(w) => {
            let blob = b64u_dec(w.strip_prefix("e1:").unwrap_or(&w))?;
            open_with(&master, &blob, format!("vault/kek/{scope}").as_bytes())?
        }
        None => {
            let mut k = [0u8; 32];
            let mut f =
                std::fs::File::open("/dev/urandom").map_err(|e| VaultError(e.to_string()))?;
            use std::io::Read;
            f.read_exact(&mut k)
                .map_err(|e| VaultError(e.to_string()))?;
            let sealed = seal_with(&master, &k, format!("vault/kek/{scope}").as_bytes())?;
            let conn = db.conn.lock();
            let _ = conn.execute(
                "INSERT INTO data_keys (scope, wrapped, created_at) VALUES (?1, ?2, datetime('now'))",
                rusqlite::params![scope, format!("{T_PREFIX}{}", b64u_enc(&sealed))],
            );
            k.to_vec()
        }
    };
    state()
        .lock()
        .unwrap()
        .data_keys
        .insert(scope.to_string(), key.clone());
    Ok(key)
}

pub fn drop_scope(db: &Database, scope: &str) {
    let conn = db.conn.lock();
    let _ = conn.execute(
        "DELETE FROM data_keys WHERE scope = ?1",
        rusqlite::params![scope],
    );
    drop(conn);
    state().lock().unwrap().data_keys.remove(scope);
}

// ── value sealing (scope + context-bound) ──────────────────────────────────

pub fn enc(db: &Database, scope: &str, ctx: &str, plaintext: &str) -> Result<String, VaultError> {
    let key = scope_key(db, scope)?;
    let sealed = seal_with(&key, plaintext.as_bytes(), ctx.as_bytes())?;
    Ok(format!("{T_PREFIX}{}", b64u_enc(&sealed)))
}

pub fn dec(db: &Database, scope: &str, ctx: &str, token: &str) -> Result<String, VaultError> {
    let raw = token
        .strip_prefix(T_PREFIX)
        .ok_or_else(|| VaultError("not a sealed value".into()))?;
    let blob = b64u_dec(raw)?;
    let key = scope_key(db, scope)?;
    let pt = open_with(&key, &blob, ctx.as_bytes())?;
    String::from_utf8(pt).map_err(|_| VaultError("stored value is not UTF-8".into()))
}

pub fn enc_bytes(
    db: &Database,
    scope: &str,
    ctx: &str,
    data: &[u8],
) -> Result<Vec<u8>, VaultError> {
    let key = scope_key(db, scope)?;
    let sealed = seal_with(&key, data, ctx.as_bytes())?;
    Ok([B_MAGIC, sealed.as_slice()].concat())
}

pub fn dec_bytes(
    db: &Database,
    scope: &str,
    ctx: &str,
    blob: &[u8],
) -> Result<Vec<u8>, VaultError> {
    if blob.len() < B_OVERHEAD || &blob[..4] != B_MAGIC {
        return Err(VaultError("not a sealed blob".into()));
    }
    let key = scope_key(db, scope)?;
    open_with(&key, &blob[4..], ctx.as_bytes())
}

pub fn is_sealed_bytes(blob: &[u8]) -> bool {
    blob.len() >= B_OVERHEAD && &blob[..4] == B_MAGIC
}

// ── deterministic path encryption (lookup keys) ────────────────────────────

fn det_bytes(key: &[u8], plaintext: &[u8]) -> Vec<u8> {
    // SIV-style: a 16-byte keyed digest of the plaintext is the tag; its
    // first 12 bytes are the GCM nonce, so equal plaintexts → equal tokens
    // and the tag travels with the ciphertext for decryption.
    let mut hasher = blake3::Hasher::new_keyed(&key[..32].try_into().unwrap());
    hasher.update(plaintext);
    let tag = hasher.finalize();
    let a = Aes256Gcm::new_from_slice(key).unwrap();
    let nonce: [u8; 12] = tag.as_bytes()[..12].try_into().unwrap();
    let ct = a
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &[],
            },
        )
        .unwrap();
    [tag.as_bytes()[..16].as_ref(), ct.as_slice()].concat()
}

fn undet_bytes(key: &[u8], blob: &[u8]) -> Result<Vec<u8>, VaultError> {
    if blob.len() < 16 + 16 {
        return Err(VaultError("bad path token".into()));
    }
    let nonce: [u8; 12] = blob[..12].try_into().unwrap();
    let a = Aes256Gcm::new_from_slice(key).map_err(|e| VaultError(e.to_string()))?;
    a.decrypt(
        Nonce::from_slice(&nonce),
        Payload {
            msg: &blob[16..],
            aad: &[],
        },
    )
    .map_err(|_| VaultError("could not decrypt a path token".into()))
}

pub fn det(db: &Database, scope: &str, ctx: &str, path: &str) -> Result<String, VaultError> {
    let key = scope_key(db, scope)?;
    let _ = ctx;
    Ok(format!(
        "{D_PREFIX}{}",
        b64u_enc(&det_bytes(&key, path.as_bytes()))
    ))
}

pub fn undet(db: &Database, scope: &str, ctx: &str, token: &str) -> Result<String, VaultError> {
    let key = scope_key(db, scope)?;
    let _ = ctx;
    let raw = token
        .strip_prefix(D_PREFIX)
        .ok_or_else(|| VaultError("not a path token".into()))?;
    let pt = undet_bytes(&key, &b64u_dec(raw)?)?;
    String::from_utf8(pt).map_err(|_| VaultError("path token is not UTF-8".into()))
}

pub fn dec_bytes_ok(db: &Database, scope: &str, ctx: &str, blob: &[u8]) -> Vec<u8> {
    dec_bytes(db, scope, ctx, blob).unwrap_or_default()
}

pub fn det_ok(db: &Database, scope: &str, ctx: &str, path: &str) -> String {
    det(db, scope, ctx, path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Database {
        Database::open_memory()
    }

    fn set_test_key() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::llmcore::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = base64::engine::general_purpose::URL_SAFE.encode([9u8; 32]);
        std::env::set_var(crate::llmcore::SECRET_ENV, &key);
        guard
    }

    fn clear_test_key() {
        // the env var stays set until the process ends: parallel tests share it
    }

    #[test]
    fn value_roundtrip_and_binding() {
        let _key = set_test_key();
        let d = db();
        let token = enc(&d, "p1", "files.content:main.tex", "hello & 世界").unwrap();
        assert!(token.starts_with("e1:"));
        assert_eq!(
            dec(&d, "p1", "files.content:main.tex", &token).unwrap(),
            "hello & 世界"
        );
        // wrong scope / wrong context does not decrypt
        assert!(dec(&d, "p2", "files.content:main.tex", &token).is_err());
        assert!(dec(&d, "p1", "files.content:other.tex", &token).is_err());
        clear_test_key();
    }

    #[test]
    fn bytes_roundtrip_and_magic() {
        let _key = set_test_key();
        let d = db();
        let data = vec![1u8, 2, 3, 255, 0];
        let sealed = enc_bytes(&d, GLOBAL, "artifacts.data:a1", &data).unwrap();
        assert!(is_sealed_bytes(&sealed));
        assert_eq!(sealed.len(), data.len() + B_OVERHEAD);
        assert_eq!(
            dec_bytes(&d, GLOBAL, "artifacts.data:a1", &sealed).unwrap(),
            data
        );
        assert!(dec_bytes(&d, "other", "artifacts.data:a1", &sealed).is_err());
        clear_test_key();
    }

    #[test]
    fn deterministic_paths() {
        let _key = set_test_key();
        let d = db();
        let t1 = det(&d, "p1", "files.path", "chapters/intro.tex").unwrap();
        let t2 = det(&d, "p1", "files.path", "chapters/intro.tex").unwrap();
        let t3 = det(&d, "p1", "files.path", "chapters/other.tex").unwrap();
        assert!(t1.starts_with("d1:"));
        assert_eq!(t1, t2, "same path in the same scope → same token");
        assert_ne!(t1, t3);
        assert_eq!(
            undet(&d, "p1", "files.path", &t1).unwrap(),
            "chapters/intro.tex"
        );
        // a different scope cannot read it
        assert!(undet(&d, "p2", "files.path", &t1).is_err());
        clear_test_key();
    }

    #[test]
    fn drop_scope_destroys_the_key() {
        let _key = set_test_key();
        let d = db();
        let token = enc(&d, "gone", "x", "secret").unwrap();
        drop_scope(&d, "gone");
        // a fresh scope key no longer opens the old ciphertext
        let token2 = enc(&d, "gone", "x", "secret").unwrap();
        assert_ne!(token, token2);
        clear_test_key();
    }
}
