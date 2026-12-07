//! End-to-end tests for connecting, switching and disconnecting databases.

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
    /// Parent of both the app database and the databases folder.
    base: PathBuf,
}

impl TestApp {
    async fn new(name: &str) -> Self {
        let base =
            std::env::temp_dir().join(format!("querymind-conn-http-{}-{name}", std::process::id()));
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

    fn databases(&self) -> PathBuf {
        self.base.join("databases")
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

    async fn connect(&self, path: &str) -> (StatusCode, Option<String>, String) {
        let encoded: String = path
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect();
        self.post("/connection", &format!("path={encoded}")).await
    }

    async fn cleanup(self) {
        self.connections.disconnect().await;
        self.app_db.close().await;
        let _ = tokio::fs::remove_dir_all(self.base).await;
    }
}

async fn create_db(path: &Path) {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO customers (name) VALUES ('Amina')")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn homepage_lists_available_databases() {
    let app = TestApp::new("list").await;
    create_db(&app.databases().join("shop.db")).await;

    let (status, _, body) = app.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Not connected"));
    assert!(body.contains("shop.db"));
    assert!(body.contains(r#"<input type="hidden" name="path" value="shop.db">"#));
    app.cleanup().await;
}

#[tokio::test]
async fn connect_disconnect_and_reconnect() {
    let app = TestApp::new("cycle").await;
    create_db(&app.databases().join("shop.db")).await;

    let (status, location, _) = app.connect("shop.db").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/?msg=connected"));

    let (_, _, body) = app.get("/?msg=connected").await;
    assert!(body.contains("Database connected."));
    assert!(body.contains(r#"<strong class="db-name">shop.db</strong>"#));
    assert!(body.contains("Disconnect"));

    let (status, location, _) = app.post("/connection/disconnect", "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/?msg=disconnected"));
    let (_, _, body) = app.get("/").await;
    assert!(body.contains("Not connected"));

    let (status, _, _) = app.connect("shop.db").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(app.connections.current().await.unwrap().name, "shop.db");
    app.cleanup().await;
}

#[tokio::test]
async fn switching_between_databases() {
    let app = TestApp::new("switch").await;
    create_db(&app.databases().join("shop.db")).await;
    create_db(&app.databases().join("archive.sqlite")).await;

    app.connect("shop.db").await;
    app.connect("archive.sqlite").await;
    assert_eq!(
        app.connections.current().await.unwrap().name,
        "archive.sqlite"
    );

    let (_, _, body) = app.get("/").await;
    assert!(body.contains("Switch"));
    assert!(
        body.contains(r#"value="shop.db""#),
        "other db still offered"
    );
    app.cleanup().await;
}

#[tokio::test]
async fn errors_are_shown_without_absolute_paths() {
    let app = TestApp::new("errors").await;
    tokio::fs::write(app.databases().join("notes.db"), "hello")
        .await
        .unwrap();
    tokio::fs::create_dir_all(app.databases().join("folder.db"))
        .await
        .unwrap();
    let outside = app.base.join("outside.db");
    create_db(&outside).await;
    let base = app.base.to_string_lossy().into_owned();

    let cases = [
        ("", StatusCode::UNPROCESSABLE_ENTITY, "Enter the name"),
        ("missing.db", StatusCode::NOT_FOUND, "No database named"),
        ("folder.db", StatusCode::UNPROCESSABLE_ENTITY, "is a folder"),
        (
            "notes.db",
            StatusCode::UNPROCESSABLE_ENTITY,
            "is not a SQLite database",
        ),
        (
            "../outside.db",
            StatusCode::FORBIDDEN,
            "Only databases inside",
        ),
        (
            &outside.to_string_lossy(),
            StatusCode::FORBIDDEN,
            "Only databases inside",
        ),
    ];
    for (input, expected_status, expected_text) in cases {
        let (status, _, body) = app.connect(input).await;
        assert_eq!(status, expected_status, "input {input:?}");
        assert!(body.contains(expected_text), "input {input:?}");
        assert!(body.contains(r#"role="alert""#), "input {input:?}");
        let message_area = body.split(r#"role="alert">"#).nth(1).unwrap_or_default();
        let message = message_area.split("</p>").next().unwrap_or_default();
        assert!(!message.contains(&base), "absolute path leaked: {message}");
    }
    assert!(app.connections.current().await.is_none());
    app.cleanup().await;
}

#[tokio::test]
async fn submitted_path_is_html_escaped() {
    let app = TestApp::new("escape").await;
    let (_, _, body) = app.connect("<script>x</script>.db").await;
    assert!(!body.contains("<script>x</script>"));
    app.cleanup().await;
}

#[tokio::test]
async fn external_database_is_never_modified() {
    let app = TestApp::new("unchanged").await;
    let path = app.databases().join("shop.db");
    create_db(&path).await;
    let before = tokio::fs::read(&path).await.unwrap();

    app.connect("shop.db").await;
    let pool = app.connections.pool().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM customers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert!(
        sqlx::query("INSERT INTO customers (name) VALUES ('x')")
            .execute(&pool)
            .await
            .is_err(),
        "write through the external pool must fail"
    );
    app.post("/connection/disconnect", "").await;

    assert_eq!(tokio::fs::read(&path).await.unwrap(), before);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!app.databases().join(format!("shop.db{suffix}")).exists());
    }
    app.cleanup().await;
}

#[tokio::test]
async fn app_database_is_separate_from_external_database() {
    let app = TestApp::new("separate").await;
    create_db(&app.databases().join("shop.db")).await;
    app.connect("shop.db").await;

    // The application database still has only its own tables.
    let customers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'customers'",
    )
    .fetch_one(&app.app_db)
    .await
    .unwrap();
    assert_eq!(customers, 0);

    // And it is still writable, unlike the external connection.
    sqlx::query("CREATE TEMP TABLE scratch (id INTEGER)")
        .execute(&app.app_db)
        .await
        .unwrap();
    app.cleanup().await;
}

#[tokio::test]
async fn disconnect_when_not_connected_is_harmless() {
    let app = TestApp::new("noop").await;
    let (status, location, _) = app.post("/connection/disconnect", "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/?msg=not_connected"));
    app.cleanup().await;
}

#[tokio::test]
async fn connection_routes_require_post() {
    let app = TestApp::new("methods").await;
    for uri in ["/connection", "/connection/disconnect"] {
        let (status, _, _) = app.get(uri).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "GET {uri}");
    }
    app.cleanup().await;
}

/// Creates a database at `path` by running `script` (test-generated SQL).
async fn create_db_with(path: &Path, script: String) {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn databases_with_too_many_tables_are_refused() {
    let app = TestApp::new("too-many-tables").await;
    let script: String = (0..=querymind::schema::MAX_SCHEMA_OBJECTS)
        .map(|i| format!("CREATE TABLE t{i} (id INTEGER);"))
        .collect();
    create_db_with(&app.databases().join("huge.db"), script).await;

    let (status, _, body) = app.connect("huge.db").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("is too large for QueryMind"), "{body}");
    assert!(app.connections.current().await.is_none());
    app.cleanup().await;
}

#[tokio::test]
async fn databases_with_too_many_columns_are_refused() {
    let app = TestApp::new("too-many-columns").await;
    // 11 tables of 2,000 columns (SQLite's default maximum) is 22,000.
    let columns: Vec<String> = (0..2000).map(|c| format!("c{c} INTEGER")).collect();
    let columns = columns.join(", ");
    let script: String = (0..11)
        .map(|t| format!("CREATE TABLE wide{t} ({columns});"))
        .collect();
    create_db_with(&app.databases().join("wide.db"), script).await;

    let (status, _, body) = app.connect("wide.db").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("columns in total"), "{body}");
    app.cleanup().await;
}

#[tokio::test]
async fn a_database_at_the_table_limit_still_connects() {
    let app = TestApp::new("table-limit").await;
    let script: String = (0..querymind::schema::MAX_SCHEMA_OBJECTS)
        .map(|i| format!("CREATE TABLE t{i} (id INTEGER);"))
        .collect();
    create_db_with(&app.databases().join("big.db"), script).await;
    let (status, _, _) = app.connect("big.db").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    app.cleanup().await;
}
