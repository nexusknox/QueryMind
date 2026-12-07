//! Access control and browser hardening for every request.
//!
//! QueryMind has a single administrator (user registration is out of
//! scope), identified with HTTP Basic authentication. Three middleware
//! layers run in front of every handler:
//!
//! 1. [`security_headers`] adds a strict Content-Security-Policy and
//!    related headers to every response.
//! 2. [`require_admin`] refuses any request without the admin username and
//!    password, except for the public CSS and JavaScript under `/static`.
//! 3. [`reject_cross_site`] refuses state-changing requests that a browser
//!    marks as coming from another site. Browsers send Basic credentials
//!    automatically, so without this a malicious page could make a
//!    logged-in browser connect databases or ask questions (CSRF).

use std::fmt;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use subtle::ConstantTimeEq;

use crate::AppState;
use crate::handlers::error_page;

/// The administrator's username and password.
///
/// `Debug` is written by hand so the password can never end up in a log.
#[derive(Clone)]
pub struct AdminCredentials {
    user: String,
    password: String,
}

impl AdminCredentials {
    pub fn new(user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password: password.into(),
        }
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// Compares in constant time, so response timing reveals nothing about
    /// how much of a guess was right. Both comparisons always run.
    fn matches(&self, user: &str, password: &str) -> bool {
        let user_ok = self.user.as_bytes().ct_eq(user.as_bytes());
        let password_ok = self.password.as_bytes().ct_eq(password.as_bytes());
        (user_ok & password_ok).into()
    }
}

impl fmt::Debug for AdminCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminCredentials")
            .field("user", &self.user)
            .field("password", &"[redacted]")
            .finish()
    }
}

/// Extracts the username and password from an `Authorization: Basic …`
/// header.
fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = STANDARD.decode(encoded.trim()).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// Requires the admin login for everything except `/static`.
pub async fn require_admin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path().starts_with("/static/") {
        return next.run(request).await;
    }
    match basic_credentials(request.headers()) {
        Some((user, password)) if state.admin.matches(&user, &password) => next.run(request).await,
        attempt => {
            if attempt.is_some() {
                // Never log what was typed: a mistyped password is often
                // close to the real one.
                tracing::warn!(path = %request.uri().path(), "rejected login attempt");
            }
            let mut response = error_page(
                StatusCode::UNAUTHORIZED,
                "Sign in with the QueryMind admin username and password.",
            );
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(r#"Basic realm="QueryMind", charset="UTF-8""#),
            );
            response
        }
    }
}

/// Whether a request with these headers came from this site (or from a
/// non-browser client, which sends neither header).
fn is_same_site(headers: &HeaderMap) -> bool {
    // Modern browsers say directly where a request came from.
    if let Some(site) = headers.get("sec-fetch-site") {
        return matches!(site.to_str(), Ok("same-origin" | "none"));
    }
    // Otherwise compare the Origin header with the Host it was sent to.
    match headers.get(header::ORIGIN) {
        None => true,
        Some(origin) => {
            let (Ok(origin), Some(Ok(host))) = (
                origin.to_str(),
                headers.get(header::HOST).map(HeaderValue::to_str),
            ) else {
                return false;
            };
            origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"))
                .is_some_and(|rest| rest.eq_ignore_ascii_case(host))
        }
    }
}

/// Refuses state-changing requests from other sites.
pub async fn reject_cross_site(request: Request, next: Next) -> Response {
    let safe_method = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if safe_method || is_same_site(request.headers()) {
        return next.run(request).await;
    }
    tracing::warn!(path = %request.uri().path(), "rejected cross-site request");
    error_page(
        StatusCode::FORBIDDEN,
        "This request came from another website and was blocked. Use QueryMind's own pages to make changes.",
    )
}

/// Content-Security-Policy for every page. Pages use no inline scripts or
/// styles, so everything except QueryMind's own files is refused. Even if
/// markup ever slipped through escaping, it could not run script or send
/// data elsewhere.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     img-src 'self'; connect-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Adds security headers to every response.
pub async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn credentials_match_only_exactly() {
        let admin = AdminCredentials::new("admin", "correct horse");
        assert!(admin.matches("admin", "correct horse"));
        assert!(!admin.matches("admin", "correct hors"));
        assert!(!admin.matches("admin", "correct horse "));
        assert!(!admin.matches("Admin", "correct horse"));
        assert!(!admin.matches("", ""));
    }

    #[test]
    fn debug_output_hides_the_password() {
        let admin = AdminCredentials::new("admin", "hunter2-secret");
        let printed = format!("{admin:?}");
        assert!(!printed.contains("hunter2-secret"));
        assert!(printed.contains("[redacted]"));
    }

    #[test]
    fn parses_basic_authorization() {
        // "admin:pa:ss" — the password may itself contain colons.
        let map = headers(&[("authorization", "Basic YWRtaW46cGE6c3M=")]);
        assert_eq!(
            basic_credentials(&map),
            Some(("admin".to_owned(), "pa:ss".to_owned()))
        );
        for bad in ["Bearer abc", "Basic", "Basic !!!", "Basic YWRtaW4="] {
            let map = headers(&[("authorization", bad)]);
            assert_eq!(basic_credentials(&map), None, "{bad}");
        }
    }

    #[test]
    fn recognises_cross_site_requests() {
        assert!(is_same_site(&headers(&[])));
        assert!(is_same_site(&headers(&[("sec-fetch-site", "same-origin")])));
        assert!(is_same_site(&headers(&[("sec-fetch-site", "none")])));
        assert!(!is_same_site(&headers(&[("sec-fetch-site", "cross-site")])));
        assert!(!is_same_site(&headers(&[("sec-fetch-site", "same-site")])));
        assert!(is_same_site(&headers(&[
            ("origin", "http://127.0.0.1:4000"),
            ("host", "127.0.0.1:4000")
        ])));
        assert!(!is_same_site(&headers(&[
            ("origin", "https://evil.example"),
            ("host", "127.0.0.1:4000")
        ])));
        assert!(!is_same_site(&headers(&[("origin", "null")])));
        assert!(!is_same_site(&headers(&[(
            "origin",
            "http://127.0.0.1:4000"
        )])));
    }
}
