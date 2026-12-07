//! Query history pages: list, view one entry, run it again, delete.
//!
//! Storage lives in `crate::history`. Running an entry again goes through
//! `crate::query::run`, the same validate-then-execute pipeline as a new
//! question; stored SQL is never trusted just because it ran before.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::ask::{query_status, record_history};
use super::error_page;
use super::query_view::QueryOutcome;
use crate::AppState;
use crate::error::AppError;
use crate::history::{self, Entry, NewEntry, Status};
use crate::query;

/// One entry as shown in the list and on its own page.
struct EntryView {
    id: i64,
    question: String,
    sql: Option<String>,
    explanation: Option<String>,
    /// "Explanation" or "Clarifying question", depending on the status.
    explanation_label: &'static str,
    status_label: &'static str,
    status_class: &'static str,
    database: String,
    error: Option<String>,
    /// e.g. "3 rows · 12 ms", for queries that ran.
    result_summary: Option<String>,
    executed_at: String,
}

impl EntryView {
    fn new(entry: Entry) -> Self {
        let result_summary = match (entry.status, entry.row_count) {
            (Status::Succeeded, Some(rows)) => Some(format!(
                "{rows} row{}{}",
                if rows == 1 { "" } else { "s" },
                entry
                    .elapsed_ms
                    .map(|ms| format!(" · {ms} ms"))
                    .unwrap_or_default()
            )),
            _ => None,
        };
        Self {
            id: entry.id,
            question: entry.question,
            sql: entry.sql,
            explanation: entry.explanation,
            explanation_label: match entry.status {
                Status::Clarification => "Clarifying question",
                _ => "Explanation",
            },
            status_label: entry.status.label(),
            status_class: entry.status.css_class(),
            database: entry.database,
            error: entry.error,
            result_summary,
            executed_at: entry.executed_at,
        }
    }
}

#[derive(Template)]
#[template(path = "history.html")]
struct HistoryTemplate {
    title: &'static str,
    entries: Vec<EntryView>,
    page: i64,
    total_pages: i64,
    total_entries: i64,
    max_entries: i64,
    message: Option<&'static str>,
    error: Option<&'static str>,
}

#[derive(Template)]
#[template(path = "history_entry.html")]
struct EntryTemplate {
    title: &'static str,
    entry: EntryView,
    /// File name of the connected database, if any.
    connected: Option<String>,
    ai_configured: bool,
    /// Results of running the SQL again, when the user just did.
    outcome: Option<QueryOutcome>,
    /// The history entry recorded for that run.
    rerun_id: Option<i64>,
    error: Option<String>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    page: Option<String>,
    msg: Option<String>,
}

/// Only known `?msg=` codes produce text.
fn flash_message(code: Option<&str>) -> Option<&'static str> {
    match code? {
        "deleted" => Some("History entry deleted."),
        "cleared" => Some("Query history cleared."),
        _ => None,
    }
}

pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Response, AppError> {
    let page = match query.page.as_deref().map(str::parse::<i64>) {
        None => 1,
        Some(Ok(page)) if page >= 1 => page,
        Some(_) => {
            return Ok(error_page(
                StatusCode::BAD_REQUEST,
                "The page number must be a whole number of 1 or more.",
            ));
        }
    };
    render_list(
        &state,
        StatusCode::OK,
        page,
        flash_message(query.msg.as_deref()),
        None,
    )
    .await
}

async fn render_list(
    state: &AppState,
    status: StatusCode,
    page: i64,
    message: Option<&'static str>,
    error: Option<&'static str>,
) -> Result<Response, AppError> {
    let Some(page) = history::list(&state.app_db, page).await? else {
        return Ok(error_page(
            StatusCode::NOT_FOUND,
            "That page of the query history does not exist.",
        ));
    };
    let view = HistoryTemplate {
        title: "Query history",
        entries: page.entries.into_iter().map(EntryView::new).collect(),
        page: page.page,
        total_pages: page.total_pages,
        total_entries: page.total_entries,
        max_entries: history::MAX_ENTRIES,
        message,
        error,
    };
    Ok((status, Html(view.render()?)).into_response())
}

/// Parses the `{id}` path segment. Anything that isn't a positive whole
/// number can't name an entry, so it is treated as not found.
fn parse_id(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|id| *id > 0)
}

fn entry_not_found() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "That history entry does not exist. It may have been deleted.",
    )
}

pub async fn show(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let Some(entry) = find(&state, &raw_id).await? else {
        return Ok(entry_not_found());
    };
    render_entry(&state, StatusCode::OK, entry, None, None, None).await
}

async fn find(state: &AppState, raw_id: &str) -> Result<Option<Entry>, AppError> {
    match parse_id(raw_id) {
        Some(id) => Ok(history::find(&state.app_db, id).await?),
        None => Ok(None),
    }
}

async fn render_entry(
    state: &AppState,
    status: StatusCode,
    entry: Entry,
    outcome: Option<QueryOutcome>,
    rerun_id: Option<i64>,
    error: Option<String>,
) -> Result<Response, AppError> {
    let view = EntryTemplate {
        title: "Query history",
        entry: EntryView::new(entry),
        connected: state.connections.current().await.map(|info| info.name),
        ai_configured: state.ai.is_some(),
        outcome,
        rerun_id,
        error,
    };
    Ok((status, Html(view.render()?)).into_response())
}

/// Runs an entry's SQL again on the currently connected database, which
/// must be the database it was originally asked about.
pub async fn run_again(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let Some(entry) = find(&state, &raw_id).await? else {
        return Ok(entry_not_found());
    };
    let Some(sql) = entry.sql.clone() else {
        let message = "This entry has no SQL to run.".to_owned();
        return render_entry(
            &state,
            StatusCode::CONFLICT,
            entry,
            None,
            None,
            Some(message),
        )
        .await;
    };
    let ctx = match state.connections.ask_context().await {
        Some(ctx) if ctx.database == entry.database => ctx,
        Some(ctx) => {
            let message = format!(
                "This query was asked about {}, but {} is connected. Connect {} to run it again.",
                entry.database, ctx.database, entry.database
            );
            return render_entry(
                &state,
                StatusCode::CONFLICT,
                entry,
                None,
                None,
                Some(message),
            )
            .await;
        }
        None => {
            let message = format!("Connect {} to run this query again.", entry.database);
            return render_entry(
                &state,
                StatusCode::CONFLICT,
                entry,
                None,
                None,
                Some(message),
            )
            .await;
        }
    };

    // Same pipeline as a new question: validated against the schema the
    // database has now, then run within the configured limits.
    let result = query::run(&ctx.pool, &ctx.schema, &sql, &state.query_limits).await;
    let status = match &result {
        Ok(result) => {
            tracing::info!(
                history_id = entry.id,
                rows = result.rows.len(),
                "history query ran again"
            );
            StatusCode::OK
        }
        Err(err) => {
            tracing::warn!(history_id = entry.id, error = %err, "history query not run");
            query_status(err)
        }
    };
    let new_entry = NewEntry::for_query(
        &entry.question,
        &sql,
        entry.explanation.as_deref(),
        &ctx.database,
        &result,
    );
    let rerun_id = record_history(&state, &new_entry).await;
    let outcome = QueryOutcome::from_result(result);
    render_entry(&state, status, entry, Some(outcome), rerun_id, None).await
}

pub async fn delete(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let Some(id) = parse_id(&raw_id) else {
        return Ok(entry_not_found());
    };
    if !history::delete(&state.app_db, id).await? {
        return Ok(entry_not_found());
    }
    tracing::info!(history_id = id, "history entry deleted");
    Ok(Redirect::to("/history?msg=deleted").into_response())
}

#[derive(Deserialize)]
pub struct ClearForm {
    #[serde(default)]
    confirm: String,
}

/// Deletes the whole history, but only when the confirmation box was
/// ticked, so a stray click can't wipe it.
pub async fn clear(
    State(state): State<AppState>,
    Form(form): Form<ClearForm>,
) -> Result<Response, AppError> {
    if form.confirm != "yes" {
        return render_list(
            &state,
            StatusCode::BAD_REQUEST,
            1,
            None,
            Some("Tick the confirmation box to delete the whole query history."),
        )
        .await;
    }
    let deleted = history::clear(&state.app_db).await?;
    tracing::info!(deleted, "query history cleared");
    Ok(Redirect::to("/history?msg=cleared").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_positive_whole_numbers_are_ids() {
        assert_eq!(parse_id("12"), Some(12));
        for bad in ["0", "-3", "abc", "1.5", "", "99999999999999999999"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn unknown_flash_codes_show_nothing() {
        assert_eq!(
            flash_message(Some("deleted")),
            Some("History entry deleted.")
        );
        assert_eq!(flash_message(Some("<script>")), None);
        assert_eq!(flash_message(None), None);
    }
}
