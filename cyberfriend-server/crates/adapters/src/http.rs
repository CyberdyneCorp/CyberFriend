//! Outbound HTTP, through one client that can be replaced.
//!
//! Everything that calls a provider takes an `Arc<dyn HttpClient>`: [`ReqwestClient`] in a process,
//! and in a test any closure from a [`Request`] to a [`Response`], which then answers for every
//! host without a network.
//!
//! Providers put API keys in URLs, headers and paths, so nothing here writes one out: the `Debug` of a
//! request and every [`HttpError`] name the host at most.
use std::{fmt, time::Duration};

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
pub use reqwest::{Method, Url};
use serde::{Serialize, de::DeserializeOwned};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("the request could not be built: {0}")]
    Request(&'static str),
    #[error("the request timed out")]
    Timeout,
    /// No answer arrived. The text comes from the client and holds no URL.
    #[error("{0}")]
    Connection(String),
    #[error("HTTP {0}")]
    Status(u16),
    #[error("the answer is not the expected JSON")]
    Json,
}

#[derive(Clone)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// How long this one may take, when it is less than the client allows.
    pub timeout: Option<Duration>,
}

impl Request {
    pub fn new(method: Method, url: &str) -> Result<Self, HttpError> {
        Ok(Self {
            method,
            url: Url::parse(url).map_err(|_| HttpError::Request("invalid URL"))?,
            headers: HeaderMap::new(),
            body: Vec::new(),
            timeout: None,
        })
    }

    pub fn get(url: &str) -> Result<Self, HttpError> {
        Self::new(Method::GET, url)
    }

    pub fn post_json(url: &str, body: &impl Serialize) -> Result<Self, HttpError> {
        let mut request =
            Self::new(Method::POST, url)?.header("content-type", "application/json")?;
        request.body = serde_json::to_vec(body).map_err(|_| HttpError::Request("invalid body"))?;
        Ok(request)
    }

    /// Adds to the query string, encoding both sides.
    pub fn query<K: AsRef<str>, V: AsRef<str>>(
        mut self,
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.url.query_pairs_mut().extend_pairs(pairs);
        self
    }

    pub fn header(mut self, name: &'static str, value: &str) -> Result<Self, HttpError> {
        let mut value =
            HeaderValue::from_str(value).map_err(|_| HttpError::Request("invalid header"))?;
        value.set_sensitive(true);
        self.headers.insert(HeaderName::from_static(name), value);
        Ok(self)
    }

    pub fn timeout(self, limit: Duration) -> Self {
        Self {
            timeout: Some(limit),
            ..self
        }
    }

    pub fn host(&self) -> &str {
        self.url.host_str().unwrap_or_default()
    }

    /// The value of a query parameter, decoded.
    pub fn param(&self, name: &str) -> Option<String> {
        let found = self.url.query_pairs().find(|(key, _)| key == name);
        found.map(|(_, value)| value.into_owned())
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.method, self.host())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
        }
    }

    pub fn json(status: u16, body: &serde_json::Value) -> Self {
        Self::new(status, body.to_string())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, HttpError> {
        serde_json::from_slice(&self.body).map_err(|_| HttpError::Json)
    }

    /// Anything but a 2xx is an error, a redirect included.
    pub fn successful(self) -> Result<Self, HttpError> {
        match self.status {
            200..300 => Ok(self),
            status => Err(HttpError::Status(status)),
        }
    }
}

#[async_trait]
pub trait HttpClient: Send + Sync {
    /// Sends one request. A status that says it failed is an answer, not an error.
    async fn send(&self, request: Request) -> Result<Response, HttpError>;
}

#[async_trait]
impl<F> HttpClient for F
where
    F: Fn(&Request) -> Result<Response, HttpError> + Send + Sync,
{
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        self(&request)
    }
}

/// The real network. Redirects are not followed: one would send the request, and the key it
/// carries, to a host nobody allowed.
pub struct ReqwestClient {
    client: reqwest::Client,
}

impl ReqwestClient {
    pub fn new(timeout: Duration, user_agent: Option<&str>) -> Result<Self, HttpError> {
        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(name) = user_agent {
            builder = builder.user_agent(name);
        }
        let client = builder.build().map_err(without_url)?;
        Ok(Self { client })
    }
}

fn without_url(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        return HttpError::Timeout;
    }
    HttpError::Connection(error.without_url().to_string())
}

#[async_trait]
impl HttpClient for ReqwestClient {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        let mut building = self
            .client
            .request(request.method, request.url)
            .headers(request.headers)
            .body(request.body);
        if let Some(limit) = request.timeout {
            building = building.timeout(limit);
        }
        let answer = building.send().await.map_err(without_url)?;
        Ok(Response {
            status: answer.status().as_u16(),
            headers: answer.headers().clone(),
            body: read_limited(answer, MAX_BODY_BYTES).await?,
        })
    }
}

/// Far above any answer we ask for. A provider gone wrong must not fill the memory.
const MAX_BODY_BYTES: usize = 32 << 20;

async fn read_limited(mut answer: reqwest::Response, limit: usize) -> Result<Vec<u8>, HttpError> {
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(without_url)? {
        if body.len() + chunk.len() > limit {
            let reason = format!("the answer is larger than {limit} bytes");
            return Err(HttpError::Connection(reason));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `text` without `secret`, for a message that may quote a URL. An empty secret hides nothing.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "***")
}
