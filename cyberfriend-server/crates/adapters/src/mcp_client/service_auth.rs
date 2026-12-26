//! A service identity for one federated server: CyberdyneAuth client credentials.
//!
//! Some servers refuse any request without a bearer. For a server given a credential, a token is
//! minted with the `client_credentials` grant, cached until shortly before it expires, and sent on
//! that server's MCP requests and nowhere else.
//!
//! Neither the client secret nor a token is logged: `Debug` hides them, and a refused grant is
//! reported by its OAuth `error` code alone.
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{RequestBuilder, Response, StatusCode, redirect::Policy};
use serde_json::{Map, Value};
use tokio::sync::Mutex;
use url::{Host, Url};

use super::{
    config::{ConfigurationError, ServerConfig, quoted},
    http::{self, Credential},
    session::{RemoteSessions, SessionFactory, ToolSession},
};

pub const ENV_PREFIX: &str = "FEDERATION_AUTH_";
pub const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
pub const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(300);
pub const TOKEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest first, so `_CLIENT_SECRET` is not read as a server named `X_CLIENT`.
const FIELDS: [&str; 5] = ["CLIENT_SECRET", "CLIENT_ID", "ISSUER", "AUDIENCE", "SCOPE"];
const REQUIRED: [&str; 3] = ["ISSUER", "CLIENT_ID", "CLIENT_SECRET"];

/// No token could be obtained. Degrades the server like any transport error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{server}: {reason}")]
pub struct ServiceTokenUnavailable {
    pub server: String,
    pub reason: String,
}

/// One server's CyberdyneAuth client.
#[derive(Clone, PartialEq, Eq)]
pub struct ServiceCredential {
    pub server: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub audience: Option<String>,
    pub scope: Option<String>,
}

impl fmt::Debug for ServiceCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceCredential")
            .field("server", &self.server)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("audience", &self.audience)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// `cyber-wealth` becomes `CYBER_WEALTH`: the `<NAME>` in `FEDERATION_AUTH_<NAME>_*`.
pub fn env_name(server: &str) -> String {
    server.to_uppercase().replace('-', "_")
}

/// `CYBERWEALTH_CLIENT_ID` becomes `CYBERWEALTH` and `CLIENT_ID`.
fn split_key(rest: &str) -> Option<(&str, &'static str)> {
    FIELDS.into_iter().find_map(|field| {
        let server = rest.strip_suffix(field)?.strip_suffix('_')?;
        (!server.is_empty()).then_some((server, field))
    })
}

/// Whether a secret may be sent there: HTTPS, or this machine.
pub fn is_secure(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(address)) => address == std::net::Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(address)) => address == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    };
    url.scheme() == "https" || (url.scheme() == "http" && local)
}

/// Scheme, host and port: the server an address reaches, whatever the path. `None` when it is not
/// the address of a server.
pub fn origin(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let port = url.port_or_known_default()?;
    Some(format!("{}://{host}:{port}", url.scheme()))
}

/// Every `FEDERATION_AUTH_*` credential, by server name.
///
/// Fails for a key naming no configured server, a half-written credential, or a bearer that would
/// travel over plain HTTP.
pub fn service_credentials(
    servers: &[ServerConfig],
    environ: impl IntoIterator<Item = (String, String)>,
) -> Result<BTreeMap<String, ServiceCredential>, ConfigurationError> {
    let mut found: BTreeMap<&str, (&ServerConfig, HashMap<&str, String>)> = BTreeMap::new();
    for (key, value) in environ {
        let value = cyberfriend_core::pytext::strip(&value);
        let Some(rest) = key.strip_prefix(ENV_PREFIX).filter(|_| !value.is_empty()) else {
            continue;
        };
        let named = split_key(rest).and_then(|(name, field)| {
            let server = servers.iter().find(|s| env_name(&s.name) == name)?;
            Some((server, field))
        });
        let Some((server, field)) = named else {
            return Err(ConfigurationError(format!(
                "{key} names no configured federation server; the form is \
                 {ENV_PREFIX}<SERVER>_ISSUER|_CLIENT_ID|_CLIENT_SECRET|_AUDIENCE|_SCOPE"
            )));
        };
        let (_, values) = found
            .entry(&server.name)
            .or_insert_with(|| (server, HashMap::new()));
        values.insert(field, value.to_owned());
    }
    found
        .into_values()
        .map(|(server, values)| Ok((server.name.clone(), credential(server, values)?)))
        .collect()
}

fn credential(
    server: &ServerConfig,
    mut values: HashMap<&str, String>,
) -> Result<ServiceCredential, ConfigurationError> {
    let name = quoted(&server.name);
    let missing: Vec<_> = REQUIRED
        .iter()
        .filter(|field| !values.contains_key(**field))
        .map(|field| format!("{ENV_PREFIX}{}_{field}", env_name(&server.name)))
        .collect();
    if !missing.is_empty() {
        let missing = missing.join(", ");
        return Err(ConfigurationError(format!(
            "service credential for {name} is missing {missing}"
        )));
    }
    let mut take = |field| values.remove(field);
    let credential = ServiceCredential {
        server: server.name.clone(),
        issuer: take("ISSUER").unwrap_or_default(),
        client_id: take("CLIENT_ID").unwrap_or_default(),
        client_secret: take("CLIENT_SECRET").unwrap_or_default(),
        audience: take("AUDIENCE"),
        scope: take("SCOPE"),
    };
    if !is_secure(&credential.issuer) {
        return Err(ConfigurationError(format!(
            "service credential for {name}: issuer is not https"
        )));
    }
    if !is_secure(&server.target) {
        return Err(ConfigurationError(format!(
            "server {name} has a service credential but its target is not https"
        )));
    }
    Ok(credential)
}

/// Time since some fixed moment. Injected, so a test can let a token expire.
pub type Monotonic = Arc<dyn Fn() -> Duration + Send + Sync>;

fn since_now() -> Monotonic {
    let start = Instant::now();
    Arc::new(move || start.elapsed())
}

struct Token {
    value: String,
    expires_at: Duration,
}

/// What the issuer's discovery document says about its token endpoint.
#[derive(Clone)]
struct Endpoint {
    url: String,
    /// The secret goes in the form and not in a Basic header.
    in_form: bool,
}

#[derive(Default)]
struct Minted {
    endpoint: Option<Endpoint>,
    token: Option<Token>,
}

/// Mints and caches one server's bearer. One fetch at a time.
pub struct ServiceTokenSource {
    credential: ServiceCredential,
    monotonic: Monotonic,
    minted: Mutex<Minted>,
}

impl fmt::Debug for ServiceTokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceTokenSource")
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

impl ServiceTokenSource {
    pub fn new(credential: ServiceCredential) -> Self {
        Self::with_monotonic(credential, since_now())
    }

    pub fn with_monotonic(credential: ServiceCredential, monotonic: Monotonic) -> Self {
        Self {
            credential,
            monotonic,
            minted: Mutex::default(),
        }
    }

    pub fn server(&self) -> &str {
        &self.credential.server
    }

    /// A token valid for at least the expiry margin, minted if needed.
    pub async fn bearer(&self) -> Result<String, ServiceTokenUnavailable> {
        let mut minted = self.minted.lock().await;
        let now = (self.monotonic)();
        if let Some(token) = minted.token.as_ref().filter(|t| now < t.expires_at) {
            return Ok(token.value.clone());
        }
        let (value, lifetime) = self.mint(&mut minted.endpoint).await?;
        let expires_at = (self.monotonic)() + lifetime.saturating_sub(EXPIRY_MARGIN);
        minted.token = Some(Token {
            value: value.clone(),
            expires_at,
        });
        Ok(value)
    }

    /// Drops `token` if it is still the cached one, because the server refused it.
    pub async fn invalidate(&self, token: &str) {
        let mut minted = self.minted.lock().await;
        if minted.token.as_ref().is_some_and(|t| t.value == token) {
            minted.token = None;
        }
    }

    fn unavailable(&self, reason: impl Into<String>) -> ServiceTokenUnavailable {
        ServiceTokenUnavailable {
            server: self.credential.server.clone(),
            reason: reason.into(),
        }
    }

    async fn mint(
        &self,
        known: &mut Option<Endpoint>,
    ) -> Result<(String, Duration), ServiceTokenUnavailable> {
        // A client of its own, which follows no redirect: the secret goes to the endpoint named by
        // the issuer and nowhere else.
        let http = reqwest::Client::builder()
            .connect_timeout(TOKEN_TIMEOUT)
            .read_timeout(TOKEN_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|_| self.unavailable("no HTTP client"))?;
        let endpoint = match known {
            Some(endpoint) => endpoint.clone(),
            None => known.insert(self.discover(&http).await?).clone(),
        };
        let response = self
            .send(self.grant(http.post(&endpoint.url), endpoint.in_form))
            .await?;
        let status = response.status();
        let body = json(response).await;
        if status != StatusCode::OK {
            let code = match body.get("error") {
                Some(Value::String(code)) => code.clone(),
                _ => format!("http {}", status.as_u16()),
            };
            tracing::warn!(
                server = self.server(),
                error = code,
                "federation.service_token.refused"
            );
            return Err(self.unavailable(format!("token refused ({code})")));
        }
        self.token_of(&body)
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, ServiceTokenUnavailable> {
        let sent = request.send().await;
        sent.map_err(|_| self.unavailable("issuer unreachable"))
    }

    async fn discover(&self, http: &reqwest::Client) -> Result<Endpoint, ServiceTokenUnavailable> {
        let issuer = self.credential.issuer.trim_end_matches('/');
        let document = json(
            self.send(http.get(format!("{issuer}{DISCOVERY_PATH}")))
                .await?,
        )
        .await;
        let text = |name: &str| document.get(name).and_then(Value::as_str);
        if text("issuer").map(|named| named.trim_end_matches('/')) != Some(issuer) {
            return Err(self.unavailable("discovery names a different issuer"));
        }
        let Some(url) = text("token_endpoint").filter(|url| is_secure(url)) else {
            return Err(self.unavailable("discovery has no usable token endpoint"));
        };
        let methods = document.get("token_endpoint_auth_methods_supported");
        let offers = |method: &str| {
            let offered = methods.and_then(Value::as_array);
            offered.is_some_and(|offered| offered.iter().any(|m| m == method))
        };
        Ok(Endpoint {
            url: url.to_owned(),
            in_form: offers("client_secret_post") && !offers("client_secret_basic"),
        })
    }

    /// The grant: `client_secret_basic`, unless only `_post` is offered.
    fn grant(&self, request: RequestBuilder, in_form: bool) -> RequestBuilder {
        let ServiceCredential {
            client_id,
            client_secret,
            audience,
            scope,
            ..
        } = &self.credential;
        let mut form = vec![("grant_type", "client_credentials")];
        for (name, value) in [("audience", audience), ("scope", scope)] {
            if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
                form.push((name, value));
            }
        }
        if in_form {
            form.push(("client_id", client_id));
            form.push(("client_secret", client_secret));
            return request.form(&form);
        }
        // RFC 6749 2.3.1: each half is form-encoded before the Basic encoding.
        let pair = format!("{}:{}", percent(client_id), percent(client_secret));
        let mut basic = http_header(&format!("Basic {}", STANDARD.encode(pair)));
        basic.set_sensitive(true);
        request.header("Authorization", basic).form(&form)
    }

    fn token_of(
        &self,
        body: &Map<String, Value>,
    ) -> Result<(String, Duration), ServiceTokenUnavailable> {
        let text = |name: &str| body.get(name).and_then(Value::as_str);
        let Some(token) = text("access_token").filter(|token| !token.is_empty()) else {
            return Err(self.unavailable("token response has no access_token"));
        };
        if !text("token_type").is_some_and(|kind| kind.eq_ignore_ascii_case("bearer")) {
            return Err(self.unavailable("token response is not a bearer token"));
        }
        let lifetime = match body.get("expires_in").and_then(Value::as_f64) {
            // Out of range means negative, which has expired, or longer than anything runs.
            Some(seconds) => {
                Duration::try_from_secs_f64(seconds.clamp(0.0, 1e9)).unwrap_or(DEFAULT_LIFETIME)
            }
            None => DEFAULT_LIFETIME,
        };
        Ok((token.to_owned(), lifetime))
    }
}

/// Base64 and ASCII letters are always a valid header value.
fn http_header(value: &str) -> reqwest::header::HeaderValue {
    reqwest::header::HeaderValue::from_str(value).expect("an ASCII header value")
}

/// `urllib.parse.quote(text, safe="")`.
fn percent(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The object in the body, or an empty one: both callers then report what they miss.
async fn json(response: Response) -> Map<String, Value> {
    match response.json().await {
        Ok(Value::Object(body)) => body,
        _ => Map::new(),
    }
}

/// The bearer on each request of one connection. After a 401 it is minted again, once.
struct ServiceBearer(Arc<ServiceTokenSource>);

#[async_trait]
impl Credential for ServiceBearer {
    async fn bearer(&self) -> anyhow::Result<String> {
        Ok(self.0.bearer().await?)
    }

    async fn rejected(&self, bearer: &str) -> bool {
        tracing::info!(
            server = self.0.server(),
            "federation.service_token.rejected"
        );
        self.0.invalidate(bearer).await;
        true
    }
}

/// Opens credentialled servers with their own bearer, and others via `fallback`.
pub struct AuthenticatedSessions {
    sources: HashMap<String, Arc<ServiceTokenSource>>,
    fallback: Arc<dyn SessionFactory>,
}

impl AuthenticatedSessions {
    pub fn new(sources: impl IntoIterator<Item = Arc<ServiceTokenSource>>) -> Self {
        Self::with_fallback(sources, Arc::new(RemoteSessions))
    }

    pub fn with_fallback(
        sources: impl IntoIterator<Item = Arc<ServiceTokenSource>>,
        fallback: Arc<dyn SessionFactory>,
    ) -> Self {
        Self {
            sources: sources
                .into_iter()
                .map(|source| (source.server().to_owned(), source))
                .collect(),
            fallback,
        }
    }
}

#[async_trait]
impl SessionFactory for AuthenticatedSessions {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        let Some(source) = self.sources.get(&server.name) else {
            return self.fallback.open(server).await;
        };
        let bearer = Arc::new(ServiceBearer(source.clone()));
        Ok(Arc::new(http::connect(server, Some(bearer)).await?))
    }
}
