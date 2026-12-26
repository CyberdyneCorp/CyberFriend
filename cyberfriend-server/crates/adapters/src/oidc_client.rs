//! What every client of an OpenID Connect issuer shares: how it authenticates, and how it sends.
//!
//! The console's sign-in and the account-provisioning adapter talk to the same kind of endpoints;
//! keeping the rules here means a fix reaches both.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    ClientBuilder, RequestBuilder,
    header::{AUTHORIZATION, HeaderValue},
    redirect,
};
use serde_json::{Map, Value};

/// The clock that ages cached keys and tokens. Injected, so a test can move it.
pub type Monotonic = Arc<dyn Fn() -> Instant + Send + Sync>;

pub fn system_monotonic() -> Monotonic {
    Arc::new(Instant::now)
}

/// The fields of a form request, in order.
pub type Form = Vec<(&'static str, String)>;

/// A complete answer of the issuer, whatever its status.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuerAnswer {
    pub status: u16,
    pub body: Vec<u8>,
}

impl IssuerAnswer {
    /// The body as a JSON object. The caller decides what anything else means.
    pub fn json_object(&self) -> Option<Map<String, Value>> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// The only way requests reach an issuer.
///
/// It never follows a redirect: a request carries the client secret or a token, and a redirect
/// would take them to a host nobody configured. Errors carry no URL.
#[derive(Clone, Debug)]
pub struct IssuerHttp(reqwest::Client);

impl IssuerHttp {
    /// `builder` is where a caller adds trust roots or a proxy. The rules above always apply on
    /// top of it, and `timeout` bounds each request as a whole.
    pub fn new(builder: ClientBuilder, timeout: Duration) -> reqwest::Result<Self> {
        builder
            .redirect(redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map(Self)
    }

    pub async fn get(&self, url: &str, bearer: Option<&str>) -> reqwest::Result<IssuerAnswer> {
        let request = self.0.get(url);
        send(match bearer {
            Some(token) => request.bearer_auth(token),
            None => request,
        })
        .await
    }

    pub async fn post_form(
        &self,
        url: &str,
        form: &Form,
        authorization: Option<HeaderValue>,
    ) -> reqwest::Result<IssuerAnswer> {
        let request = self.0.post(url).form(form);
        send(match authorization {
            Some(value) => request.header(AUTHORIZATION, value),
            None => request,
        })
        .await
    }

    pub async fn post_json(
        &self,
        url: &str,
        body: &Value,
        bearer: &str,
    ) -> reqwest::Result<IssuerAnswer> {
        send(self.0.post(url).bearer_auth(bearer).json(body)).await
    }
}

/// Far above any answer of an issuer. One that is cut off here is no valid JSON and is refused as such.
const MAX_BODY_BYTES: usize = 4 << 20;

async fn send(request: RequestBuilder) -> reqwest::Result<IssuerAnswer> {
    let answer = async {
        let mut response = request.send().await?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY_BYTES {
                break;
            }
        }
        Ok(IssuerAnswer { status, body })
    };
    answer.await.map_err(reqwest::Error::without_url)
}

/// `token_endpoint_auth_methods_supported`, keeping only the strings.
pub fn token_auth_methods(discovery: &Map<String, Value>) -> Vec<String> {
    let methods = discovery.get("token_endpoint_auth_methods_supported");
    let methods = methods.and_then(Value::as_array).into_iter().flatten();
    methods
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The token request's form and `Authorization` header: `client_secret_basic`, unless the issuer
/// offers only `client_secret_post`.
pub fn client_auth(
    mut form: Form,
    client_id: &str,
    client_secret: &str,
    methods: &[String],
) -> (Form, Option<HeaderValue>) {
    let offers = |method: &str| methods.iter().any(|offered| offered == method);
    if !offers("client_secret_basic") && offers("client_secret_post") {
        form.push(("client_id", client_id.to_owned()));
        form.push(("client_secret", client_secret.to_owned()));
        return (form, None);
    }
    // RFC 6749 2.3.1: form-encode each half before the Basic encoding.
    let pair = format!("{}:{}", quote(client_id), quote(client_secret));
    let mut header = HeaderValue::from_str(&format!("Basic {}", BASE64_STANDARD.encode(pair)))
        .expect("base64 is a valid header value");
    header.set_sensitive(true);
    (form, Some(header))
}

const RESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

/// Percent-encodes everything but the unreserved characters of RFC 3986.
fn quote(text: &str) -> String {
    utf8_percent_encode(text, RESERVED).to_string()
}

/// `endpoint` with `params` added to its query, spaces written as `+`.
pub fn with_query(endpoint: &str, params: &[(&str, &str)]) -> String {
    let separator = if endpoint.contains('?') { '&' } else { '?' };
    let query: Vec<String> = params
        .iter()
        .map(|(name, value)| format!("{}={}", quote(name), quote(value)).replace("%20", "+"))
        .collect();
    format!("{endpoint}{separator}{}", query.join("&"))
}
