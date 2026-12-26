//! Reading asks out of a model's answer: what is accepted, what is dropped, and what it cost.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::Response,
    llm::asks_extraction::{OpenAICompatibleAskExtractor, Usage, UsageMeter},
};
use cyberfriend_core::{
    app::asks::{
        model::{AddresseeSignal, AskCandidate, Extraction},
        ports::AskExtractor,
        prompt::output_schema,
    },
    pyjson,
    testing::builders::{alice, message},
};
use serde_json::{Value, json};

use super::support::{FakeServer, saying};

fn an_ask() -> Value {
    json!({
        "kind": "request",
        "text": "review the migration",
        "addressee": "mentioned",
        "confidence": 0.9,
    })
}

async fn extract(server: &Arc<FakeServer>) -> anyhow::Result<Extraction> {
    let candidate = AskCandidate::new(
        message(2, alice(), "can you review the migration?"),
        AddresseeSignal::Mention,
    );
    let extractor = OpenAICompatibleAskExtractor::new(server.endpoint(), "cheap");
    extractor.extract(&candidate).await
}

/// How many asks are read out of an answer with this content.
async fn read(content: &str) -> usize {
    let server = FakeServer::answering(&saying(content));
    extract(&server).await.unwrap().asks.len()
}

/// A stack that dropped the wrapper object and returned the array is read all the same.
#[tokio::test]
async fn an_answer_is_read_with_or_without_its_wrapper() {
    assert_eq!(read(&json!({"asks": [an_ask()]}).to_string()).await, 1);
    assert_eq!(read(&json!([an_ask()]).to_string()).await, 1);
}

/// Never salvaged into an obligation somebody would then be told they owe.
#[tokio::test]
async fn prose_extracts_nothing() {
    for content in ["", "They asked for a review.", "42", "{\"asks\": ["] {
        assert_eq!(read(content).await, 0, "{content}");
    }
}

/// The schema then goes into the prompt, so the output is still checked, just not by the server.
#[tokio::test(start_paused = true)]
async fn a_stack_without_schemas_is_asked_for_plain_json() {
    let refused = Response::json(400, &json!({"error": "json_schema is not supported"}));
    let answer = Response::json(200, &saying(&json!({"asks": [an_ask()]}).to_string()));
    let server = FakeServer::trying([Ok(refused), Ok(answer)]);
    assert_eq!(extract(&server).await.unwrap().asks.len(), 1);
    let sent = server.bodies();
    assert_eq!(sent[1]["response_format"], json!({"type": "json_object"}));
    let system = sent[1]["messages"][0]["content"].as_str().unwrap();
    assert!(system.ends_with(&pyjson::dumps(&output_schema())));
}

/// Refused twice, the second time without a schema, it is given up on at once.
#[tokio::test(start_paused = true)]
async fn a_request_refused_for_another_reason_is_an_error() {
    let server = FakeServer::trying([Ok(Response::new(400, ""))]);
    let error = extract(&server).await.unwrap_err();
    assert_eq!(error.to_string(), "Error code: 400");
    assert_eq!(server.calls(), 2);
}

/// Three attempts, each of three requests.
#[tokio::test(start_paused = true)]
async fn a_lasting_failure_is_an_error() {
    let server = FakeServer::trying([Ok(Response::new(500, ""))]);
    assert!(extract(&server).await.is_err());
    assert_eq!(server.calls(), 9);
}

#[tokio::test]
async fn what_it_cost_is_counted() {
    let server = FakeServer::answering(&saying("{}"));
    let meter = Arc::new(UsageMeter::default());
    let extractor = OpenAICompatibleAskExtractor::new(server.endpoint(), "cheap");
    let extractor = extractor.with_usage(meter.clone());
    let candidate = AskCandidate::new(message(2, alice(), "hm"), AddresseeSignal::Mention);
    extractor.extract(&candidate).await.unwrap();
    extractor.extract(&candidate).await.unwrap();
    let expected = Usage {
        calls: 2,
        prompt_tokens: 240,
        completion_tokens: 60,
    };
    assert_eq!(extractor.usage(), expected);
    assert_eq!(
        meter.total().average_prompt_tokens().to_bits(),
        120f64.to_bits()
    );
    assert_eq!(
        Usage::default().average_completion_tokens().to_bits(),
        0f64.to_bits()
    );
}
