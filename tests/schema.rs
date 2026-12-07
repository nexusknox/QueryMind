//! End-to-end tests for schema display and refresh.

mod common;

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use querymind::config::QueryLimits;
use querymind::connections::allowed_dir::AllowedDir;
use querymind::connections::manager::ConnectionManager;
use querymind::{AppState, app_db, handlers};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tower::ServiceExt;

struct TestApp {
    router: Router,
    app_db: SqlitePool,
    connections: ConnectionManager,
    base: PathBuf,
}

impl TestApp {
    async fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "querymind-schema-http-{}-{name}",
            std::process::id()
        ));
        let _ = tokio::fs::remove_dir_all(&base).await;
        let app_db = app_db::connect(&base.join("data/app.db")).await.unwrap();
        let connections =
            ConnectionManager::new(AllowedDir::new(&base.join("databases")).await.unwrap());
        let state = AppState {
            app_db: app_db.clone(),
            connections: connections.clone(),
            ai: None,
            query_limits: QueryLimits::default(),
            admin: common::admin(),
        };
        let static_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        Self {
            router: handlers::router(state, &static_dir),
            app_db,
            connections,
            base,
        }
    }

    fn database(&self, name: &str) -> PathBuf {
        self.base.join("databases").join(name)
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Option<String>, String) {
        let response = self
            .router
            .clone()
            .oneshot(common::authorized(request))
            .await
            .unwrap();
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            location,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    async fn get(&self, uri: &str) -> (StatusCode, Option<String>, String) {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&self, uri: &str, form: &str) -> (StatusCode, Option<String>, String) {
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.send(request).await
    }

    async fn cleanup(self) {
        self.connections.disconnect().await;
        self.app_db.close().await;
        let _ = tokio::fs::remove_dir_all(self.base).await;
    }
}

/// Runs `statements` against a database file using a separate, writable
/// connection (standing in for another program that owns the database).
async fn run_sql(path: &Path, statements: &[&'static str]) {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    for &sql in statements {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
}

const SHOP: &[&str] = &[
    "CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE)",
    "CREATE TABLE orders (
        id INTEGER PRIMARY KEY,
        customer_id INTEGER NOT NULL REFERENCES customers (id) ON DELETE CASCADE,
        status TEXT DEFAULT 'new'
    )",
    "CREATE INDEX orders_by_customer ON orders (customer_id)",
    "INSERT INTO customers (email) VALUES ('secret-row@example.com')",
];

#[tokio::test]
async fn no_schema_section_when_disconnected() {
    let app = TestApp::new("disconnected").await;
    let (_, _, body) = app.get("/").await;
    assert!(!body.contains("Refresh schema"));
    app.cleanup().await;
}

#[tokio::test]
async fn shows_tables_columns_keys_indexes_and_relationships() {
    let app = TestApp::new("display").await;
    run_sql(&app.database("shop.db"), SHOP).await;
    app.post("/connection", "path=shop.db").await;

    let (status, _, body) = app.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"<h2 id="schema-heading">Schema</h2>"#));
    assert!(body.contains("2 tables"));
    assert!(body.contains("1 relationship"));
    for expected in [
        r#"<span class="table-name">customers</span>"#,
        r#"<span class="table-name">orders</span>"#,
        "customer_id",
        "INTEGER",
        "NOT NULL",
        r#"<span class="tag tag-key">PK</span>"#,
        "orders_by_customer",
        "unique constraint",
        // The foreign key, shown on the column and in the relationship list.
        "customers.id",
        "orders.customer_id",
        "on delete CASCADE",
        "&#39;new&#39;",
    ] {
        assert!(body.contains(expected), "missing {expected:?}");
    }
    // Schema inspection never reads table contents.
    assert!(!body.contains("secret-row@example.com"));

    app.cleanup().await;
}

#[tokio::test]
async fn refresh_detects_new_tables() {
    let app = TestApp::new("refresh").await;
    let path = app.database("shop.db");
    run_sql(&path, SHOP).await;
    app.post("/connection", "path=shop.db").await;

    let (status, location, _) = app.post("/schema/refresh", "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/?msg=schema_unchanged"));

    run_sql(
        &path,
        &["CREATE TABLE invoices (id INTEGER PRIMARY KEY, total REAL)"],
    )
    .await;
    let (_, _, body) = app.get("/").await;
    assert!(
        !body.contains("invoices"),
        "schema should be cached until refreshed"
    );

    let (_, location, _) = app.post("/schema/refresh", "").await;
    assert_eq!(location.as_deref(), Some("/?msg=schema_changed"));
    let (_, _, body) = app.get("/?msg=schema_changed").await;
    assert!(body.contains("Changes were found"));
    assert!(body.contains(r#"<span class="table-name">invoices</span>"#));
    assert!(body.contains("3 tables"));

    app.cleanup().await;
}

#[tokio::test]
async fn refresh_without_connection_redirects() {
    let app = TestApp::new("refresh-none").await;
    let (status, location, _) = app.post("/schema/refresh", "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/?msg=not_connected"));
    app.cleanup().await;
}

#[tokio::test]
async fn refresh_requires_post() {
    let app = TestApp::new("refresh-get").await;
    let (status, _, _) = app.get("/schema/refresh").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    app.cleanup().await;
}

#[tokio::test]
async fn hostile_names_are_escaped() {
    let app = TestApp::new("escape").await;
    run_sql(
        &app.database("odd.db"),
        &[r#"CREATE TABLE "<script>alert(1)</script>" ("<img src=x onerror=alert(2)>" TEXT)"#],
    )
    .await;
    app.post("/connection", "path=odd.db").await;

    let (_, _, body) = app.get("/").await;
    assert!(!body.contains("<script>alert(1)"));
    assert!(!body.contains("<img src=x"));
    // Askama escapes `<` and `>` as numeric entities.
    assert!(body.contains("&#60;script&#62;alert(1)"));
    // Anchors use positions, not names.
    assert!(body.contains(r#"id="table-0""#));

    app.cleanup().await;
}

#[tokio::test]
async fn empty_database_says_so() {
    let app = TestApp::new("empty").await;
    // A valid database file needs at least one write; create then drop.
    run_sql(
        &app.database("empty.db"),
        &["CREATE TABLE t (id INTEGER)", "DROP TABLE t"],
    )
    .await;
    app.post("/connection", "path=empty.db").await;
    let (_, _, body) = app.get("/").await;
    assert!(body.contains("This database has no tables yet."));
    app.cleanup().await;
}
