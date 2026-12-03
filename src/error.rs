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
}

/// Implementing `IntoResponse` lets handlers return `Result<_, AppError>`.
/// The details are logged; the browser only sees a generic error page.
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!(error = %self, "request failed");
        error_page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong. Please try again.",
        )
    }
}
