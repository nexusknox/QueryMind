//! Running a validated query with time, row and size limits.

use std::fmt;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use sqlx::sqlite::SqliteRow;
use sqlx::{
    AssertSqlSafe, Column, Decode, Executor, Row, SqlSafeStr, Sqlite, SqlitePool, Statement,
    TypeInfo, ValueRef,
};

use super::guard;
use super::validate::ValidatedQuery;
use crate::config::QueryLimits;

/// How many SQLite virtual machine steps run between deadline checks.
/// Small enough to stop within milliseconds, large enough to cost nothing.
const PROGRESS_STEPS: i32 = 1_000;

/// Extra time allowed on top of the query timeout before the request
/// gives up waiting on SQLite (which should already have been interrupted).
const TIMEOUT_GRACE: Duration = Duration::from_secs(2);

/// Approximate bytes counted for a NULL or a number in the size limit.
const SCALAR_BYTES: usize = 8;

/// One value in a result row.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    /// Blobs are not shown, only their size.
    Blob(usize),
}

impl Cell {
    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }

    /// Bytes this value counts towards the result size limit.
    fn size(&self) -> usize {
        match self {
            Cell::Text(text) => text.len(),
            Cell::Blob(len) => (*len).max(SCALAR_BYTES),
            Cell::Null | Cell::Integer(_) | Cell::Real(_) => SCALAR_BYTES,
        }
    }
}

impl fmt::Display for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cell::Null => f.write_str("NULL"),
            Cell::Integer(value) => write!(f, "{value}"),
            Cell::Real(value) => write!(f, "{value}"),
            Cell::Text(text) => f.write_str(text),
            Cell::Blob(len) => write!(f, "[blob, {len} bytes]"),
        }
    }
}

/// Why a result was cut short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
    /// More rows existed than `max_rows`.
    Rows,
    /// The values would have exceeded `max_result_bytes`.
    Size,
}

/// The rows a query returned.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub truncated: Option<Truncation>,
    pub elapsed: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error("the query took longer than the {} second limit", .0.as_secs())]
    Timeout(Duration),
    #[error("SQLite refused an operation the query needs (not authorized)")]
    NotAuthorized,
    #[error("a value in the result is larger than the size limit")]
    ValueTooBig,
    #[error("could not get a database connection: {0}")]
    Connection(#[source] sqlx::Error),
    #[error("SQLite reported an error: {0}")]
    Sqlite(#[source] sqlx::Error),
}

impl ExecutionError {
    /// A message that is safe to show: SQLite's own error text (e.g.
    /// "no such column: nme") is useful to the user and never contains file
    /// paths, but connection errors might, so those stay generic.
    pub fn user_message(&self) -> String {
        match self {
            ExecutionError::Timeout(limit) => format!(
                "The query was stopped because it ran longer than {} seconds.",
                limit.as_secs()
            ),
            ExecutionError::NotAuthorized => {
                "The query was blocked by the database guard: it tried an operation that is not a plain read."
                    .to_owned()
            }
            ExecutionError::ValueTooBig => {
                "The query was stopped because it built a value larger than the result size limit."
                    .to_owned()
            }
            ExecutionError::Connection(_) => {
                "Could not get a connection to the database. Try reconnecting it.".to_owned()
            }
            ExecutionError::Sqlite(err) => match err.as_database_error() {
                Some(db) => format!("SQLite could not run the query: {}", db.message()),
                None => "SQLite could not run the query.".to_owned(),
            },
        }
    }
}

/// Runs `query` on a fresh connection from `pool` and collects its rows.
///
/// The connection is closed afterwards instead of going back to the pool,
/// so the authorizer and progress handler installed on it can never leak
/// into other work, even if this future is cancelled part-way.
pub async fn execute(
    pool: &SqlitePool,
    query: &ValidatedQuery,
    limits: &QueryLimits,
) -> Result<QueryResult, ExecutionError> {
    let started = Instant::now();
    let outcome =
        tokio::time::timeout(limits.timeout + TIMEOUT_GRACE, run(pool, query, limits)).await;
    match outcome {
        Ok(Ok((columns, rows, truncated))) => Ok(QueryResult {
            columns,
            rows,
            truncated,
            elapsed: started.elapsed(),
        }),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(ExecutionError::Timeout(limits.timeout)),
    }
}

type Collected = (Vec<String>, Vec<Vec<Cell>>, Option<Truncation>);

async fn run(
    pool: &SqlitePool,
    query: &ValidatedQuery,
    limits: &QueryLimits,
) -> Result<Collected, ExecutionError> {
    let mut conn = pool.acquire().await.map_err(ExecutionError::Connection)?;
    conn.close_on_drop();

    let deadline = Instant::now() + limits.timeout;
    {
        let mut handle = conn
            .lock_handle()
            .await
            .map_err(ExecutionError::Connection)?;
        guard::install(&mut handle, limits.max_result_bytes);
        // Called by SQLite every PROGRESS_STEPS instructions; returning
        // false interrupts the running statement.
        handle.set_progress_handler(PROGRESS_STEPS, move || Instant::now() < deadline);
    }

    let classify = |err: sqlx::Error| classify(err, limits.timeout);

    // Preparing compiles the statement, which is when the authorizer runs.
    // It also gives the column names even if no rows come back.
    let statement = (&mut *conn)
        .prepare(AssertSqlSafe(query.sql().to_owned()).into_sql_str())
        .await
        .map_err(classify)?;
    let columns: Vec<String> = statement
        .columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect();

    let mut used = columns.iter().map(String::len).sum::<usize>();
    let mut rows = Vec::new();
    let mut truncated = None;

    let mut stream = statement.query().persistent(false).fetch(&mut *conn);
    while let Some(row) = stream.try_next().await.map_err(classify)? {
        if rows.len() == limits.max_rows {
            truncated = Some(Truncation::Rows);
            break;
        }
        let cells = read_row(&row).map_err(classify)?;
        let size: usize = cells.iter().map(Cell::size).sum();
        if used + size > limits.max_result_bytes {
            truncated = Some(Truncation::Size);
            break;
        }
        used += size;
        rows.push(cells);
    }
    // Dropping the stream finalizes the statement; the connection is then
    // closed rather than returned to the pool.
    drop(stream);
    Ok((columns, rows, truncated))
}

/// Converts each column of `row` by its actual storage class. SQLite
/// columns are dynamically typed, so the declared type is not trusted.
fn read_row(row: &SqliteRow) -> Result<Vec<Cell>, sqlx::Error> {
    (0..row.len())
        .map(|index| {
            let value = row.try_get_raw(index)?;
            if value.is_null() {
                return Ok(Cell::Null);
            }
            let kind = value.type_info().name().to_owned();
            let cell = match kind.as_str() {
                "INTEGER" => Cell::Integer(decode::<i64>(value)?),
                "REAL" => Cell::Real(decode::<f64>(value)?),
                "BLOB" => Cell::Blob(decode::<&[u8]>(value)?.len()),
                // TEXT (and anything unexpected): read the bytes so
                // invalid UTF-8 is shown with replacement characters
                // instead of failing the whole query.
                _ => Cell::Text(String::from_utf8_lossy(decode::<&[u8]>(value)?).into_owned()),
            };
            Ok(cell)
        })
        .collect()
}

fn decode<'r, T: Decode<'r, Sqlite>>(
    value: <Sqlite as sqlx::Database>::ValueRef<'r>,
) -> Result<T, sqlx::Error> {
    T::decode(value).map_err(sqlx::Error::Decode)
}

/// Maps SQLite result codes to specific errors. Codes are the primary
/// result codes from sqlite3.h (the low byte of the extended code).
fn classify(err: sqlx::Error, timeout: Duration) -> ExecutionError {
    const SQLITE_INTERRUPT: i64 = 9;
    const SQLITE_TOOBIG: i64 = 18;
    const SQLITE_AUTH: i64 = 23;

    let database_error = err.as_database_error();
    // A denied function comes back as a generic SQLITE_ERROR with this
    // message rather than SQLITE_AUTH.
    if database_error.is_some_and(|db| db.message().starts_with("not authorized")) {
        return ExecutionError::NotAuthorized;
    }
    let code = database_error
        .and_then(|db| db.code())
        .and_then(|code| code.parse::<i64>().ok())
        .map(|code| code & 0xff);
    match code {
        Some(SQLITE_INTERRUPT) => ExecutionError::Timeout(timeout),
        Some(SQLITE_AUTH) => ExecutionError::NotAuthorized,
        Some(SQLITE_TOOBIG) => ExecutionError::ValueTooBig,
        _ => ExecutionError::Sqlite(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::validate::validate;
    use crate::schema;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    /// A read-only pool over a fresh database file, opened the same way
    /// `connections::sqlite_file` opens user databases.
    async fn database(name: &str, setup: &str) -> (SqlitePool, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("querymind-exec-{}-{name}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("test.db");

        let writer = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(setup.to_owned()))
            .execute(&writer)
            .await
            .unwrap();
        writer.close().await;

        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .read_only(true)
                    .pragma("query_only", "ON"),
            )
            .await
            .unwrap();
        (pool, dir)
    }

    const SETUP: &str = "
        CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL, data BLOB, note TEXT);
        WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 50)
        INSERT INTO items (name, price, data, note) SELECT 'item ' || x, x * 1.5, randomblob(4), NULL FROM n;
    ";

    fn test_limits() -> QueryLimits {
        QueryLimits {
            timeout: Duration::from_secs(2),
            max_rows: 100,
            max_result_bytes: 64 * 1024,
        }
    }

    async fn run_sql(
        pool: &SqlitePool,
        sql: &str,
        limits: &QueryLimits,
    ) -> Result<QueryResult, ExecutionError> {
        let schema = schema::inspect(pool).await.unwrap();
        let query = validate(sql, &schema).unwrap();
        execute(pool, &query, limits).await
    }

    #[tokio::test]
    async fn returns_columns_and_typed_values() {
        let (pool, dir) = database("values", SETUP).await;
        let result = run_sql(
            &pool,
            "SELECT id, name, price, data, note FROM items WHERE id = 2",
            &test_limits(),
        )
        .await
        .unwrap();
        assert_eq!(result.columns, ["id", "name", "price", "data", "note"]);
        assert_eq!(
            result.rows,
            vec![vec![
                Cell::Integer(2),
                Cell::Text("item 2".into()),
                Cell::Real(3.0),
                Cell::Blob(4),
                Cell::Null,
            ]]
        );
        assert_eq!(result.truncated, None);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn empty_result_still_has_columns() {
        let (pool, dir) = database("empty", SETUP).await;
        let result = run_sql(
            &pool,
            "SELECT id, name FROM items WHERE id < 0",
            &test_limits(),
        )
        .await
        .unwrap();
        assert_eq!(result.columns, ["id", "name"]);
        assert!(result.rows.is_empty());
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn row_limit_truncates() {
        let (pool, dir) = database("rows", SETUP).await;
        let limits = QueryLimits {
            max_rows: 10,
            ..test_limits()
        };
        let result = run_sql(&pool, "SELECT * FROM items", &limits)
            .await
            .unwrap();
        assert_eq!(result.rows.len(), 10);
        assert_eq!(result.truncated, Some(Truncation::Rows));

        // Exactly at the limit is not truncated.
        let result = run_sql(&pool, "SELECT * FROM items LIMIT 10", &limits)
            .await
            .unwrap();
        assert_eq!(result.rows.len(), 10);
        assert_eq!(result.truncated, None);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn size_limit_truncates_and_caps_single_values() {
        let (pool, dir) = database("size", SETUP).await;
        let limits = QueryLimits {
            max_result_bytes: 16 * 1024,
            ..test_limits()
        };
        // Each row is ~1 KB of text, so only about 15 rows fit.
        let result = run_sql(
            &pool,
            "SELECT id, printf('%.1000c', 'x') FROM items",
            &limits,
        )
        .await
        .unwrap();
        assert_eq!(result.truncated, Some(Truncation::Size));
        assert!(result.rows.len() <= 16, "{}", result.rows.len());

        // A single value bigger than the limit is refused by SQLite itself.
        let err = run_sql(&pool, "SELECT zeroblob(1000000)", &limits)
            .await
            .unwrap_err();
        assert!(matches!(err, ExecutionError::ValueTooBig), "{err:?}");
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn long_running_query_is_interrupted() {
        let (pool, dir) = database("timeout", SETUP).await;
        let limits = QueryLimits {
            timeout: Duration::from_secs(1),
            ..test_limits()
        };
        let started = Instant::now();
        // An effectively endless recursive count; only the deadline stops it.
        let err = run_sql(
            &pool,
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT COUNT(*) FROM n",
            &limits,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ExecutionError::Timeout(_)), "{err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );

        // The pool still works afterwards.
        let result = run_sql(&pool, "SELECT COUNT(*) FROM items", &test_limits())
            .await
            .unwrap();
        assert_eq!(result.rows, vec![vec![Cell::Integer(50)]]);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn guard_blocks_writes_even_without_the_parser() {
        let (pool, dir) = database("guard", SETUP).await;
        // Bypass validation on purpose to test the database-level layer on
        // its own: these must be refused by the authorizer.
        for sql in [
            "DELETE FROM items",
            "PRAGMA query_only = OFF",
            "ATTACH DATABASE ':memory:' AS other",
            "SELECT * FROM pragma_table_info('items')",
            "SELECT load_extension('nothing')",
        ] {
            let query = ValidatedQuery::for_tests(sql);
            let err = execute(&pool, &query, &test_limits()).await.unwrap_err();
            assert!(
                matches!(err, ExecutionError::NotAuthorized),
                "{sql}: {err:?}"
            );
        }

        // Nothing changed, and the pool's own connections are unaffected:
        // schema inspection (which uses PRAGMA functions) still works.
        let result = run_sql(&pool, "SELECT COUNT(*) FROM items", &test_limits())
            .await
            .unwrap();
        assert_eq!(result.rows, vec![vec![Cell::Integer(50)]]);
        assert_eq!(schema::inspect(&pool).await.unwrap().tables.len(), 1);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn sqlite_errors_are_reported() {
        let (pool, dir) = database("errors", SETUP).await;
        let err = run_sql(&pool, "SELECT nme FROM items", &test_limits())
            .await
            .unwrap_err();
        assert!(matches!(err, ExecutionError::Sqlite(_)), "{err:?}");
        assert_eq!(
            err.user_message(),
            "SQLite could not run the query: no such column: nme"
        );
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
}
