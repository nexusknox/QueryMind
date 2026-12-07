//! Turning a query outcome into what the results section displays.
//!
//! Everything here produces plain strings; Askama HTML-escapes them when
//! the template renders, so values from the database can never inject
//! markup.

use std::time::Duration;

use crate::query::{Cell, ExecutionError, QueryError, QueryResult, Truncation};

/// Text longer than this many characters is collapsed behind a
/// "show all" toggle.
const LONG_TEXT_CHARS: usize = 160;
/// Text with more lines than this is collapsed too.
const LONG_TEXT_LINES: usize = 4;
/// Characters of a collapsed value shown before the toggle.
const PREVIEW_CHARS: usize = 100;

/// What happened to the SQL the model proposed.
pub(super) enum QueryOutcome {
    /// It passed validation and ran.
    Ran(ResultView),
    /// Validation refused it; it never reached the database.
    Rejected(String),
    /// It was valid but running it failed (timeout, SQLite error, …).
    Failed { message: String, hint: &'static str },
}

impl QueryOutcome {
    pub(super) fn from_result(result: Result<QueryResult, QueryError>) -> Self {
        match result {
            Ok(result) => QueryOutcome::Ran(ResultView::new(result)),
            Err(err @ QueryError::Rejected(_)) => QueryOutcome::Rejected(err.user_message()),
            Err(QueryError::Failed(err)) => QueryOutcome::Failed {
                message: err.user_message(),
                hint: failure_hint(&err),
            },
        }
    }
}

/// A suggestion for what to try next after a query failed to run.
fn failure_hint(err: &ExecutionError) -> &'static str {
    match err {
        ExecutionError::Timeout(_) => {
            "Try a narrower question, for example one that filters by date or asks for fewer rows."
        }
        ExecutionError::ValueTooBig => {
            "Ask for fewer or shorter columns, or for a summary instead of the full values."
        }
        ExecutionError::NotAuthorized => {
            "QueryMind only reads data. Rephrase the question so it asks for information rather than changes."
        }
        ExecutionError::Connection(_) => {
            "Reconnect the database using the form above, then ask again."
        }
        ExecutionError::Sqlite(_) => {
            "The generated SQL probably refers to a column or function that does not exist. Rephrase the question, using names from the schema below."
        }
    }
}

/// The results of a query that ran.
pub(super) struct ResultView {
    pub columns: Vec<ColumnView>,
    pub rows: Vec<Vec<CellView>>,
    /// Shown above the table when rows were cut off.
    pub truncated: Option<String>,
    /// e.g. "12 ms" or "0.4 ms".
    pub elapsed: String,
    /// e.g. "1 row", "500 rows (limit reached)".
    pub row_count: String,
}

pub(super) struct ColumnView {
    pub name: String,
    /// The SQLite storage classes seen in this column, e.g. "integer",
    /// "text", "number" (integers and reals) or "mixed".
    pub kind: &'static str,
}

/// One displayed value.
pub(super) struct CellView {
    /// CSS class describing the value's type.
    pub class: &'static str,
    /// What the cell shows (a preview for long text).
    pub text: String,
    /// The full value when `text` is only a preview.
    pub full: Option<String>,
    /// Extra description for the value, e.g. "120 characters".
    pub detail: Option<String>,
}

impl ResultView {
    fn new(result: QueryResult) -> Self {
        let shown = result.rows.len();
        let plural = if shown == 1 { "row" } else { "rows" };
        let truncated = result.truncated.map(|reason| match reason {
            Truncation::Rows => format!(
                "Showing the first {shown} {plural}. The query returned more; add a LIMIT or narrow the question to see the rest."
            ),
            Truncation::Size => format!(
                "Showing the first {shown} {plural}. The result was cut off because it exceeded the size limit."
            ),
        });
        let row_count = match result.truncated {
            Some(_) => format!("{shown} {plural} (limit reached)"),
            None => format!("{shown} {plural}"),
        };
        let columns = result
            .columns
            .into_iter()
            .enumerate()
            .map(|(index, name)| ColumnView {
                kind: column_kind(result.rows.iter().filter_map(|row| row.get(index))),
                name,
            })
            .collect();
        Self {
            columns,
            rows: result
                .rows
                .into_iter()
                .map(|row| row.into_iter().map(CellView::new).collect())
                .collect(),
            truncated,
            elapsed: format_elapsed(result.elapsed),
            row_count,
        }
    }
}

/// Summarises the storage classes of a column's non-NULL values.
fn column_kind<'a>(cells: impl Iterator<Item = &'a Cell>) -> &'static str {
    let (mut int, mut real, mut text, mut blob) = (false, false, false, false);
    for cell in cells {
        match cell {
            Cell::Null => {}
            Cell::Integer(_) => int = true,
            Cell::Real(_) => real = true,
            Cell::Text(_) => text = true,
            Cell::Blob(_) => blob = true,
        }
    }
    match (int, real, text, blob) {
        (false, false, false, false) => "null",
        (true, false, false, false) => "integer",
        (false, true, false, false) => "real",
        (true, true, false, false) => "number",
        (false, false, true, false) => "text",
        (false, false, false, true) => "blob",
        _ => "mixed",
    }
}

impl CellView {
    fn new(cell: Cell) -> Self {
        match cell {
            Cell::Null => Self::simple("null", "NULL"),
            Cell::Integer(value) => Self::simple("integer", value.to_string()),
            Cell::Real(value) => Self::simple("real", format_real(value)),
            Cell::Blob(len) => Self {
                class: "blob",
                text: format!("BLOB · {}", format_bytes(len)),
                full: None,
                detail: Some(format!("Binary data, {len} bytes (not shown)")),
            },
            Cell::Text(text) if text.is_empty() => Self {
                class: "empty",
                text: "(empty)".to_owned(),
                full: None,
                detail: Some("Empty text".to_owned()),
            },
            Cell::Text(text) => {
                let chars = text.chars().count();
                if chars > LONG_TEXT_CHARS || text.lines().count() > LONG_TEXT_LINES {
                    let preview: String = text
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(PREVIEW_CHARS)
                        .collect();
                    Self {
                        class: "text long",
                        text: format!("{}…", preview.trim_end()),
                        detail: Some(format!("{chars} characters")),
                        full: Some(text),
                    }
                } else {
                    Self::simple("text", text)
                }
            }
        }
    }

    fn simple(class: &'static str, text: impl Into<String>) -> Self {
        Self {
            class,
            text: text.into(),
            full: None,
            detail: None,
        }
    }
}

/// Formats a REAL so it never looks like an INTEGER: `3.0`, not `3`.
fn format_real(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

fn format_bytes(len: usize) -> String {
    const KB: f64 = 1024.0;
    let len_f = len as f64;
    if len < 1024 {
        format!("{len} B")
    } else if len_f < KB * KB {
        format!("{:.1} KB", len_f / KB)
    } else {
        format!("{:.1} MB", len_f / (KB * KB))
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    let ms = elapsed.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else if ms < 10_000.0 {
        format!("{} ms", ms.round() as u64)
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(columns: &[&str], rows: Vec<Vec<Cell>>) -> QueryResult {
        QueryResult {
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            rows,
            truncated: None,
            elapsed: Duration::from_millis(3),
        }
    }

    #[test]
    fn each_type_gets_its_own_class_and_text() {
        let cells = [
            (Cell::Null, "null", "NULL"),
            (Cell::Integer(42), "integer", "42"),
            (Cell::Real(3.0), "real", "3.0"),
            (Cell::Real(2.5), "real", "2.5"),
            (Cell::Text("hi".into()), "text", "hi"),
            (Cell::Text(String::new()), "empty", "(empty)"),
            (Cell::Blob(2048), "blob", "BLOB · 2.0 KB"),
        ];
        for (cell, class, text) in cells {
            let view = CellView::new(cell);
            assert_eq!((view.class, view.text.as_str()), (class, text));
        }
    }

    #[test]
    fn null_and_the_text_null_are_distinguishable() {
        let real_null = CellView::new(Cell::Null);
        let text_null = CellView::new(Cell::Text("NULL".into()));
        assert_ne!(real_null.class, text_null.class);
    }

    #[test]
    fn long_text_is_collapsed_but_kept_in_full() {
        let long = "word ".repeat(100);
        let view = CellView::new(Cell::Text(long.clone()));
        assert_eq!(view.class, "text long");
        assert!(view.text.chars().count() <= PREVIEW_CHARS + 1);
        assert!(view.text.ends_with('…'));
        assert_eq!(view.full.as_deref(), Some(long.as_str()));
        assert_eq!(view.detail.as_deref(), Some("500 characters"));
    }

    #[test]
    fn many_lines_are_collapsed_and_preview_uses_the_first_line() {
        let text = "first\nsecond\nthird\nfourth\nfifth".to_owned();
        let view = CellView::new(Cell::Text(text.clone()));
        assert_eq!(view.text, "first…");
        assert_eq!(view.full, Some(text));
    }

    #[test]
    fn previews_do_not_split_multibyte_characters() {
        let view = CellView::new(Cell::Text("é".repeat(300)));
        assert_eq!(view.text, format!("{}…", "é".repeat(PREVIEW_CHARS)));
    }

    #[test]
    fn column_kinds_summarise_their_values() {
        let view = ResultView::new(result(
            &["id", "price", "mixed_num", "name", "empty", "odd"],
            vec![
                vec![
                    Cell::Integer(1),
                    Cell::Real(1.5),
                    Cell::Integer(1),
                    Cell::Text("a".into()),
                    Cell::Null,
                    Cell::Integer(1),
                ],
                vec![
                    Cell::Null,
                    Cell::Real(2.0),
                    Cell::Real(1.5),
                    Cell::Text("b".into()),
                    Cell::Null,
                    Cell::Text("x".into()),
                ],
            ],
        ));
        let kinds: Vec<_> = view.columns.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            ["integer", "real", "number", "text", "null", "mixed"]
        );
    }

    #[test]
    fn row_count_mentions_the_limit_when_truncated() {
        let mut r = result(&["n"], vec![vec![Cell::Integer(1)]]);
        assert_eq!(ResultView::new(r.clone()).row_count, "1 row");
        r.truncated = Some(Truncation::Rows);
        let view = ResultView::new(r);
        assert_eq!(view.row_count, "1 row (limit reached)");
        assert!(view.truncated.is_some());
        let empty = ResultView::new(result(&["n"], vec![]));
        assert_eq!(empty.row_count, "0 rows");
    }

    #[test]
    fn elapsed_and_sizes_are_readable() {
        assert_eq!(format_elapsed(Duration::from_micros(400)), "0.4 ms");
        assert_eq!(format_elapsed(Duration::from_millis(250)), "250 ms");
        assert_eq!(format_elapsed(Duration::from_millis(12_340)), "12.3 s");
        assert_eq!(format_bytes(10), "10 B");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_real(1e20), "100000000000000000000");
        assert_eq!(format_real(-0.25), "-0.25");
    }
}
