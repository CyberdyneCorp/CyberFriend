//! Real HTTP servers on this machine: MCP servers of each shape, and a token issuer.
use std::{
    borrow::Cow,
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService,
        session::{local::LocalSessionManager, never::NeverSessionManager},
    },
};
use serde_json::{Value, json};

use super::support::arguments;

/// One request as a server saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: Method,
    pub authorization: Option<String>,
    pub session: Option<String>,
    pub referer: Option<String>,
}

/// Who may pass, and what everybody else is told.
#[derive(Clone, Default)]
pub struct Door {
    accepted: Option<Arc<Mutex<BTreeSet<String>>>>,
    challenge: bool,
}

impl Door {
    /// Any request passes.
    pub fn open() -> Self {
        Self::default()
    }

    /// 401 for any bearer not listed. With `challenge` the refusal has a `WWW-Authenticate` header,
    /// which repeats the refused bearer, as does the body: a server may be that careless.
    pub fn accepting<const N: usize>(bearers: [&str; N], challenge: bool) -> Self {
        let accepted = bearers.map(|bearer| format!("Bearer {bearer}")).into();
        Self {
            accepted: Some(Arc::new(Mutex::new(accepted))),
            challenge,
        }
    }

    /// Stops accepting a bearer.
    pub fn revoke(&self, bearer: &str) {
        let accepted = self.accepted.as_ref().unwrap();
        accepted.lock().unwrap().remove(&format!("Bearer {bearer}"));
    }

    fn refuses(&self, authorization: Option<&String>) -> bool {
        self.accepted.as_ref().is_some_and(|accepted| {
            !authorization.is_some_and(|sent| accepted.lock().unwrap().contains(sent))
        })
    }
}

/// A listening server. It stops with the test's runtime.
pub struct Served {
    pub origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Served {
    pub fn mcp(&self) -> String {
        format!("{}/mcp", self.origin)
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// The `Authorization` of every request so far.
    pub fn authorizations(&self) -> Vec<Option<String>> {
        let seen = self.seen();
        seen.into_iter().map(|seen| seen.authorization).collect()
    }
}

fn read(request: &Request) -> Seen {
    let header = |name: &str| {
        let values = request.headers().get_all(name).iter();
        let values: Vec<_> = values.map(|value| value.to_str().unwrap()).collect();
        (!values.is_empty()).then(|| values.join(" and "))
    };
    Seen {
        method: request.method().clone(),
        authorization: header(AUTHORIZATION.as_str()),
        session: header("mcp-session-id"),
        referer: header("referer"),
    }
}

type Gate = (Door, Arc<Mutex<Vec<Seen>>>);

async fn gate(State((door, seen)): State<Gate>, request: Request, next: Next) -> Response {
    let read = read(&request);
    let authorization = read.authorization.clone();
    seen.lock().unwrap().push(read);
    if !door.refuses(authorization.as_ref()) {
        return next.run(request).await;
    }
    let echoed = authorization.unwrap_or_default();
    let body = Json(json!({"code": "auth", "sent": echoed}));
    let mut refusal = (StatusCode::UNAUTHORIZED, body).into_response();
    if door.challenge {
        let challenge = format!("Bearer error=\"invalid_token\", error_description=\"{echoed}\"");
        let headers = refusal.headers_mut();
        headers.insert("www-authenticate", challenge.parse().unwrap());
    }
    refusal
}

pub async fn serve(app: Router, door: Door) -> Served {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::<Mutex<Vec<Seen>>>::default();
    let app = app.layer(middleware::from_fn_with_state((door, seen.clone()), gate));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Served { origin, seen }
}

/// An MCP server built with the SDK.
#[derive(Clone)]
struct Probe {
    versions: &'static [ProtocolVersion],
}

fn definitions() -> Vec<Tool> {
    let schema = |value: Value| Arc::new(arguments(value));
    let nothing = || schema(json!({"type": "object", "properties": {}}));
    vec![
        Tool::new(
            "search_issues",
            "Search issues by text",
            schema(json!({
                "type": "object",
                "properties": {"q": {"type": "string"}},
                "required": ["q"],
            })),
        )
        .with_annotations(ToolAnnotations::new().read_only(true)),
        Tool::new(
            "close_issue",
            "Close an issue",
            schema(json!({"type": "object", "properties": {"number": {"type": "integer"}}})),
        ),
        Tool::new("intel_server_info", "CyberWealth server version", nothing()),
        Tool::new("my_context", "who this key acts for", nothing()),
        Tool::new("broken", "Always fails", nothing()),
    ]
}

/// What a tool of the probe answers, in the wire's own form.
fn answer(name: &str, sent: &Value) -> Value {
    let text = |text: String| json!([{"type": "text", "text": text}]);
    match name {
        "search_issues" => json!({"content": [
            {"type": "text", "text": format!("issue matching {}", sent["q"].as_str().unwrap())},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"},
            {"type": "text", "text": "second line"},
        ]}),
        "close_issue" => json!({"content": text(format!("closed {}", sent["number"]))}),
        "intel_server_info" => json!({"content": text("CyberWealth MCP 1.0".into())}),
        "my_context" => json!({
            "content": text("Household: Silva".into()),
            "structuredContent": {"visibility": "personal", "household": "Silva"},
        }),
        _ => json!({"content": text("boom".into()), "isError": true}),
    }
}

impl ServerHandler for Probe {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.versions.into()
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(definitions()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let sent = Value::Object(request.arguments.unwrap_or_default());
        let answer = answer(&request.name, &sent);
        let blocks: Vec<ContentBlock> = serde_json::from_value(answer["content"].clone()).unwrap();
        let mut result = CallToolResult::success(blocks);
        result.structured_content = answer.get("structuredContent").cloned();
        result.is_error = Some(answer["isError"] == true);
        Ok(result.into())
    }
}

/// As Mnemosyne is served: no session, plain JSON, 405 to GET.
pub fn stateless() -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let probe = Probe {
        versions: ProtocolVersion::KNOWN_VERSIONS,
    };
    let sessions = Arc::new(NeverSessionManager::default());
    let service = StreamableHttpService::new(move || Ok(probe.clone()), sessions, config);
    Router::new().route_service("/mcp", service)
}

/// A server of the revisions before `2026-07-28`: a session, and answers as event streams.
pub fn with_sessions() -> Router {
    let probe = Probe {
        versions: &[ProtocolVersion::V_2025_06_18, ProtocolVersion::V_2025_11_25],
    };
    let service = StreamableHttpService::new(
        move || Ok(probe.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    Router::new().route_service("/mcp", service)
}

/// A stateless server written by hand to the 2025 revision, which knows `initialize` and not
/// `server/discover`. It shares no code with the client under test.
pub fn stateless_2025() -> Router {
    Router::new().route("/mcp", post(answer_2025))
}

/// As [`stateless_2025`], but with a session, and answering 400 to a request without it: what a server
/// with sessions says to a client that starts with `server/discover`.
pub fn strict_sessions(refusal: &'static str) -> Router {
    const SESSION: (&str, &str) = ("mcp-session-id", "session-1");
    let answer = move |headers: HeaderMap, body: Bytes| async move {
        let message: Value = serde_json::from_slice(&body).unwrap();
        let starting = message["method"] == "initialize";
        if !starting && headers.get(SESSION.0).is_none_or(|id| id != SESSION.1) {
            let kind = if refusal.starts_with('{') {
                "application/json"
            } else {
                "text/plain"
            };
            return (StatusCode::BAD_REQUEST, [("content-type", kind)], refusal).into_response();
        }
        ([SESSION], answer_2025(body).await).into_response()
    };
    Router::new().route("/mcp", post(answer).delete(|| async { StatusCode::OK }))
}

async fn answer_2025(body: Bytes) -> Response {
    let message: Value = serde_json::from_slice(&body).unwrap();
    let Some(id) = message.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = &message["params"];
    let result = match message["method"].as_str().unwrap() {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "probe", "version": "1"},
        }),
        "tools/list" => json!({"tools": definitions()}),
        "tools/call" => answer(params["name"].as_str().unwrap(), &params["arguments"]),
        _ => {
            let error = json!({"code": -32601, "message": "Method not found"});
            return Json(json!({"jsonrpc": "2.0", "id": id, "error": error})).into_response();
        }
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

/// Knows the handshake, and answers any `method` in `failing` with an error that repeats the bearer.
pub fn repeating(failing: &'static [&'static str]) -> Router {
    let answer = move |headers: HeaderMap, body: Bytes| async move {
        let message: Value = serde_json::from_slice(&body).unwrap();
        if !failing.contains(&message["method"].as_str().unwrap()) {
            return answer_2025(body).await;
        }
        let sent = headers
            .get(AUTHORIZATION)
            .map(|sent| sent.to_str().unwrap());
        let error = json!({"code": -32000, "message": sent, "data": sent});
        Json(json!({"jsonrpc": "2.0", "id": message["id"], "error": error})).into_response()
    };
    Router::new().route("/mcp", post(answer))
}

/// A server whose every answer is `status`, sending the client to `location`.
pub fn redirecting(status: StatusCode, location: String) -> Router {
    Router::new().fallback(any(move || {
        let location = location.clone();
        async move { (status, [("location", location)]) }
    }))
}

/// Discovery and a token endpoint that hands out numbered tokens.
pub struct Issuer {
    pub expires_in: Option<Value>,
    pub refuse: bool,
    pub methods: Vec<&'static str>,
    /// What discovery says instead of the issuer's own origin.
    pub named: Option<&'static str>,
    /// Answers the token endpoint with a redirect to here.
    pub redirect: Option<String>,
}

impl Default for Issuer {
    fn default() -> Self {
        Self {
            expires_in: Some(json!(3600)),
            refuse: false,
            methods: vec!["client_secret_basic", "client_secret_post"],
            named: None,
            redirect: None,
        }
    }
}

/// The form and the `Authorization` of one token request.
pub type Grant = (Vec<(String, String)>, Option<String>);

pub struct ServedIssuer {
    pub served: Served,
    grants: Arc<Mutex<Vec<Grant>>>,
}

impl ServedIssuer {
    pub fn origin(&self) -> &str {
        &self.served.origin
    }

    pub fn grants(&self) -> Vec<Grant> {
        self.grants.lock().unwrap().clone()
    }
}

impl Issuer {
    pub async fn serve(self) -> ServedIssuer {
        let grants = Arc::<Mutex<Vec<Grant>>>::default();
        let issuer = Arc::new(self);
        let discovery = {
            let issuer = issuer.clone();
            move |headers: HeaderMap| async move {
                let own = format!("http://{}", headers["host"].to_str().unwrap());
                Json(json!({
                    "issuer": issuer.named.unwrap_or(&own),
                    "token_endpoint": format!("{own}/api/v1/auth/oauth2/token"),
                    "token_endpoint_auth_methods_supported": issuer.methods,
                }))
            }
        };
        let recorded = grants.clone();
        let token = move |headers: HeaderMap, body: Bytes| async move {
            let form = url::form_urlencoded::parse(&body).into_owned().collect();
            let authorization = headers.get(AUTHORIZATION);
            let authorization = authorization.map(|value| value.to_str().unwrap().to_owned());
            let number = {
                let mut grants = recorded.lock().unwrap();
                grants.push((form, authorization));
                grants.len()
            };
            issuer.token(number)
        };
        let app = Router::new()
            .route("/.well-known/openid-configuration", any(discovery))
            .route("/api/v1/auth/oauth2/token", post(token));
        let served = serve(app, Door::open()).await;
        ServedIssuer { served, grants }
    }

    fn token(&self, number: usize) -> Response {
        if let Some(location) = &self.redirect {
            let headers = [("location", location.clone())];
            return (StatusCode::TEMPORARY_REDIRECT, headers).into_response();
        }
        if self.refuse {
            let refusal = Json(json!({"error": "invalid_client"}));
            return (StatusCode::UNAUTHORIZED, refusal).into_response();
        }
        let mut body = json!({"access_token": format!("token-{number}"), "token_type": "Bearer"});
        if let Some(lifetime) = &self.expires_in {
            body["expires_in"] = lifetime.clone();
        }
        Json(body).into_response()
    }
}
