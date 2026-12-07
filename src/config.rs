//! Application configuration loaded from environment variables.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::Url;

use crate::auth::AdminCredentials;

const DEFAULT_BIND_ADDR: &str = "127.0.0.1:4000";
const DEFAULT_DATABASE_PATH: &str = "data/querymind.db";
const DEFAULT_STATIC_DIR: &str = "static";
const DEFAULT_DATABASES_DIR: &str = "databases";
const DEFAULT_AI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_AI_MODEL: &str = "gpt-4.1-mini";
const DEFAULT_AI_TIMEOUT_SECS: u64 = 30;
const MAX_AI_TIMEOUT_SECS: u64 = 300;
const DEFAULT_QUERY_TIMEOUT_SECS: u64 = 5;
const MAX_QUERY_TIMEOUT_SECS: u64 = 60;
const DEFAULT_MAX_ROWS: usize = 500;
const MAX_MAX_ROWS: usize = 10_000;
const DEFAULT_MAX_RESULT_KB: usize = 1024;
const MIN_MAX_RESULT_KB: usize = 16;
const MAX_MAX_RESULT_KB: usize = 16 * 1024;
const DEFAULT_ADMIN_USER: &str = "admin";
/// Shortest admin password accepted. Basic auth has no lockout, so the
/// password itself must resist guessing.
pub const MIN_ADMIN_PASSWORD_CHARS: usize = 12;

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
    /// Limits applied to every query run against a connected database.
    pub query_limits: QueryLimits,
    /// `QUERYMIND_ADMIN_USER` and `QUERYMIND_ADMIN_PASSWORD`: the login
    /// required for every page.
    pub admin: AdminCredentials,
}

/// Resource limits for running a validated query.
///
/// They protect QueryMind (and the machine it runs on) from queries that
/// would run for a long time or return more data than a page can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryLimits {
    /// `QUERYMIND_QUERY_TIMEOUT_SECS`: how long one query may run.
    pub timeout: Duration,
    /// `QUERYMIND_MAX_ROWS`: rows returned before the result is cut off.
    pub max_rows: usize,
    /// `QUERYMIND_MAX_RESULT_KB` (in bytes here): total size of the values
    /// returned before the result is cut off. Also caps the size of any
    /// single string or blob SQLite will build while running the query.
    pub max_result_bytes: usize,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_QUERY_TIMEOUT_SECS),
            max_rows: DEFAULT_MAX_ROWS,
            max_result_bytes: DEFAULT_MAX_RESULT_KB * 1024,
        }
    }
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
        "QUERYMIND_ADMIN_PASSWORD is not set. Choose a password of at least {MIN_ADMIN_PASSWORD_CHARS} characters; every page requires it"
    )]
    MissingAdminPassword,
    #[error("QUERYMIND_ADMIN_PASSWORD must be at least {MIN_ADMIN_PASSWORD_CHARS} characters long")]
    AdminPasswordTooShort,
    #[error("QUERYMIND_ADMIN_USER must not contain a colon or control characters")]
    InvalidAdminUser,
    #[error(
        "QUERYMIND_BIND_ADDR {value:?} is not a valid socket address (expected e.g. 127.0.0.1:4000)"
    )]
    InvalidBindAddr { value: String },
    #[error(
        "QUERYMIND_AI_BASE_URL {value:?} must be an https:// URL (plain http:// is only allowed for localhost)"
    )]
    InvalidAiBaseUrl { value: String },
    #[error(
        "QUERYMIND_AI_TIMEOUT_SECS must be a whole number from 1 to {MAX_AI_TIMEOUT_SECS}, got {value:?}"
    )]
    InvalidAiTimeout { value: String },
    #[error(
        "QUERYMIND_QUERY_TIMEOUT_SECS must be a whole number from 1 to {MAX_QUERY_TIMEOUT_SECS}, got {value:?}"
    )]
    InvalidQueryTimeout { value: String },
    #[error("QUERYMIND_MAX_ROWS must be a whole number from 1 to {MAX_MAX_ROWS}, got {value:?}")]
    InvalidMaxRows { value: String },
    #[error(
        "QUERYMIND_MAX_RESULT_KB must be a whole number from {MIN_MAX_RESULT_KB} to {MAX_MAX_RESULT_KB}, got {value:?}"
    )]
    InvalidMaxResultKb { value: String },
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

        let query_timeout = match optional("QUERYMIND_QUERY_TIMEOUT_SECS") {
            None => Duration::from_secs(DEFAULT_QUERY_TIMEOUT_SECS),
            Some(value) => match value.parse::<u64>() {
                Ok(secs @ 1..=MAX_QUERY_TIMEOUT_SECS) => Duration::from_secs(secs),
                _ => return Err(ConfigError::InvalidQueryTimeout { value }),
            },
        };
        let max_rows = match optional("QUERYMIND_MAX_ROWS") {
            None => DEFAULT_MAX_ROWS,
            Some(value) => match value.parse::<usize>() {
                Ok(rows @ 1..=MAX_MAX_ROWS) => rows,
                _ => return Err(ConfigError::InvalidMaxRows { value }),
            },
        };
        let max_result_kb = match optional("QUERYMIND_MAX_RESULT_KB") {
            None => DEFAULT_MAX_RESULT_KB,
            Some(value) => match value.parse::<usize>() {
                Ok(kb @ MIN_MAX_RESULT_KB..=MAX_MAX_RESULT_KB) => kb,
                _ => return Err(ConfigError::InvalidMaxResultKb { value }),
            },
        };

        let admin_user = get("QUERYMIND_ADMIN_USER", DEFAULT_ADMIN_USER);
        if admin_user.contains(':') || admin_user.chars().any(char::is_control) {
            return Err(ConfigError::InvalidAdminUser);
        }
        // Not trimmed: spaces in a password may be intentional.
        let admin_password = lookup("QUERYMIND_ADMIN_PASSWORD")
            .filter(|v| !v.trim().is_empty())
            .ok_or(ConfigError::MissingAdminPassword)?;
        if admin_password.chars().count() < MIN_ADMIN_PASSWORD_CHARS {
            return Err(ConfigError::AdminPasswordTooShort);
        }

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
            query_limits: QueryLimits {
                timeout: query_timeout,
                max_rows,
                max_result_bytes: max_result_kb * 1024,
            },
            admin: AdminCredentials::new(admin_user, admin_password),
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

    const TEST_PASSWORD: &str = "a-long-test-password";

    /// Builds a config from `pairs`, adding an admin password unless the
    /// test sets one itself.
    fn config_from(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut map: HashMap<&str, &str> = pairs.iter().copied().collect();
        map.entry("QUERYMIND_ADMIN_PASSWORD")
            .or_insert(TEST_PASSWORD);
        Config::from_lookup(|key| map.get(key).map(|v| v.to_string()))
    }

    #[test]
    fn admin_password_is_required_and_long_enough() {
        let missing = Config::from_lookup(|_| None).unwrap_err();
        assert!(matches!(missing, ConfigError::MissingAdminPassword));
        let blank = config_from(&[("QUERYMIND_ADMIN_PASSWORD", "   ")]).unwrap_err();
        assert!(matches!(blank, ConfigError::MissingAdminPassword));
        let short = config_from(&[("QUERYMIND_ADMIN_PASSWORD", "short-pass1")]).unwrap_err();
        assert!(matches!(short, ConfigError::AdminPasswordTooShort));

        let cfg = config_from(&[]).unwrap();
        assert_eq!(cfg.admin.user(), "admin");
        // The password never appears when the config is printed.
        assert!(!format!("{cfg:?}").contains(TEST_PASSWORD));
    }

    #[test]
    fn admin_user_can_be_changed_but_not_to_contain_a_colon() {
        let cfg = config_from(&[("QUERYMIND_ADMIN_USER", "analyst")]).unwrap();
        assert_eq!(cfg.admin.user(), "analyst");
        let err = config_from(&[("QUERYMIND_ADMIN_USER", "a:b")]).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidAdminUser));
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
            assert!(matches!(err, ConfigError::InvalidAiBaseUrl { .. }), "{bad}");
        }
    }

    #[test]
    fn ai_timeout_must_be_in_range() {
        for bad in ["0", "-5", "abc", "301"] {
            let err = config_from(&[("QUERYMIND_AI_TIMEOUT_SECS", bad)]).unwrap_err();
            assert!(matches!(err, ConfigError::InvalidAiTimeout { .. }), "{bad}");
        }
    }

    #[test]
    fn query_limits_default_and_override() {
        let cfg = config_from(&[]).unwrap();
        assert_eq!(cfg.query_limits, QueryLimits::default());

        let cfg = config_from(&[
            ("QUERYMIND_QUERY_TIMEOUT_SECS", "12"),
            ("QUERYMIND_MAX_ROWS", "50"),
            ("QUERYMIND_MAX_RESULT_KB", "64"),
        ])
        .unwrap();
        assert_eq!(cfg.query_limits.timeout, Duration::from_secs(12));
        assert_eq!(cfg.query_limits.max_rows, 50);
        assert_eq!(cfg.query_limits.max_result_bytes, 64 * 1024);
    }

    #[test]
    fn query_limits_must_be_in_range() {
        for bad in ["0", "61", "x"] {
            let err = config_from(&[("QUERYMIND_QUERY_TIMEOUT_SECS", bad)]).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidQueryTimeout { .. }),
                "{bad}"
            );
        }
        for bad in ["0", "10001", "-1"] {
            let err = config_from(&[("QUERYMIND_MAX_ROWS", bad)]).unwrap_err();
            assert!(matches!(err, ConfigError::InvalidMaxRows { .. }), "{bad}");
        }
        for bad in ["15", "16385", "big"] {
            let err = config_from(&[("QUERYMIND_MAX_RESULT_KB", bad)]).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidMaxResultKb { .. }),
                "{bad}"
            );
        }
    }
}
