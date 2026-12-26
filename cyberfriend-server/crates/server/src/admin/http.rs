//! The console's requests and responses.
//!
//! A request is resolved to its route once (see `routing`), and the guards and the handlers read the
//! same [`Request`]. Who is acting is a field of it that only the guards write: no header, query
//! parameter or body field can name a principal.
use std::{
    borrow::Cow,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    response::Response,
};
use chrono::Utc;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::Serialize;
use serde_json::{Value, ser::Formatter};

use super::{
    auth::{Principal, Unauthenticated},
    handlers::support::Refused,
    user::service::UserPrincipal,
};

/// More than any form or settings value holds. `POST /link` is read before anybody is known.
const MAX_BODY_BYTES: usize = 2 << 20;

pub struct Request {
    pub method: Method,
    /// Percent-decoded, once: the guards and the routes compare the same text.
    pub path: String,
    pub headers: HeaderMap,
    pub(super) params: Vec<(&'static str, String)>,
    pub(super) principal: Option<Principal>,
    pub(super) user: Option<Arc<UserPrincipal>>,
    raw_query: Option<String>,
    /// In a lock only because a body cannot be shared between threads, and a handler's future holds
    /// the request.
    body: Mutex<Body>,
}

impl Request {
    pub fn new(parts: Parts, body: Body) -> Self {
        let path = percent_decode_str(parts.uri.path()).decode_utf8_lossy();
        Self {
            path: path.into_owned(),
            method: parts.method,
            headers: parts.headers,
            params: Vec::new(),
            principal: None,
            user: None,
            raw_query: parts.uri.query().map(str::to_owned),
            body: Mutex::new(body),
        }
    }

    pub fn is_read(&self) -> bool {
        self.method == Method::GET || self.method == Method::HEAD
    }

    /// A part of the path the route names.
    pub fn param(&self, name: &str) -> &str {
        let found = self.params.iter().find(|(n, _)| *n == name);
        found.map_or("", |(_, value)| value)
    }

    /// A query parameter. Where it repeats, the last one counts.
    pub fn query(&self, name: &str) -> Option<String> {
        let query = self.raw_query.as_deref().unwrap_or_default();
        let pairs = url::form_urlencoded::parse(query.as_bytes());
        let named = pairs.filter(|(n, _)| n == name).last();
        named.map(|(_, value)| value.into_owned())
    }

    /// The body, once.
    pub async fn body(&mut self) -> Result<Bytes, Refused> {
        let body = self.body.get_mut().unwrap_or_else(PoisonError::into_inner);
        let body = std::mem::take(body);
        to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| {
            Refused::with_status(StatusCode::PAYLOAD_TOO_LARGE, "the body is too large")
        })
    }

    /// The principal the credential on this request established.
    pub fn principal(&self) -> Result<&Principal, Unauthenticated> {
        // Always there while the guard runs first. If it is ever removed, this fails closed instead
        // of recording a change with nobody's name against it.
        self.principal.as_ref().ok_or(Unauthenticated)
    }

    /// The account signed in on this `/me` request.
    pub fn user(&self) -> Result<Arc<UserPrincipal>, Unauthenticated> {
        self.user.clone().ok_or(Unauthenticated)
    }

    /// The path and query with another path, on the host the browser named.
    pub(super) fn url_with_path(&self, path: &str) -> String {
        let host = self.headers.get(header::HOST);
        let host = host.and_then(|h| h.to_str().ok()).unwrap_or_default();
        let query = self.raw_query.as_ref().map(|q| format!("?{q}"));
        format!("http://{host}{path}{}", query.unwrap_or_default())
    }
}

pub fn header_values(headers: &HeaderMap, name: impl header::AsHeaderName) -> Vec<&HeaderValue> {
    headers.get_all(name).iter().collect()
}

/// A header's bytes as characters. Invalid UTF-8 must not make one header read as another.
pub fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().map(|b| char::from(*b)).collect()
}

/// The one value of a cookie, or `None` when it is absent, empty or repeated.
///
/// Repeated is refused rather than resolved: whichever copy this reads, something in front of the
/// console might read the other.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut found = headers.get_all(header::COOKIE).iter().flat_map(|header| {
        let header = latin1(header);
        let pairs = header.split(';').filter_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            (key == name).then(|| value.trim().to_owned())
        });
        pairs.collect::<Vec<_>>()
    });
    let only = found.next()?;
    (found.next().is_none() && !only.is_empty()).then_some(only)
}

// --- responses -------------------------------------------------------------

/// JSON as the Python release wrote it: no spaces, and an exponent of at least two digits.
struct Compact;

impl Formatter for Compact {
    fn write_f64<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        value: f64,
    ) -> std::io::Result<()> {
        writer.write_all(cyberfriend_core::pyjson::float(value).as_bytes())
    }
}

fn compact(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut out, Compact,
        ))
        .expect("JSON values serialize into memory");
    out
}

pub fn content(status: StatusCode, media_type: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    let media_type = HeaderValue::from_static(media_type);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, media_type);
    response
}

pub fn json(status: StatusCode, body: &Value) -> Response {
    content(status, "application/json", compact(body))
}

pub fn html(status: StatusCode, body: impl Into<Cow<'static, str>>) -> Response {
    content(status, "text/html; charset=utf-8", body.into())
}

pub fn plain(status: StatusCode, body: &'static str) -> Response {
    content(status, "text/plain; charset=utf-8", body)
}

/// What a URL keeps as it is. Everything else is percent-encoded, so a `Location` stays one line.
const URL_KEEPS: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

pub fn redirect(status: StatusCode, url: &str) -> Response {
    let location = utf8_percent_encode(url, URL_KEEPS).to_string();
    let location = HeaderValue::try_from(location).expect("percent-encoded text is a header value");
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response.headers_mut().insert(header::LOCATION, location);
    response
}

pub fn no_store(response: Response) -> Response {
    with_header(response, header::CACHE_CONTROL, "no-store")
}

pub fn with_header(mut response: Response, name: HeaderName, value: &'static str) -> Response {
    let value = HeaderValue::from_static(value);
    response.headers_mut().insert(name, value);
    response
}

/// One of the console's cookies. All are `HttpOnly; Secure; Path=/`, which `__Host-` needs.
#[derive(Clone, Copy, Debug)]
pub struct Cookie {
    pub name: &'static str,
    pub same_site: &'static str,
}

impl Cookie {
    /// Sets the cookie to a value this process made: base64url text.
    pub fn set(self, response: &mut Response, value: &str, max_age: Option<i64>) {
        self.append(response, value, "", max_age);
    }

    pub fn clear(self, response: &mut Response) {
        let now = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
        self.append(response, "\"\"", &format!(" expires={now};"), Some(0));
    }

    fn append(self, response: &mut Response, value: &str, expires: &str, max_age: Option<i64>) {
        let Self { name, same_site } = self;
        let max_age = max_age.map(|seconds| format!(" Max-Age={seconds};"));
        let max_age = max_age.unwrap_or_default();
        let cookie = format!(
            "{name}={value};{expires} HttpOnly;{max_age} Path=/; SameSite={same_site}; Secure"
        );
        let cookie = HeaderValue::try_from(cookie).expect("cookie values are base64url");
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
}
