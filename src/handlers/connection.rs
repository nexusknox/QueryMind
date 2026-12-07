//! Connecting, switching and disconnecting the external database.
//!
//! These handlers only parse the request and choose a response; the
//! actual work happens in `crate::connections`.

use axum::Form;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::home::{self, HomeView};
use crate::AppState;
use crate::connections::ConnectionError;
use crate::error::AppError;

#[derive(Deserialize)]
pub struct ConnectForm {
    #[serde(default)]
    path: String,
}

/// Connects to (or switches to) the database named in the form.
pub async fn connect(
    State(state): State<AppState>,
    Form(form): Form<ConnectForm>,
) -> Result<Response, AppError> {
    match state.connections.connect(&form.path).await {
        Ok(info) => {
            tracing::info!(database = %info.name, "connected external database");
            Ok(Redirect::to("/?msg=connected").into_response())
        }
        Err(err) => {
            // `source()` holds the underlying I/O or SQLite error; it goes to
            // the log only, never to the page.
            let detail = std::error::Error::source(&err).map(ToString::to_string);
            tracing::warn!(error = %err, detail = ?detail, "database connection failed");
            home::render(
                &state,
                status_for(&err),
                HomeView {
                    path_value: form.path,
                    error: Some(err.to_string()),
                    ..HomeView::default()
                },
            )
            .await
        }
    }
}

pub async fn disconnect(State(state): State<AppState>) -> Redirect {
    if state.connections.disconnect().await {
        tracing::info!("disconnected external database");
        Redirect::to("/?msg=disconnected")
    } else {
        Redirect::to("/?msg=not_connected")
    }
}

fn status_for(err: &ConnectionError) -> StatusCode {
    match err {
        ConnectionError::OutsideAllowedDir | ConnectionError::PermissionDenied(_) => {
            StatusCode::FORBIDDEN
        }
        ConnectionError::NotFound(_) => StatusCode::NOT_FOUND,
        ConnectionError::EmptyPath
        | ConnectionError::NotAFile(_)
        | ConnectionError::NotSqlite(_)
        | ConnectionError::Unreadable { .. }
        | ConnectionError::SchemaUnreadable { .. }
        | ConnectionError::SchemaTooLarge { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        ConnectionError::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
