//! Error type returned by request handlers.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::handlers::error_page;

/// Errors that can occur while handling a request.
///
/// `#[from]` (from `thiserror`) generates a `From` impl, so a handler can
/// use `?` on an `askama::Error` and have it converted automatically.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("template error: {0}")]
    Template(#[from] askama::Error),
    /// QueryMind's own database (e.g. the query history) failed.
    #[error("application database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Implementing `IntoResponse` lets handlers return `Result<_, AppError>`.
/// The details are logged; the browser only sees a generic error page.
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!(error = %self, "request failed");
        let message = match self {
            AppError::Template(_) => {
                "Something went wrong while building this page. Please try again."
            }
            AppError::Database(_) => {
                "QueryMind could not read or update its own database (where the query history is kept). Check that the data folder is writable and see the server log for details."
            }
        };
        error_page(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}
