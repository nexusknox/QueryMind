//! Asking a question about the connected database.
//!
//! The handler only gathers what's needed (the question, the connected
//! database's pool and schema, and the AI client), calls
//! `crate::sql_generation` for a proposal and, if it is SQL, hands it to
//! `crate::query::run`, the one validate-then-execute pipeline. No SQL is
//! inspected or run here.

use axum::Form;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use super::home::{self, Answer, HomeView};
use super::query_view::QueryOutcome;
use crate::AppState;
use crate::ai::AiError;
use crate::error::AppError;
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
    // Pool and schema come from one read of the connection, so the query
    // is validated against the schema of the database it runs on.
    let Some((pool, schema)) = state.connections.pool_with_schema().await else {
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
        model = client.model(),
        "generating SQL"
    );
    let proposal = match sql_generation::generate(client, &schema, None, question).await {
        Ok(proposal) => proposal,
        Err(err) => {
            tracing::warn!(error = %err, "SQL generation failed");
            return Err((status_for(&err), err.user_message().to_owned()));
        }
    };

    let (status, outcome) = match &proposal {
        Proposal::Sql { sql, .. } => {
            let result = query::run(&pool, &schema, sql, &state.query_limits).await;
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
            (status, Some(QueryOutcome::from_result(result)))
        }
        Proposal::Clarification { .. } | Proposal::CannotAnswer { .. } => (StatusCode::OK, None),
    };

    Ok((
        status,
        Answer {
            question: question.to_owned(),
            proposal,
            outcome,
        },
    ))
}

fn query_status(err: &QueryError) -> StatusCode {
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
