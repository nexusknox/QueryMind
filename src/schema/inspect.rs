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

use super::{
    Column, DatabaseSchema, ForeignKey, Index, IndexOrigin, InspectError, MAX_SCHEMA_COLUMNS,
    MAX_SCHEMA_OBJECTS, TableKind, TableSchema,
};

/// Tables and views, skipping SQLite's own `sqlite_*` tables.
const LIST_TABLES: &str = r"
    SELECT name, type, COALESCE(sql, '')
    FROM sqlite_master
    WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\_%' ESCAPE '\'
    ORDER BY name COLLATE NOCASE
    LIMIT ?";

/// `notnull` is an SQL keyword, hence the quotes.
const LIST_COLUMNS: &str = r#"
    SELECT name, type, "notnull", dflt_value, pk
    FROM pragma_table_info(?)
    ORDER BY cid"#;

/// One row per column of each constraint; `id` groups the rows of a
/// multi-column key. `table`, `from` and `to` are keywords, hence quoted.
const LIST_FOREIGN_KEYS: &str = r#"
    SELECT id, "table", "from", "to", on_update, on_delete
    FROM pragma_foreign_key_list(?)
    ORDER BY id, seq"#;

const LIST_INDEXES: &str = r#"
    SELECT name, "unique", origin, partial
    FROM pragma_index_list(?)
    ORDER BY name COLLATE NOCASE"#;

/// `name` is NULL for expression parts of an index.
const LIST_INDEX_COLUMNS: &str = "
    SELECT name
    FROM pragma_index_info(?)
    ORDER BY seqno";

/// Reads the full schema of the database behind `pool`.
///
/// All queries run inside one read transaction, so the result is a
/// consistent snapshot even if another program alters the database while
/// it is being inspected.
///
/// Fails with [`InspectError::TooManyObjects`] or
/// [`InspectError::TooManyColumns`] when the catalog is larger than
/// QueryMind is willing to hold in memory; only one object past the limit
/// is ever read before giving up.
pub async fn inspect(pool: &SqlitePool) -> Result<DatabaseSchema, InspectError> {
    let mut tx = pool.begin().await?;

    // One extra row tells "exactly at the limit" apart from "over it".
    let entries: Vec<(String, String, String)> = sqlx::query_as(LIST_TABLES)
        .bind(MAX_SCHEMA_OBJECTS as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
    if entries.len() > MAX_SCHEMA_OBJECTS {
        return Err(InspectError::TooManyObjects);
    }

    let mut tables = Vec::with_capacity(entries.len());
    let mut total_columns = 0;
    for (name, kind, sql) in entries {
        let kind = table_kind(&kind, &sql);
        let table = inspect_table(&mut tx, name, kind).await;
        total_columns += table.columns.len();
        if total_columns > MAX_SCHEMA_COLUMNS {
            return Err(InspectError::TooManyColumns);
        }
        tables.push(table);
    }

    // Nothing was changed; rolling back just ends the read transaction.
    tx.rollback().await?;

    let mut schema = DatabaseSchema { tables };
    fill_implicit_references(&mut schema);
    Ok(schema)
}

/// Describes one table. A failure here (e.g. a virtual table whose module
/// this SQLite build lacks) marks just that table instead of failing the
/// whole inspection.
async fn inspect_table(conn: &mut SqliteConnection, name: String, kind: TableKind) -> TableSchema {
    match describe(conn, &name).await {
        Ok((columns, foreign_keys, indexes)) => TableSchema {
            name,
            kind,
            columns,
            foreign_keys,
            indexes,
            inspect_failed: false,
        },
        Err(err) => {
            tracing::warn!(table = %name, %err, "could not inspect table");
            TableSchema {
                name,
                kind,
                columns: Vec::new(),
                foreign_keys: Vec::new(),
                indexes: Vec::new(),
                inspect_failed: true,
            }
        }
    }
}

type Description = (Vec<Column>, Vec<ForeignKey>, Vec<Index>);

async fn describe(conn: &mut SqliteConnection, table: &str) -> Result<Description, sqlx::Error> {
    Ok((
        columns(conn, table).await?,
        foreign_keys(conn, table).await?,
        indexes(conn, table).await?,
    ))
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

async fn foreign_keys(
    conn: &mut SqliteConnection,
    table: &str,
) -> Result<Vec<ForeignKey>, sqlx::Error> {
    type Row = (i64, String, String, Option<String>, String, String);
    let rows: Vec<Row> = sqlx::query_as(LIST_FOREIGN_KEYS)
        .bind(table)
        .fetch_all(&mut *conn)
        .await?;

    // Rows arrive ordered by constraint id, so a new id starts a new key.
    let mut keys: Vec<(i64, ForeignKey)> = Vec::new();
    for (id, to_table, from, to, on_update, on_delete) in rows {
        match keys.last_mut() {
            Some((last_id, key)) if *last_id == id => {
                key.from_columns.push(from);
                key.to_columns.extend(to);
            }
            _ => keys.push((
                id,
                ForeignKey {
                    from_columns: vec![from],
                    to_table,
                    to_columns: to.into_iter().collect(),
                    on_update,
                    on_delete,
                },
            )),
        }
    }
    Ok(keys.into_iter().map(|(_, key)| key).collect())
}

async fn indexes(conn: &mut SqliteConnection, table: &str) -> Result<Vec<Index>, sqlx::Error> {
    let rows: Vec<(String, i64, String, i64)> = sqlx::query_as(LIST_INDEXES)
        .bind(table)
        .fetch_all(&mut *conn)
        .await?;

    let mut indexes = Vec::with_capacity(rows.len());
    for (name, unique, origin, partial) in rows {
        let columns: Vec<Option<String>> = sqlx::query_scalar(LIST_INDEX_COLUMNS)
            .bind(&name)
            .fetch_all(&mut *conn)
            .await?;
        indexes.push(Index {
            name,
            columns,
            unique: unique != 0,
            origin: match origin.as_str() {
                "u" => IndexOrigin::Unique,
                "pk" => IndexOrigin::PrimaryKey,
                _ => IndexOrigin::Created,
            },
            partial: partial != 0,
        });
    }
    Ok(indexes)
}

/// `REFERENCES customers` with no column list means "customers' primary
/// key". SQLite reports no target columns for those, so they are looked
/// up from the parent table once every table has been read.
fn fill_implicit_references(schema: &mut DatabaseSchema) {
    let mut fills = Vec::new();
    for (t, table) in schema.tables.iter().enumerate() {
        for (k, key) in table.foreign_keys.iter().enumerate() {
            if key.to_columns.is_empty()
                && let Some(parent) = schema.table(&key.to_table)
            {
                let columns: Vec<String> = parent
                    .primary_key()
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                fills.push((t, k, columns));
            }
        }
    }
    for (t, k, columns) in fills {
        schema.tables[t].foreign_keys[k].to_columns = columns;
    }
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
        assert_eq!(
            customers.columns[2].default_value.as_deref(),
            Some("'active'")
        );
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

    #[tokio::test]
    async fn reads_foreign_keys_and_relationships() {
        let pool = memory_db(&[
            "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT UNIQUE)",
            "CREATE TABLE products (sku TEXT, region TEXT, PRIMARY KEY (sku, region))",
            "CREATE TABLE orders (
                id INTEGER PRIMARY KEY,
                customer_id INTEGER REFERENCES customers ON DELETE CASCADE,
                sku TEXT,
                region TEXT,
                FOREIGN KEY (sku, region) REFERENCES products (sku, region)
            )",
            "CREATE TABLE notes (order_ref INTEGER REFERENCES missing_table (id))",
        ])
        .await;
        let schema = inspect(&pool).await.unwrap();
        let orders = schema.table("orders").unwrap();

        assert_eq!(orders.foreign_keys.len(), 2);
        let to_customers = orders
            .foreign_keys
            .iter()
            .find(|k| k.to_table == "customers")
            .unwrap();
        assert_eq!(to_customers.from_columns, ["customer_id"]);
        // No column list in the DDL: resolved to the parent's primary key.
        assert_eq!(to_customers.to_columns, ["id"]);
        assert_eq!(to_customers.on_delete, "CASCADE");

        let to_products = orders
            .foreign_keys
            .iter()
            .find(|k| k.to_table == "products")
            .unwrap();
        assert_eq!(to_products.from_columns, ["sku", "region"]);
        assert_eq!(to_products.to_columns, ["sku", "region"]);

        let relationships = schema.relationships();
        assert_eq!(relationships.len(), 3);
        let dangling = relationships
            .iter()
            .find(|r| r.from_table == "notes")
            .unwrap();
        assert!(!dangling.target_exists);
        assert!(
            relationships
                .iter()
                .filter(|r| r.from_table == "orders")
                .all(|r| r.target_exists)
        );

        let referencing: Vec<_> = schema
            .referenced_by("Customers")
            .iter()
            .map(|r| r.from_table)
            .collect();
        assert_eq!(referencing, ["orders"]);
    }

    #[tokio::test]
    async fn reads_indexes() {
        let pool = memory_db(&[
            "CREATE TABLE users (
                id INTEGER PRIMARY KEY,
                email TEXT UNIQUE,
                last_name TEXT,
                first_name TEXT,
                active INTEGER
            )",
            "CREATE INDEX users_by_name ON users (last_name, first_name)",
            "CREATE INDEX users_lower_email ON users (lower(email)) WHERE active = 1",
            "CREATE TABLE tags (name TEXT PRIMARY KEY)",
        ])
        .await;
        let schema = inspect(&pool).await.unwrap();
        let users = schema.table("users").unwrap();

        let by_name = users
            .indexes
            .iter()
            .find(|i| i.name == "users_by_name")
            .unwrap();
        assert_eq!(
            by_name.columns,
            [Some("last_name".to_owned()), Some("first_name".to_owned())]
        );
        assert!(!by_name.unique);
        assert_eq!(by_name.origin, IndexOrigin::Created);

        let expression = users
            .indexes
            .iter()
            .find(|i| i.name == "users_lower_email")
            .unwrap();
        assert_eq!(expression.columns, [None]);
        assert!(expression.partial);

        let unique = users
            .indexes
            .iter()
            .find(|i| i.origin == IndexOrigin::Unique)
            .unwrap();
        assert!(unique.unique);
        assert_eq!(unique.columns, [Some("email".to_owned())]);

        // A TEXT primary key gets an automatic index; INTEGER PRIMARY KEY
        // (an alias for the rowid) does not.
        let tags = schema.table("tags").unwrap();
        assert_eq!(tags.indexes[0].origin, IndexOrigin::PrimaryKey);
        assert_eq!(users.indexes.len(), 3);
    }

    #[test]
    fn recognises_virtual_tables() {
        assert_eq!(
            table_kind("table", "  create virtual table docs USING fts5(body)"),
            TableKind::Virtual
        );
        assert_eq!(table_kind("table", "CREATE TABLE t (id)"), TableKind::Table);
        assert_eq!(
            table_kind("view", "CREATE VIEW v AS SELECT 1"),
            TableKind::View
        );
        assert_eq!(table_kind("table", ""), TableKind::Table);
    }
}
