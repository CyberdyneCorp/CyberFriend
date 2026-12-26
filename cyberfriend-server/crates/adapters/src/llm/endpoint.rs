//! One OpenAI-compatible endpoint: where it is, its key, and how a request to it is retried.
//!
//! The Python release calls these endpoints through the vendor's SDK, which retries on its own
//! below the retries each adapter makes. Both levels are kept: a rate limit that lasts seconds is
//! waited out here, with the delay the server asks for, before an adapter sees an error.
//!
//! The key is written into a request header and nowhere else. An [`ApiError`] names the kind of
//! failure and never quotes the answer, which can repeat part of the key.
use std::{fmt, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use rand::Rng;
use serde_json::Value;
use tokio::time::sleep;

use crate::http::{HttpClient, HttpError, Request, Response};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
const QUICK_RETRIES: u32 = 2;
const FIRST_QUICK_DELAY: f64 = 0.5;
const LONGEST_QUICK_DELAY: f64 = 8.0;
/// A server that asks for a longer wait than this is not waited for.
const LONGEST_HINT: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    #[error("Request timed out.")]
    Timeout,
    #[error("Connection error.")]
    Connection,
    #[error("Error code: {0}")]
    Status(u16),
    #[error("the endpoint did not answer with the expected JSON")]
    Unreadable,
}

impl ApiError {
    /// The kind of failure, as the logs name it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Timeout => "APITimeoutError",
            Self::Connection => "APIConnectionError",
            Self::Unreadable => "APIResponseValidationError",
            Self::Status(400) => "BadRequestError",
            Self::Status(401) => "AuthenticationError",
            Self::Status(403) => "PermissionDeniedError",
            Self::Status(404) => "NotFoundError",
            Self::Status(409) => "ConflictError",
            Self::Status(422) => "UnprocessableEntityError",
            Self::Status(429) => "RateLimitError",
            Self::Status(500..) => "InternalServerError",
            Self::Status(_) => "APIStatusError",
        }
    }

    /// Whether an adapter asks again. An answer that cannot be read would be read the same way.
    pub fn may_pass(self) -> bool {
        self != Self::Unreadable
    }
}

impl From<HttpError> for ApiError {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Timeout => Self::Timeout,
            HttpError::Status(status) => Self::Status(status),
            HttpError::Json => Self::Unreadable,
            HttpError::Request(_) | HttpError::Connection(_) => Self::Connection,
        }
    }
}

/// The waits between an adapter's own attempts: one second, then twice as long each time.
pub(super) struct Backoff(Duration);

impl Backoff {
    pub(super) fn new() -> Self {
        Self(Duration::from_secs(1))
    }

    pub(super) async fn wait(&mut self) {
        sleep(self.0).await;
        self.0 *= 2;
    }
}

#[derive(Clone)]
pub struct Endpoint {
    http: Arc<dyn HttpClient>,
    base_url: String,
    api_key: String,
    timeout: Duration,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    pub fn new(http: Arc<dyn HttpClient>, base_url: &str, api_key: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// One attempt, authorized and bounded.
    pub(super) async fn send(&self, request: Request) -> Result<Response, HttpError> {
        let request = request
            .header("authorization", &format!("Bearer {}", self.api_key))?
            .timeout(self.timeout);
        self.http.send(request).await
    }

    /// The JSON answer to `body`, after the quick retries.
    pub(super) async fn post(&self, path: &str, body: &Value) -> Result<Value, ApiError> {
        let request = Request::post_json(&self.url(path), body)?;
        let mut retries = 0;
        loop {
            let answer = self.send(request.clone()).await;
            let Some(wait) = quick_retry(&answer).filter(|_| retries < QUICK_RETRIES) else {
                return Ok(answer?.successful()?.parse()?);
            };
            sleep(wait.unwrap_or_else(|| quick_delay(retries))).await;
            retries += 1;
        }
    }
}

/// Whether to ask again at once, and the wait the server asked for if it named one.
fn quick_retry(answer: &Result<Response, HttpError>) -> Option<Option<Duration>> {
    let Ok(response) = answer else {
        return Some(None);
    };
    let hint = retry_hint(response);
    if hint.is_some_and(|seconds| seconds > LONGEST_HINT) {
        return None;
    }
    let is_passing = match (header(response, "x-should-retry"), response.status) {
        (Some("true"), 300..) => true,
        (Some("false"), _) => false,
        (_, status) => matches!(status, 408 | 409 | 429 | 500..),
    };
    is_passing.then(|| hint.map(Duration::from_secs_f64))
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response.headers.get(name)?.to_str().ok()
}

/// The positive number of seconds the server asked to be left alone for.
fn retry_hint(response: &Response) -> Option<f64> {
    let number = |name| header(response, name).and_then(|text| text.trim().parse::<f64>().ok());
    let until = || {
        let date = DateTime::parse_from_rfc2822(header(response, "retry-after")?).ok()?;
        Some((date.with_timezone(&Utc) - Utc::now()).as_seconds_f64())
    };
    let seconds = number("retry-after-ms")
        .map(|milliseconds| milliseconds / 1000.0)
        .or_else(|| number("retry-after"))
        .or_else(until)?;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

fn quick_delay(retries: u32) -> Duration {
    let longest = (FIRST_QUICK_DELAY * f64::from(1 << retries)).min(LONGEST_QUICK_DELAY);
    let jitter = 1.0 - 0.25 * rand::thread_rng().r#gen::<f64>();
    Duration::from_secs_f64(longest * jitter)
}
