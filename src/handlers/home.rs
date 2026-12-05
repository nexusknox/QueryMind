//! Homepage: database connection, schema, question input and results.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use super::query_view::QueryOutcome;
use super::schema::SchemaView;
use crate::AppState;
use crate::connections::manager::ConnectionInfo;
use crate::error::AppError;
use crate::sql_generation::{MAX_QUESTION_CHARS, Proposal};

/// `#[derive(Template)]` makes Askama compile `templates/home.html` into
/// Rust code at build time, so a template referring to a field that
/// doesn't exist is a compile error rather than a runtime surprise.
#[derive(Template)]
#[template(path = "home.html")]
struct HomeTemplate {
    title: &'static str,
    connection: Option<ConnectionInfo>,
    /// Present whenever `connection` is.
    schema: Option<SchemaView>,
    databases: Vec<DatabaseOption>,
    /// Value to show in the path input (what the user last typed).
    path_value: String,
    error: Option<String>,
    message: Option<&'static str>,
    /// The model in use, or `None` when AI isn't configured.
    ai_model: Option<String>,
    question_value: String,
    max_question_chars: usize,
    answer: Option<Answer>,
    ask_error: Option<String>,
}

/// A question, what the model proposed for it and, for SQL proposals,
/// what happened when the SQL was validated and run.
pub(super) struct Answer {
    pub question: String,
    pub proposal: Proposal,
    pub outcome: Option<QueryOutcome>,
}

/// One entry in the "available databases" list.
struct DatabaseOption {
    name: String,
    is_current: bool,
}

#[derive(Deserialize)]
pub struct HomeQuery {
    msg: Option<String>,
}

/// Only known `?msg=` codes produce text, so the page never echoes
/// arbitrary query-string input.
fn flash_message(code: Option<&str>) -> Option<&'static str> {
    match code? {
        "connected" => Some("Database connected."),
        "disconnected" => Some("Database disconnected."),
        "not_connected" => Some("No database was connected."),
        "schema_changed" => Some("Schema refreshed. Changes were found and are shown below."),
        "schema_unchanged" => Some("Schema refreshed. No changes since it was last read."),
        _ => None,
    }
}

pub async fn index(
    State(state): State<AppState>,
    Query(query): Query<HomeQuery>,
) -> Result<Response, AppError> {
    render(
        &state,
        StatusCode::OK,
        HomeView {
            message: flash_message(query.msg.as_deref()),
            ..HomeView::default()
        },
    )
    .await
}

/// The parts of the homepage that differ between requests.
#[derive(Default)]
pub(super) struct HomeView {
    pub path_value: String,
    pub error: Option<String>,
    pub message: Option<&'static str>,
    pub question_value: String,
    pub answer: Option<Answer>,
    pub ask_error: Option<String>,
}

/// Renders the homepage with the current connection state.
pub(super) async fn render(
    state: &AppState,
    status: StatusCode,
    view: HomeView,
) -> Result<Response, AppError> {
    let (connection, schema) = match state.connections.current_with_schema().await {
        Some((info, schema)) => (Some(info), Some(SchemaView::new(&schema))),
        None => (None, None),
    };
    let databases = state
        .connections
        .available_databases()
        .await
        .into_iter()
        .map(|name| DatabaseOption {
            is_current: connection.as_ref().is_some_and(|c| c.name == name),
            name,
        })
        .collect();

    let page = HomeTemplate {
        title: "Home",
        connection,
        schema,
        databases,
        path_value: view.path_value,
        error: view.error,
        message: view.message,
        ai_model: state.ai.as_ref().map(|client| client.model().to_owned()),
        question_value: view.question_value,
        max_question_chars: MAX_QUESTION_CHARS,
        answer: view.answer,
        ask_error: view.ask_error,
    };
    Ok((status, Html(page.render()?)).into_response())
}
