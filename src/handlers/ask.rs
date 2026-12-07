//! Asking a question about the connected database.
//!
//! The handler only gathers what's needed (the question, the connected
//! database's pool, schema and conversation history, and the AI client),
//! calls `crate::sql_generation` for a proposal and, if it is SQL, hands it
//! to `crate::query::run`, the one validate-then-execute pipeline. No SQL
//! is inspected or run here.
//!
//! Follow-up questions work the same way as first questions: the earlier
//! turns only go into the prompt, and the new SQL is validated on its own.
//! Afterwards the turn (question, reply and outcome, never result rows) is
//! added to the conversation and recorded in the query history.

use axum::Form;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use super::home::{self, Answer, HomeView};
use super::query_view::QueryOutcome;
use crate::AppState;
use crate::ai::AiError;
use crate::conversation::{TurnOutcome, TurnReply};
use crate::error::AppError;
use crate::history::{self, NewEntry, Status};
use crate::query::{self, ExecutionError, QueryError};
use crate::sql_generation::{self, GenerationError, Proposal};

#[derive(Deserialize)]
pub struct AskForm {
    #[serde(default)]
    question: String,
}

pub async fn ask(
    State(state): State<AppState>,
    Form(form): Form<AskForm>,
) -> Result<Response, AppError> {
    let outcome = answer(&state, &form.question).await;
    let (status, view) = match outcome {
        Ok((status, answer)) => (
            status,
            HomeView {
                answer: Some(answer),
                ..HomeView::default()
            },
        ),
        Err((status, message)) => (
            status,
            HomeView {
                ask_error: Some(message),
                ..HomeView::default()
            },
        ),
    };
    // Keep the question in the box so it can be edited and asked again.
    home::render(
        &state,
        status,
        HomeView {
            question_value: form.question,
            ..view
        },
    )
    .await
}

/// Runs the question through SQL generation and, for SQL proposals, the
/// validation and execution pipeline. Every failure becomes a status code
/// and a message that is safe to show.
async fn answer(
    state: &AppState,
    question: &str,
) -> Result<(StatusCode, Answer), (StatusCode, String)> {
    let question = sql_generation::clean_question(question)
        .map_err(|err| (StatusCode::BAD_REQUEST, err.user_message().to_owned()))?;
    // Pool, schema and history come from one read of the connection, so
    // the query is validated against the schema of the database it runs on.
    let Some(ctx) = state.connections.ask_context().await else {
        return Err((
            StatusCode::CONFLICT,
            "Connect a database before asking a question.".to_owned(),
        ));
    };
    let Some(client) = &state.ai else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "AI is not configured. Set QUERYMIND_AI_API_KEY and restart QueryMind to ask questions."
                .to_owned(),
        ));
    };

    // Only the length is logged: questions may contain private details.
    tracing::info!(
        chars = question.chars().count(),
        follow_up = ctx.history.is_some(),
        model = client.model(),
        "generating SQL"
    );
    let proposal =
        match sql_generation::generate(client, &ctx.schema, ctx.history.as_deref(), question).await
        {
            Ok(proposal) => proposal,
            Err(err) => {
                tracing::warn!(error = %err, "SQL generation failed");
                let message = err.user_message();
                record_history(
                    state,
                    &NewEntry {
                        question,
                        sql: None,
                        explanation: None,
                        status: Status::AiError,
                        database: &ctx.database,
                        error: Some(message.to_owned()),
                        row_count: None,
                        elapsed_ms: None,
                    },
                )
                .await;
                return Err((status_for(&err), message.to_owned()));
            }
        };

    let (status, outcome, reply, entry) = match &proposal {
        Proposal::Sql { sql, explanation } => {
            // Validated independently, exactly like a first question.
            let result = query::run(&ctx.pool, &ctx.schema, sql, &state.query_limits).await;
            let entry = NewEntry::for_query(
                question,
                sql,
                Some(explanation.as_str()).filter(|e| !e.is_empty()),
                &ctx.database,
                &result,
            );
            let status = match &result {
                Ok(result) => {
                    tracing::info!(
                        rows = result.rows.len(),
                        truncated = result.truncated.is_some(),
                        elapsed_ms = result.elapsed.as_millis() as u64,
                        "query ran"
                    );
                    StatusCode::OK
                }
                Err(err) => {
                    tracing::warn!(error = %err, "query not run");
                    query_status(err)
                }
            };
            let reply = TurnReply::Sql {
                sql: sql.clone(),
                explanation: explanation.clone(),
                outcome: TurnOutcome::from_result(&result),
            };
            (
                status,
                Some(QueryOutcome::from_result(result)),
                reply,
                entry,
            )
        }
        Proposal::Clarification {
            question: clarifying,
            ..
        } => (
            StatusCode::OK,
            None,
            TurnReply::Clarification {
                question: clarifying.clone(),
            },
            NewEntry {
                question,
                sql: None,
                // The clarifying question is what the user needs to see again.
                explanation: Some(clarifying),
                status: Status::Clarification,
                database: &ctx.database,
                error: None,
                row_count: None,
                elapsed_ms: None,
            },
        ),
        Proposal::CannotAnswer { explanation } => (
            StatusCode::OK,
            None,
            TurnReply::CannotAnswer {
                explanation: explanation.clone(),
            },
            NewEntry {
                question,
                sql: None,
                explanation: Some(explanation),
                status: Status::CannotAnswer,
                database: &ctx.database,
                error: None,
                row_count: None,
                elapsed_ms: None,
            },
        ),
    };
    let history_id = record_history(state, &entry).await;

    let turn_number = state
        .connections
        .record_turn(ctx.conversation_id, question.to_owned(), reply)
        .await;
    if turn_number.is_none() {
        tracing::info!("conversation changed while answering; turn not recorded");
    }

    Ok((
        status,
        Answer {
            question: question.to_owned(),
            proposal,
            outcome,
            turn_number,
            follow_up: ctx.history.is_some(),
            history_id,
        },
    ))
}

/// Saves `entry` to the query history. A failure is logged and reported
/// as `None`, but never stops the answer from being shown.
pub(super) async fn record_history(state: &AppState, entry: &NewEntry<'_>) -> Option<i64> {
    match history::record(&state.app_db, entry).await {
        Ok(id) => {
            tracing::info!(
                history_id = id,
                status = entry.status.as_str(),
                database = entry.database,
                "query recorded in history"
            );
            Some(id)
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to record query history");
            None
        }
    }
}

pub(super) fn query_status(err: &QueryError) -> StatusCode {
    match err {
        QueryError::Rejected(_) => StatusCode::UNPROCESSABLE_ENTITY,
        QueryError::Failed(ExecutionError::Timeout(_)) => StatusCode::GATEWAY_TIMEOUT,
        QueryError::Failed(ExecutionError::Connection(_)) => StatusCode::SERVICE_UNAVAILABLE,
        QueryError::Failed(_) => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

fn status_for(err: &GenerationError) -> StatusCode {
    match err {
        GenerationError::EmptyQuestion | GenerationError::QuestionTooLong => {
            StatusCode::BAD_REQUEST
        }
        GenerationError::Ai(AiError::Timeout) => StatusCode::GATEWAY_TIMEOUT,
        GenerationError::Ai(_) | GenerationError::Malformed(_) => StatusCode::BAD_GATEWAY,
    }
}
