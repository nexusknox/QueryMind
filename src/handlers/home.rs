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
use crate::conversation::{Conversation, TurnOutcome, TurnReply};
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
    /// Earlier turns of the conversation, oldest first. The turn shown in
    /// full under Results is left out.
    earlier_turns: Vec<TurnView>,
    /// Whether the conversation has any turns (including the current one).
    has_conversation: bool,
}

/// A question, what the model proposed for it and, for SQL proposals,
/// what happened when the SQL was validated and run.
pub(super) struct Answer {
    pub question: String,
    pub proposal: Proposal,
    pub outcome: Option<QueryOutcome>,
    /// Its number in the conversation, if it was recorded.
    pub turn_number: Option<usize>,
    /// Whether earlier turns were used as context.
    pub follow_up: bool,
    /// The query history entry, or `None` if saving it failed.
    pub history_id: Option<i64>,
}

/// One earlier turn in the conversation list.
struct TurnView {
    number: usize,
    question: String,
    sql: Option<String>,
    /// CSS class for the status badge.
    status_class: &'static str,
    status_label: String,
    /// Clarifying question, explanation or failure reason.
    note: Option<String>,
}

impl TurnView {
    fn new(turn: &crate::conversation::Turn) -> Self {
        let (sql, status_class, status_label, note) = match &turn.reply {
            TurnReply::Sql { sql, outcome, .. } => {
                let (class, note) = match outcome {
                    TurnOutcome::Ran { .. } => ("status-ok", None),
                    TurnOutcome::Rejected { reason } => ("status-rejected", Some(reason.clone())),
                    TurnOutcome::Failed { reason } => ("status-failed", Some(reason.clone())),
                };
                (Some(sql.clone()), class, outcome.label(), note)
            }
            TurnReply::Clarification { question } => (
                None,
                "status-none",
                "Asked to clarify".to_owned(),
                Some(question.clone()),
            ),
            TurnReply::CannotAnswer { explanation } => (
                None,
                "status-none",
                "Cannot answer".to_owned(),
                Some(explanation.clone()),
            ),
        };
        Self {
            number: turn.number,
            question: turn.question.clone(),
            sql,
            status_class,
            status_label,
            note,
        }
    }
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
        "new_conversation" => {
            Some("Started a new conversation. Earlier questions will no longer be used as context.")
        }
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

    let conversation = state.connections.conversation().await;
    let current_turn = view.answer.as_ref().and_then(|a| a.turn_number);
    let earlier_turns = conversation
        .iter()
        .flat_map(Conversation::turns)
        .filter(|turn| Some(turn.number) != current_turn)
        .map(TurnView::new)
        .collect();
    let has_conversation = conversation.as_ref().is_some_and(|c| !c.is_empty());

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
        earlier_turns,
        has_conversation,
    };
    Ok((status, Html(page.render()?)).into_response())
}
