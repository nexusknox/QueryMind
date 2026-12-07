//! End-to-end tests that send requests through the full router.

mod common;

use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use querymind::config::QueryLimits;
use querymind::connections::allowed_dir::AllowedDir;
use querymind::connections::manager::ConnectionManager;
use querymind::{AppState, app_db, handlers};
// `oneshot` sends a single request to a service without starting a server.
use tower::ServiceExt;

/// Builds the app against a fresh application database in a temp directory.
async fn test_app(name: &str) -> (Router, PathBuf) {
    let dir = std::env::temp_dir().join(format!("querymind-http-{}-{name}", std::process::id()));
    let pool = app_db::connect(&dir.join("app.db")).await.unwrap();
    let allowed = AllowedDir::new(&dir.join("databases")).await.unwrap();
    let state = AppState {
        app_db: pool,
        connections: ConnectionManager::new(allowed),
        ai: None,
        query_limits: QueryLimits::default(),
        admin: common::admin(),
    };
    let static_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
    (handlers::router(state, &static_dir), dir)
}

async fn get(app: Router, uri: &str) -> (StatusCode, String, String) {
    let response = app
        .oneshot(common::authorized(
            Request::get(uri).body(Body::empty()).unwrap(),
        ))
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        content_type,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

#[tokio::test]
async fn homepage_has_all_sections() {
    let (app, dir) = test_app("home").await;
    let (status, content_type, body) = get(app, "/").await;

    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert!(body.contains("<title>Home · QueryMind</title>"));
    assert!(body.contains(r#"href="/static/css/style.css""#));
    for section in ["Database", "Ask a question", "Results"] {
        assert!(body.contains(section), "missing section {section:?}");
    }
    assert!(body.contains("Not connected"));
    assert!(body.contains(r#"<textarea id="question""#));
    assert!(body.contains("No results yet."));

    let _ = tokio::fs::remove_dir_all(dir).await;
}

#[tokio::test]
async fn question_box_stays_disabled_until_its_phase() {
    let (app, dir) = test_app("disabled").await;
    let (_, _, body) = get(app, "/").await;
    // Only the question form is still a placeholder; the database form works.
    assert_eq!(body.matches("<fieldset disabled>").count(), 1);
    assert!(body.contains(r#"action="/connection""#));
    let _ = tokio::fs::remove_dir_all(dir).await;
}

#[tokio::test]
async fn serves_stylesheet() {
    let (app, dir) = test_app("css").await;
    let (status, content_type, body) = get(app, "/static/css/style.css").await;

    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/css"), "{content_type}");
    assert!(body.contains(".panel"));

    let _ = tokio::fs::remove_dir_all(dir).await;
}

#[tokio::test]
async fn serves_copy_script() {
    let (app, dir) = test_app("js").await;
    let (status, content_type, body) = get(app, "/static/js/copy.js").await;

    assert_eq!(status, StatusCode::OK);
    assert!(content_type.contains("javascript"), "{content_type}");
    assert!(body.contains("data-copy-target"));

    let _ = tokio::fs::remove_dir_all(dir).await;
}

#[tokio::test]
async fn unknown_route_returns_html_404() {
    let (app, dir) = test_app("404").await;
    let (status, content_type, body) = get(app, "/does-not-exist").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert!(body.contains("404"));

    let _ = tokio::fs::remove_dir_all(dir).await;
}
