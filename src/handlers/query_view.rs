//! Turning a query outcome into what the results section displays.

use crate::query::{Cell, QueryError, QueryResult, Truncation};

/// What happened to the SQL the model proposed.
pub(super) enum QueryOutcome {
    /// It passed validation and ran.
    Ran(ResultView),
    /// Validation refused it; it never reached the database.
    Rejected(String),
    /// It was valid but running it failed (timeout, SQLite error, …).
    Failed(String),
}

impl QueryOutcome {
    pub(super) fn from_result(result: Result<QueryResult, QueryError>) -> Self {
        match result {
            Ok(result) => QueryOutcome::Ran(ResultView::new(result)),
            Err(err @ QueryError::Rejected(_)) => QueryOutcome::Rejected(err.user_message()),
            Err(err @ QueryError::Failed(_)) => QueryOutcome::Failed(err.user_message()),
        }
    }
}

/// A basic table of results.
pub(super) struct ResultView {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<CellView>>,
    /// Shown above the table when rows were cut off.
    pub truncated: Option<String>,
    pub elapsed_ms: u128,
}

pub(super) struct CellView {
    pub text: String,
    pub is_null: bool,
    pub is_number: bool,
}

impl ResultView {
    fn new(result: QueryResult) -> Self {
        let shown = result.rows.len();
        let truncated = result.truncated.map(|reason| match reason {
            Truncation::Rows => format!(
                "Showing the first {shown} rows. The query returned more; add a LIMIT or narrow the question to see the rest."
            ),
            Truncation::Size => format!(
                "Showing the first {shown} rows. The result was cut off because it exceeded the size limit."
            ),
        });
        Self {
            columns: result.columns,
            rows: result
                .rows
                .into_iter()
                .map(|row| row.into_iter().map(CellView::new).collect())
                .collect(),
            truncated,
            elapsed_ms: result.elapsed.as_millis(),
        }
    }
}

impl CellView {
    fn new(cell: Cell) -> Self {
        Self {
            is_null: cell.is_null(),
            is_number: matches!(cell, Cell::Integer(_) | Cell::Real(_)),
            text: cell.to_string(),
        }
    }
}
