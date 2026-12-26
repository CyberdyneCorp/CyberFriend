//! Streamable HTTP to one server, carrying at most that server's credential.
//!
//! Every connection has an HTTP client of its own, and the credential is attached per request, never
//! as a default header. A redirect is followed only within the server's own origin, so neither
//! another server nor a redirect target can receive it.
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use http::{HeaderName, HeaderValue, StatusCode};
use reqwest::redirect::{Attempt, Policy};
use rmcp::{
    ClientServiceExt, RoleClient,
    model::{
        ClientCapabilities, ClientConfig, ClientJsonRpcMessage, Implementation, ProtocolVersion,
    },
    service::{ClientInitializeError, ClientLifecycleMode, RunningService},
    transport::{
        StreamableHttpClientTransport,
        streamable_http_client::{
            AuthRequiredError, SseError, StreamableHttpClient, StreamableHttpClientTransportConfig,
            StreamableHttpError, StreamableHttpPostResponse, StreamableHttpResponseLimits,
        },
    },
};
use sse_stream::Sse;
use url::Url;

use super::{config::ServerConfig, session::McpToolSession};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_REDIRECTS: usize = 10;

type Failed = StreamableHttpError<reqwest::Error>;

/// What authenticates the requests to one server.
#[async_trait]
pub(super) trait Credential: Send + Sync {
    async fn bearer(&self) -> anyhow::Result<String>;

    /// The server answered 401 to `bearer`. Whether the request is worth one more try.
    async fn rejected(&self, bearer: &str) -> bool;
}

/// Connects to `server` and completes the MCP handshake.
pub(super) async fn connect(
    server: &ServerConfig,
    credential: Option<Arc<dyn Credential>>,
) -> anyhow::Result<McpToolSession> {
    let http = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(Policy::custom(within_origin))
        // The target may carry an API key in its query.
        .referer(false)
        .build()?;
    let http = ServerHttp {
        http,
        credential,
        answered: Arc::default(),
    };
    let modern = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::LATEST],
        legacy_version: None,
    };
    let running = match handshake(server, &http, modern).await {
        // Not every server of the older revisions refuses the discovery of the newest one in a way
        // the SDK reads as "older": one with sessions answers 400, for want of a session. Any answer
        // but a 401 is worth the older handshake.
        Err(_) if http.answered.load(Ordering::SeqCst) => {
            handshake(server, &http, ClientLifecycleMode::Initialize).await?
        }
        connected => connected?,
    };
    Ok(McpToolSession::new(running))
}

/// The target, without its user information if a bearer takes that place: the HTTP client would send
/// both.
fn uri_of(server: &ServerConfig, with_bearer: bool) -> String {
    let Ok(mut url) = Url::parse(&server.target) else {
        return server.target.clone();
    };
    if with_bearer && url.has_authority() {
        // These fail for a URL without a host, which has no user information.
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    url.into()
}

type Running = RunningService<RoleClient, ClientConfig>;

async fn handshake(
    server: &ServerConfig,
    http: &ServerHttp,
    lifecycle: ClientLifecycleMode,
) -> anyhow::Result<Running> {
    let transport = StreamableHttpClientTransport::with_client(
        http.clone(),
        // A lost session loses the server, as every other transport error does.
        StreamableHttpClientTransportConfig::with_uri(uri_of(server, http.credential.is_some()))
            .reinit_on_expired_session(false),
    );
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("mcp", "0.1.0"),
    )
    .with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
    let connected = client.serve_with_lifecycle(transport, lifecycle).await;
    connected.map_err(|error| match error {
        ClientInitializeError::TransportError { .. }
        | ClientInitializeError::ConnectionClosed(_)
        | ClientInitializeError::NoCompatibleProtocolVersion { .. } => error.into(),
        // The others quote the server, which may repeat the bearer.
        _ => anyhow::anyhow!("the server did not complete the MCP handshake"),
    })
}

/// Follows a redirect only if it keeps the method and stays on the origin of the first request, or
/// upgrades that origin to HTTPS.
fn within_origin(attempt: Attempt<'_>) -> reqwest::redirect::Action {
    let keeps_method = matches!(
        attempt.status(),
        StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
    );
    let target = attempt.url();
    let same = attempt.previous().first().is_some_and(|first| {
        let upgraded = first.scheme() == "http"
            && target.scheme() == "https"
            && first.host() == target.host()
            && first.port().is_none()
            && target.port().is_none();
        first.origin() == target.origin() || upgraded
    });
    let bare = target.username().is_empty() && target.password().is_none();
    if keeps_method && same && bare && attempt.previous().len() <= MAX_REDIRECTS {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

/// The HTTP client of one connection.
#[derive(Clone)]
struct ServerHttp {
    http: reqwest::Client,
    credential: Option<Arc<dyn Credential>>,
    /// Whether the last request reached the server and was not refused for its credential.
    answered: Arc<AtomicBool>,
}

impl ServerHttp {
    async fn send<T, F>(&self, attempt: impl Fn(Option<String>) -> F) -> Result<T, Failed>
    where
        F: Future<Output = Result<T, Failed>>,
    {
        let sent = self.send_with_bearer(attempt).await;
        let answered = !sent.as_ref().is_err_and(never_answered);
        self.answered.store(answered, Ordering::SeqCst);
        sent.map_err(without_secrets)
    }

    /// Sends with this server's bearer, and once more if the credential has a better one after a 401.
    async fn send_with_bearer<T, F>(
        &self,
        attempt: impl Fn(Option<String>) -> F,
    ) -> Result<T, Failed>
    where
        F: Future<Output = Result<T, Failed>>,
    {
        let Some(credential) = &self.credential else {
            return attempt(None).await;
        };
        let bearer = bearer_of(credential.as_ref()).await?;
        let sent = attempt(Some(bearer.clone())).await;
        let refused = sent.as_ref().is_err_and(is_unauthorized);
        if !refused || !credential.rejected(&bearer).await {
            return sent;
        }
        attempt(Some(bearer_of(credential.as_ref()).await?)).await
    }
}

async fn bearer_of(credential: &dyn Credential) -> Result<String, Failed> {
    credential
        .bearer()
        .await
        .map_err(|error| std::io::Error::other(error).into())
}

/// The SDK gives a 401 three shapes: with a challenge, without one, and on the event stream.
fn is_unauthorized(error: &Failed) -> bool {
    match error {
        StreamableHttpError::AuthRequired(_) => true,
        StreamableHttpError::UnexpectedServerResponse(text) => text.starts_with("HTTP 401 "),
        StreamableHttpError::Client(error) => error.status() == Some(StatusCode::UNAUTHORIZED),
        _ => false,
    }
}

/// A network failure, a token that could not be had, or a 401: nothing the server said about MCP.
fn never_answered(error: &Failed) -> bool {
    match error {
        StreamableHttpError::Client(sent) => sent.status().is_none() || is_unauthorized(error),
        StreamableHttpError::Io(_) => true,
        _ => is_unauthorized(error),
    }
}

/// Drops what an error quotes: the target's URL, which may hold an API key, and whatever the server
/// wrote, which may repeat the bearer. The SDK logs these errors, and so do we.
fn without_secrets(error: Failed) -> Failed {
    match error {
        StreamableHttpError::Client(error) => StreamableHttpError::Client(error.without_url()),
        StreamableHttpError::AuthRequired(_) => {
            StreamableHttpError::AuthRequired(AuthRequiredError::new("<hidden>".into()))
        }
        StreamableHttpError::InsufficientScope(_) => {
            StreamableHttpError::UnexpectedServerResponse("HTTP 403 Forbidden".into())
        }
        StreamableHttpError::UnexpectedServerResponse(text) => {
            let summary = text.split(": ").next().unwrap_or_default().to_owned();
            StreamableHttpError::UnexpectedServerResponse(summary.into())
        }
        other => other,
    }
}

impl StreamableHttpClient for ServerHttp {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, Failed> {
        let limits = StreamableHttpResponseLimits::default();
        self.post_message_with_response_limits(
            uri,
            message,
            session_id,
            auth_header,
            custom_headers,
            limits,
        )
        .await
    }

    /// `_unused` is the SDK's own way to attach a bearer. Nothing sets it.
    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _unused: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, Failed> {
        self.send(|bearer| {
            self.http.post_message_with_response_limits(
                uri.clone(),
                message.clone(),
                session_id.clone(),
                bearer,
                custom_headers.clone(),
                limits,
            )
        })
        .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        _unused: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), Failed> {
        self.send(|bearer| {
            self.http.delete_session(
                uri.clone(),
                session_id.clone(),
                bearer,
                custom_headers.clone(),
            )
        })
        .await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failed> {
        let limits = StreamableHttpResponseLimits::default();
        self.get_stream_with_max_sse_event_size(
            uri,
            session_id,
            last_event_id,
            auth_header,
            custom_headers,
            limits.max_sse_event_size,
        )
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _unused: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failed> {
        self.send(|bearer| {
            self.http.get_stream_with_max_sse_event_size(
                uri.clone(),
                session_id.clone(),
                last_event_id.clone(),
                bearer,
                custom_headers.clone(),
                max_sse_event_size,
            )
        })
        .await
    }
}
