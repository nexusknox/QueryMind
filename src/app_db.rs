//! QueryMind's own application database.
//!
//! This database stores QueryMind's data (later: query history and
//! conversations). It is opened read-write and is completely separate from
//! the external databases users connect to ask questions about, which will
//! get their own read-only connection pools.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::migrate::MigrateError;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

#[derive(Debug, thiserror::Error)]
pub enum AppDbError {
    #[error("failed to create database directory {path:?}: {source}")]
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to open application database: {0}")]
    Connect(#[from] sqlx::Error),
    #[error("failed to run application database migrations: {0}")]
    Migrate(#[from] MigrateError),
}

/// Opens (creating if necessary) the application database at `path` and
/// applies pending migrations.
pub async fn connect(path: &Path) -> Result<SqlitePool, AppDbError> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        // tokio::fs runs the blocking filesystem call on a background thread,
        // so it doesn't stall the async runtime's worker threads.
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|source| AppDbError::CreateDir {
                path: dir.to_path_buf(),
                source,
            })?;
    }

    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

    migrate(&pool).await?;
    Ok(pool)
}

/// Applies pending migrations. `sqlx::migrate!` embeds the files in
/// `migrations/` into the binary at compile time.
pub async fn migrate(pool: &SqlitePool) -> Result<(), MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db_path(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("querymind-test-{}-{name}", std::process::id()))
            .join("app.db")
    }

    async fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
    }

    #[tokio::test]
    async fn creates_database_and_migration_table() {
        let path = temp_db_path("create");
        let pool = connect(&path).await.unwrap();
        assert!(path.exists());

        // SQLx records applied migrations here; its presence shows the
        // migration step ran against this database.
        let tracked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(tracked, 1);

        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal, "wal");

        pool.close().await;
        cleanup(&path).await;
    }

    #[tokio::test]
    async fn reconnecting_is_idempotent() {
        let path = temp_db_path("reopen");
        connect(&path).await.unwrap().close().await;
        connect(&path).await.unwrap().close().await;
        cleanup(&path).await;
    }
}
