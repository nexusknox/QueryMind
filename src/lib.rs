//! QueryMind: ask questions about a SQLite database in plain English.

pub mod app_db;
pub mod config;
pub mod connections;
pub mod error;
pub mod handlers;

use sqlx::SqlitePool;

/// Shared state handed to every request handler.
///
/// Axum clones the state for each request, so it must be cheap to clone.
/// `SqlitePool` is internally reference-counted, so a clone is just another
/// handle to the same pool of connections.
#[derive(Clone)]
pub struct AppState {
    /// QueryMind's own database. Never used for a user's questions.
    pub app_db: SqlitePool,
}
