//! End-to-end tests for asking questions.
//!
//! A tiny local HTTP server stands in for the AI provider, so these tests
//! never touch the network or need a real API key. It records each request
//! it receives and answers with whatever reply the test configures.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use querymind::ai::AiClient;
use querymind::config::QueryLimits;
use querymind::config::{AiSettings, ApiKey};
use querymind::connections::allowed_dir::AllowedDir;
use querymind::connections::manager::ConnectionManager;
use querymind::{AppState, app_db, handlers};
use reqwest::Url;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::net::TcpListener;
use tower::ServiceExt;

const API_KEY: &str = "sk-test-key-1234";

/// What the fake provider answers with.
#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    delay: Duration,
}

/// A request the fake provider received.
struct Received {
    authorization: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct MockProvider {
    reply: Arc<Mutex<Reply>>,
    received: Arc<Mutex<Vec<Received>>>,
}

impl MockProvider {
    /// Starts the fake provider on a free local port.
    async fn start() -> (Self, Url) {
        let mock = Self {
            reply: Arc::new(Mutex::new(Reply {
                status: 200,
                body: String::new(),
                delay: Duration::ZERO,
            })),
            received: Arc::new(Mutex::new(Vec::new())),
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(mock.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = Url::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap();
        (mock, url)
    }

    fn set(&self, status: u16, body: impl Into<String>) {
        *self.reply.lock().unwrap() = Reply {
            status,
            body: body.into(),
            delay: Duration::ZERO,
        };
    }

    /// Replies as the model would, with `content` as the message text.
    fn model_says(&self, content: Value) {
        let content = match content {
            Value::String(text) => text,
            other => other.to_string(),
        };
        self.set(
            200,
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": "stop"
                }]
            })
            .to_string(),
        );
    }

    fn delay(&self, delay: Duration) {
        self.reply.lock().unwrap().delay = delay;
    }

    fn request_count(&self) -> usize {
        self.received.lock().unwrap().len()
    }
}

async fn chat(State(mock): State<MockProvider>, headers: HeaderMap, body: String) -> Response {
    mock.received.lock().unwrap().push(Received {
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
    });
    let reply = mock.reply.lock().unwrap().clone();
    tokio::time::sleep(reply.delay).await;
    (
        StatusCode::from_u16(reply.status).unwrap(),
        [(header::CONTENT_TYPE, "application/json")],
        reply.body,
    )
        .into_response()
}

struct TestApp {
    router: Router,
    app_db: SqlitePool,
    connections: ConnectionManager,
    base: PathBuf,
}

impl TestApp {
    /// An app with the AI client pointed at `ai_url` (or no AI at all),
    /// and a `shop.db` database available to connect.
    async fn new(name: &str, ai_url: Option<Url>, timeout: Duration) -> Self {
        Self::with_limits(name, ai_url, timeout, QueryLimits::default()).await
    }

    async fn with_limits(
        name: &str,
        ai_url: Option<Url>,
        timeout: Duration,
        query_limits: QueryLimits,
    ) -> Self {
        let base =
            std::env::temp_dir().join(format!("querymind-ask-{}-{name}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&base).await;
        let app_db = app_db::connect(&base.join("data/app.db")).await.unwrap();
        let connections =
            ConnectionManager::new(AllowedDir::new(&base.join("databases")).await.unwrap());
        create_shop(&base.join("databases/shop.db")).await;

        let ai = ai_url.map(|base_url| {
            let settings = AiSettings {
                api_key: Some(ApiKey::new(API_KEY)),
                base_url,
                model: "test-model".into(),
                timeout,
            };
            Arc::new(AiClient::from_settings(&settings).unwrap().unwrap())
        });
        let state = AppState {
            app_db: app_db.clone(),
            connections: connections.clone(),
            ai,
            query_limits,
        };
        let static_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        Self {
            router: handlers::router(state, &static_dir),
            app_db,
            connections,
            base,
        }
    }

    async fn with_mock(name: &str) -> (Self, MockProvider) {
        let (mock, url) = MockProvider::start().await;
        let app = Self::new(name, Some(url), Duration::from_secs(10)).await;
        (app, mock)
    }

    /// Like `with_mock`, with custom query limits.
    async fn with_mock_limits(name: &str, limits: QueryLimits) -> (Self, MockProvider) {
        let (mock, url) = MockProvider::start().await;
        let app = Self::with_limits(name, Some(url), Duration::from_secs(10), limits).await;
        (app, mock)
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, String) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn get(&self, uri: &str) -> (StatusCode, String) {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&self, uri: &str, form: &str) -> (StatusCode, String) {
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.send(request).await
    }

    async fn connect_shop(&self) {
        let (status, _) = self.post("/connection", "path=shop.db").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
    }

    async fn ask(&self, question: &str) -> (StatusCode, String) {
        let form = format!("question={}", urlencode(question));
        self.post("/ask", &form).await
    }

    async fn customer_count(&self) -> i64 {
        let pool = writable(&self.base.join("databases/shop.db")).await;
        let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM customers")
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        count
    }

    async fn cleanup(self) {
        self.connections.disconnect().await;
        self.app_db.close().await;
        let _ = tokio::fs::remove_dir_all(self.base).await;
    }
}

fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_owned(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn writable(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

async fn create_shop(path: &Path) {
    let pool = writable(path).await;
    for sql in [
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        "CREATE TABLE orders (
            id INTEGER PRIMARY KEY,
            customer_id INTEGER NOT NULL REFERENCES customers (id),
            total REAL NOT NULL
        )",
        "INSERT INTO customers (name) VALUES ('Ada'), ('Grace')",
        "INSERT INTO orders (customer_id, total) VALUES (1, 10.5), (2, 99.0)",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
}

#[tokio::test]
async fn proposed_sql_is_validated_and_run() {
    let (app, mock) = TestApp::with_mock("sql").await;
    app.connect_shop().await;
    mock.model_says(json!({
        "status": "sql",
        "sql": "SELECT c.name, SUM(o.total) AS spent FROM customers c JOIN orders o ON o.customer_id = c.id GROUP BY c.id ORDER BY spent DESC LIMIT 5",
        "explanation": "Adds up each customer's orders and lists the top five.",
        "clarification": null
    }));

    let (status, body) = app
        .ask("Show me the five customers who have spent the most money.")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Generated SQL"), "{body}");
    assert!(body.contains("SELECT c.name, SUM(o.total) AS spent FROM customers c"));
    assert!(
        body.contains("Adds up each customer&#39;s orders")
            || body.contains("Adds up each customer&#x27;s orders"),
        "{body}"
    );
    // The query ran and its rows are shown, biggest spender first.
    assert!(body.contains("<h3>Results</h3>"), "{body}");
    assert!(body.contains("2 rows"), "{body}");
    assert!(
        body.contains(r#"<th scope="col">spent<span class="col-kind">"#),
        "{body}"
    );
    let grace = body
        .find(r#"<td class="text">Grace</td>"#)
        .expect("Grace row");
    let ada = body.find(r#"<td class="text">Ada</td>"#).expect("Ada row");
    assert!(grace < ada, "rows out of order");
    assert!(
        body.contains(r#"<td class="integer">99</td>"#)
            || body.contains(r#"<td class="real">99.0</td>"#),
        "{body}"
    );
    // The question stays in the box for editing.
    assert!(body.contains(">Show me the five customers who have spent the most money.</textarea>"));

    {
        let received = mock.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        let request = &received[0];
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {API_KEY}").as_str())
        );
        assert_eq!(request.body["model"], "test-model");
        assert_eq!(request.body["response_format"]["type"], "json_object");
        let system = request.body["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("Never invent tables or columns"),
            "{system}"
        );
        let user = request.body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("TABLE \"customers\""), "{user}");
        assert!(
            user.contains("FOREIGN KEY (\"customer_id\") REFERENCES \"customers\" (\"id\")"),
            "{user}"
        );
        assert!(
            user.contains("<question>\nShow me the five customers"),
            "{user}"
        );
        // Only structure goes to the model: no row data, no file paths.
        assert!(!user.contains("Ada") && !user.contains("Grace"), "{user}");
        assert!(
            !user.contains("shop.db") && !user.contains("databases"),
            "{user}"
        );
    }

    app.cleanup().await;
}

#[tokio::test]
async fn destructive_sql_from_the_model_is_never_executed() {
    let (app, mock) = TestApp::with_mock("destructive").await;
    app.connect_shop().await;
    mock.model_says(json!({
        "status": "sql",
        "sql": "DELETE FROM customers",
        "explanation": "Deletes everything."
    }));

    let (status, body) = app.ask("Remove all customers").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("DELETE FROM customers"));
    assert!(body.contains("Query rejected"), "{body}");
    assert!(body.contains("a DELETE statement"), "{body}");
    assert!(!body.contains("<h3>Results</h3>"), "{body}");
    assert_eq!(app.customer_count().await, 2);

    app.cleanup().await;
}

/// Asks with the model replying `sql` and returns status and page.
async fn ask_with_sql(app: &TestApp, mock: &MockProvider, sql: &str) -> (StatusCode, String) {
    mock.model_says(json!({ "status": "sql", "sql": sql, "explanation": "Test query." }));
    app.ask("test question").await
}

#[tokio::test]
async fn write_and_admin_queries_are_rejected_and_change_nothing() {
    let (app, mock) = TestApp::with_mock("writes").await;
    app.connect_shop().await;

    for sql in [
        "INSERT INTO customers (name) VALUES ('Mallory')",
        "UPDATE customers SET name = 'x'",
        "DROP TABLE customers",
        "ALTER TABLE customers RENAME TO c2",
        "CREATE TABLE x (y)",
        "REPLACE INTO customers (id, name) VALUES (1, 'x')",
        "ATTACH DATABASE 'other.db' AS other",
        "DETACH DATABASE main",
        "PRAGMA query_only = OFF",
        "VACUUM",
        "WITH gone AS (SELECT 1) DELETE FROM customers",
        "SELECT * FROM pragma_table_info('customers')",
        "SELECT load_extension('evil')",
    ] {
        let (status, body) = ask_with_sql(&app, &mock, sql).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{sql}");
        assert!(body.contains("Query rejected"), "{sql}: {body}");
    }
    assert_eq!(app.customer_count().await, 2);

    app.cleanup().await;
}

#[tokio::test]
async fn multiple_statements_are_rejected() {
    let (app, mock) = TestApp::with_mock("multi").await;
    app.connect_shop().await;

    for sql in [
        "SELECT * FROM customers; DELETE FROM customers",
        "SELECT 1; SELECT 2",
        "SELECT name FROM customers;DROP TABLE customers;--",
    ] {
        let (status, body) = ask_with_sql(&app, &mock, sql).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{sql}");
        assert!(body.contains("Only one SQL statement"), "{sql}: {body}");
    }
    assert_eq!(app.customer_count().await, 2);

    app.cleanup().await;
}

#[tokio::test]
async fn unknown_tables_and_sqlite_errors_are_explained() {
    let (app, mock) = TestApp::with_mock("unknown").await;
    app.connect_shop().await;

    let (status, body) = ask_with_sql(&app, &mock, "SELECT * FROM invoices").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("does not exist: invoices"), "{body}");

    // A made-up column passes the parser but SQLite reports it.
    let (status, body) = ask_with_sql(&app, &mock, "SELECT email FROM customers").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("The query could not be completed"), "{body}");
    assert!(body.contains("no such column: email"), "{body}");
    // No file paths in error output.
    assert!(!body.contains(&app.base.display().to_string()), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn row_limit_is_applied_and_explained() {
    let limits = QueryLimits {
        max_rows: 1,
        ..QueryLimits::default()
    };
    let (app, mock) = TestApp::with_mock_limits("row-limit", limits).await;
    app.connect_shop().await;

    let (status, body) = ask_with_sql(&app, &mock, "SELECT name FROM customers ORDER BY id").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Showing the first 1 rows"), "{body}");
    assert!(body.contains(">Ada</td>"), "{body}");
    assert!(!body.contains(">Grace</td>"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn slow_queries_are_stopped() {
    let limits = QueryLimits {
        timeout: Duration::from_secs(1),
        ..QueryLimits::default()
    };
    let (app, mock) = TestApp::with_mock_limits("query-timeout", limits).await;
    app.connect_shop().await;

    let started = std::time::Instant::now();
    let (status, body) = ask_with_sql(
        &app,
        &mock,
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT COUNT(*) FROM n",
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert!(body.contains("ran longer than 1 seconds"), "{body}");
    assert!(started.elapsed() < Duration::from_secs(5));

    // The connection is still usable afterwards.
    let (status, body) = ask_with_sql(&app, &mock, "SELECT COUNT(*) AS n FROM customers").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(r#"<td class="integer">2</td>"#), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn empty_results_show_columns() {
    let (app, mock) = TestApp::with_mock("empty-result").await;
    app.connect_shop().await;

    let (status, body) =
        ask_with_sql(&app, &mock, "SELECT id, name FROM customers WHERE id > 100").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("0 rows"), "{body}");
    assert!(body.contains("returned no rows"), "{body}");
    assert!(body.contains(r#"<th scope="col">name</th>"#), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn model_output_is_html_escaped() {
    let (app, mock) = TestApp::with_mock("escape").await;
    app.connect_shop().await;
    mock.model_says(json!({
        "status": "sql",
        "sql": "SELECT '<script>alert(1)</script>' AS x",
        "explanation": "<img src=x onerror=alert(2)>"
    }));

    let (_, body) = app.ask("anything").await;
    assert!(!body.contains("<script>alert(1)"), "{body}");
    assert!(!body.contains("<img src=x"), "{body}");
    assert!(body.contains("&#60;script&#62;alert(1)"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn clarification_and_missing_information_are_shown() {
    let (app, mock) = TestApp::with_mock("clarify").await;
    app.connect_shop().await;

    mock.model_says(json!({
        "status": "clarification",
        "sql": null,
        "explanation": "Sales could mean order count or order total.",
        "clarification": "Do you mean the number of orders or the total amount?"
    }));
    let (status, body) = app.ask("Who are the best customers?").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("The question needs clarifying"));
    assert!(body.contains("Do you mean the number of orders or the total amount?"));
    assert!(!body.contains("Generated SQL"));

    mock.model_says(json!({
        "status": "cannot_answer",
        "sql": null,
        "explanation": "There is no table with employee data.",
        "clarification": null
    }));
    let (status, body) = app.ask("How many employees are there?").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("This database can"));
    assert!(body.contains("There is no table with employee data."));
    assert!(!body.contains("Generated SQL"));

    app.cleanup().await;
}

#[tokio::test]
async fn malformed_model_replies_are_reported() {
    let (app, mock) = TestApp::with_mock("malformed").await;
    app.connect_shop().await;

    for content in [
        json!("Sure! SELECT * FROM customers"),
        json!({ "status": "sql", "sql": "" }),
        json!({ "status": "run_this", "sql": "SELECT 1" }),
    ] {
        mock.model_says(content.clone());
        let (status, body) = app.ask("List customers").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{content}");
        assert!(
            body.contains("not in the expected format"),
            "{content}: {body}"
        );
        assert!(!body.contains("Generated SQL"));
    }

    // A response that isn't a chat completion at all.
    mock.set(200, "<html>proxy login page</html>");
    let (status, body) = app.ask("List customers").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("could not use"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn provider_errors_are_explained_without_leaking_details() {
    let (app, mock) = TestApp::with_mock("errors").await;
    app.connect_shop().await;

    let cases = [
        (
            401,
            "Incorrect API key provided: sk-tes****1234",
            "rejected the API key",
        ),
        (
            429,
            "You exceeded your current quota",
            "rate limit or quota",
        ),
        (
            404,
            "The model `test-model` does not exist",
            "QUERYMIND_AI_MODEL",
        ),
        (503, "The engine is currently overloaded", "having problems"),
    ];
    for (code, provider_message, expected) in cases {
        mock.set(
            code,
            json!({ "error": { "message": provider_message, "type": "error" } }).to_string(),
        );
        let (status, body) = app.ask("List customers").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{code}");
        assert!(body.contains(expected), "{code}: {body}");
        assert!(
            !body.contains(provider_message),
            "{code} leaked provider text"
        );
        assert!(!body.contains(API_KEY));
    }

    app.cleanup().await;
}

#[tokio::test]
async fn slow_providers_time_out() {
    let (mock, url) = MockProvider::start().await;
    let app = TestApp::new("timeout", Some(url), Duration::from_secs(1)).await;
    app.connect_shop().await;
    mock.model_says(json!({ "status": "sql", "sql": "SELECT 1", "explanation": "x" }));
    mock.delay(Duration::from_secs(5));

    let started = std::time::Instant::now();
    let (status, body) = app.ask("List customers").await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert!(body.contains("took too long"), "{body}");
    assert!(started.elapsed() < Duration::from_secs(4));

    app.cleanup().await;
}

#[tokio::test]
async fn unreachable_provider_is_reported() {
    // Bind a port, then free it, so nothing is listening there.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = Url::parse(&format!("http://127.0.0.1:{port}/v1")).unwrap();
    let app = TestApp::new("unreachable", Some(url), Duration::from_secs(5)).await;
    app.connect_shop().await;

    let (status, body) = app.ask("List customers").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("Could not reach the AI provider"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn questions_are_checked_before_calling_the_provider() {
    let (app, mock) = TestApp::with_mock("checks").await;

    // Not connected yet.
    let (status, body) = app.ask("List customers").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("Connect a database before asking a question."));

    app.connect_shop().await;
    let (status, body) = app.ask("   ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Please type a question."));

    let (status, body) = app.ask(&"x".repeat(1001)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("too long"));

    assert_eq!(mock.request_count(), 0);
    app.cleanup().await;
}

#[tokio::test]
async fn without_an_api_key_asking_is_disabled() {
    let app = TestApp::new("no-ai", None, Duration::from_secs(5)).await;
    app.connect_shop().await;

    let (status, body) = app.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("AI not configured"));
    assert!(body.contains("QUERYMIND_AI_API_KEY"));
    assert!(body.contains("<fieldset disabled>"), "{body}");

    let (status, body) = app.ask("List customers").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("AI is not configured"));

    app.cleanup().await;
}

#[tokio::test]
async fn ask_form_is_enabled_once_connected() {
    let (app, _mock) = TestApp::with_mock("enabled").await;

    let (_, body) = app.get("/").await;
    assert!(body.contains("<fieldset disabled>"));
    assert!(body.contains("Model: <span class=\"mono\">test-model</span>"));

    app.connect_shop().await;
    let (_, body) = app.get("/").await;
    assert!(body.contains(r#"<form class="ask-form" method="post" action="/ask">"#));
    assert!(body.contains("<fieldset>"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn databases_without_tables_are_answered_locally() {
    let (app, mock) = TestApp::with_mock("empty-db").await;
    // A real SQLite file whose only table has been dropped again.
    let pool = writable(&app.base.join("databases/empty.db")).await;
    for sql in ["CREATE TABLE t (x)", "DROP TABLE t"] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
    let (status, _) = app.post("/connection", "path=empty.db").await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let (status, body) = app.ask("How many customers?").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("no tables or views"), "{body}");
    assert_eq!(mock.request_count(), 0);

    app.cleanup().await;
}

#[tokio::test]
async fn results_show_the_full_summary_and_a_copy_button() {
    let (app, mock) = TestApp::with_mock("summary").await;
    app.connect_shop().await;

    let (status, body) =
        ask_with_sql(&app, &mock, "SELECT id, name FROM customers ORDER BY id").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Question, status, rows, time, SQL, explanation and table are all there.
    assert!(body.contains("You asked:"), "{body}");
    assert!(
        body.contains(r#"<span class="status status-ok">Succeeded</span>"#),
        "{body}"
    );
    assert!(
        body.contains("<dt>Rows returned</dt><dd>2 rows</dd>"),
        "{body}"
    );
    assert!(body.contains("<dt>Execution time</dt><dd>"), "{body}");
    assert!(body.contains(" ms</dd>"), "{body}");
    assert!(
        body.contains(
            r#"<code id="generated-sql">SELECT id, name FROM customers ORDER BY id</code>"#
        ),
        "{body}"
    );
    assert!(body.contains("<h3>Explanation</h3>"), "{body}");
    assert!(body.contains("Test query."), "{body}");
    // The copy button targets the SQL and starts hidden until the script runs.
    assert!(
        body.contains(r#"data-copy-target="generated-sql" hidden>Copy SQL</button>"#),
        "{body}"
    );
    assert!(body.contains(r#"<script src="/static/js/copy.js" defer></script>"#));
    // Row numbers and column types.
    assert!(
        body.contains(r#"<th scope="row" class="row-num">2</th>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"id<span class="col-kind">integer</span>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"name<span class="col-kind">text</span>"#),
        "{body}"
    );

    app.cleanup().await;
}

#[tokio::test]
async fn every_sqlite_type_is_displayed_distinctly() {
    let (app, mock) = TestApp::with_mock("types").await;
    app.connect_shop().await;

    let long = format!("<script>alert(1)</script>{}", "lorem ipsum ".repeat(30));
    let sql = format!(
        "SELECT NULL AS missing, 7 AS whole, 2.0 AS fraction, 'NULL' AS word, '' AS blank, \
         X'00FF10' AS bytes, '{long}' AS essay, 'line one\nline two' AS lines"
    );
    let (status, body) = ask_with_sql(&app, &mock, &sql).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(body.contains(r#"<td class="null">NULL</td>"#), "{body}");
    assert!(body.contains(r#"<td class="integer">7</td>"#), "{body}");
    // A REAL never looks like an INTEGER.
    assert!(body.contains(r#"<td class="real">2.0</td>"#), "{body}");
    // The text "NULL" is not styled as a real NULL.
    assert!(body.contains(r#"<td class="text">NULL</td>"#), "{body}");
    assert!(
        body.contains(r#"<td class="empty" title="Empty text">(empty)</td>"#),
        "{body}"
    );
    assert!(body.contains("BLOB · 3 B"), "{body}");
    assert!(body.contains("Binary data, 3 bytes (not shown)"), "{body}");
    // Long text is collapsed, still complete, and escaped.
    assert!(body.contains(r#"<details class="long-text">"#), "{body}");
    assert!(body.contains("show all"), "{body}");
    assert!(body.contains("lorem ipsum lorem ipsum"), "{body}");
    assert!(!body.contains("<script>alert(1)</script>"), "{body}");
    assert!(
        body.contains(r#"class="full-text">&#60;script&#62;alert(1)&#60;/script&#62;"#),
        "{body}"
    );
    // Short multi-line text stays as-is (shown with its line break by CSS).
    assert!(
        body.contains("<td class=\"text\">line one\nline two</td>"),
        "{body}"
    );
    // Many columns get the sideways-scrolling hint.
    assert!(
        body.contains("Scroll sideways to see all 8 columns."),
        "{body}"
    );

    app.cleanup().await;
}

#[tokio::test]
async fn failures_show_their_status_and_what_to_try() {
    let (app, mock) = TestApp::with_mock("failure-status").await;
    app.connect_shop().await;

    let (_, body) = ask_with_sql(&app, &mock, "DELETE FROM customers").await;
    assert!(
        body.contains(r#"<span class="status status-rejected">Rejected &mdash; not run</span>"#),
        "{body}"
    );
    assert!(!body.contains("Rows returned"), "{body}");
    // The rejected SQL is still shown so it can be read and copied.
    assert!(
        body.contains(r#"<code id="generated-sql">DELETE FROM customers</code>"#),
        "{body}"
    );

    let (_, body) = ask_with_sql(&app, &mock, "SELECT email FROM customers").await;
    assert!(
        body.contains(r#"<span class="status status-failed">Failed</span>"#),
        "{body}"
    );
    assert!(body.contains("using names from the schema below"), "{body}");

    app.cleanup().await;
}

// ---- Conversations and follow-up questions ----

impl MockProvider {
    /// The user message of the `index`-th request the provider received.
    fn user_prompt(&self, index: usize) -> String {
        let received = self.received.lock().unwrap();
        received[index].body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

impl TestApp {
    /// Posts with no body and returns the status and `Location` header.
    async fn post_redirect(&self, uri: &str) -> (StatusCode, String) {
        let response = self
            .router
            .clone()
            .oneshot(Request::post(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        (response.status(), location)
    }
}

fn sql_reply(sql: &str) -> Value {
    json!({ "status": "sql", "sql": sql, "explanation": "Runs the query.", "clarification": null })
}

#[tokio::test]
async fn follow_up_questions_send_earlier_turns_but_never_rows() {
    let (app, mock) = TestApp::with_mock("follow-up").await;
    app.connect_shop().await;

    mock.model_says(sql_reply("SELECT name FROM customers ORDER BY name"));
    let (status, body) = app.ask("Show me all customers.").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Ada") && body.contains("Grace"), "{body}");
    assert!(!body.contains("Follow-up: earlier questions"), "{body}");

    mock.model_says(sql_reply(
        "SELECT name FROM customers ORDER BY name DESC LIMIT 1",
    ));
    let (status, body) = app.ask("Only the last one alphabetically.").await;
    assert_eq!(status, StatusCode::OK);
    // The new query ran on its own and the page marks it as a follow-up.
    assert!(body.contains("1 row"), "{body}");
    assert!(body.contains("Follow-up: earlier questions"), "{body}");
    // The earlier turn is listed in the conversation, the current one isn't.
    assert!(
        body.contains(r#"<span class="turn-number">#1</span>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<span class="turn-question">Show me all customers.</span>"#),
        "{body}"
    );
    assert!(
        !body.contains(r#"<span class="turn-question">Only the last one"#),
        "{body}"
    );
    assert!(body.contains("New conversation"), "{body}");

    let first = mock.user_prompt(0);
    assert!(!first.contains("<conversation>"), "{first}");

    let second = mock.user_prompt(1);
    assert!(second.contains("<conversation>\nTurn 1\n"), "{second}");
    assert!(
        second.contains("Question: Show me all customers."),
        "{second}"
    );
    assert!(
        second.contains("SELECT name FROM customers ORDER BY name\n"),
        "{second}"
    );
    assert!(
        second.contains(r#"ran and returned 2 rows; result columns: "name""#),
        "{second}"
    );
    assert!(
        second.ends_with("<question>\nOnly the last one alphabetically.\n</question>"),
        "{second}"
    );
    // Result values never reach the model.
    assert!(
        !second.contains("Ada") && !second.contains("Grace"),
        "{second}"
    );
    // The schema is still sent with every follow-up.
    assert!(second.contains("<schema>\nTABLE \"customers\""), "{second}");

    app.cleanup().await;
}

#[tokio::test]
async fn follow_up_queries_are_validated_independently() {
    let (app, mock) = TestApp::with_mock("follow-up-validate").await;
    app.connect_shop().await;

    // A first query that fails when run.
    mock.model_says(sql_reply("SELECT email FROM customers"));
    let (status, _) = app.ask("Show customer emails.").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A follow-up whose SQL tries to write: rejected, never run.
    mock.model_says(sql_reply("DELETE FROM customers"));
    let (status, body) = app.ask("Then remove them all.").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Query rejected"), "{body}");
    assert_eq!(app.customer_count().await, 2);

    // The model is told what happened to each earlier query.
    let second = mock.user_prompt(1);
    assert!(
        second.contains("failed when run: SQLite could not run the query: no such column: email"),
        "{second}"
    );
    mock.model_says(sql_reply("SELECT name FROM customers"));
    let (status, body) = app.ask("Just their names then.").await;
    assert_eq!(status, StatusCode::OK);
    let third = mock.user_prompt(2);
    assert!(
        third.contains("rejected by validation and NOT run"),
        "{third}"
    );
    assert!(third.contains("may be wrong"), "{third}");
    // Both earlier turns show their outcome in the conversation list.
    assert!(body.contains(r#"status status-failed">Failed<"#), "{body}");
    assert!(
        body.contains(r#"status status-rejected">Rejected<"#),
        "{body}"
    );

    app.cleanup().await;
}

#[tokio::test]
async fn clarifications_carry_into_the_next_question() {
    let (app, mock) = TestApp::with_mock("follow-up-clarify").await;
    app.connect_shop().await;

    mock.model_says(json!({
        "status": "clarification",
        "sql": null,
        "explanation": null,
        "clarification": "Do you mean the number of orders or their total value?"
    }));
    app.ask("How big are the orders?").await;

    mock.model_says(sql_reply("SELECT SUM(total) FROM orders"));
    let (status, body) = app.ask("Their total value.").await;
    assert_eq!(status, StatusCode::OK);
    let second = mock.user_prompt(1);
    assert!(
        second.contains(
            "asked the user to clarify: Do you mean the number of orders or their total value?"
        ),
        "{second}"
    );
    assert!(body.contains("Asked to clarify"), "{body}");

    app.cleanup().await;
}

#[tokio::test]
async fn new_conversation_clears_the_context() {
    let (app, mock) = TestApp::with_mock("follow-up-new").await;

    // Without a connection there is nothing to clear.
    let (status, location) = app.post_redirect("/conversation/new").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location, "/?msg=not_connected");

    app.connect_shop().await;
    mock.model_says(sql_reply("SELECT name FROM customers"));
    app.ask("Show me all customers.").await;
    let (_, page) = app.get("/").await;
    assert!(page.contains("conversation-heading"), "{page}");

    let (status, location) = app.post_redirect("/conversation/new").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location, "/?msg=new_conversation");
    let (_, page) = app.get(&location).await;
    assert!(page.contains("Started a new conversation"), "{page}");
    assert!(!page.contains("conversation-heading"), "{page}");

    app.ask("Show me all orders.").await;
    let prompt = mock.user_prompt(1);
    assert!(!prompt.contains("<conversation>"), "{prompt}");

    app.cleanup().await;
}

#[tokio::test]
async fn reconnecting_or_failed_generation_does_not_carry_context() {
    let (app, mock) = TestApp::with_mock("follow-up-reconnect").await;
    app.connect_shop().await;
    mock.model_says(sql_reply("SELECT name FROM customers"));
    app.ask("Show me all customers.").await;

    // Connecting again (or switching databases) starts a new conversation.
    app.connect_shop().await;
    app.ask("Show me all orders.").await;
    assert!(!mock.user_prompt(1).contains("<conversation>"));

    // A failed AI call is not recorded as a turn.
    mock.set(500, r#"{"error":{"message":"boom"}}"#);
    let (status, _) = app.ask("Anything else?").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    mock.model_says(sql_reply("SELECT 1"));
    app.ask("Count them.").await;
    let prompt = mock.user_prompt(3);
    assert!(prompt.contains("Question: Show me all orders."), "{prompt}");
    assert!(!prompt.contains("Anything else?"), "{prompt}");
    assert!(!prompt.contains("Show me all customers."), "{prompt}");

    app.cleanup().await;
}
