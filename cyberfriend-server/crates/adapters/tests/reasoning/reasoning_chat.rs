//! Model capability validation, and the OpenAI-compatible chat adapter.
//!
//! What is tested is the refusal to start, the request, and the reading of an answer.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_adapters::llm::chat::{
    CHAT_ONLY, ChatConfig, FULL, OpenAICompatibleChat, capabilities_for,
};
use cyberfriend_core::app::reasoning::{
    capabilities::{
        MissingCapabilityError, ModelCapability, Stage, missing_capabilities,
        required_capabilities, validate_model_capabilities,
    },
    ports::{ChatModel, ToolDefinition},
};
use serde_json::{Map, Value, json};

use super::support::{FakeServer, chat, completion, config, saying};

fn evaluating(content: &str) -> (OpenAICompatibleChat, Arc<FakeServer>) {
    let server = FakeServer::answering(&saying(content));
    (chat(&server, Stage::Evaluate), server)
}

/// What was refused, given that it was refused for a missing capability.
fn refusal<T>(result: anyhow::Result<T>) -> String {
    let Err(error) = result else {
        panic!("was not refused")
    };
    error
        .downcast::<MissingCapabilityError>()
        .unwrap()
        .to_string()
}

// --- what each stage needs ---------------------------------------------

#[test]
fn routing_needs_nothing_from_a_model() {
    assert_eq!(required_capabilities(&[Stage::Route]), BTreeSet::new());
}

#[test]
fn evaluation_and_synthesis_need_structured_output() {
    let needed = required_capabilities(&[Stage::Evaluate, Stage::Synthesize]);
    assert!(needed.contains(&ModelCapability::StructuredOutput));
}

#[test]
fn missing_capabilities_name_the_stages_that_wanted_them() {
    let stages = [Stage::Evaluate, Stage::FederatedTools];
    let missing = missing_capabilities(&stages, &CHAT_ONLY.into());
    let wanted = |capability| missing[&capability].clone();
    assert_eq!(
        wanted(ModelCapability::StructuredOutput),
        [Stage::Evaluate].into()
    );
    assert_eq!(
        wanted(ModelCapability::ToolCalling),
        [Stage::FederatedTools].into()
    );
}

#[test]
fn validation_names_the_missing_capability() {
    let provides = CHAT_ONLY.into();
    let refused = validate_model_capabilities("local-qwen3", &provides, &[Stage::Evaluate]);
    let message = refused.unwrap_err().to_string();
    for named in ["structured_output", "local-qwen3", "evaluate"] {
        assert!(message.contains(named), "{message}");
    }
}

// --- refusing to start -------------------------------------------------

/// The alternative is malformed JSON on request four hundred, in production.
#[test]
fn an_undeclared_model_is_assumed_to_do_chat_and_nothing_else() {
    assert_eq!(capabilities_for("some-self-hosted-build"), CHAT_ONLY.into());
    assert_eq!(capabilities_for("gpt-4o"), FULL.into());
}

#[test]
fn constructing_against_an_incapable_model_refuses_to_start() {
    let config = ChatConfig::new("some-self-hosted-build", [Stage::Evaluate]);
    let refused = OpenAICompatibleChat::new(FakeServer::default_endpoint(), config);
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("structured_output"), "{message}");
}

#[test]
fn a_declared_capable_model_constructs() {
    let (chat, _) = evaluating("{}");
    assert_eq!(chat.model(), "local-qwen3");
    assert_eq!(*chat.provides(), FULL.into());
}

// --- models that reason by default -------------------------------------

/// `gpt-6-luna` refuses `temperature` and tools while it reasons, which it does by default. Another
/// endpoint may refuse the parameter itself.
#[tokio::test]
async fn reasoning_is_switched_off_only_for_a_model_that_needs_it() {
    let tool = ToolDefinition {
        name: "issues:search".into(),
        description: String::new(),
        input_schema: Map::new(),
    };
    let calls = json!([{"id": "1", "function": {"name": "ping", "arguments": "{}"}}]);
    for (model, sent) in [("gpt-6-luna", json!("none")), ("local-qwen3", Value::Null)] {
        let server = FakeServer::answering(&completion(&json!(r#"{"ok": true}"#), &calls));
        let config = ChatConfig {
            provides: Some(FULL.into()),
            ..ChatConfig::new(model, [Stage::Evaluate, Stage::FederatedTools])
        };
        let chat = OpenAICompatibleChat::new(server.endpoint(), config).unwrap();
        chat.complete_text("sys", "user").await.unwrap();
        verdict(&chat).await.unwrap();
        let tools = [tool.clone()];
        let answer = chat.complete_with_tools("sys", "user", &tools);
        answer.await.unwrap();
        chat.probe().await.unwrap();

        let bodies = server.bodies();
        assert_eq!(bodies.len(), 5);
        for body in bodies {
            assert_eq!(body["reasoning_effort"], sent, "{body}");
            assert_eq!(body["temperature"], 0.0);
        }
    }
}

// --- reading responses -------------------------------------------------

async fn verdict(chat: &OpenAICompatibleChat) -> anyhow::Result<Value> {
    let schema = json!({"type": "object"});
    let answer = chat.complete_json("sys", "user", &schema, "evidence_verdict");
    answer.await.map(|answer| Value::Object(answer.data))
}

#[tokio::test]
async fn structured_output_is_requested_by_schema_and_parsed() {
    let (chat, server) = evaluating(r#"{"verdict": "sufficient", "score": 0.8}"#);
    let schema = json!({"type": "object"});
    let answer = chat.complete_json("sys", "user", &schema, "evidence_verdict");
    let answer = answer.await.unwrap();
    assert_eq!(answer.data["verdict"], "sufficient");
    assert_eq!((answer.prompt_tokens, answer.completion_tokens), (120, 30));
    assert_eq!(answer.model, "local-qwen3");

    let sent = &server.bodies()[0]["response_format"];
    assert_eq!(sent["type"], "json_schema");
    assert_eq!(sent["json_schema"]["name"], "evidence_verdict");
    assert_eq!(sent["json_schema"]["strict"], true);
}

#[tokio::test]
async fn output_that_is_not_json_is_reported_as_a_missing_capability() {
    let (chat, _) = evaluating("Sure! Here is the verdict: sufficient.");
    let message = refusal(verdict(&chat).await);
    assert!(message.contains("structured_output"), "{message}");
}

#[tokio::test]
async fn json_that_is_not_an_object_is_refused() {
    let (chat, _) = evaluating("[1, 2, 3]");
    let message = refusal(verdict(&chat).await);
    assert!(
        message.contains("returned list rather than an object"),
        "{message}"
    );
}

#[tokio::test]
async fn plain_text_completion_sends_no_response_format() {
    let server = FakeServer::answering(&saying("a sentence"));
    let answer = chat(&server, Stage::Synthesize)
        .complete_text("sys", "user")
        .await;
    assert_eq!(answer.unwrap().text, "a sentence");
    assert_eq!(server.bodies()[0].get("response_format"), None);
}

/// An endpoint that answers with no choices is reported, not read as an empty answer.
#[tokio::test]
async fn an_answer_without_choices_is_refused() {
    let server = FakeServer::answering(&json!({"choices": []}));
    let answer = chat(&server, Stage::Synthesize)
        .complete_text("sys", "user")
        .await;
    assert!(refusal(answer).contains("returned no choices"));
}

// --- the cheap second handle -------------------------------------------

#[tokio::test]
async fn the_scorer_is_a_cheaper_model_on_the_same_client() {
    let server = FakeServer::answering(&saying("{}"));
    let config = ChatConfig {
        scoring_model: Some("local-qwen3-small".into()),
        ..config(Stage::Evaluate)
    };
    let chat = OpenAICompatibleChat::new(server.endpoint(), config).unwrap();
    let scorer = chat.scorer().unwrap();
    assert_eq!(scorer.model(), "local-qwen3-small");
    // The sharing is the point: both reach the one client.
    scorer.complete_text("sys", "user").await.unwrap();
    chat.complete_text("sys", "user").await.unwrap();
    let models: Vec<_> = server.bodies().iter().map(|b| b["model"].clone()).collect();
    assert_eq!(models, ["local-qwen3-small", "local-qwen3"]);
}

/// A handle that serves a stage needing nothing still cannot become a scorer that needs structured
/// output.
#[test]
fn the_scorer_is_validated_for_its_own_stage() {
    let config = ChatConfig {
        provides: Some(CHAT_ONLY.into()),
        ..config(Stage::Route)
    };
    let chat = OpenAICompatibleChat::new(FakeServer::default_endpoint(), config).unwrap();
    let message = chat.scorer().unwrap_err().to_string();
    assert!(message.contains("structured_output"), "{message}");
}

// --- probing the live endpoint -----------------------------------------

#[tokio::test]
async fn probe_accepts_an_endpoint_that_honours_the_schema() {
    evaluating(r#"{"ok": true}"#).0.probe().await.unwrap();
}

#[tokio::test]
async fn probe_rejects_an_endpoint_that_ignores_the_schema() {
    let message = refusal(evaluating("{}").0.probe().await);
    assert!(message.contains("ignored the response schema"), "{message}");
}

#[tokio::test]
async fn probe_checks_tool_calling_when_a_stage_needs_it() {
    let ok = r#"{"ok": true}"#;
    let server = FakeServer::answering(&saying(ok));
    let message = refusal(chat(&server, Stage::FederatedTools).probe().await);
    assert!(message.contains("tool_calling"), "{message}");

    let calling = completion(&json!(ok), &json!([{"id": "1"}]));
    let server = FakeServer::answering(&calling);
    chat(&server, Stage::FederatedTools).probe().await.unwrap();
}
