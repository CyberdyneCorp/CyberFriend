//! The bytes of every request to a model against the ones the vendor's SDK sends for Python.
//!
//! `parity/export_reasoning.py` writes the fixture and holds the same inputs.
use std::{collections::BTreeMap, sync::Arc};

use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    llm::{
        asks_extraction::{DEFAULT_MODEL, OpenAICompatibleAskExtractor},
        chat::{ChatConfig, OpenAICompatibleChat},
        embeddings::OpenAICompatibleEmbeddings,
        endpoint::Endpoint,
    },
};
use cyberfriend_core::{
    app::{
        asks::{
            model::{AddresseeSignal, AskCandidate},
            ports::AskExtractor,
        },
        reasoning::{
            capabilities::Stage,
            ports::{ChatModel, ToolDefinition},
            stages::CRITIC_SCHEMA,
        },
    },
    domain::identity::PersonRef,
    ports::sources::EmbeddingClient,
    testing::{Shared, builders::message, tool_surface::object},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::support::{BASE_URL, KEY, completion};

#[derive(Deserialize)]
struct Fixture {
    system: String,
    user: String,
    /// The body of one request of each kind.
    sent: BTreeMap<String, String>,
}

impl Fixture {
    fn load() -> Self {
        serde_json::from_str(include_str!("../fixtures/model_requests.json")).unwrap()
    }

    #[track_caller]
    fn compare(&self, kind: &str, sent: &Sent) {
        let last = sent.0.lock().last().cloned().unwrap();
        assert_eq!(last, self.sent[kind], "{kind}");
    }
}

/// The bodies an endpoint received. It accepts `response_format` with a schema only when told to.
#[derive(Clone, Default)]
struct Sent(Arc<Shared<Vec<String>>>);

impl Sent {
    fn endpoint(&self, accepts_schemas: bool) -> Endpoint {
        let sent = self.0.clone();
        let answer = move |request: &Request| -> Result<Response, HttpError> {
            sent.lock().push(request_text(request));
            let body: Value = request_json(request);
            if let Some(input) = body["input"].as_array() {
                let rows = vec![json!({"embedding": [0.5, -1.0]}); input.len()];
                return Ok(Response::json(200, &json!({"data": rows})));
            }
            if !accepts_schemas && body["response_format"]["type"] == "json_schema" {
                return Ok(Response::json(400, &json!({"error": "no schemas"})));
            }
            let call = json!([{"id": "1", "function": {"name": "ping", "arguments": "{}"}}]);
            Ok(Response::json(
                200,
                &completion(&json!("{\"ok\": true}"), &call),
            ))
        };
        Endpoint::new(Arc::new(answer), BASE_URL, KEY)
    }
}

fn request_text(request: &Request) -> String {
    String::from_utf8(request.body.clone()).unwrap()
}

fn request_json(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

fn tools() -> [ToolDefinition; 2] {
    let schema = json!({
        "type": "object",
        "properties": {"q": {"type": "string", "maxLength": 80}, "a": {"type": "number"}},
        "required": ["q"],
        "additionalProperties": false,
    });
    [
        ToolDefinition {
            name: "wiki:search".into(),
            description: "Search \"the\" wiki — é".into(),
            input_schema: object(schema),
        },
        ToolDefinition {
            name: "wiki_search".into(),
            description: String::new(),
            input_schema: Map::new(),
        },
    ]
}

#[tokio::test]
async fn a_chat_request_is_the_one_the_sdk_sends() {
    let (fixture, sent) = (Fixture::load(), Sent::default());
    let (system, user) = (&*fixture.system, &*fixture.user);
    // One is told not to reason, the other is not asked.
    for model in ["gpt-4o", "gpt-6-luna"] {
        let config = ChatConfig::new(model, [Stage::FederatedTools]);
        let chat = OpenAICompatibleChat::new(sent.endpoint(true), config).unwrap();
        let compare = |kind| fixture.compare(&format!("{model}/{kind}"), &sent);

        let answer = chat.complete_json(system, user, &CRITIC_SCHEMA, "evidence_verdict");
        answer.await.unwrap();
        compare("json");
        chat.complete_text(system, user).await.unwrap();
        compare("text");
        let tools = tools();
        let answer = chat.complete_with_tools(system, user, &tools);
        answer.await.unwrap();
        compare("tools");
        chat.probe().await.unwrap();
        compare("probe");
    }
}

#[tokio::test]
async fn an_embedding_request_is_the_one_the_sdk_sends() {
    let (fixture, sent) = (Fixture::load(), Sent::default());
    let model = "text-embedding-3-small";
    let embeddings = OpenAICompatibleEmbeddings::new(sent.endpoint(true), model, 2);
    let texts = [fixture.system.clone(), fixture.user.clone()];
    let vectors = embeddings.embed(&texts).await.unwrap();
    assert_eq!(vectors, [[0.5, -1.0], [0.5, -1.0]]);
    fixture.compare("embeddings", &sent);
}

#[tokio::test]
async fn an_extraction_request_is_the_one_the_sdk_sends() {
    let fixture = Fixture::load();
    let asking = PersonRef::new("discord", 7);
    let message = message(2, asking, &fixture.user);
    let candidate = AskCandidate::new(message, AddresseeSignal::Mention);
    for (kind, accepts_schemas) in [("extraction", true), ("extraction_without_schema", false)] {
        let sent = Sent::default();
        let endpoint = sent.endpoint(accepts_schemas);
        let extractor = OpenAICompatibleAskExtractor::new(endpoint, DEFAULT_MODEL);
        extractor.extract(&candidate).await.unwrap();
        fixture.compare(kind, &sent);
    }
}
