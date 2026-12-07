//! End-to-end tests for the query history: recording, viewing, running
//! again and deleting.

mod common;

use axum::http::StatusCode;
use common::*;
use querymind::{app_db, history};
use serde_json::json;

/// The history id linked from an answer page ("Saved to query history").
fn saved_id(body: &str) -> i64 {
    let start = body
        .find(r#"Saved to <a href="/history/"#)
        .expect("answer links to its history entry")
        + r#"Saved to <a href="/history/"#.len();
    let end = body[start..].find('"').unwrap() + start;
    body[start..end].parse().unwrap()
}

#[tokio::test]
async fn every_kind_of_answer_is_recorded() {
    let (app, mock) = TestApp::with_mock("history-record").await;
    app.connect_shop().await;

    mock.model_says(sql_reply("SELECT name FROM customers ORDER BY name"));
    let (status, body) = app.ask("List the customers").await;
    assert_eq!(status, StatusCode::OK);
    let ok_id = saved_id(&body);

    mock.model_says(sql_reply("DELETE FROM customers"));
    let (_, body) = app.ask("Remove everyone").await;
    let rejected_id = saved_id(&body);

    mock.model_says(json!({
        "status": "clarification",
        "sql": null,
        "explanation": null,
        "clarification": "Which year do you mean?"
    }));
    let (_, body) = app.ask("Sales last year?").await;
    let clarify_id = saved_id(&body);

    mock.set(500, "upstream exploded");
    let (status, _) = app.ask("Anything").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);

    let page = history::list(&app.app_db, 1).await.unwrap().unwrap();
    assert_eq!(page.total_entries, 4);
    let statuses: Vec<_> = page.entries.iter().map(|e| e.status).collect();
    assert_eq!(
        statuses,
        [
            history::Status::AiError,
            history::Status::Clarification,
            history::Status::Rejected,
            history::Status::Succeeded
        ]
    );

    let ok = history::find(&app.app_db, ok_id).await.unwrap().unwrap();
    assert_eq!(ok.question, "List the customers");
    assert_eq!(
        ok.sql.as_deref(),
        Some("SELECT name FROM customers ORDER BY name")
    );
    assert_eq!(ok.database, "shop.db");
    assert_eq!(ok.row_count, Some(2));
    assert!(ok.error.is_none());

    let rejected = history::find(&app.app_db, rejected_id)
        .await
        .unwrap()
        .unwrap();
    assert!(rejected.error.unwrap().contains("SELECT"));

    let clarify = history::find(&app.app_db, clarify_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        clarify.explanation.as_deref(),
        Some("Which year do you mean?")
    );

    let ai_error = &page.entries[0];
    assert!(ai_error.sql.is_none());
    // The provider's own message is never stored, only the safe summary.
    assert!(!ai_error.error.as_deref().unwrap().contains("exploded"));

    // Result rows are never stored anywhere in the history.
    let (leaks,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM query_history
         WHERE question || COALESCE(generated_sql, '') || COALESCE(explanation, '')
               || COALESCE(error_message, '') LIKE '%Grace%'",
    )
    .fetch_one(&app.app_db)
    .await
    .unwrap();
    assert_eq!(leaks, 0);

    app.cleanup().await;
}

#[tokio::test]
async fn questions_without_a_database_or_ai_are_not_recorded() {
    let (app, _mock) = TestApp::with_mock("history-skip").await;
    // Not connected: nothing to record.
    let (status, _) = app.ask("How many customers?").await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Empty question: rejected before anything else.
    app.connect_shop().await;
    let (status, _) = app.ask("   ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let page = history::list(&app.app_db, 1).await.unwrap().unwrap();
    assert_eq!(page.total_entries, 0);
    app.cleanup().await;
}

#[tokio::test]
async fn history_list_shows_entries_escaped_with_copy_buttons() {
    let (app, mock) = TestApp::with_mock("history-list").await;
    app.connect_shop().await;
    mock.model_says(sql_reply("SELECT name FROM customers"));
    let (_, body) = app.ask("<script>alert(1)</script> customers").await;
    let id = saved_id(&body);

    let (status, body) = app.get("/history").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("1 entry"), "{body}");
    assert!(
        body.contains("&#60;script&#62;alert(1)&#60;/script&#62; customers"),
        "{body}"
    );
    assert!(!body.contains("<script>alert(1)"));
    assert!(body.contains(&format!(r#"href="/history/{id}""#)));
    assert!(body.contains(&format!(r#"data-copy-target="sql-{id}""#)));
    assert!(body.contains(&format!(
        r#"<code id="sql-{id}">SELECT name FROM customers</code>"#
    )));
    assert!(body.contains("Succeeded"));
    assert!(body.contains("shop.db"));

    let (status, body) = app.get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"<a href="/history">History</a>"#));

    app.cleanup().await;
}

#[tokio::test]
async fn history_pages_and_bad_page_numbers() {
    let (app, _mock) = TestApp::with_mock("history-pages").await;
    let (status, body) = app.get("/history").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No questions yet"), "{body}");

    for page in ["0", "-1", "abc"] {
        let (status, _) = app.get(&format!("/history?page={page}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "page={page}");
    }
    let (status, _) = app.get("/history?page=2").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    for _ in 0..(history::PAGE_SIZE + 1) {
        record_entry(&app, "SELECT 1").await;
    }
    let (status, body) = app.get("/history?page=2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Page 2 of 2"), "{body}");
    assert!(body.contains("Newer"));

    app.cleanup().await;
}

/// Stores an entry for `shop.db` directly, as if it had been asked.
async fn record_entry(app: &TestApp, sql: &str) -> i64 {
    history::record(
        &app.app_db,
        &history::NewEntry {
            question: "Saved question",
            sql: Some(sql),
            explanation: Some("Saved explanation."),
            status: history::Status::Succeeded,
            database: "shop.db",
            error: None,
            row_count: Some(1),
            elapsed_ms: Some(1),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn an_entry_can_be_reopened() {
    let (app, _mock) = TestApp::with_mock("history-show").await;
    let id = record_entry(&app, "SELECT name FROM customers").await;

    let (status, body) = app.get(&format!("/history/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("Entry #{id}")));
    assert!(body.contains("Saved question"));
    assert!(body.contains(r#"<code id="entry-sql">SELECT name FROM customers</code>"#));
    assert!(body.contains(r#"data-copy-target="entry-sql""#));
    assert!(body.contains("Saved explanation."));
    // Not connected, so running it again is disabled with a hint.
    assert!(body.contains("Run this query again</button>"));
    assert!(
        body.contains(r#"type="submit" disabled>Run this query again"#),
        "{body}"
    );
    assert!(body.contains("connect <span class=\"mono\">shop.db</span>"));

    for bad in ["999", "0", "abc", "-1"] {
        let (status, _) = app.get(&format!("/history/{bad}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    app.cleanup().await;
}

#[tokio::test]
async fn running_again_uses_the_same_validation_pipeline() {
    let (app, _mock) = TestApp::with_mock("history-rerun").await;
    let good = record_entry(&app, "SELECT name FROM customers ORDER BY name").await;
    let bad = record_entry(&app, "DELETE FROM customers").await;

    // Needs the same database connected.
    let (status, body) = app.post(&format!("/history/{good}/run"), "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body.contains("Connect shop.db to run this query again."),
        "{body}"
    );

    app.connect_shop().await;
    let (status, body) = app.post(&format!("/history/{good}/run"), "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h3>Results</h3>"), "{body}");
    assert!(body.contains(r#"<td class="text">Ada</td>"#));
    assert!(body.contains("Saved to the history as"));

    // Stored SQL is checked again, never trusted: the DELETE is refused.
    let (status, body) = app.post(&format!("/history/{bad}/run"), "").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Query rejected"), "{body}");
    assert_eq!(app.customer_count().await, 2);

    // Each run is recorded as a new entry.
    let page = history::list(&app.app_db, 1).await.unwrap().unwrap();
    assert_eq!(page.total_entries, 4);
    assert_eq!(page.entries[0].status, history::Status::Rejected);
    assert_eq!(page.entries[1].status, history::Status::Succeeded);

    let (status, _) = app.post("/history/12345/run", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    app.cleanup().await;
}

#[tokio::test]
async fn running_again_on_a_different_database_is_refused() {
    let (app, _mock) = TestApp::with_mock("history-otherdb").await;
    let id = history::record(
        &app.app_db,
        &history::NewEntry {
            question: "Old question",
            sql: Some("SELECT name FROM customers"),
            explanation: None,
            status: history::Status::Succeeded,
            database: "other.db",
            error: None,
            row_count: Some(1),
            elapsed_ms: Some(1),
        },
    )
    .await
    .unwrap();
    app.connect_shop().await;
    let (status, body) = app.post(&format!("/history/{id}/run"), "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body.contains("asked about other.db, but shop.db is connected"),
        "{body}"
    );
    app.cleanup().await;
}

#[tokio::test]
async fn entries_can_be_deleted_one_at_a_time_or_all_together() {
    let (app, _mock) = TestApp::with_mock("history-delete").await;
    let a = record_entry(&app, "SELECT 1").await;
    let b = record_entry(&app, "SELECT 2").await;

    let (status, _) = app.post(&format!("/history/{a}/delete"), "").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(history::find(&app.app_db, a).await.unwrap().is_none());
    let (status, _) = app.post(&format!("/history/{a}/delete"), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, body) = app.get("/history?msg=deleted").await;
    assert!(body.contains("History entry deleted."));

    // Clearing needs the confirmation box.
    let (status, body) = app.post("/history/clear", "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Tick the confirmation box"));
    assert!(history::find(&app.app_db, b).await.unwrap().is_some());

    let (status, _) = app.post("/history/clear", "confirm=yes").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let page = history::list(&app.app_db, 1).await.unwrap().unwrap();
    assert_eq!(page.total_entries, 0);
    app.cleanup().await;
}

#[tokio::test]
async fn history_persists_across_restarts() {
    let (app, mock) = TestApp::with_mock("history-persist").await;
    app.connect_shop().await;
    mock.model_says(sql_reply("SELECT name FROM customers"));
    app.ask("Who are the customers?").await;

    let path = app.base.join("data/app.db");
    app.app_db.close().await;
    let reopened = app_db::connect(&path).await.unwrap();
    let page = history::list(&reopened, 1).await.unwrap().unwrap();
    assert_eq!(page.total_entries, 1);
    assert_eq!(page.entries[0].question, "Who are the customers?");
    reopened.close().await;
    app.cleanup().await;
}
