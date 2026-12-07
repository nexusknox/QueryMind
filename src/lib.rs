//! QueryMind: ask questions about a SQLite database in plain English.

pub mod ai;
pub mod app_db;
pub mod auth;
pub mod config;
pub mod connections;
pub mod conversation;
pub mod error;
pub mod handlers;
pub mod history;
pub mod query;
pub mod schema;
pub mod sql_generation;

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::ai::AiClient;
use crate::auth::AdminCredentials;
use crate::config::QueryLimits;
use crate::connections::manager::ConnectionManager;

/// Shared state handed to every request handler.
///
/// Axum clones the state for each request, so it must be cheap to clone.
/// `SqlitePool` is internally reference-counted, so a clone is just another
/// handle to the same pool of connections.
#[derive(Clone)]
pub struct AppState {
    /// QueryMind's own database. Never used for a user's questions.
    pub app_db: SqlitePool,
    /// The user's connected database (read-only), if any. Kept separate
    /// from `app_db` so the two can never be confused.
    pub connections: ConnectionManager,
    /// The language model client, or `None` when no API key is configured.
    /// The app still runs without it; asking questions is then disabled.
    pub ai: Option<Arc<AiClient>>,
    /// Time, row and size limits for running queries.
    pub query_limits: QueryLimits,
    /// The login required for every page.
    pub admin: Arc<AdminCredentials>,
}
