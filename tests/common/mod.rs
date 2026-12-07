//! Helpers shared by the integration tests.
//!
//! A tiny local HTTP server stands in for the AI provider, so tests never
//! touch the network or need a real API key. It records each request it
//! receives and answers with whatever reply the test configures.
//!
//! Each test binary uses a different subset of these helpers, so unused
//! ones are expected.
#![allow(dead_code)]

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
use querymind::auth::AdminCredentials;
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

pub const API_KEY: &str = "sk-test-key-1234";

/// The admin login every test app is built with.
pub const ADMIN_USER: &str = "admin";
pub const ADMIN_PASSWORD: &str = "test-admin-password";

pub fn admin() -> Arc<AdminCredentials> {
    Arc::new(AdminCredentials::new(ADMIN_USER, ADMIN_PASSWORD))
}

/// `Authorization` header value for `user` and `password`.
pub fn basic_auth(user: &str, password: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    format!("Basic {encoded}")
}

/// Adds the admin login to `request`.
pub fn authorized(mut request: Request<Body>) -> Request<Body> {
    request.headers_mut().insert(
        header::AUTHORIZATION,
        basic_auth(ADMIN_USER, ADMIN_PASSWORD).parse().unwrap(),
    );
    request
}

/// What the fake provider answers with.
#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    pub delay: Duration,
}

/// A request the fake provider received.
pub struct Received {
    pub authorization: Option<String>,
    pub body: Value,
}

#[derive(Clone)]
pub struct MockProvider {
    pub reply: Arc<Mutex<Reply>>,
    pub received: Arc<Mutex<Vec<Received>>>,
}

impl MockProvider {
    /// Starts the fake provider on a free local port.
    pub async fn start() -> (Self, Url) {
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

    pub fn set(&self, status: u16, body: impl Into<String>) {
        *self.reply.lock().unwrap() = Reply {
            status,
            body: body.into(),
            delay: Duration::ZERO,
        };
    }

    /// Replies as the model would, with `content` as the message text.
    pub fn model_says(&self, content: Value) {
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

    pub fn delay(&self, delay: Duration) {
        self.reply.lock().unwrap().delay = delay;
    }

    pub fn request_count(&self) -> usize {
        self.received.lock().unwrap().len()
    }
}

pub async fn chat(State(mock): State<MockProvider>, headers: HeaderMap, body: String) -> Response {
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

pub struct TestApp {
    pub router: Router,
    pub app_db: SqlitePool,
    pub connections: ConnectionManager,
    pub base: PathBuf,
}

impl TestApp {
    /// An app with the AI client pointed at `ai_url` (or no AI at all),
    /// and a `shop.db` database available to connect.
    pub async fn new(name: &str, ai_url: Option<Url>, timeout: Duration) -> Self {
        Self::with_limits(name, ai_url, timeout, QueryLimits::default()).await
    }

    pub async fn with_limits(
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
            admin: admin(),
        };
        let static_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        Self {
            router: handlers::router(state, &static_dir),
            app_db,
            connections,
            base,
        }
    }

    pub async fn with_mock(name: &str) -> (Self, MockProvider) {
        let (mock, url) = MockProvider::start().await;
        let app = Self::new(name, Some(url), Duration::from_secs(10)).await;
        (app, mock)
    }

    /// Like `with_mock`, with custom query limits.
    pub async fn with_mock_limits(name: &str, limits: QueryLimits) -> (Self, MockProvider) {
        let (mock, url) = MockProvider::start().await;
        let app = Self::with_limits(name, Some(url), Duration::from_secs(10), limits).await;
        (app, mock)
    }

    pub async fn send(&self, request: Request<Body>) -> (StatusCode, String) {
        let response = self
            .router
            .clone()
            .oneshot(authorized(request))
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, String) {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    pub async fn post(&self, uri: &str, form: &str) -> (StatusCode, String) {
        let request = Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.send(request).await
    }

    pub async fn connect_shop(&self) {
        let (status, _) = self.post("/connection", "path=shop.db").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
    }

    pub async fn ask(&self, question: &str) -> (StatusCode, String) {
        let form = format!("question={}", urlencode(question));
        self.post("/ask", &form).await
    }

    pub async fn customer_count(&self) -> i64 {
        let pool = writable(&self.base.join("databases/shop.db")).await;
        let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM customers")
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        count
    }

    pub async fn cleanup(self) {
        self.connections.disconnect().await;
        self.app_db.close().await;
        let _ = tokio::fs::remove_dir_all(self.base).await;
    }
}

pub fn urlencode(text: &str) -> String {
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

pub async fn writable(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

pub async fn create_shop(path: &Path) {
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

pub fn sql_reply(sql: &str) -> Value {
    json!({ "status": "sql", "sql": sql, "explanation": "Runs the query.", "clarification": null })
}
