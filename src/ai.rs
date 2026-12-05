//! Talking to the language model provider.
//!
//! This module knows how to send a prompt to an OpenAI-compatible
//! Chat Completions endpoint and get text back. It knows nothing about
//! databases or SQL: building the prompt and interpreting the answer is
//! the job of `crate::sql_generation`. Keeping the two apart means a
//! different provider API only requires changing this file.
//!
//! The model never gets database access. It only ever sees the text we
//! put in the prompt and only ever returns text.

use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;

use crate::config::{AiSettings, ApiKey};

/// Responses larger than this are rejected instead of being read into memory.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// Provider error messages are cut to this many characters before logging.
const MAX_LOGGED_ERROR_CHARS: usize = 300;

/// A configured connection to the model provider.
///
/// `reqwest::Client` keeps a pool of HTTP connections internally and is
/// meant to be created once and shared, which is why this lives in the
/// application state rather than being built per request.
#[derive(Debug)]
pub struct AiClient {
    http: reqwest::Client,
    endpoint: Url,
    model: String,
    api_key: ApiKey,
}

/// One prompt: fixed instructions plus the user's input.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    /// Instructions the model should follow.
    pub system: &'a str,
    /// The material to work on (schema and question).
    pub user: &'a str,
}

/// Everything that can go wrong while asking the model.
///
/// `Display` (via `thiserror`) is the detailed text for logs.
/// `user_message()` is the short, safe text shown in the page.
#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("request to the AI provider timed out")]
    Timeout,
    #[error("could not reach the AI provider: {0}")]
    Network(String),
    #[error("AI provider rejected the credentials (HTTP {status}): {message}")]
    Unauthorized { status: u16, message: String },
    #[error("AI provider rate limit or quota exceeded: {message}")]
    RateLimited { message: String },
    #[error("AI provider rejected the request (HTTP {status}): {message}")]
    Rejected { status: u16, message: String },
    #[error("AI provider is unavailable (HTTP {status}): {message}")]
    Unavailable { status: u16, message: String },
    #[error("AI provider response was larger than {MAX_RESPONSE_BYTES} bytes")]
    ResponseTooLarge,
    #[error("AI provider response could not be understood: {0}")]
    InvalidResponse(String),
    #[error("the model's answer was cut off before it finished")]
    Truncated,
    #[error("the model declined to answer: {0}")]
    Refused(String),
}

impl AiError {
    /// A short explanation for the user. Never includes provider error
    /// bodies, which can contain account details.
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::Timeout => "The AI provider took too long to respond. Please try again.",
            Self::Network(_) => {
                "Could not reach the AI provider. Check the network connection and QUERYMIND_AI_BASE_URL."
            }
            Self::Unauthorized { .. } => {
                "The AI provider rejected the API key. Check QUERYMIND_AI_API_KEY."
            }
            Self::RateLimited { .. } => {
                "The AI provider's rate limit or quota was reached. Wait a moment and try again."
            }
            Self::Rejected { .. } => {
                "The AI provider rejected the request. Check that QUERYMIND_AI_MODEL names a model your account can use."
            }
            Self::Unavailable { .. } => {
                "The AI provider is having problems right now. Please try again later."
            }
            Self::ResponseTooLarge | Self::InvalidResponse(_) | Self::Truncated => {
                "The AI provider sent an answer QueryMind could not use. Please try again."
            }
            Self::Refused(_) => "The model declined to answer this question.",
        }
    }
}

impl AiClient {
    /// Builds a client from the settings, or returns `Ok(None)` when no API
    /// key is configured (AI features are then shown as unavailable).
    pub fn from_settings(settings: &AiSettings) -> Result<Option<Self>, reqwest::Error> {
        let Some(api_key) = settings.api_key.clone() else {
            return Ok(None);
        };
        let http = reqwest::Client::builder()
            .timeout(settings.timeout)
            .connect_timeout(settings.timeout.min(Duration::from_secs(10)))
            // Never follow redirects: the request carries the API key and
            // should only ever go to the configured endpoint.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("querymind/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Some(Self {
            http,
            endpoint: chat_endpoint(&settings.base_url),
            model: settings.model.clone(),
            api_key,
        }))
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Sends the prompt and returns the model's reply text.
    ///
    /// The model is asked for a JSON object (`response_format`), but the
    /// text is returned as-is: the caller must still treat it as
    /// untrusted and validate it.
    pub async fn complete(&self, request: ChatRequest<'_>) -> Result<String, AiError> {
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": request.system },
                { "role": "user", "content": request.user },
            ],
            "response_format": { "type": "json_object" },
        });

        let response = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(self.api_key.expose())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(transport_error)?;

        let status = response.status();
        let bytes = read_limited(response).await?;

        if !status.is_success() {
            let message = self.redact(&provider_error_message(&bytes));
            return Err(status_error(status, message));
        }
        parse_completion(&bytes)
    }

    /// Removes the API key from text that is about to be logged, in case a
    /// provider echoes it back in an error message.
    fn redact(&self, text: &str) -> String {
        let key = self.api_key.expose();
        if key.len() >= 4 {
            text.replace(key, "[redacted]")
        } else {
            text.to_owned()
        }
    }
}

/// `https://host/v1` + `chat/completions`. A trailing slash is added first
/// so `Url::join` appends rather than replacing the last path segment.
fn chat_endpoint(base: &Url) -> Url {
    let mut base = base.clone();
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    // Joining a fixed relative path onto a valid http(s) URL cannot fail.
    base.join("chat/completions").unwrap_or(base)
}

fn transport_error(err: reqwest::Error) -> AiError {
    if err.is_timeout() {
        AiError::Timeout
    } else {
        // `without_url` keeps the endpoint out of the message; only the
        // reason (DNS failure, connection refused, TLS error...) remains.
        AiError::Network(err.without_url().to_string())
    }
}

/// Reads the body in chunks, giving up once it exceeds the size limit,
/// so a misbehaving server can't make us buffer gigabytes.
async fn read_limited(mut response: reqwest::Response) -> Result<Vec<u8>, AiError> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(AiError::ResponseTooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(AiError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn status_error(status: StatusCode, message: String) -> AiError {
    let code = status.as_u16();
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => AiError::Unauthorized {
            status: code,
            message,
        },
        StatusCode::TOO_MANY_REQUESTS => AiError::RateLimited { message },
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => AiError::Timeout,
        s if s.is_server_error() => AiError::Unavailable {
            status: code,
            message,
        },
        _ => AiError::Rejected {
            status: code,
            message,
        },
    }
}

/// Pulls `error.message` out of an OpenAI-style error body, falling back
/// to the start of the raw body. Always truncated.
fn provider_error_message(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        message: String,
    }

    let text = match serde_json::from_slice::<ErrorBody>(body) {
        Ok(parsed) => parsed.error.message,
        Err(_) => String::from_utf8_lossy(body).into_owned(),
    };
    truncate_chars(text.trim(), MAX_LOGGED_ERROR_CHARS)
}

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// Extracts the reply text from a successful Chat Completions response.
fn parse_completion(body: &[u8]) -> Result<String, AiError> {
    #[derive(Deserialize)]
    struct Completion {
        choices: Vec<Choice>,
    }
    #[derive(Deserialize)]
    struct Choice {
        message: Message,
        finish_reason: Option<String>,
    }
    #[derive(Deserialize)]
    struct Message {
        content: Option<String>,
        refusal: Option<String>,
    }

    let completion: Completion = serde_json::from_slice(body)
        .map_err(|err| AiError::InvalidResponse(format!("not a chat completion: {err}")))?;
    let choice = completion
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| AiError::InvalidResponse("no choices returned".into()))?;

    if let Some(refusal) = choice.message.refusal.filter(|r| !r.trim().is_empty()) {
        return Err(AiError::Refused(truncate_chars(
            &refusal,
            MAX_LOGGED_ERROR_CHARS,
        )));
    }
    if choice.finish_reason.as_deref() == Some("length") {
        return Err(AiError::Truncated);
    }
    match choice.message.content {
        Some(content) if !content.trim().is_empty() => Ok(content),
        _ => Err(AiError::InvalidResponse("empty message content".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_to_base_path() {
        let url = |s: &str| chat_endpoint(&Url::parse(s).unwrap()).to_string();
        assert_eq!(
            url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            url("http://localhost:11434"),
            "http://localhost:11434/chat/completions"
        );
    }

    #[test]
    fn parses_message_content() {
        let body = br#"{"choices":[{"message":{"role":"assistant","content":"{\"status\":\"sql\"}"},"finish_reason":"stop"}]}"#;
        assert_eq!(parse_completion(body).unwrap(), r#"{"status":"sql"}"#);
    }

    type Check = fn(&AiError) -> bool;

    #[test]
    fn rejects_unusable_completions() {
        let cases: [(&[u8], Check); 5] = [
            (b"not json", |e| matches!(e, AiError::InvalidResponse(_))),
            (br#"{"choices":[]}"#, |e| matches!(e, AiError::InvalidResponse(_))),
            (
                br#"{"choices":[{"message":{"content":"  "},"finish_reason":"stop"}]}"#,
                |e| matches!(e, AiError::InvalidResponse(_)),
            ),
            (
                br#"{"choices":[{"message":{"content":"{\"sql\":"},"finish_reason":"length"}]}"#,
                |e| matches!(e, AiError::Truncated),
            ),
            (
                br#"{"choices":[{"message":{"content":null,"refusal":"I can't help"},"finish_reason":"stop"}]}"#,
                |e| matches!(e, AiError::Refused(_)),
            ),
        ];
        for (body, expected) in cases {
            let err = parse_completion(body).unwrap_err();
            assert!(
                expected(&err),
                "{err:?} for {}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn maps_status_codes() {
        let e = |code: u16| status_error(StatusCode::from_u16(code).unwrap(), String::new());
        assert!(matches!(e(401), AiError::Unauthorized { .. }));
        assert!(matches!(e(403), AiError::Unauthorized { .. }));
        assert!(matches!(e(429), AiError::RateLimited { .. }));
        assert!(matches!(e(504), AiError::Timeout));
        assert!(matches!(e(500), AiError::Unavailable { .. }));
        assert!(matches!(e(503), AiError::Unavailable { .. }));
        assert!(matches!(e(400), AiError::Rejected { .. }));
        assert!(matches!(e(404), AiError::Rejected { .. }));
    }

    #[test]
    fn extracts_and_truncates_provider_errors() {
        let body = br#"{"error":{"message":"The model `nope` does not exist","type":"invalid_request_error"}}"#;
        assert_eq!(
            provider_error_message(body),
            "The model `nope` does not exist"
        );
        let long = "x".repeat(1000);
        let msg = provider_error_message(long.as_bytes());
        assert_eq!(msg.chars().count(), MAX_LOGGED_ERROR_CHARS + 1);
    }

    #[test]
    fn user_messages_never_contain_provider_text() {
        let err = AiError::Unauthorized {
            status: 401,
            message: "Incorrect API key provided: sk-abc".into(),
        };
        assert!(!err.user_message().contains("sk-abc"));
    }
}
