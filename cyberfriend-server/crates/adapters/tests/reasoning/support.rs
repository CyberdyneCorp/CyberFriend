//! Endpoints that answer from a script. Holds no tests.
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock},
};

use async_trait::async_trait;
use cyberfriend_adapters::{
    http::{HttpClient, HttpError, Request, Response},
    llm::{
        chat::{ChatConfig, FULL, OpenAICompatibleChat},
        endpoint::Endpoint,
    },
    tracing::LangfuseProject,
};
use cyberfriend_core::{app::reasoning::capabilities::Stage, testing::Shared};
use serde_json::{Value, json};
use tracing::Dispatch;

use super::federation::Logs;

pub const KEY: &str = "sk-very-secret";
pub const BASE_URL: &str = "https://llm.example/v1/";

/// Gives its answers in order, the last one for every request after that, and keeps the requests.
#[derive(Default)]
pub struct FakeServer {
    answers: Shared<VecDeque<Result<Response, HttpError>>>,
    pub requests: Shared<Vec<Request>>,
}

impl FakeServer {
    pub fn trying(answers: impl IntoIterator<Item = Result<Response, HttpError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Shared::new(answers.into_iter().collect()),
            requests: Shared::default(),
        })
    }

    pub fn answering(body: &Value) -> Arc<Self> {
        Self::trying([Ok(Response::json(200, body))])
    }

    pub fn endpoint(self: &Arc<Self>) -> Endpoint {
        Endpoint::new(self.clone(), BASE_URL, KEY)
    }

    /// Where a request is never expected.
    pub fn default_endpoint() -> Endpoint {
        Arc::<Self>::default().endpoint()
    }

    pub fn calls(&self) -> usize {
        self.requests.lock().len()
    }

    /// The JSON body of each request.
    pub fn bodies(&self) -> Vec<Value> {
        let requests = self.requests.lock();
        let read = |request: &Request| serde_json::from_slice(&request.body).unwrap();
        requests.iter().map(read).collect()
    }
}

#[async_trait]
impl HttpClient for FakeServer {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        self.requests.lock().push(request);
        let mut answers = self.answers.lock();
        if answers.len() > 1 {
            return answers.pop_front().unwrap();
        }
        answers.front().cloned().expect("nothing to answer")
    }
}

/// A destination that never answers.
pub struct Hanging;

#[async_trait]
impl HttpClient for Hanging {
    async fn send(&self, _: Request) -> Result<Response, HttpError> {
        std::future::pending().await
    }
}

/// A chat completion with one choice.
pub fn completion(content: &Value, tool_calls: &Value) -> Value {
    json!({
        "choices": [{"message": {"content": content, "tool_calls": tool_calls}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 30},
    })
}

pub fn saying(content: &str) -> Value {
    completion(&json!(content), &Value::Null)
}

pub fn config(stage: Stage) -> ChatConfig {
    ChatConfig {
        provides: Some(FULL.into()),
        ..ChatConfig::new("local-qwen3", [stage])
    }
}

pub fn chat(server: &Arc<FakeServer>, stage: Stage) -> OpenAICompatibleChat {
    OpenAICompatibleChat::new(server.endpoint(), config(stage)).unwrap()
}

pub const SECRET_KEY: &str = "sk-lf-secret";

/// A Langfuse project behind `http`.
pub fn project(http: Arc<dyn HttpClient>) -> LangfuseProject {
    LangfuseProject::new(http, "http://langfuse.invalid/", "pk", SECRET_KEY)
}

/// A Langfuse that accepts every export.
pub fn accepting() -> Arc<FakeServer> {
    let accepted = json!({"successes": [], "errors": []});
    FakeServer::trying([Ok(Response::json(207, &accepted))])
}

/// One page of `/traces` with these rows.
pub fn page(rows: &[Value], total_pages: i64) -> Value {
    json!({"data": rows, "meta": {"page": 1, "totalPages": total_pages}})
}

/// What this thread logs from here on.
///
/// While one subscriber exists, `tracing` asks only the thread that first reaches a log statement
/// whether it is wanted, and remembers a no from a test that captures nothing. A second subscriber
/// makes it ask them all.
pub fn capture_logs() -> Logs {
    static SECOND: LazyLock<Dispatch> =
        LazyLock::new(|| Dispatch::new(tracing_subscriber::registry()));
    LazyLock::force(&SECOND);
    Logs::capture()
}
