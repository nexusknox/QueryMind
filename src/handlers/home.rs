//! Homepage: database connection, question input and results sections.

use askama::Template;
use axum::response::Html;

use crate::error::AppError;

/// `#[derive(Template)]` makes Askama compile `templates/home.html` into
/// Rust code at build time, so a template referring to a field that
/// doesn't exist is a compile error rather than a runtime surprise.
#[derive(Template)]
#[template(path = "home.html")]
struct HomeTemplate {
    title: &'static str,
}

pub async fn index() -> Result<Html<String>, AppError> {
    let page = HomeTemplate { title: "Home" };
    Ok(Html(page.render()?))
}
