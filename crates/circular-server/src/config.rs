//! The server's configuration file (plan 04 §2).

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::search::SearchConfig;
use crate::auth::AuthConfig;
use crate::error::{Result, ServerError};
use crate::sync::{JobConfig, SyncConfig};

/// `circular.toml`: everything lives under `[server]`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    pub server: ServerConfig,
}

/// `[server]`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Falls back to `DATABASE_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_url: Option<String>,
    /// How long `events` rows are kept for resuming watches (D86).
    #[serde(default = "default_retention")]
    pub event_retention_days: u32,
    #[serde(default = "default_body")]
    pub max_body_bytes: usize,
    /// Write-job workers (plan 05 gap-fill 8).
    #[serde(default = "default_write_workers")]
    pub write_workers: usize,
    /// Mutations per request in a bulk job.
    #[serde(default = "default_write_batch")]
    pub write_batch: usize,
    /// `[server.search]` (plan 06 §6).
    #[serde(default)]
    pub search: SearchConfig,
    pub github: SyncConfig,
    pub auth: AuthConfig,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8080))
}
const fn default_retention() -> u32 {
    7
}
const fn default_body() -> usize {
    1024 * 1024
}
const fn default_write_workers() -> usize {
    2
}
const fn default_write_batch() -> usize {
    20
}

/// The limits `[server]` sets, which handlers and the pruner read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_body_bytes: usize,
    pub event_retention_days: u32,
    pub jobs: JobConfig,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_body_bytes: default_body(),
            event_retention_days: default_retention(),
            jobs: JobConfig::default(),
        }
    }
}

impl ServerConfig {
    /// The file's limits.
    pub fn limits(&self) -> Limits {
        Limits {
            max_body_bytes: self.max_body_bytes,
            event_retention_days: self.event_retention_days,
            jobs: JobConfig {
                workers: self.write_workers,
                batch: self.write_batch,
                ..JobConfig::default()
            },
        }
    }

    /// A config with every default around the given GitHub and auth sections.
    pub fn new(github: SyncConfig, auth: AuthConfig) -> Self {
        Self {
            listen: default_listen(),
            database_url: None,
            event_retention_days: default_retention(),
            max_body_bytes: default_body(),
            write_workers: default_write_workers(),
            write_batch: default_write_batch(),
            search: SearchConfig::default(),
            github,
            auth,
        }
    }

    /// Reads and parses a config file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bad = |e: String| ServerError::Config(format!("{}: {e}", path.display()));
        let text = std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?;
        let file: ConfigFile = toml::from_str(&text).map_err(|e| bad(e.to_string()))?;
        Ok(file.server)
    }

    /// The database URL from the file, else `DATABASE_URL`.
    pub fn database_url(&self) -> Result<String> {
        self.database_url
            .clone()
            .or_else(|| std::env::var("DATABASE_URL").ok())
            .ok_or_else(|| {
                ServerError::Config("set [server] database_url or DATABASE_URL".into())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_minimal_file() {
        let file: ConfigFile = toml::from_str(
            r#"
            [server]
            listen = "0.0.0.0:9000"
            [server.github]
            app_id = 1
            private_key_path = "/k"
            webhook_secret_path = "/s"
            [server.auth]
            public_url = "https://c.example"
            client_id = "Iv1"
            client_secret_path = "/cs"
            session_key_path = "/sk"
            data_key_path = "/dk"
            admins = ["root"]
            "#,
        )
        .unwrap();
        let s = file.server;
        assert_eq!(s.listen.port(), 9000);
        assert_eq!(s.event_retention_days, 7);
        assert_eq!(s.auth.session_ttl_days, 30);
        assert!(toml::from_str::<ConfigFile>("[server]\nbogus = 1").is_err());
    }
}
