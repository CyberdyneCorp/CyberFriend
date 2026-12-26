//! The HTTP side of the protocol, as clients in use know it from the Python SDK.
//!
//! `rmcp` runs the protocol, but refuses other requests than the Python SDK, and in other words. So
//! every request is checked here first, in the order and with the answers of the Python release.
//! What is left is well formed, and goes to `rmcp` reduced to the parts it needs.
//!
//! Each POST is answered on its own, as JSON: no session ties a client to one replica, and there is
//! no stream for a proxy to hold back.
use std::{collections::HashMap, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
        header::{ACCEPT, ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN},
    },
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use serde::Serialize;
use serde_json::{Map, Value, json, value::RawValue};

use super::{
    params::{self, CAPABILITIES_KEY, Era, VERSION_KEY, Verdict},
    tools::{SERVER_NAME, SERVER_VERSION, Tools},
};

/// Of a request body.
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Far above fifty results of the largest windows.
const MAX_ANSWER_BYTES: usize = 64 * 1024 * 1024;

/// The versions whose clients begin with `initialize`. A request that names no version is one of
/// theirs; any other name is taken for the newer protocol, which reports the ones it lacks.
const HANDSHAKE_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const PER_REQUEST_VERSION: &str = "2026-07-28";

const PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const MCP_METHOD: HeaderName = HeaderName::from_static("mcp-method");
const MCP_NAME: HeaderName = HeaderName::from_static("mcp-name");

const JSON: &str = "application/json";
const EVENT_STREAM: &str = "text/event-stream";

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const HEADER_MISMATCH: i32 = -32020;
const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;

const LISTEN: &str = "subscriptions/listen";

/// A refusal, ready to send. Boxed because a response is large.
type Refusal = Box<Response>;

#[derive(Clone)]
pub struct Transport {
    /// Empty: any host, and any origin.
    allowed_hosts: Arc<[String]>,
    protocol: StreamableHttpService<Tools, NeverSessionManager>,
}

impl Transport {
    pub fn new(tools: Tools, allowed_hosts: &[String]) -> Self {
        // Hosts and origins are checked here, and the body has been read by then.
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_sse_retry(None)
            .disable_allowed_hosts()
            .disable_allowed_origins()
            .with_max_request_body_bytes(2 * MAX_BODY_BYTES);
        let sessions = Arc::new(NeverSessionManager::default());
        let allowed_hosts = allowed_hosts.iter().map(|host| host.to_lowercase());
        Self {
            allowed_hosts: allowed_hosts.collect(),
            protocol: StreamableHttpService::new(move || Ok(tools.clone()), sessions, config),
        }
    }

    pub async fn answer(&self, request: Request) -> Response {
        let answered = self.try_answer(request).await;
        answered.unwrap_or_else(|refusal| *refusal)
    }

    async fn try_answer(&self, request: Request) -> Result<Response, Refusal> {
        let (parts, body) = request.into_parts();
        let body = read_body(&parts.headers, body).await?;
        let era = era_of(&parts.headers);
        self.check_origin(&parts.method, &parts.headers)?;
        if parts.method != Method::POST {
            return Err(method_not_allowed(era));
        }
        let message = match era {
            Era::Handshake => handshake_message(&parts.headers, &body)?,
            Era::PerRequest => per_request_message(&parts.headers, &body)?,
        };
        message.check_params(era)?;
        let forwarded = message.forwarded(era);
        let headers = message.forwarded_headers(era);
        let mut request = Request::new(Body::from(forwarded.to_string()));
        *request.method_mut() = Method::POST;
        *request.headers_mut() = headers;
        // The viewer among them.
        *request.extensions_mut() = parts.extensions;
        let answer = self.protocol.handle(request).await.map(Body::new);
        message.finished(era, answer).await
    }

    /// Against DNS rebinding, when the operator named the hosts this server is reached by.
    ///
    /// The check of the content type belongs to it: it comes first, and applies always.
    fn check_origin(&self, method: &Method, headers: &HeaderMap) -> Result<(), Refusal> {
        if method == Method::POST {
            let kind = first(headers, &CONTENT_TYPE).unwrap_or_default();
            if !kind.to_lowercase().starts_with(JSON) {
                return refuse(StatusCode::BAD_REQUEST, "Invalid Content-Type header");
            }
        }
        if self.allowed_hosts.is_empty() {
            return Ok(());
        }
        let is_allowed = only(headers, &HOST).is_some_and(|host| self.allows(&host));
        if !is_allowed {
            return refuse(StatusCode::MISDIRECTED_REQUEST, "Invalid Host header");
        }
        // No origin is allowed: a client that is not a web page sends none.
        let mut origins = headers.get_all(ORIGIN).iter();
        if origins.any(|origin| !origin.is_empty()) || headers.get_all(ORIGIN).iter().count() > 1 {
            return refuse(StatusCode::FORBIDDEN, "Invalid Origin header");
        }
        Ok(())
    }

    /// An entry that ends in `:*` allows every port.
    fn allows(&self, host: &str) -> bool {
        let host = host.to_lowercase();
        let any_port = host.rsplit_once(':').and_then(|(name, port)| {
            let is_port = !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
            is_port.then(|| format!("{name}:*"))
        });
        let mut allowed = self.allowed_hosts.iter();
        allowed.any(|entry| *entry == host || Some(entry) == any_port.as_ref())
    }
}

// --- the headers ---------------------------------------------------------------------

/// Bytes as Latin-1, the way HTTP defines them.
fn text(value: &HeaderValue) -> String {
    value.as_bytes().iter().copied().map(char::from).collect()
}

fn first(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    headers.get(name).map(text)
}

/// The value of a header that is there once.
fn only(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let mut values = headers.get_all(name).iter();
    values.next().filter(|_| values.next().is_none()).map(text)
}

fn era_of(headers: &HeaderMap) -> Era {
    match first(headers, &PROTOCOL_VERSION) {
        Some(version) if !HANDSHAKE_VERSIONS.contains(&version.as_str()) => Era::PerRequest,
        _ => Era::Handshake,
    }
}

/// Whether the client takes JSON, and whether it takes an event stream. Weights do not count.
fn accepted(headers: &HeaderMap) -> (bool, bool) {
    let accept = first(headers, &ACCEPT).unwrap_or_default().to_lowercase();
    let kinds = accept.split(',').map(|kind| {
        let essence = kind.split(';').next().unwrap_or_default();
        essence.trim().to_owned()
    });
    let kinds: Vec<_> = kinds.collect();
    let takes = |known: [&str; 3]| kinds.iter().any(|kind| known.contains(&kind.as_str()));
    (
        takes(["*/*", "application/*", JSON]),
        takes(["*/*", "text/*", EVENT_STREAM]),
    )
}

async fn read_body(headers: &HeaderMap, body: Body) -> Result<Vec<u8>, Refusal> {
    const TOO_LARGE: &str = "Request body too large";
    let announced = first(headers, &CONTENT_LENGTH).and_then(|length| length.parse().ok());
    if announced.is_some_and(|length: u64| length > MAX_BODY_BYTES as u64) {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE);
    }
    match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(body) => Ok(body.into()),
        // Or the client left, and reads no answer.
        Err(_) => refuse(StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE),
    }
}

/// `=?base64?...?=`, for a value that does not survive in a header as it is. `None` if damaged.
fn decoded(value: String) -> Option<String> {
    let encoded = value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="));
    match encoded {
        Some(encoded) => String::from_utf8(STANDARD.decode(encoded).ok()?).ok(),
        None => Some(value),
    }
}

// --- refusals --------------------------------------------------------------------------

/// Plain text without a content type.
fn refuse<T>(status: StatusCode, reason: &'static str) -> Result<T, Refusal> {
    Err(Box::new((status, Body::from(reason)).into_response()))
}

fn method_not_allowed(era: Era) -> Refusal {
    let mut response = match era {
        Era::Handshake => {
            let error = RpcError::new(INVALID_REQUEST, "Method Not Allowed");
            error.response(StatusCode::METHOD_NOT_ALLOWED, None)
        }
        Era::PerRequest => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(ALLOW, HeaderValue::from_static("POST"));
    Box::new(response)
}

#[derive(Serialize)]
struct RpcError {
    code: i32,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(self, data: Value) -> Self {
        Self {
            data: Some(data),
            ..self
        }
    }

    fn response(&self, status: StatusCode, id: Option<&RawValue>) -> Response {
        #[derive(Serialize)]
        struct Answer<'a> {
            jsonrpc: &'static str,
            id: Option<&'a RawValue>,
            error: &'a RpcError,
        }
        let answer = Answer {
            jsonrpc: "2.0",
            id,
            error: self,
        };
        (status, axum::Json(answer)).into_response()
    }

    fn refuse<T>(&self, status: StatusCode, id: Option<&RawValue>) -> Result<T, Refusal> {
        Err(Box::new(self.response(status, id)))
    }

    fn bad_request<T>(&self, id: Option<&RawValue>) -> Result<T, Refusal> {
        self.refuse(StatusCode::BAD_REQUEST, id)
    }
}

fn unsupported_version(requested: &str) -> RpcError {
    RpcError::new(UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version")
        .with_data(json!({"supported": [PER_REQUEST_VERSION], "requested": requested}))
}

// --- the message -----------------------------------------------------------------------

/// The body of a POST, as far as it could be read.
struct Posted {
    body: Option<Value>,
    /// The id, exactly as the client wrote it, if it is a valid one.
    id: Option<Box<RawValue>>,
}

impl Posted {
    fn read(body: &[u8]) -> Self {
        // Looked at without its contents first: a request that fails to parse deep inside is
        // still answered under its own id.
        let outline = std::str::from_utf8(body).ok().and_then(|text| {
            let text = text.trim_start_matches('\u{feff}');
            serde_json::from_str::<HashMap<String, &RawValue>>(text).ok()
        });
        let id = outline.and_then(|outline| {
            let id = outline.get("id").filter(|id| is_id(id.get()))?;
            Some((*id).to_owned())
        });
        Self {
            body: serde_json::from_slice(body).ok(),
            id,
        }
    }

    /// The id to answer under: of a request, also one that is malformed.
    fn answerable_id(&self, body: &[u8]) -> Option<&RawValue> {
        let outline: Option<HashMap<String, &RawValue>> = std::str::from_utf8(body)
            .ok()
            .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok());
        let id = self.id.as_deref();
        id.filter(|_| outline.is_some_and(|outline| outline.contains_key("method")))
    }
}

/// Text or a whole number.
fn is_id(raw: &str) -> bool {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if raw.starts_with('"') {
        // Not one with half a surrogate pair: that could not be sent back.
        serde_json::from_str::<String>(raw).is_ok()
    } else {
        digits.bytes().all(|byte| byte.is_ascii_digit())
    }
}

/// `jsonrpc`, `method` and `params` of a request or a notification.
fn is_call(message: &Map<String, Value>) -> bool {
    is_version_2(message)
        && message.get("method").is_some_and(Value::is_string)
        && matches!(
            message.get("params"),
            None | Some(Value::Null | Value::Object(_))
        )
}

fn is_version_2(message: &Map<String, Value>) -> bool {
    message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
}

/// A result or an error, of a request this server never made.
fn is_reply(message: &Map<String, Value>, has_valid_id: bool) -> bool {
    let has_null_id = message.get("id").is_some_and(Value::is_null);
    let is_error = message.get("error").is_some_and(|error| {
        let code = error.get("code").map(super::arguments::whole);
        matches!(code, Some(Ok(_))) && error.get("message").is_some_and(Value::is_string)
    });
    let has_result = message.get("result").is_some_and(Value::is_object);
    is_version_2(message)
        && ((has_valid_id && has_result) || ((has_valid_id || has_null_id) && is_error))
}

/// A well-formed request.
struct Message {
    id: Box<RawValue>,
    method: String,
    params: Option<Map<String, Value>>,
}

impl Message {
    fn new(mut message: Map<String, Value>, id: Box<RawValue>) -> Self {
        let method = message.get("method").and_then(Value::as_str);
        Self {
            id,
            method: method.unwrap_or_default().to_owned(),
            params: match message.remove("params") {
                Some(Value::Object(params)) => Some(params),
                _ => None,
            },
        }
    }

    fn check_params(&self, era: Era) -> Result<(), Refusal> {
        let error = match params::check(era, &self.method, self.params.as_ref()) {
            Verdict::Serve => return Ok(()),
            Verdict::MethodNotFound => {
                let method = Value::from(self.method.as_str());
                RpcError::new(METHOD_NOT_FOUND, "Method not found").with_data(method)
            }
            Verdict::InvalidParams => {
                RpcError::new(INVALID_PARAMS, "Invalid request parameters").with_data("".into())
            }
        };
        let is_envelope_valid = params::has_valid_envelope(self.params.as_ref());
        let status = match (era, error.code) {
            (Era::Handshake, _) => StatusCode::OK,
            (Era::PerRequest, METHOD_NOT_FOUND) => StatusCode::NOT_FOUND,
            (Era::PerRequest, _) if is_envelope_valid => StatusCode::OK,
            (Era::PerRequest, _) => StatusCode::BAD_REQUEST,
        };
        error.refuse(status, Some(&self.id))
    }

    /// The request as `rmcp` gets it: checked, and with nothing it does not need.
    fn forwarded(&self, era: Era) -> Value {
        let mut params = params::needed(&self.method, self.params.as_ref());
        if era == Era::PerRequest {
            // What the client says about itself changes no answer.
            params.insert(
                "_meta".to_owned(),
                json!({VERSION_KEY: PER_REQUEST_VERSION, CAPABILITIES_KEY: {}}),
            );
        }
        if self.method == "initialize" {
            params.insert("capabilities".to_owned(), json!({}));
        }
        // The stream names its request, so the id is passed on. Elsewhere it is put back after:
        // `rmcp` reads no number beyond 64 bits.
        let id = match self.method.as_str() {
            LISTEN => serde_json::from_str(self.id.get()).unwrap_or(Value::Null),
            _ => json!(0),
        };
        json!({"jsonrpc": "2.0", "id": id, "method": self.method, "params": params})
    }

    fn forwarded_headers(&self, era: Era) -> HeaderMap {
        let both = HeaderValue::from_static("application/json, text/event-stream");
        let mut headers = HeaderMap::from_iter([
            (ACCEPT, both),
            // Required, and checked by then.
            (HOST, HeaderValue::from_static("localhost")),
            (CONTENT_TYPE, HeaderValue::from_static(JSON)),
        ]);
        if era == Era::PerRequest {
            let version = HeaderValue::from_static(PER_REQUEST_VERSION);
            headers.insert(PROTOCOL_VERSION, version);
            if let Ok(method) = HeaderValue::from_str(&self.method) {
                headers.insert(MCP_METHOD, method);
            }
            if let Some(name) = self.name() {
                let encoded = format!("=?base64?{}?=", STANDARD.encode(name));
                headers.extend(HeaderValue::from_str(&encoded).ok().map(|v| (MCP_NAME, v)));
            }
        }
        headers
    }

    /// The parameter that the `Mcp-Name` header repeats.
    fn name_parameter(&self) -> Option<&'static str> {
        match self.method.as_str() {
            "tools/call" | "prompts/get" => Some("name"),
            "resources/read" => Some("uri"),
            _ => None,
        }
    }

    fn name(&self) -> Option<&str> {
        let params = self.params.as_ref()?;
        params.get(self.name_parameter()?)?.as_str()
    }

    /// The answer of `rmcp`, as the client gets it.
    async fn finished(&self, era: Era, answer: Response) -> Result<Response, Refusal> {
        let (mut parts, body) = answer.into_parts();
        let is_stream = parts
            .headers
            .get(CONTENT_TYPE)
            .is_some_and(|kind| kind.as_bytes().starts_with(EVENT_STREAM.as_bytes()));
        if is_stream {
            let unchanged = HeaderValue::from_static("no-cache, no-transform");
            parts.headers.insert(CACHE_CONTROL, unchanged);
            // Tells nginx to pass events on at once.
            let name = HeaderName::from_static("x-accel-buffering");
            parts.headers.insert(name, HeaderValue::from_static("no"));
            return Ok(Response::from_parts(parts, body));
        }
        let body = to_bytes(body, MAX_ANSWER_BYTES).await.unwrap_or_default();
        let Ok(mut answer) = serde_json::from_slice::<HashMap<String, Value>>(&body) else {
            tracing::error!(status = parts.status.as_u16(), "mcp.request_not_understood");
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error");
        };
        if era == Era::PerRequest
            && let Some(result) = answer.get_mut("result").and_then(Value::as_object_mut)
        {
            let server = json!({"name": SERVER_NAME, "version": SERVER_VERSION});
            let stamp = json!({"io.modelcontextprotocol/serverInfo": server});
            result.insert("_meta".to_owned(), stamp);
        }
        Ok((parts.status, axum::Json(self.under_own_id(answer))).into_response())
    }

    fn under_own_id(&self, answer: HashMap<String, Value>) -> HashMap<String, Box<RawValue>> {
        let raw = answer.iter().filter_map(|(name, value)| {
            let value = serde_json::value::to_raw_value(value).ok()?;
            Some((name.clone(), value))
        });
        let mut raw: HashMap<_, _> = raw.collect();
        raw.insert("id".to_owned(), self.id.clone());
        raw
    }
}

/// A request of a client that began with `initialize`, or could have.
fn handshake_message(headers: &HeaderMap, body: &[u8]) -> Result<Message, Refusal> {
    if !accepted(headers).0 {
        let reason = "Not Acceptable: Client must accept application/json";
        let error = RpcError::new(INVALID_REQUEST, reason);
        return error.refuse(StatusCode::NOT_ACCEPTABLE, None);
    }
    let kind = first(headers, &CONTENT_TYPE).unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default();
    if !kind.split(',').any(|kind| kind.trim() == JSON) {
        let reason = "Unsupported Media Type: Content-Type must be application/json";
        let error = RpcError::new(INVALID_REQUEST, reason);
        return error.refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, None);
    }
    let posted = Posted::read(body);
    let Some(decoded) = &posted.body else {
        return RpcError::new(PARSE_ERROR, "Parse error").bad_request(posted.answerable_id(body));
    };
    let reason = "Body must be a single JSON-RPC message";
    let malformed = RpcError::new(INVALID_REQUEST, reason);
    let Some(message) = decoded.as_object() else {
        return malformed.bad_request(None);
    };
    let is_notification = !message.contains_key("id")
        || message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method.starts_with("notifications/"));
    match &posted.id {
        Some(id) if is_call(message) => Ok(Message::new(message.clone(), id.clone())),
        None if is_call(message) && is_notification => Err(noted()),
        id if !is_call(message) && is_reply(message, id.is_some()) => Err(noted()),
        _ => malformed.bad_request(posted.answerable_id(body)),
    }
}

/// A notification or a reply. Nothing here waits for one.
fn noted() -> Refusal {
    let kind = [(CONTENT_TYPE, JSON)];
    Box::new((StatusCode::ACCEPTED, kind, Body::empty()).into_response())
}

/// A request of the newer protocol, whose headers repeat what its body says.
fn per_request_message(headers: &HeaderMap, body: &[u8]) -> Result<Message, Refusal> {
    let (takes_json, takes_events) = accepted(headers);
    let not_acceptable = || Err(Box::new(StatusCode::NOT_ACCEPTABLE.into_response()));
    if !takes_json {
        return not_acceptable();
    }
    let posted = Posted::read(body);
    let Some(decoded) = &posted.body else {
        return RpcError::new(PARSE_ERROR, "Parse error").bad_request(posted.answerable_id(body));
    };
    let reason = "Body must be a single JSON-RPC request or notification object";
    let malformed = RpcError::new(INVALID_REQUEST, reason);
    let Some(message) = decoded.as_object() else {
        return malformed.bad_request(None);
    };
    if !message.contains_key("id") {
        return Err(notification_answer(headers, message, &malformed));
    }
    let id = match &posted.id {
        Some(id) if is_call(message) => id,
        _ => return malformed.bad_request(posted.answerable_id(body)),
    };
    let message = Message::new(message.clone(), id.clone());
    if message.method == LISTEN && !takes_events {
        return not_acceptable();
    }
    match first_contradiction(headers, &message) {
        Some(error) => error.bad_request(Some(id)),
        None => Ok(message),
    }
}

fn notification_answer(
    headers: &HeaderMap,
    message: &Map<String, Value>,
    malformed: &RpcError,
) -> Refusal {
    let version = first(headers, &PROTOCOL_VERSION).unwrap_or_default();
    Box::new(if !is_call(message) {
        malformed.response(StatusCode::BAD_REQUEST, None)
    } else if version != PER_REQUEST_VERSION {
        unsupported_version(&version).response(StatusCode::BAD_REQUEST, None)
    } else {
        StatusCode::ACCEPTED.into_response()
    })
}

/// The first thing wrong with the envelope, or with the headers that repeat it: a client that
/// disagrees with itself is told that before it is told that its version is unknown.
fn first_contradiction(headers: &HeaderMap, message: &Message) -> Option<RpcError> {
    let routing = [PROTOCOL_VERSION, MCP_METHOD, MCP_NAME];
    if let Some(name) = repeated(headers, &routing) {
        let reason = format!("{name} header appears more than once");
        return Some(RpcError::new(HEADER_MISMATCH, reason));
    }
    let meta = message
        .params
        .as_ref()
        .and_then(|params| params.get("_meta"));
    let Some(meta) = meta.and_then(Value::as_object) else {
        let reason = format!(
            "params._meta must be an object carrying the required '{VERSION_KEY}' and \
             '{CAPABILITIES_KEY}' envelope keys"
        );
        return Some(RpcError::new(INVALID_PARAMS, reason));
    };
    let mut missing = vec![VERSION_KEY, CAPABILITIES_KEY];
    missing.retain(|key| !meta.contains_key(*key));
    if !missing.is_empty() {
        let missing = missing.join(", ");
        let reason = format!("params._meta is missing the required envelope key(s): {missing}");
        return Some(RpcError::new(INVALID_PARAMS, reason));
    }
    let version = first(headers, &PROTOCOL_VERSION).unwrap_or_default();
    if let Some(claim) = mismatch(headers, message, &version, &meta[VERSION_KEY]) {
        return Some(RpcError::new(HEADER_MISMATCH, claim));
    }
    (version != PER_REQUEST_VERSION).then(|| unsupported_version(&version))
}

fn repeated<'a>(headers: &HeaderMap, names: &'a [HeaderName]) -> Option<&'a HeaderName> {
    let mut names = names.iter();
    names.find(|name| headers.get_all(*name).iter().count() > 1)
}

fn mismatch(
    headers: &HeaderMap,
    message: &Message,
    version: &str,
    claimed: &Value,
) -> Option<String> {
    if claimed.as_str() != Some(version) {
        let reason = "header does not match the request envelope's protocol version";
        return Some(format!("{PROTOCOL_VERSION} {reason}"));
    }
    if first(headers, &MCP_METHOD).as_ref() != Some(&message.method) {
        let reason = "header does not match the request body's method";
        return Some(format!("{MCP_METHOD} {reason}"));
    }
    let parameter = message.name_parameter()?;
    let named = message.params.as_ref()?.get(parameter)?;
    let presented = first(headers, &MCP_NAME).and_then(decoded);
    let agrees = named.is_null() || presented.is_some_and(|name| named.as_str() == Some(&name));
    (!agrees).then(|| {
        let reason = "header does not match the request body's";
        format!("{MCP_NAME} {reason} '{parameter}' parameter")
    })
}
