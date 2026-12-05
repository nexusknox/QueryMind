//! Asking a question about the connected database.
//!
//! The handler only gathers what's needed (the question, the current
//! schema and the AI client), calls `crate::sql_generation`, and shows the
//! outcome. The proposed SQL is displayed but not run: validation and
//! execution are a separate step added later.

use axum::Form;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use super::home::{self, Answer, HomeView};
use crate::AppState;
use crate::ai::AiError;
use crate::error::AppError;
use crate::sql_generation::{self, GenerationError};

#[derive(Deserialize)]
pub struct AskForm {
    #[serde(default)]
    question: String,
}

pub async fn ask(
    State(state): State<AppState>,
    Form(form): Form<AskForm>,
) -> Result<Response, AppError> {
    let outcome = propose(&state, &form.question).await;
    let (status, view) = match outcome {
        Ok(proposal) => (
            StatusCode::OK,
            HomeView {
                answer: Some(Answer {
                    question: form.question.trim().to_owned(),
                    proposal,
                }),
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

/// Runs the question through SQL generation, turning every failure into
/// a status code and a message that is safe to show.
async fn propose(
    state: &AppState,
    question: &str,
) -> Result<sql_generation::Proposal, (StatusCode, String)> {
    let question = sql_generation::clean_question(question)
        .map_err(|err| (StatusCode::BAD_REQUEST, err.user_message().to_owned()))?;
    let Some(schema) = state.connections.schema().await else {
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
    match sql_generation::generate(client, &schema, question).await {
        Ok(proposal) => Ok(proposal),
        Err(err) => {
            tracing::warn!(error = %err, "SQL generation failed");
            Err((status_for(&err), err.user_message().to_owned()))
        }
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
