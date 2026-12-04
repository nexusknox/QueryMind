//! Validating and opening an external SQLite file without modifying it.

use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::io::AsyncReadExt;

use super::ConnectionError;
use super::allowed_dir::AllowedFile;

/// Every SQLite 3 database file starts with these 16 bytes.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Small pool: questions run one at a time per user, and fewer open
/// connections means fewer file handles on someone else's database.
const MAX_CONNECTIONS: u32 = 2;

/// Checks the file looks like SQLite, opens it read-only, and confirms it
/// can actually be read. Returns the pool and the connection time (UTC).
pub async fn open_read_only(file: &AllowedFile) -> Result<(SqlitePool, String), ConnectionError> {
    check_header(file).await?;

    let options = SqliteConnectOptions::new()
        .filename(&file.path)
        // Opens with SQLITE_OPEN_READONLY: SQLite itself refuses writes.
        .read_only(true)
        // Never create an empty database if the file vanished meanwhile.
        .create_if_missing(false)
        // A second, independent guard: query_only makes SQLite reject any
        // statement that would change the database, even on a connection
        // that could otherwise write.
        .pragma("query_only", "ON");
    // Deliberately *not* setting journal_mode, auto_vacuum, etc.: changing
    // those would write to the user's file.

    let pool = SqlitePoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await
        .map_err(|source| ConnectionError::Unreadable {
            name: file.name.clone(),
            source,
        })?;

    // Reading the schema table forces SQLite to parse the file, which
    // catches corruption that the header check can't. SQLite also supplies
    // the timestamp, which avoids a date/time dependency.
    let checked: Result<(i64, String), sqlx::Error> = sqlx::query_as(
        "SELECT COUNT(*), strftime('%Y-%m-%d %H:%M:%S UTC', 'now') FROM sqlite_master",
    )
    .fetch_one(&pool)
    .await;

    match checked {
        Ok((_, connected_at)) => Ok((pool, connected_at)),
        Err(source) => {
            pool.close().await;
            Err(ConnectionError::Unreadable {
                name: file.name.clone(),
                source,
            })
        }
    }
}

/// Reads only the first 16 bytes, so non-database files are rejected
/// before SQLite ever opens them.
async fn check_header(file: &AllowedFile) -> Result<(), ConnectionError> {
    let mut handle = tokio::fs::File::open(&file.path)
        .await
        .map_err(|err| ConnectionError::from_io(&file.name, err))?;

    let mut header = [0u8; 16];
    match handle.read_exact(&mut header).await {
        Ok(_) if &header == SQLITE_HEADER => Ok(()),
        // Too short (UnexpectedEof) or different bytes: not SQLite.
        Ok(_) => Err(ConnectionError::NotSqlite(file.name.clone())),
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(ConnectionError::NotSqlite(file.name.clone()))
        }
        Err(err) => Err(ConnectionError::from_io(&file.name, err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::allowed_dir::AllowedDir;
    use std::path::{Path, PathBuf};

    async fn setup(name: &str) -> (AllowedDir, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "querymind-sqlite-file-{}-{name}",
            std::process::id()
        ));
        let _ = tokio::fs::remove_dir_all(&base).await;
        let dir = base.join("databases");
        let allowed = AllowedDir::new(&dir).await.unwrap();
        (allowed, dir)
    }

    /// Creates a small database with a separate read-write connection,
    /// closed before the test opens it read-only.
    pub(crate) async fn create_sample_db(path: &Path) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO customers (name) VALUES ('Amina'), ('Brian')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    async fn cleanup(dir: &Path) {
        if let Some(base) = dir.parent() {
            let _ = tokio::fs::remove_dir_all(base).await;
        }
    }

    #[tokio::test]
    async fn opens_valid_database() {
        let (allowed, dir) = setup("valid").await;
        create_sample_db(&dir.join("shop.db")).await;

        let file = allowed.resolve("shop.db").await.unwrap();
        let (pool, connected_at) = open_read_only(&file).await.unwrap();
        assert!(connected_at.ends_with("UTC"));

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM customers")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 2);

        pool.close().await;
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn rejects_files_that_are_not_sqlite() {
        let (allowed, dir) = setup("not-sqlite").await;
        tokio::fs::write(dir.join("notes.db"), "just some text, not a database")
            .await
            .unwrap();
        tokio::fs::write(dir.join("empty.db"), b"").await.unwrap();

        for name in ["notes.db", "empty.db"] {
            let file = allowed.resolve(name).await.unwrap();
            let err = open_read_only(&file).await.unwrap_err();
            assert!(
                matches!(err, ConnectionError::NotSqlite(_)),
                "{name}: {err:?}"
            );
        }
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn rejects_corrupt_database_with_valid_header() {
        let (allowed, dir) = setup("corrupt").await;
        let mut bytes = SQLITE_HEADER.to_vec();
        bytes.extend(std::iter::repeat_n(0xAB, 4096));
        tokio::fs::write(dir.join("broken.db"), &bytes)
            .await
            .unwrap();

        let file = allowed.resolve("broken.db").await.unwrap();
        let err = open_read_only(&file).await.unwrap_err();
        assert!(matches!(err, ConnectionError::Unreadable { .. }), "{err:?}");
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn writes_are_rejected() {
        let (allowed, dir) = setup("writes").await;
        create_sample_db(&dir.join("shop.db")).await;
        let file = allowed.resolve("shop.db").await.unwrap();
        let (pool, _) = open_read_only(&file).await.unwrap();

        let attempts = [
            "INSERT INTO customers (name) VALUES ('Mallory')",
            "UPDATE customers SET name = 'x'",
            "DELETE FROM customers",
            "DROP TABLE customers",
            "CREATE TABLE evil (id INTEGER)",
            "PRAGMA user_version = 7",
        ];
        for sql in attempts {
            assert!(
                sqlx::query(sql).execute(&pool).await.is_err(),
                "write succeeded: {sql}"
            );
        }

        pool.close().await;
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn file_is_unchanged_and_no_sidecar_files_appear() {
        let (allowed, dir) = setup("unchanged").await;
        let path = dir.join("shop.db");
        create_sample_db(&path).await;
        let before = tokio::fs::read(&path).await.unwrap();

        let file = allowed.resolve("shop.db").await.unwrap();
        let (pool, _) = open_read_only(&file).await.unwrap();
        let _: Vec<(i64, String)> = sqlx::query_as("SELECT id, name FROM customers")
            .fetch_all(&pool)
            .await
            .unwrap();
        let _ = sqlx::query("DELETE FROM customers").execute(&pool).await;
        pool.close().await;

        assert_eq!(tokio::fs::read(&path).await.unwrap(), before);
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = dir.join(format!("shop.db{suffix}"));
            assert!(!sidecar.exists(), "{} was created", sidecar.display());
        }
        cleanup(&dir).await;
    }
}
