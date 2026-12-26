//! What ask extraction puts on the wire for each kind of model.
use cyberfriend_adapters::llm::asks_extraction::OpenAICompatibleAskExtractor;
use cyberfriend_core::{
    app::asks::{
        model::{AddresseeSignal, AskCandidate},
        ports::AskExtractor,
    },
    domain::identity::PersonRef,
    testing::builders::message,
};
use serde_json::{Value, json};

use super::support::{FakeServer, saying};

#[tokio::test]
async fn extraction_switches_reasoning_off_for_a_model_that_needs_it() {
    let asked = message(2, PersonRef::new("discord", 7), "can you review it?");
    let candidate = AskCandidate::new(asked, AddresseeSignal::Mention);
    for (model, sent) in [("gpt-6-luna", json!("none")), ("local-qwen3", Value::Null)] {
        let server = FakeServer::answering(&saying(r#"{"asks": []}"#));
        let extractor = OpenAICompatibleAskExtractor::new(server.endpoint(), model);
        extractor.extract(&candidate).await.unwrap();
        let [body] = &server.bodies()[..] else {
            panic!("asked more than once")
        };
        assert_eq!(
            (&body["model"], &body["reasoning_effort"]),
            (&json!(model), &sent)
        );
        assert_eq!(body["temperature"], 0.0);
    }
}
