//! What several files of this area share.
use std::{cell::RefCell, io, sync::Once};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use cyberfriend_core::domain::identity::{ChannelRef, PersonRef};
use serde_json::{Value, json};
use tower::ServiceExt;

pub const GUILD: i64 = 7000;
pub const GENERAL: i64 = 100;
pub const LEADERSHIP: i64 = 300;

pub fn alice() -> PersonRef {
    PersonRef::new("discord", 1001)
}

pub fn bob() -> PersonRef {
    PersonRef::new("discord", 1002)
}

pub fn channels<const N: usize>(ids: [i64; N]) -> [ChannelRef; N] {
    ids.map(|id| ChannelRef::new("discord", id))
}

// --- requests -------------------------------------------------------------------

#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub async fn send(app: &Router, request: Request<Body>) -> Answer {
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    Answer {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, usize::MAX).await.unwrap(),
    }
}

pub async fn get(app: &Router, path: &str, headers: &[(&str, &str)]) -> Answer {
    let request = Request::get(path);
    let request = headers.iter().fold(request, |request, (name, value)| {
        request.header(*name, *value)
    });
    send(app, request.body(Body::empty()).unwrap()).await
}

/// Someone's client, with their token.
pub struct Client<'a> {
    app: &'a Router,
    path: String,
    headers: Vec<(&'static str, String)>,
}

impl<'a> Client<'a> {
    pub fn new(app: &'a Router, token: &str) -> Self {
        Self {
            headers: vec![("authorization", format!("Bearer {token}"))],
            ..Self::anonymous(app)
        }
    }

    pub fn anonymous(app: &'a Router) -> Self {
        Self {
            app,
            path: "/mcp".to_owned(),
            headers: Vec::new(),
        }
    }

    pub fn at(self, path: String) -> Self {
        Self { path, ..self }
    }

    pub fn sending(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }

    pub async fn post(&self, method: &str, params: Value) -> Answer {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let request = Request::post(&self.path)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        let request = self.headers.iter().fold(request, |request, (name, value)| {
            request.header(*name, value)
        });
        let request = request.body(Body::from(message.to_string())).unwrap();
        send(self.app, request).await
    }

    /// The result of a request that succeeds.
    pub async fn result(&self, method: &str, params: Value) -> Value {
        let answer = self.post(method, params).await;
        assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
        answer.json()["result"].take()
    }

    /// The result of a tool, whether it answered or refused.
    pub async fn call(&self, tool: &str, arguments: Value) -> Value {
        let params = json!({"name": tool, "arguments": arguments});
        self.result("tools/call", params).await
    }

    /// What a tool answered, as data.
    pub async fn answer(&self, tool: &str, arguments: Value) -> Value {
        let mut result = self.call(tool, arguments).await;
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"].take()
    }

    pub async fn channel_ids(&self) -> Vec<String> {
        let answer = self.answer("list_channels", json!({})).await;
        listed(&answer["channels"])
    }
}

/// The `channel_id` of each.
pub fn listed(items: &Value) -> Vec<String> {
    let items = items.as_array().unwrap().iter();
    items
        .map(|item| item["channel_id"].as_str().unwrap().to_owned())
        .collect()
}

// --- log lines --------------------------------------------------------------------

thread_local! {
    static CAPTURED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// The subscriber's writer: to the buffer of the thread, and so of the test, that logs.
struct ThisThread;

impl io::Write for ThisThread {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        CAPTURED.with_borrow_mut(|captured| captured.extend_from_slice(line));
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Notes what this test logs from here on, fields included.
///
/// One subscriber for the whole process: with one per test, a log line that another thread is the
/// first to reach stays switched off for every test.
pub fn capture_logs() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| ThisThread)
            .init();
        tracing::callsite::rebuild_interest_cache();
    });
    CAPTURED.take();
}

/// Everything logged since [`capture_logs`].
pub fn logged() -> String {
    String::from_utf8(CAPTURED.take()).unwrap()
}
