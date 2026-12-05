//! Reading the schema from SQLite's catalog.
//!
//! # Why table-valued pragma functions
//!
//! The classic `PRAGMA table_info(customers)` takes the table name as part
//! of the SQL text, so inspecting a table called `x); DROP TABLE y; --`
//! would mean pasting untrusted text into a statement. SQLite also exposes
//! each pragma as a function, `pragma_table_info(?)`, whose argument is an
//! ordinary bound parameter. Names are therefore never spliced into SQL,
//! and every statement here is a fixed `&'static str`.

use sqlx::{SqliteConnection, SqlitePool};

use super::{Column, DatabaseSchema, TableKind, TableSchema};

/// Tables and views, skipping SQLite's own `sqlite_*` tables.
const LIST_TABLES: &str = r"
    SELECT name, type, COALESCE(sql, '')
    FROM sqlite_master
    WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\_%' ESCAPE '\'
    ORDER BY name COLLATE NOCASE";

/// `notnull` is an SQL keyword, hence the quotes.
const LIST_COLUMNS: &str = r#"
    SELECT name, type, "notnull", dflt_value, pk
    FROM pragma_table_info(?)
    ORDER BY cid"#;

/// Reads the full schema of the database behind `pool`.
///
/// All queries run inside one read transaction, so the result is a
/// consistent snapshot even if another program alters the database while
/// it is being inspected.
pub async fn inspect(pool: &SqlitePool) -> Result<DatabaseSchema, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let entries: Vec<(String, String, String)> =
        sqlx::query_as(LIST_TABLES).fetch_all(&mut *tx).await?;

    let mut tables = Vec::with_capacity(entries.len());
    for (name, kind, sql) in entries {
        let kind = table_kind(&kind, &sql);
        tables.push(inspect_table(&mut tx, name, kind).await);
    }

    // Nothing was changed; rolling back just ends the read transaction.
    tx.rollback().await?;
    Ok(DatabaseSchema { tables })
}

/// Describes one table. A failure here (e.g. a virtual table whose module
/// this SQLite build lacks) marks just that table instead of failing the
/// whole inspection.
async fn inspect_table(conn: &mut SqliteConnection, name: String, kind: TableKind) -> TableSchema {
    match columns(conn, &name).await {
        Ok(columns) => TableSchema {
            name,
            kind,
            columns,
            inspect_failed: false,
        },
        Err(err) => {
            tracing::warn!(table = %name, %err, "could not inspect table");
            TableSchema {
                name,
                kind,
                columns: Vec::new(),
                inspect_failed: true,
            }
        }
    }
}

async fn columns(conn: &mut SqliteConnection, table: &str) -> Result<Vec<Column>, sqlx::Error> {
    let rows: Vec<(String, String, i64, Option<String>, i64)> = sqlx::query_as(LIST_COLUMNS)
        .bind(table)
        .fetch_all(&mut *conn)
        .await?;

    Ok(rows
        .into_iter()
        .map(|(name, data_type, not_null, default_value, pk)| Column {
            name,
            data_type,
            not_null: not_null != 0,
            default_value,
            primary_key: u32::try_from(pk).ok().filter(|&p| p > 0),
        })
        .collect())
}

fn table_kind(kind: &str, sql: &str) -> TableKind {
    if kind == "view" {
        TableKind::View
    } else if sql
        .trim_start()
        .get(..20)
        .is_some_and(|start| start.eq_ignore_ascii_case("CREATE VIRTUAL TABLE"))
    {
        TableKind::Virtual
    } else {
        TableKind::Table
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    /// An in-memory database built from `statements`. One connection only,
    /// because each in-memory connection would otherwise be its own
    /// separate, empty database.
    pub(crate) async fn memory_db(statements: &[&'static str]) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .await
            .unwrap();
        for &sql in statements {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        pool
    }

    #[tokio::test]
    async fn empty_database_has_no_tables() {
        let pool = memory_db(&[]).await;
        assert_eq!(inspect(&pool).await.unwrap(), DatabaseSchema::default());
    }

    #[tokio::test]
    async fn reads_tables_columns_and_types() {
        let pool = memory_db(&[
            "CREATE TABLE customers (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                status VARCHAR(10) DEFAULT 'active',
                notes
            )",
            "CREATE TABLE Accounts (id INTEGER PRIMARY KEY)",
        ])
        .await;
        let schema = inspect(&pool).await.unwrap();

        // Sorted case-insensitively.
        let names: Vec<_> = schema.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Accounts", "customers"]);

        let customers = schema.table("CUSTOMERS").unwrap();
        assert_eq!(customers.kind, TableKind::Table);
        assert!(!customers.inspect_failed);
        let columns: Vec<_> = customers
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.not_null))
            .collect();
        assert_eq!(
            columns,
            [
                ("id", "INTEGER", false),
                ("name", "TEXT", true),
                ("status", "VARCHAR(10)", false),
                ("notes", "", false),
            ]
        );
        assert_eq!(customers.columns[2].default_value.as_deref(), Some("'active'"));
        assert_eq!(customers.primary_key(), ["id"]);
    }

    #[tokio::test]
    async fn composite_primary_key_keeps_key_order() {
        let pool = memory_db(&["CREATE TABLE order_items (
                product_id INTEGER,
                order_id INTEGER,
                quantity INTEGER,
                PRIMARY KEY (order_id, product_id)
            )"])
        .await;
        let schema = inspect(&pool).await.unwrap();
        let items = schema.table("order_items").unwrap();
        assert_eq!(items.primary_key(), ["order_id", "product_id"]);
        assert_eq!(items.columns[2].primary_key, None);
    }

    #[tokio::test]
    async fn detects_views_and_skips_internal_tables() {
        let pool = memory_db(&[
            "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT)",
            "INSERT INTO t (v) VALUES ('x')",
            "CREATE VIEW recent AS SELECT id, v FROM t",
        ])
        .await;
        let schema = inspect(&pool).await.unwrap();

        // AUTOINCREMENT creates sqlite_sequence, which is SQLite's own.
        assert!(schema.table("sqlite_sequence").is_none());
        let view = schema.table("recent").unwrap();
        assert_eq!(view.kind, TableKind::View);
        let names: Vec<_> = view.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "v"]);
        assert_eq!(schema.count(TableKind::Table), 1);
        assert_eq!(schema.count(TableKind::View), 1);
    }

    #[tokio::test]
    async fn hostile_names_are_handled_as_data() {
        let pool = memory_db(&[
            r#"CREATE TABLE "x'); DROP TABLE safe; --" ("<b>col</b>" TEXT)"#,
            "CREATE TABLE safe (id INTEGER)",
        ])
        .await;
        let schema = inspect(&pool).await.unwrap();
        let odd = schema.table("x'); DROP TABLE safe; --").unwrap();
        assert_eq!(odd.columns[0].name, "<b>col</b>");
        assert!(schema.table("safe").is_some());
    }

    #[test]
    fn recognises_virtual_tables() {
        assert_eq!(
            table_kind("table", "  create virtual table docs USING fts5(body)"),
            TableKind::Virtual
        );
        assert_eq!(table_kind("table", "CREATE TABLE t (id)"), TableKind::Table);
        assert_eq!(table_kind("view", "CREATE VIEW v AS SELECT 1"), TableKind::View);
        assert_eq!(table_kind("table", ""), TableKind::Table);
    }
}
