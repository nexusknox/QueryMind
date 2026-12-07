//! Tracking which external database is currently connected.

use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::RwLock;

use super::allowed_dir::AllowedDir;
use super::sqlite_file::open_read_only;
use super::{ConnectionError, RefreshError};
use crate::conversation::{Conversation, TurnReply};
use crate::schema::{self, DatabaseSchema, InspectError};

/// The connected database: its read-only pool, display details and the
/// schema discovered when it was connected (or last refreshed).
struct ActiveConnection {
    info: ConnectionInfo,
    pool: SqlitePool,
    /// Shared via `Arc` so pages and (later) the AI prompt builder can hold
    /// on to the schema without copying it or keeping the lock.
    schema: Arc<DatabaseSchema>,
    /// Questions asked about this database. Living inside the connection
    /// means connecting, switching or disconnecting always discards it.
    conversation: Conversation,
}

/// Everything needed to answer a question about the connected database,
/// read under one lock so all of it belongs to the same database.
pub struct AskContext {
    /// File name of the connected database, for the query history.
    pub database: String,
    pub pool: SqlitePool,
    pub schema: Arc<DatabaseSchema>,
    /// Identifies the conversation the context came from; pass it back to
    /// [`ConnectionManager::record_turn`].
    pub conversation_id: u64,
    /// Earlier turns for the prompt, or `None` for the first question.
    pub history: Option<String>,
}

/// Result of a successful schema refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    Unchanged,
    Changed,
}

/// What the UI shows about the current connection. Contains no absolute
/// paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    /// File name relative to the databases folder.
    pub name: String,
    /// When the connection was made, e.g. "2026-12-04 09:15:02 UTC".
    pub connected_at: String,
}

/// Owns the (at most one) active external database connection.
///
/// # Why `Arc<RwLock<...>>` here
///
/// Most state in this app is read-only after startup, so it needs no lock.
/// The current connection is the exception: one request (Connect) changes
/// it and every other request must see that change. That's genuinely
/// shared, mutable state, which is what `Arc` + a lock are for:
///
/// * `Arc` (atomically reference-counted pointer) lets every clone of
///   `ConnectionManager`, one per request via Axum's state, point at the
///   *same* slot rather than a copy.
/// * `RwLock` allows many simultaneous readers (pages showing the current
///   database) but only one writer (connect/disconnect) at a time.
///
/// Tokio's `RwLock` is used instead of `std::sync::RwLock` because it never
/// blocks an async worker thread while waiting; it yields instead. Locks
/// are only held briefly, and never while closing a pool.
#[derive(Clone)]
pub struct ConnectionManager {
    allowed: Arc<AllowedDir>,
    active: Arc<RwLock<Option<ActiveConnection>>>,
}

impl ConnectionManager {
    pub fn new(allowed: AllowedDir) -> Self {
        Self {
            allowed: Arc::new(allowed),
            active: Arc::new(RwLock::new(None)),
        }
    }

    /// Connects to `input` (relative to the databases folder) and reads its
    /// schema, replacing and closing any existing connection. On failure
    /// the existing connection is left untouched.
    pub async fn connect(&self, input: &str) -> Result<ConnectionInfo, ConnectionError> {
        let file = self.allowed.resolve(input).await?;
        let (pool, connected_at) = open_read_only(&file).await?;
        let schema = match schema::inspect(&pool).await {
            Ok(schema) => schema,
            Err(err) => {
                pool.close().await;
                return Err(match err {
                    InspectError::Sqlite(source) => ConnectionError::SchemaUnreadable {
                        name: file.name,
                        source,
                    },
                    InspectError::TooManyObjects | InspectError::TooManyColumns => {
                        ConnectionError::SchemaTooLarge { name: file.name }
                    }
                });
            }
        };
        let info = ConnectionInfo {
            name: file.name,
            connected_at,
        };

        let new = ActiveConnection {
            info: info.clone(),
            pool,
            schema: Arc::new(schema),
            conversation: Conversation::new(),
        };
        // `replace` swaps in the new connection and hands back the old one.
        // The write guard is a temporary, dropped at the end of this
        // statement, so the lock is released before we await `close()`.
        let previous = self.active.write().await.replace(new);
        if let Some(old) = previous {
            old.pool.close().await;
        }
        Ok(info)
    }

    /// Closes the current connection. Returns `false` if none was open.
    pub async fn disconnect(&self) -> bool {
        let previous = self.active.write().await.take();
        match previous {
            Some(old) => {
                old.pool.close().await;
                true
            }
            None => false,
        }
    }

    /// Details of the current connection, if any.
    pub async fn current(&self) -> Option<ConnectionInfo> {
        self.active.read().await.as_ref().map(|c| c.info.clone())
    }

    /// The current connection together with its schema, read under one
    /// lock so the two always belong to the same database.
    pub async fn current_with_schema(&self) -> Option<(ConnectionInfo, Arc<DatabaseSchema>)> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|c| (c.info.clone(), Arc::clone(&c.schema)))
    }

    /// The schema of the connected database, if any.
    pub async fn schema(&self) -> Option<Arc<DatabaseSchema>> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|c| Arc::clone(&c.schema))
    }

    /// Re-reads the schema of the connected database so that tables or
    /// columns added since connecting become visible.
    ///
    /// The lock is not held while inspecting (that can take a while on a
    /// large schema). Instead the old schema's `Arc` is remembered, and the
    /// new one is stored only if the connection still holds that same
    /// `Arc`, i.e. nobody switched databases in the meantime.
    pub async fn refresh_schema(&self) -> Result<RefreshOutcome, RefreshError> {
        let (name, pool, old) = {
            let guard = self.active.read().await;
            let active = guard.as_ref().ok_or(RefreshError::NotConnected)?;
            (
                active.info.name.clone(),
                active.pool.clone(),
                Arc::clone(&active.schema),
            )
        };

        let fresh = schema::inspect(&pool).await.map_err(|err| match err {
            InspectError::Sqlite(source) => RefreshError::Inspect { name, source },
            InspectError::TooManyObjects | InspectError::TooManyColumns => {
                RefreshError::TooLarge { name }
            }
        })?;
        let outcome = if fresh == *old {
            RefreshOutcome::Unchanged
        } else {
            RefreshOutcome::Changed
        };

        let mut guard = self.active.write().await;
        match guard.as_mut() {
            Some(active) if Arc::ptr_eq(&active.schema, &old) => {
                active.schema = Arc::new(fresh);
                Ok(outcome)
            }
            _ => Err(RefreshError::ConnectionChanged),
        }
    }

    /// The current read-only pool together with its schema, read under one
    /// lock so a query is always validated against the schema of the
    /// database it will run on.
    pub async fn pool_with_schema(&self) -> Option<(SqlitePool, Arc<DatabaseSchema>)> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|c| (c.pool.clone(), Arc::clone(&c.schema)))
    }

    /// Pool, schema and conversation history for answering a question.
    pub async fn ask_context(&self) -> Option<AskContext> {
        self.active.read().await.as_ref().map(|c| AskContext {
            database: c.info.name.clone(),
            pool: c.pool.clone(),
            schema: Arc::clone(&c.schema),
            conversation_id: c.conversation.id(),
            history: c.conversation.prompt_context(),
        })
    }

    /// Adds a turn to the conversation, but only if `conversation_id` is
    /// still the current conversation. If the user started a new
    /// conversation or switched databases while the model was answering,
    /// the turn is dropped rather than attached to the wrong one.
    /// Returns the turn number when it was recorded.
    pub async fn record_turn(
        &self,
        conversation_id: u64,
        question: String,
        reply: TurnReply,
    ) -> Option<usize> {
        let mut guard = self.active.write().await;
        let active = guard.as_mut()?;
        (active.conversation.id() == conversation_id)
            .then(|| active.conversation.push(question, reply))
    }

    /// Starts a new, empty conversation. Returns `false` if no database is
    /// connected.
    pub async fn new_conversation(&self) -> bool {
        match self.active.write().await.as_mut() {
            Some(active) => {
                active.conversation = Conversation::new();
                true
            }
            None => false,
        }
    }

    /// A copy of the current conversation, if connected.
    pub async fn conversation(&self) -> Option<Conversation> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|c| c.conversation.clone())
    }

    /// A handle to the current read-only pool, if connected. Cloning a
    /// pool is cheap; it shares the same underlying connections.
    pub async fn pool(&self) -> Option<SqlitePool> {
        self.active.read().await.as_ref().map(|c| c.pool.clone())
    }

    /// Database files that can be connected. Listing errors are logged and
    /// treated as an empty list so the page still renders.
    pub async fn available_databases(&self) -> Vec<String> {
        self.allowed.list_databases().await.unwrap_or_else(|err| {
            tracing::warn!(%err, "could not list the databases folder");
            Vec::new()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::path::{Path, PathBuf};

    async fn setup(name: &str) -> (ConnectionManager, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("querymind-manager-{}-{name}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&base).await;
        let dir = base.join("databases");
        let manager = ConnectionManager::new(AllowedDir::new(&dir).await.unwrap());
        (manager, dir)
    }

    async fn create_db(path: &Path, table: &str) {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        // Table names come from the test itself, not from user input.
        let sql = match table {
            "orders" => "CREATE TABLE orders (id INTEGER PRIMARY KEY)",
            _ => "CREATE TABLE customers (id INTEGER PRIMARY KEY)",
        };
        sqlx::query(sql).execute(&pool).await.unwrap();
        pool.close().await;
    }

    async fn has_table(manager: &ConnectionManager, table: &str) -> bool {
        let pool = manager.pool().await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        count == 1
    }

    async fn cleanup(dir: &Path) {
        if let Some(base) = dir.parent() {
            let _ = tokio::fs::remove_dir_all(base).await;
        }
    }

    #[tokio::test]
    async fn starts_disconnected() {
        let (manager, dir) = setup("empty").await;
        assert!(manager.current().await.is_none());
        assert!(manager.pool().await.is_none());
        assert!(!manager.disconnect().await);
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn connect_disconnect_and_reconnect() {
        let (manager, dir) = setup("cycle").await;
        create_db(&dir.join("shop.db"), "customers").await;

        let info = manager.connect("shop.db").await.unwrap();
        assert_eq!(info.name, "shop.db");
        assert_eq!(manager.current().await, Some(info));
        assert!(has_table(&manager, "customers").await);

        assert!(manager.disconnect().await);
        assert!(manager.current().await.is_none());
        assert!(manager.pool().await.is_none());

        manager.connect("shop.db").await.unwrap();
        assert!(has_table(&manager, "customers").await);

        manager.disconnect().await;
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn switching_closes_the_previous_pool() {
        let (manager, dir) = setup("switch").await;
        create_db(&dir.join("shop.db"), "customers").await;
        create_db(&dir.join("sales.sqlite"), "orders").await;

        manager.connect("shop.db").await.unwrap();
        let old_pool = manager.pool().await.unwrap();

        manager.connect("sales.sqlite").await.unwrap();
        assert_eq!(manager.current().await.unwrap().name, "sales.sqlite");
        assert!(has_table(&manager, "orders").await);
        assert!(!has_table(&manager, "customers").await);
        assert!(old_pool.is_closed(), "previous pool should be closed");

        manager.disconnect().await;
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn failed_connect_keeps_existing_connection() {
        let (manager, dir) = setup("keep").await;
        create_db(&dir.join("shop.db"), "customers").await;
        tokio::fs::write(dir.join("notes.db"), "not a database")
            .await
            .unwrap();

        manager.connect("shop.db").await.unwrap();
        assert!(manager.connect("notes.db").await.is_err());
        assert!(manager.connect("../escape.db").await.is_err());
        assert_eq!(manager.current().await.unwrap().name, "shop.db");

        manager.disconnect().await;
        cleanup(&dir).await;
    }

    async fn add_table(path: &Path) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        sqlx::query("CREATE TABLE invoices (id INTEGER PRIMARY KEY, total REAL)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn schema_is_read_on_connect_and_cleared_on_disconnect() {
        let (manager, dir) = setup("schema").await;
        create_db(&dir.join("shop.db"), "customers").await;
        assert!(manager.schema().await.is_none());

        manager.connect("shop.db").await.unwrap();
        let (info, schema) = manager.current_with_schema().await.unwrap();
        assert_eq!(info.name, "shop.db");
        assert_eq!(schema.tables.len(), 1);
        assert_eq!(schema.tables[0].name, "customers");

        manager.disconnect().await;
        assert!(manager.schema().await.is_none());
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn refresh_detects_schema_changes() {
        let (manager, dir) = setup("refresh").await;
        let path = dir.join("shop.db");
        create_db(&path, "customers").await;
        manager.connect("shop.db").await.unwrap();

        assert_eq!(
            manager.refresh_schema().await.unwrap(),
            RefreshOutcome::Unchanged
        );

        // Another program changes the database while we're connected.
        add_table(&path).await;
        // The cached schema doesn't change by itself...
        assert!(manager.schema().await.unwrap().table("invoices").is_none());
        // ...until it is refreshed.
        assert_eq!(
            manager.refresh_schema().await.unwrap(),
            RefreshOutcome::Changed
        );
        let schema = manager.schema().await.unwrap();
        let invoices = schema.table("invoices").unwrap();
        assert_eq!(invoices.columns.len(), 2);

        manager.disconnect().await;
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn refresh_without_connection_fails() {
        let (manager, dir) = setup("refresh-none").await;
        assert!(matches!(
            manager.refresh_schema().await,
            Err(RefreshError::NotConnected)
        ));
        cleanup(&dir).await;
    }

    fn reply() -> TurnReply {
        TurnReply::CannotAnswer {
            explanation: "nothing".into(),
        }
    }

    #[tokio::test]
    async fn conversation_follows_the_connection() {
        let (manager, dir) = setup("conversation").await;
        create_db(&dir.join("shop.db"), "customers").await;
        create_db(&dir.join("sales.sqlite"), "orders").await;
        assert!(manager.ask_context().await.is_none());
        assert!(!manager.new_conversation().await);

        manager.connect("shop.db").await.unwrap();
        let ctx = manager.ask_context().await.unwrap();
        assert!(ctx.history.is_none());
        assert_eq!(
            manager
                .record_turn(ctx.conversation_id, "first".into(), reply())
                .await,
            Some(1)
        );
        let ctx = manager.ask_context().await.unwrap();
        assert!(ctx.history.unwrap().contains("Question: first"));

        // Refreshing the schema keeps the conversation.
        manager.refresh_schema().await.unwrap();
        assert!(!manager.conversation().await.unwrap().is_empty());

        // Switching databases starts a fresh one.
        manager.connect("sales.sqlite").await.unwrap();
        assert!(manager.conversation().await.unwrap().is_empty());
        assert_ne!(
            manager.ask_context().await.unwrap().conversation_id,
            ctx.conversation_id
        );

        manager.disconnect().await;
        assert!(manager.conversation().await.is_none());
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn late_turns_are_not_added_to_a_new_conversation() {
        let (manager, dir) = setup("conversation-late").await;
        create_db(&dir.join("shop.db"), "customers").await;
        manager.connect("shop.db").await.unwrap();

        let old = manager.ask_context().await.unwrap().conversation_id;
        assert!(manager.new_conversation().await);
        assert_eq!(manager.record_turn(old, "late".into(), reply()).await, None);
        assert!(manager.conversation().await.unwrap().is_empty());

        manager.disconnect().await;
        assert_eq!(manager.record_turn(old, "late".into(), reply()).await, None);
        cleanup(&dir).await;
    }

    #[tokio::test]
    async fn lists_available_databases() {
        let (manager, dir) = setup("list").await;
        create_db(&dir.join("shop.db"), "customers").await;
        tokio::fs::write(dir.join("readme.txt"), "hi")
            .await
            .unwrap();
        assert_eq!(manager.available_databases().await, ["shop.db"]);
        cleanup(&dir).await;
    }
}
