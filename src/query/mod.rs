//! The single pipeline every proposed SQL query goes through:
//! validate, then execute with limits.
//!
//! Layers, from outside in:
//!
//! 1. [`validate`]: a real SQL parser checks the text is exactly one
//!    `SELECT` over tables and views that exist.
//! 2. [`guard`]: a SQLite authorizer on the executing connection refuses
//!    any operation other than reading, plus a cap on value sizes.
//! 3. The connection itself is opened read-only with `query_only=ON`
//!    (see `connections::sqlite_file`), so SQLite cannot write the file.
//! 4. [`execute`]: a deadline interrupts long queries, and rows and total
//!    result size are capped.
//!
//! HTTP handlers only call [`run`]; they never touch SQL directly.

pub mod execute;
mod guard;
pub mod validate;

use sqlx::SqlitePool;

use crate::config::QueryLimits;
use crate::schema::DatabaseSchema;
pub use execute::{Cell, ExecutionError, QueryResult, Truncation};
pub use validate::{ValidatedQuery, ValidationError};

/// Why a query did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("rejected: {0}")]
    Rejected(#[from] ValidationError),
    #[error("execution failed: {0}")]
    Failed(#[from] ExecutionError),
}

impl QueryError {
    /// A message that is safe to show to the user.
    pub fn user_message(&self) -> String {
        match self {
            QueryError::Rejected(err) => err.to_string(),
            QueryError::Failed(err) => err.user_message(),
        }
    }
}

/// Validates `sql` against `schema` and, only if it passes, runs it on
/// `pool` within `limits`.
pub async fn run(
    pool: &SqlitePool,
    schema: &DatabaseSchema,
    sql: &str,
    limits: &QueryLimits,
) -> Result<QueryResult, QueryError> {
    let query = validate::validate(sql, schema)?;
    Ok(execute::execute(pool, &query, limits).await?)
}
