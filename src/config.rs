//! Application configuration loaded from environment variables.

use std::net::SocketAddr;
use std::path::PathBuf;

const DEFAULT_BIND_ADDR: &str = "127.0.0.1:4000";
const DEFAULT_DATABASE_PATH: &str = "data/querymind.db";
const DEFAULT_STATIC_DIR: &str = "static";
const DEFAULT_DATABASES_DIR: &str = "databases";

#[derive(Debug, Clone)]
pub struct Config {
    /// Address the HTTP server listens on (`QUERYMIND_BIND_ADDR`).
    pub bind_addr: SocketAddr,
    /// Path to QueryMind's own SQLite database (`QUERYMIND_DATABASE_PATH`).
    /// This is never the database a user asks questions about.
    pub database_path: PathBuf,
    /// Directory containing static assets such as CSS (`QUERYMIND_STATIC_DIR`).
    pub static_dir: PathBuf,
    /// The only directory users may connect databases from
    /// (`QUERYMIND_DATABASES_DIR`). Paths outside it are rejected.
    pub databases_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(
        "QUERYMIND_BIND_ADDR {value:?} is not a valid socket address (expected e.g. 127.0.0.1:4000)"
    )]
    InvalidBindAddr { value: String },
}

impl Config {
    /// Reads configuration from the process environment, falling back to defaults.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Builds a config from any key/value lookup.
    ///
    /// Taking a closure instead of reading `std::env` directly lets tests
    /// supply values without mutating the real process environment, which
    /// is `unsafe` in Rust 2024 because other threads may read it concurrently.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |key: &str, default: &str| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_owned())
        };

        let bind_value = get("QUERYMIND_BIND_ADDR", DEFAULT_BIND_ADDR);
        let bind_addr = bind_value
            .parse()
            .map_err(|_| ConfigError::InvalidBindAddr { value: bind_value })?;

        Ok(Self {
            bind_addr,
            database_path: get("QUERYMIND_DATABASE_PATH", DEFAULT_DATABASE_PATH).into(),
            static_dir: get("QUERYMIND_STATIC_DIR", DEFAULT_STATIC_DIR).into(),
            databases_dir: get("QUERYMIND_DATABASES_DIR", DEFAULT_DATABASES_DIR).into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config_from(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        Config::from_lookup(|key| map.get(key).map(|v| v.to_string()))
    }

    #[test]
    fn uses_defaults_when_unset() {
        let cfg = config_from(&[]).unwrap();
        assert_eq!(cfg.bind_addr.to_string(), DEFAULT_BIND_ADDR);
        assert_eq!(cfg.database_path, PathBuf::from(DEFAULT_DATABASE_PATH));
        assert_eq!(cfg.static_dir, PathBuf::from(DEFAULT_STATIC_DIR));
        assert_eq!(cfg.databases_dir, PathBuf::from(DEFAULT_DATABASES_DIR));
    }

    #[test]
    fn blank_values_fall_back_to_defaults() {
        let cfg = config_from(&[("QUERYMIND_DATABASE_PATH", "  ")]).unwrap();
        assert_eq!(cfg.database_path, PathBuf::from(DEFAULT_DATABASE_PATH));
    }

    #[test]
    fn reads_values_from_lookup() {
        let cfg = config_from(&[
            ("QUERYMIND_BIND_ADDR", "0.0.0.0:8080"),
            ("QUERYMIND_DATABASE_PATH", "/var/lib/querymind/app.db"),
            ("QUERYMIND_STATIC_DIR", "/srv/querymind/static"),
            ("QUERYMIND_DATABASES_DIR", "/srv/querymind/databases"),
        ])
        .unwrap();
        assert_eq!(cfg.bind_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(
            cfg.database_path,
            PathBuf::from("/var/lib/querymind/app.db")
        );
        assert_eq!(cfg.static_dir, PathBuf::from("/srv/querymind/static"));
        assert_eq!(cfg.databases_dir, PathBuf::from("/srv/querymind/databases"));
    }

    #[test]
    fn rejects_invalid_bind_addr() {
        let err = config_from(&[("QUERYMIND_BIND_ADDR", "4000")]).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidBindAddr { .. }));
    }
}
