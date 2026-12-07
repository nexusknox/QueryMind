//! Query history, stored in QueryMind's own database.
//!
//! Each entry records what was asked, the SQL the model proposed, what
//! happened to it and which database it was asked about. Result rows are
//! never stored: they may hold private data and can be large. Re-running
//! an entry runs its SQL again instead.
//!
//! Text is cut to fixed lengths before it is stored and the table keeps at
//! most [`MAX_ENTRIES`] rows (oldest removed first), so the history can't
//! grow without bound.

use sqlx::{Row, SqlitePool};

use crate::query::{QueryError, QueryResult};

/// The most entries kept. Older ones are deleted as new ones arrive.
pub const MAX_ENTRIES: i64 = 1000;
/// Entries shown per page of the history list.
pub const PAGE_SIZE: i64 = 25;

const MAX_QUESTION_CHARS: usize = 1_000;
const MAX_SQL_CHARS: usize = 20_000;
const MAX_EXPLANATION_CHARS: usize = 2_000;
const MAX_ERROR_CHARS: usize = 500;
const MAX_DATABASE_CHARS: usize = 255;

/// What happened to a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The SQL passed validation and ran.
    Succeeded,
    /// Validation refused the SQL; it never ran.
    Rejected,
    /// The SQL was valid but running it failed (timeout, SQLite error, …).
    Failed,
    /// The model asked a clarifying question instead of writing SQL.
    Clarification,
    /// The model said the database can't answer the question.
    CannotAnswer,
    /// The AI request itself failed (timeout, bad key, malformed reply, …).
    AiError,
}

impl Status {
    /// The value stored in the `status` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Succeeded => "succeeded",
            Status::Rejected => "rejected",
            Status::Failed => "failed",
            Status::Clarification => "clarification",
            Status::CannotAnswer => "cannot_answer",
            Status::AiError => "ai_error",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "succeeded" => Status::Succeeded,
            "rejected" => Status::Rejected,
            "failed" => Status::Failed,
            "clarification" => Status::Clarification,
            "cannot_answer" => Status::CannotAnswer,
            "ai_error" => Status::AiError,
            _ => return None,
        })
    }

    /// Text for the status badge.
    pub fn label(self) -> &'static str {
        match self {
            Status::Succeeded => "Succeeded",
            Status::Rejected => "Rejected",
            Status::Failed => "Failed",
            Status::Clarification => "Asked to clarify",
            Status::CannotAnswer => "Cannot answer",
            Status::AiError => "AI error",
        }
    }

    /// CSS class for the status badge.
    pub fn css_class(self) -> &'static str {
        match self {
            Status::Succeeded => "status-ok",
            Status::Rejected => "status-rejected",
            Status::Failed | Status::AiError => "status-failed",
            Status::Clarification | Status::CannotAnswer => "status-none",
        }
    }
}

/// An entry about to be recorded.
#[derive(Debug, Clone)]
pub struct NewEntry<'a> {
    pub question: &'a str,
    pub sql: Option<&'a str>,
    pub explanation: Option<&'a str>,
    pub status: Status,
    pub database: &'a str,
    /// Safe-to-show error text, for rejected, failed and AI-error entries.
    pub error: Option<String>,
    pub row_count: Option<i64>,
    pub elapsed_ms: Option<i64>,
}

impl<'a> NewEntry<'a> {
    /// An entry for SQL that went through the query pipeline.
    pub fn for_query(
        question: &'a str,
        sql: &'a str,
        explanation: Option<&'a str>,
        database: &'a str,
        result: &Result<QueryResult, QueryError>,
    ) -> Self {
        let (status, error, row_count, elapsed_ms) = match result {
            Ok(result) => (
                Status::Succeeded,
                None,
                i64::try_from(result.rows.len()).ok(),
                i64::try_from(result.elapsed.as_millis()).ok(),
            ),
            Err(err @ QueryError::Rejected(_)) => {
                (Status::Rejected, Some(err.user_message()), None, None)
            }
            Err(err @ QueryError::Failed(_)) => {
                (Status::Failed, Some(err.user_message()), None, None)
            }
        };
        Self {
            question,
            sql: Some(sql),
            explanation,
            status,
            database,
            error,
            row_count,
            elapsed_ms,
        }
    }
}

/// A stored entry.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: i64,
    pub question: String,
    pub sql: Option<String>,
    pub explanation: Option<String>,
    pub status: Status,
    pub database: String,
    pub error: Option<String>,
    pub row_count: Option<i64>,
    pub elapsed_ms: Option<i64>,
    /// UTC, e.g. "2026-12-07 09:15:02".
    pub executed_at: String,
}

/// One page of the history list, newest first.
#[derive(Debug)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub page: i64,
    pub total_pages: i64,
    pub total_entries: i64,
}

/// Cuts `text` to at most `max` characters, on a character boundary.
fn bounded(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// Stores `entry` and removes the oldest entries beyond [`MAX_ENTRIES`].
/// Returns the new entry's id.
pub async fn record(pool: &SqlitePool, entry: &NewEntry<'_>) -> Result<i64, sqlx::Error> {
    // One transaction, so a crash can't leave the insert without the prune.
    let mut tx = pool.begin().await?;
    let id = sqlx::query(
        "INSERT INTO query_history
             (question, generated_sql, explanation, status, database_name,
              error_message, row_count, elapsed_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(bounded(entry.question, MAX_QUESTION_CHARS))
    .bind(entry.sql.map(|s| bounded(s, MAX_SQL_CHARS)))
    .bind(entry.explanation.map(|s| bounded(s, MAX_EXPLANATION_CHARS)))
    .bind(entry.status.as_str())
    .bind(bounded(entry.database, MAX_DATABASE_CHARS))
    .bind(entry.error.as_deref().map(|s| bounded(s, MAX_ERROR_CHARS)))
    .bind(entry.row_count)
    .bind(entry.elapsed_ms)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();

    sqlx::query(
        "DELETE FROM query_history
         WHERE id <= (SELECT id FROM query_history ORDER BY id DESC LIMIT 1 OFFSET ?)",
    )
    .bind(MAX_ENTRIES)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn entry_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Entry, sqlx::Error> {
    let status: String = row.try_get("status")?;
    let status = Status::parse(&status).ok_or_else(|| sqlx::Error::ColumnDecode {
        index: "status".into(),
        source: format!("unknown history status {status:?}").into(),
    })?;
    Ok(Entry {
        id: row.try_get("id")?,
        question: row.try_get("question")?,
        sql: row.try_get("generated_sql")?,
        explanation: row.try_get("explanation")?,
        status,
        database: row.try_get("database_name")?,
        error: row.try_get("error_message")?,
        row_count: row.try_get("row_count")?,
        elapsed_ms: row.try_get("elapsed_ms")?,
        executed_at: row.try_get("executed_at")?,
    })
}

/// Page `page` (1-based) of the history, newest first. Returns `None` for
/// a page past the end; page 1 always exists, even when empty.
pub async fn list(pool: &SqlitePool, page: i64) -> Result<Option<Page>, sqlx::Error> {
    if page < 1 {
        return Ok(None);
    }
    let total_entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM query_history")
        .fetch_one(pool)
        .await?;
    let total_pages = ((total_entries + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    if page > total_pages {
        return Ok(None);
    }
    let rows = sqlx::query(
        "SELECT id, question, generated_sql, explanation, status, database_name,
                error_message, row_count, elapsed_ms, executed_at
         FROM query_history ORDER BY id DESC LIMIT ? OFFSET ?",
    )
    .bind(PAGE_SIZE)
    .bind((page - 1) * PAGE_SIZE)
    .fetch_all(pool)
    .await?;
    let entries = rows.iter().map(entry_from_row).collect::<Result<_, _>>()?;
    Ok(Some(Page {
        entries,
        page,
        total_pages,
        total_entries,
    }))
}

/// The entry with `id`, if it exists.
pub async fn find(pool: &SqlitePool, id: i64) -> Result<Option<Entry>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT id, question, generated_sql, explanation, status, database_name,
                error_message, row_count, elapsed_ms, executed_at
         FROM query_history WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(entry_from_row).transpose()
}

/// Deletes one entry. Returns `false` if it didn't exist.
pub async fn delete(pool: &SqlitePool, id: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM query_history WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Deletes every entry. Returns how many were deleted.
pub async fn clear(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM query_history")
        .execute(pool)
        .await?
        .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_db;

    async fn test_pool(name: &str) -> (SqlitePool, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("querymind-history-{}-{name}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        let pool = app_db::connect(&dir.join("app.db")).await.unwrap();
        (pool, dir)
    }

    fn entry(question: &str, status: Status) -> NewEntry<'_> {
        NewEntry {
            question,
            sql: Some("SELECT 1"),
            explanation: Some("Counts."),
            status,
            database: "shop.db",
            error: None,
            row_count: Some(1),
            elapsed_ms: Some(3),
        }
    }

    #[tokio::test]
    async fn records_and_reads_back_an_entry() {
        let (pool, dir) = test_pool("roundtrip").await;
        let mut new = entry("How many orders?", Status::Rejected);
        new.error = Some("Only SELECT queries are allowed.".into());
        let id = record(&pool, &new).await.unwrap();

        let stored = find(&pool, id).await.unwrap().unwrap();
        assert_eq!(stored.question, "How many orders?");
        assert_eq!(stored.sql.as_deref(), Some("SELECT 1"));
        assert_eq!(stored.status, Status::Rejected);
        assert_eq!(stored.database, "shop.db");
        assert_eq!(
            stored.error.as_deref(),
            Some("Only SELECT queries are allowed.")
        );
        assert_eq!(stored.row_count, Some(1));
        assert_eq!(stored.executed_at.len(), "2026-12-07 09:15:02".len());

        assert!(find(&pool, id + 1).await.unwrap().is_none());
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn lists_newest_first_with_pages() {
        let (pool, dir) = test_pool("pages").await;
        for i in 0..(PAGE_SIZE + 3) {
            let question = format!("question {i}");
            record(&pool, &entry(&question, Status::Succeeded))
                .await
                .unwrap();
        }
        let first = list(&pool, 1).await.unwrap().unwrap();
        assert_eq!(first.total_entries, PAGE_SIZE + 3);
        assert_eq!(first.total_pages, 2);
        assert_eq!(first.entries.len() as i64, PAGE_SIZE);
        assert_eq!(
            first.entries[0].question,
            format!("question {}", PAGE_SIZE + 2)
        );

        let second = list(&pool, 2).await.unwrap().unwrap();
        assert_eq!(second.entries.len(), 3);
        assert_eq!(second.entries[2].question, "question 0");

        assert!(list(&pool, 3).await.unwrap().is_none());
        assert!(list(&pool, 0).await.unwrap().is_none());
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn empty_history_has_one_empty_page() {
        let (pool, dir) = test_pool("empty").await;
        let page = list(&pool, 1).await.unwrap().unwrap();
        assert!(page.entries.is_empty());
        assert_eq!(page.total_pages, 1);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn deletes_one_entry_or_all() {
        let (pool, dir) = test_pool("delete").await;
        let a = record(&pool, &entry("a", Status::Succeeded)).await.unwrap();
        let b = record(&pool, &entry("b", Status::Failed)).await.unwrap();
        record(&pool, &entry("c", Status::AiError)).await.unwrap();

        assert!(delete(&pool, a).await.unwrap());
        assert!(!delete(&pool, a).await.unwrap());
        assert!(find(&pool, a).await.unwrap().is_none());
        assert!(find(&pool, b).await.unwrap().is_some());

        assert_eq!(clear(&pool).await.unwrap(), 2);
        assert_eq!(list(&pool, 1).await.unwrap().unwrap().total_entries, 0);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn keeps_at_most_max_entries() {
        let (pool, dir) = test_pool("prune").await;
        let mut first_id = 0;
        for i in 0..(MAX_ENTRIES + 5) {
            let question = format!("q{i}");
            let id = record(&pool, &entry(&question, Status::Succeeded))
                .await
                .unwrap();
            if i == 0 {
                first_id = id;
            }
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM query_history")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, MAX_ENTRIES);
        // The five oldest were removed.
        assert!(find(&pool, first_id).await.unwrap().is_none());
        assert!(find(&pool, first_id + 5).await.unwrap().is_some());
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn long_text_is_cut_before_storing() {
        let (pool, dir) = test_pool("bounds").await;
        let question = "é".repeat(MAX_QUESTION_CHARS + 50);
        let mut new = entry(&question, Status::Failed);
        new.error = Some("x".repeat(MAX_ERROR_CHARS * 3));
        let id = record(&pool, &new).await.unwrap();
        let stored = find(&pool, id).await.unwrap().unwrap();
        assert_eq!(stored.question.chars().count(), MAX_QUESTION_CHARS);
        assert_eq!(stored.error.unwrap().len(), MAX_ERROR_CHARS);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[test]
    fn status_round_trips_through_its_stored_value() {
        for status in [
            Status::Succeeded,
            Status::Rejected,
            Status::Failed,
            Status::Clarification,
            Status::CannotAnswer,
            Status::AiError,
        ] {
            assert_eq!(Status::parse(status.as_str()), Some(status));
        }
        assert_eq!(Status::parse("deleted"), None);
    }
}
