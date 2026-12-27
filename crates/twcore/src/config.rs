//! Runtime configuration (`config.toml`), mirroring the upstream loader's
//! public (redacted) shape. Provider API keys are never exposed by
//! [`Config::public`].

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub backend: Backend,
    pub providers: ProvidersCfg,
    #[serde(rename = "default")]
    pub default_provider: DefaultProvider,
    #[serde(rename = "import")]
    pub imports: ImportCfg,
    #[serde(rename = "bibliography")]
    pub bibliography: BibliographyCfg,
    pub assistant: AssistantCfg,
    pub auth: AuthCfg,
}

/// `[auth]` — accounts for the standalone app (Sprints/S4). `enabled`
/// defaults to true (register on first boot); setting `enabled = false` in
/// `<app-data>/config.toml` restores the account-free single-user mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthCfg {
    pub enabled: bool,
}

impl Default for AuthCfg {
    fn default() -> Self {
        AuthCfg { enabled: true }
    }
}

impl AuthCfg {
    pub fn disabled() -> AuthCfg {
        AuthCfg { enabled: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Backend {
    pub host: String,
    pub port: u16,
    pub metasqlite_db: String,
}

impl Backend {
    pub fn db_path(&self) -> std::path::PathBuf {
        let over = std::env::var("TEX2WORD_DB").unwrap_or_default();
        if !over.is_empty() {
            return over.into();
        }
        if self.metasqlite_db.is_empty() || self.metasqlite_db == "tex2word.db" {
            "tex2word.db".into()
        } else {
            self.metasqlite_db.clone().into()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProvidersCfg {
    /// `[providers.<name>]` tables.
    #[serde(flatten, skip_serializing)]
    pub entries: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DefaultProvider {
    pub provider: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportCfg {
    pub max_archive_mb: u64,
    pub max_archive_files: u64,
}

impl Default for ImportCfg {
    fn default() -> Self {
        ImportCfg {
            max_archive_mb: 100,
            max_archive_files: 500,
        }
    }
}

impl ImportCfg {
    pub fn max_archive_bytes(&self) -> u64 {
        self.max_archive_mb * 1024 * 1024
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BibliographyCfg {
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantCfg {
    pub instructions: String,
    pub max_steps: u32,
}

impl Default for AssistantCfg {
    fn default() -> Self {
        AssistantCfg {
            instructions: String::new(),
            max_steps: 24,
        }
    }
}

impl Config {
    /// Load `config.toml` if present; fall back to defaults (upstream falls
    /// back to `config.sample.toml`, whose values equal the defaults).
    pub fn load(path: &std::path::Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_default(),
            Err(_) => Config::default(),
        }
    }

    /// The redacted view served by `GET /api/config` (no key material).
    pub fn public(&self) -> Value {
        json!({
            "backend": {
                "host": self.backend.host,
                "port": self.backend.port,
                "metasqlite_db": self.backend.db_path().display().to_string(),
            },
            "import": {
                "max_archive_mb": self.imports.max_archive_mb,
                "max_archive_files": self.imports.max_archive_files,
            },
            "bibliography": { "online": self.bibliography.online },
            "assistant": {
                "instructions": self.assistant.instructions,
                "max_steps": self.assistant.max_steps,
            },
            "default": {
                "provider": self.default_provider.provider,
                "model": self.default_provider.model,
            },
            "cors": [],
        })
    }
}
