//! HTTP routing and request handlers.
//!
//! Handlers only translate between HTTP and the rest of the application.
//! Database access, SQL generation and validation live in their own
//! modules and are called from here.

mod ask;
mod connection;
mod conversation;
mod history;
mod home;
mod query_view;
mod schema;

use std::path::Path;

use askama::Template;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use tower_http::services::ServeDir;
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};
use tracing::Level;

use crate::AppState;
use crate::auth;

/// Largest request body accepted. Every form is small (a question is at
/// most 1000 characters), so anything bigger is refused before parsing.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Builds the application router.
///
/// Layers wrap the routes from the inside out, so a request passes them in
/// the reverse order they are listed: tracing, security headers, the
/// admin login, the cross-site check, the body limit, then the handler.
pub fn router(state: AppState, static_dir: &Path) -> Router {
    Router::new()
        .route("/", get(home::index))
        .route("/ask", post(ask::ask))
        .route("/connection", post(connection::connect))
        .route("/connection/disconnect", post(connection::disconnect))
        .route("/conversation/new", post(conversation::new_conversation))
        .route("/history", get(history::list))
        .route("/history/clear", post(history::clear))
        .route("/history/{id}", get(history::show))
        .route("/history/{id}/run", post(history::run_again))
        .route("/history/{id}/delete", post(history::delete))
        .route("/schema/refresh", post(schema::refresh))
        .nest_service("/static", ServeDir::new(static_dir))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn(auth::reject_cross_site))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_admin,
        ))
        .layer(middleware::from_fn(auth::security_headers))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .with_state(state)
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorTemplate<'a> {
    title: &'a str,
    status: u16,
    message: &'a str,
}

/// Renders the HTML error page, falling back to plain text if the template
/// itself fails to render.
pub(crate) fn error_page(status: StatusCode, message: &str) -> Response {
    let page = ErrorTemplate {
        title: status.canonical_reason().unwrap_or("Error"),
        status: status.as_u16(),
        message,
    };
    match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(err) => {
            tracing::error!(%err, "failed to render error page");
            (status, message.to_owned()).into_response()
        }
    }
}

async fn not_found() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "The page you are looking for does not exist.",
    )
}
