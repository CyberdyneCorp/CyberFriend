//! The served application: MCP over HTTP, plus health and readiness.
//!
//! Health lives on the port of the tools because that is the only port the orchestrator is given,
//! and it needs no credential because a probe holds none and learns no message content.
//!
//! What a person puts into their client:
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "chatmemory": {
//!       "type": "http",
//!       "url": "https://chatmemory.example.com/mcp",
//!       "headers": { "Authorization": "Bearer cfm_..." }
//!     }
//!   }
//! }
//! ```
//!
//! The token is the whole identity. There is no field for a viewer, and adding one changes nothing.
use std::sync::Arc;

use axum::{
    Router,
    extract::Request,
    http::{
        HeaderValue, StatusCode,
        header::{ALLOW, HOST, LOCATION},
    },
    response::{IntoResponse, Response},
    routing::any,
};
use cyberfriend_core::ports::store::SearchBackend;

use super::{
    auth::{Authenticator, require_credential},
    tools::Tools,
    transport::Transport,
};
use crate::health::{self, HealthReport, HealthState, ReadinessCheck};

pub const MCP_PATH: &str = "/mcp";
pub const HEALTH_PATHS: [&str; 2] = ["/health", "/ready"];

/// What the application is built from: the retrieval port and an authenticator rather than a
/// database, so tests serve the same wiring over fakes.
pub struct Served {
    pub search: Arc<dyn SearchBackend>,
    pub authenticator: Authenticator,
    pub guild_id: i64,
    pub state: HealthState,
    pub readiness: ReadinessCheck,
    /// The `Host` headers to accept. Empty accepts any: the check defends a server on somebody's
    /// own machine against a page in their browser, while this one is published behind a proxy and
    /// guarded by the token. A list guessed wrong refuses every request.
    pub allowed_hosts: Vec<String>,
}

impl Served {
    /// Ready and connected, on any host.
    pub fn new(
        search: Arc<dyn SearchBackend>,
        authenticator: Authenticator,
        guild_id: i64,
    ) -> Self {
        let connected = HealthReport {
            gateway_connected: true,
            ..HealthReport::default()
        };
        Self {
            search,
            authenticator,
            guild_id,
            state: HealthState::new(connected),
            readiness: Arc::new(|| Box::pin(std::future::ready(true))),
            allowed_hosts: Vec::new(),
        }
    }
}

pub fn build_app(served: Served) -> Router {
    let tools = Tools::new(served.search, served.guild_id);
    let transport = Transport::new(tools, &served.allowed_hosts);
    let answer = move |request: Request| {
        let transport = transport.clone();
        async move { transport.answer(request).await }
    };
    let app = health::build_app(served.state, Some(served.readiness))
        .method_not_allowed_fallback(method_not_allowed)
        .route(MCP_PATH, any(answer))
        .fallback(elsewhere);
    require_credential(app, served.authenticator)
}

async fn method_not_allowed() -> Response {
    let allow = [(ALLOW, "GET, HEAD")];
    (StatusCode::METHOD_NOT_ALLOWED, allow, "Method Not Allowed").into_response()
}

/// A path with a slash too many is sent to the right one, as clients in use may rely on.
async fn elsewhere(request: Request) -> Response {
    let path = request.uri().path().trim_end_matches('/');
    let is_known = path == MCP_PATH || HEALTH_PATHS.contains(&path);
    if !is_known {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    let host = request
        .headers()
        .get(HOST)
        .and_then(|host| host.to_str().ok());
    let base = host
        .map(|host| format!("http://{host}"))
        .unwrap_or_default();
    let query = request.uri().query();
    let query = query.map(|query| format!("?{query}")).unwrap_or_default();
    match HeaderValue::from_str(&format!("{base}{path}{query}")) {
        Ok(target) => (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, target)]).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}
