//! Application configuration loaded from environment variables.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::Url;

const DEFAULT_BIND_ADDR: &str = "127.0.0.1:4000";
const DEFAULT_DATABASE_PATH: &str = "data/querymind.db";
const DEFAULT_STATIC_DIR: &str = "static";
const DEFAULT_DATABASES_DIR: &str = "databases";
const DEFAULT_AI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_AI_MODEL: &str = "gpt-4.1-mini";
const DEFAULT_AI_TIMEOUT_SECS: u64 = 30;
const MAX_AI_TIMEOUT_SECS: u64 = 300;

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
    /// Settings for the language model that turns questions into SQL.
    pub ai: AiSettings,
}

/// Language model settings.
///
/// QueryMind talks to any provider that offers an OpenAI-compatible
/// Chat Completions endpoint (OpenAI itself, and many others including
/// locally hosted models), so switching provider is a matter of changing
/// the base URL, model and key.
#[derive(Debug, Clone)]
pub struct AiSettings {
    /// `QUERYMIND_AI_API_KEY`. `None` means AI features are unavailable;
    /// the rest of the app still works.
    pub api_key: Option<ApiKey>,
    /// `QUERYMIND_AI_BASE_URL`, e.g. `https://api.openai.com/v1`.
    pub base_url: Url,
    /// `QUERYMIND_AI_MODEL`.
    pub model: String,
    /// `QUERYMIND_AI_TIMEOUT_SECS`: how long one request may take in total.
    pub timeout: Duration,
}

/// An API key that never appears in logs.
///
/// `Config` derives `Debug`, and a stray `tracing::debug!(?config)` would
/// otherwise print the key. Writing `Debug` by hand for this one type
/// prevents that; the real value is only reachable through `expose()`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// The real key, for building the `Authorization` header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey([redacted])")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(
        "QUERYMIND_BIND_ADDR {value:?} is not a valid socket address (expected e.g. 127.0.0.1:4000)"
    )]
    InvalidBindAddr { value: String },
    #[error(
        "QUERYMIND_AI_BASE_URL {value:?} must be an https:// URL (plain http:// is only allowed for localhost)"
    )]
    InvalidAiBaseUrl { value: String },
    #[error("QUERYMIND_AI_TIMEOUT_SECS must be a whole number from 1 to {MAX_AI_TIMEOUT_SECS}, got {value:?}")]
    InvalidAiTimeout { value: String },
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
        let optional = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let get = |key: &str, default: &str| optional(key).unwrap_or_else(|| default.to_owned());

        let bind_value = get("QUERYMIND_BIND_ADDR", DEFAULT_BIND_ADDR);
        let bind_addr = bind_value
            .parse()
            .map_err(|_| ConfigError::InvalidBindAddr { value: bind_value })?;

        let base_value = get("QUERYMIND_AI_BASE_URL", DEFAULT_AI_BASE_URL);
        let base_url = parse_ai_base_url(&base_value)
            .ok_or(ConfigError::InvalidAiBaseUrl { value: base_value })?;

        let timeout = match optional("QUERYMIND_AI_TIMEOUT_SECS") {
            None => Duration::from_secs(DEFAULT_AI_TIMEOUT_SECS),
            Some(value) => match value.parse::<u64>() {
                Ok(secs @ 1..=MAX_AI_TIMEOUT_SECS) => Duration::from_secs(secs),
                _ => return Err(ConfigError::InvalidAiTimeout { value }),
            },
        };

        Ok(Self {
            bind_addr,
            database_path: get("QUERYMIND_DATABASE_PATH", DEFAULT_DATABASE_PATH).into(),
            static_dir: get("QUERYMIND_STATIC_DIR", DEFAULT_STATIC_DIR).into(),
            databases_dir: get("QUERYMIND_DATABASES_DIR", DEFAULT_DATABASES_DIR).into(),
            ai: AiSettings {
                api_key: optional("QUERYMIND_AI_API_KEY").map(ApiKey::new),
                base_url,
                model: get("QUERYMIND_AI_MODEL", DEFAULT_AI_MODEL),
                timeout,
            },
        })
    }
}

/// Accepts `https://` URLs, and `http://` only for the local machine (for
/// self-hosted models), so the API key is never sent unencrypted over a
/// network. Query strings and fragments are rejected because endpoint
/// paths are appended to this URL.
fn parse_ai_base_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && local);
    if !scheme_ok
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url)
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
        assert!(cfg.ai.api_key.is_none());
        assert_eq!(cfg.ai.base_url.as_str(), "https://api.openai.com/v1");
        assert_eq!(cfg.ai.model, DEFAULT_AI_MODEL);
        assert_eq!(cfg.ai.timeout, Duration::from_secs(DEFAULT_AI_TIMEOUT_SECS));
    }

    #[test]
    fn blank_values_fall_back_to_defaults() {
        let cfg = config_from(&[
            ("QUERYMIND_DATABASE_PATH", "  "),
            ("QUERYMIND_AI_API_KEY", " "),
        ])
        .unwrap();
        assert_eq!(cfg.database_path, PathBuf::from(DEFAULT_DATABASE_PATH));
        assert!(cfg.ai.api_key.is_none());
    }

    #[test]
    fn reads_values_from_lookup() {
        let cfg = config_from(&[
            ("QUERYMIND_BIND_ADDR", "0.0.0.0:8080"),
            ("QUERYMIND_DATABASE_PATH", "/var/lib/querymind/app.db"),
            ("QUERYMIND_STATIC_DIR", "/srv/querymind/static"),
            ("QUERYMIND_DATABASES_DIR", "/srv/querymind/databases"),
            ("QUERYMIND_AI_API_KEY", "sk-test"),
            ("QUERYMIND_AI_BASE_URL", "https://llm.example.com/v1"),
            ("QUERYMIND_AI_MODEL", "some-model"),
            ("QUERYMIND_AI_TIMEOUT_SECS", "45"),
        ])
        .unwrap();
        assert_eq!(cfg.bind_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(
            cfg.database_path,
            PathBuf::from("/var/lib/querymind/app.db")
        );
        assert_eq!(cfg.static_dir, PathBuf::from("/srv/querymind/static"));
        assert_eq!(cfg.databases_dir, PathBuf::from("/srv/querymind/databases"));
        assert_eq!(cfg.ai.api_key, Some(ApiKey::new("sk-test")));
        assert_eq!(cfg.ai.base_url.as_str(), "https://llm.example.com/v1");
        assert_eq!(cfg.ai.model, "some-model");
        assert_eq!(cfg.ai.timeout, Duration::from_secs(45));
    }

    #[test]
    fn rejects_invalid_bind_addr() {
        let err = config_from(&[("QUERYMIND_BIND_ADDR", "4000")]).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidBindAddr { .. }));
    }

    #[test]
    fn api_key_is_redacted_in_debug_output() {
        let cfg = config_from(&[("QUERYMIND_AI_API_KEY", "sk-very-secret")]).unwrap();
        let printed = format!("{cfg:?}");
        assert!(!printed.contains("sk-very-secret"), "{printed}");
        assert!(printed.contains("[redacted]"));
    }

    #[test]
    fn ai_base_url_must_be_https_unless_local() {
        for ok in [
            "https://api.openai.com/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.1:8080/v1",
        ] {
            assert!(
                config_from(&[("QUERYMIND_AI_BASE_URL", ok)]).is_ok(),
                "{ok}"
            );
        }
        for bad in [
            "http://api.openai.com/v1",
            "ftp://example.com",
            "not a url",
            "https://example.com/v1?key=abc",
            "https://user:pass@example.com/v1",
        ] {
            let err = config_from(&[("QUERYMIND_AI_BASE_URL", bad)]).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidAiBaseUrl { .. }),
                "{bad}"
            );
        }
    }

    #[test]
    fn ai_timeout_must_be_in_range() {
        for bad in ["0", "-5", "abc", "301"] {
            let err = config_from(&[("QUERYMIND_AI_TIMEOUT_SECS", bad)]).unwrap_err();
            assert!(matches!(err, ConfigError::InvalidAiTimeout { .. }), "{bad}");
        }
    }
}
