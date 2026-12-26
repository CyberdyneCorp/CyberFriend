//! Asking a model which tool to call: what goes on the wire, and what is read back.
//!
//! The schema a server advertises is tested with federation, and the web tools' own schema with the
//! web providers.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    llm::{
        chat::{CHAT_ONLY, ChatConfig, MAX_TOOL_NAME_CHARS, OpenAICompatibleChat, wire_names},
        endpoint::Endpoint,
    },
};
use cyberfriend_core::{
    app::reasoning::{
        capabilities::{MissingCapabilityError, Stage},
        ports::{
            ChatModel, ExternalTool, ToolCall, ToolCapableChat, ToolCompletion, ToolDefinition,
        },
    },
    testing::tool_surface::object,
};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{
    federation::read_tool,
    support::{BASE_URL, FakeServer, KEY, chat, completion, config, saying},
};

fn search_schema() -> Map<String, Value> {
    object(json!({
        "type": "object",
        "properties": {"q": {"type": "string", "description": "what to search for"}},
        "required": ["q"],
        "additionalProperties": false,
    }))
}

fn definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: search_schema(),
    }
}

fn a_tool_call(name: &str, arguments: &str, id: &str) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
}

fn calling(calls: Value) -> Arc<FakeServer> {
    FakeServer::answering(&completion(&Value::Null, &calls))
}

fn is_wirable(name: &str) -> bool {
    let grammar = Regex::new("^[a-zA-Z0-9_-]{1,64}$").unwrap();
    grammar.is_match(name)
}

async fn offer(
    server: &Arc<FakeServer>,
    tools: &[ToolDefinition],
) -> anyhow::Result<ToolCompletion> {
    let chat = chat(server, Stage::FederatedTools);
    chat.complete_with_tools("sys", "q", tools).await
}

/// Offers `tools` to an endpoint that calls the one at `position` by the exact name it was handed.
///
/// The wire spelling is never written in a test, so a translation that is wrong on the way out and
/// wrong again on the way in cannot pass.
async fn echoed(
    tools: &[ToolDefinition],
    position: usize,
    arguments: &'static str,
) -> anyhow::Result<ToolCompletion> {
    let echo = move |request: &Request| -> Result<Response, HttpError> {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let sent = body["tools"][position]["function"]["name"]
            .as_str()
            .unwrap();
        assert!(is_wirable(sent), "a strict endpoint answers 400 to {sent}");
        let calls = json!([a_tool_call(sent, arguments, "call_1")]);
        Ok(Response::json(200, &completion(&Value::Null, &calls)))
    };
    let endpoint = Endpoint::new(Arc::new(echo), BASE_URL, KEY);
    let chat = OpenAICompatibleChat::new(endpoint, config(Stage::FederatedTools))?;
    chat.complete_with_tools("sys", "q", tools).await
}

fn refusal<T>(result: anyhow::Result<T>) -> String {
    let Err(error) = result else {
        panic!("was not refused")
    };
    error
        .downcast::<MissingCapabilityError>()
        .unwrap()
        .to_string()
}

// --- emitting a call ----------------------------------------------------

#[tokio::test]
async fn a_model_that_wants_no_tool_returns_text() {
    let server = FakeServer::answering(&saying("they shipped on Tuesday"));
    let answer = offer(&server, &[definition("wiki:search")]).await.unwrap();
    assert_eq!(answer.text, "they shipped on Tuesday");
    assert_eq!(answer.call, None);
    assert_eq!((answer.prompt_tokens, answer.completion_tokens), (120, 30));
}

#[tokio::test]
async fn a_tool_call_comes_back_under_the_name_it_was_offered() {
    let answer = echoed(&[definition("wiki:search")], 0, r#"{"q": "mars rover"}"#).await;
    let expected = ToolCall {
        name: "wiki:search".into(),
        arguments: object(json!({"q": "mars rover"})),
        call_id: "call_1".into(),
    };
    assert_eq!(answer.unwrap().call, Some(expected));
}

/// The one function the endpoint was sent.
async fn sent_function(tool: ToolDefinition) -> Value {
    let server = FakeServer::answering(&saying("no tool needed"));
    offer(&server, &[tool]).await.unwrap();
    server.bodies()[0]["tools"][0]["function"].clone()
}

#[tokio::test]
async fn the_schema_of_each_tool_is_what_is_sent_as_its_parameters() {
    let function = sent_function(definition("wiki:search")).await;
    assert_eq!(function["parameters"], Value::Object(search_schema()));
    assert_eq!(function["description"], "the wiki:search tool");
}

/// Never as "takes no arguments": that describes a call that can only fail.
#[tokio::test]
async fn a_tool_with_no_stated_schema_is_sent_as_an_unconstrained_object() {
    let unstated = ToolDefinition {
        input_schema: Map::new(),
        ..definition("wiki:search")
    };
    let function = sent_function(unstated).await;
    assert_eq!(function["parameters"], json!({"type": "object"}));
}

#[tokio::test]
async fn arguments_arrive_as_a_mapping_not_a_json_string() {
    let answer = echoed(
        &[definition("wiki:search")],
        0,
        r#"{"q": "mars", "limit": 3}"#,
    )
    .await;
    let arguments = answer.unwrap().call.unwrap().arguments;
    assert_eq!(arguments, object(json!({"q": "mars", "limit": 3})));
}

/// OpenAI sends "{}" for a call without arguments; some proxies send nothing.
#[tokio::test]
async fn an_empty_arguments_blob_is_an_empty_mapping() {
    let answer = echoed(&[definition("ping:ping")], 0, "").await;
    assert_eq!(answer.unwrap().call.unwrap().arguments, Map::new());
}

#[tokio::test]
async fn arguments_that_are_not_json_name_the_missing_capability() {
    let message = refusal(echoed(&[definition("wiki:search")], 0, "q=mars rover").await);
    assert!(message.contains("tool_calling"), "{message}");
}

/// A list passed on as a mapping fails as the tool's problem, not the endpoint's.
#[tokio::test]
async fn arguments_that_are_not_an_object_are_refused_rather_than_coerced() {
    let message = refusal(echoed(&[definition("wiki:search")], 0, r#"["mars"]"#).await);
    assert!(message.contains("rather than an object"), "{message}");
}

/// A confirmation shows a person one tool and one set of arguments, and a batch is how an unwanted
/// call rides along.
#[tokio::test]
async fn only_the_first_of_several_calls_is_returned() {
    let server = calling(json!([
        a_tool_call("wiki_search", r#"{"q": "mars"}"#, "first"),
        a_tool_call("issues_close", r#"{"number": 7}"#, "second"),
    ]));
    let answer = offer(&server, &[definition("wiki:search")]).await.unwrap();
    assert_eq!(answer.call.unwrap().call_id, "first");
}

/// So the invoke-time gate refuses an unknown tool, rather than this adapter guessing which offered
/// one was meant.
#[tokio::test]
async fn a_name_that_was_never_offered_is_passed_through_unchanged() {
    let server = calling(json!([a_tool_call("delete_everything", "{}", "1")]));
    let answer = offer(&server, &[definition("wiki:search")]).await.unwrap();
    assert_eq!(answer.call.unwrap().name, "delete_everything");
}

#[tokio::test]
async fn an_unrecognised_call_shape_is_read_as_no_call() {
    let server = calling(json!([{"id": "1"}]));
    let answer = offer(&server, &[definition("wiki:search")]).await.unwrap();
    assert_eq!(answer.call, None);
}

// --- what goes on the wire ----------------------------------------------

/// Some endpoints reject an empty tools array.
#[tokio::test]
async fn no_tools_means_no_tools_field_and_a_plain_answer() {
    let server = FakeServer::answering(&saying("nobody mentioned it"));
    let answer = offer(&server, &[]).await.unwrap();
    assert_eq!(answer.text, "nobody mentioned it");
    let sent = &server.bodies()[0];
    assert_eq!((sent.get("tools"), sent.get("tool_choice")), (None, None));
}

async fn sent_body() -> Value {
    let server = FakeServer::answering(&saying("no tool needed"));
    offer(&server, &[definition("wiki:search")]).await.unwrap();
    server.bodies().remove(0)
}

/// Forcing a call would turn every federated run into an outbound request.
#[tokio::test]
async fn the_model_is_never_forced_to_call_a_tool() {
    assert_eq!(sent_body().await["tool_choice"], "auto");
}

/// The endpoint may be a proxy: a feature it silently ignores is worse than one never asked for.
#[tokio::test]
async fn nothing_provider_specific_is_sent() {
    let sent = object(sent_body().await);
    let mut fields: Vec<_> = sent.keys().map(String::as_str).collect();
    fields.sort_unstable();
    let expected = ["messages", "model", "temperature", "tool_choice", "tools"];
    assert_eq!(fields, expected);
    assert_eq!(sent["tools"][0]["type"], "function");
}

// --- translating federated names ----------------------------------------

#[test]
fn a_qualified_name_survives_the_grammar_the_api_imposes() {
    let names = ["github:search_issues", "wikipedia:summary"];
    let mapping = wire_names(names);
    assert!(mapping.values().eq(names));
    for wire in mapping.keys() {
        assert!(is_wirable(wire), "{wire}");
    }
}

/// Letting them collide would hand a call to whichever was offered first.
#[test]
fn two_names_that_flatten_onto_one_stay_distinct() {
    let names = ["issues:search", "issues_search"];
    let mapping = wire_names(names);
    assert_eq!(mapping.len(), 2);
    assert!(mapping.values().eq(names));
}

#[test]
fn an_over_long_name_is_cut_to_what_the_api_accepts() {
    let long = format!("server:{}", "a".repeat(200));
    let mapping = wire_names([long.as_str(), &long.replace(':', "_")]);
    assert_eq!(mapping.len(), 2);
    assert!(mapping.keys().all(|wire| wire.len() <= MAX_TOOL_NAME_CHARS));
}

/// Paired by position, not by looking the name back up.
#[tokio::test]
async fn two_tools_offered_under_one_name_still_go_out_as_two() {
    let server = FakeServer::answering(&saying("no tool needed"));
    let twice = [definition("wiki:search"), definition("wiki:search")];
    offer(&server, &twice).await.unwrap();
    let sent = &server.bodies()[0]["tools"];
    assert_eq!(sent.as_array().unwrap().len(), 2);
    assert_ne!(sent[0]["function"]["name"], sent[1]["function"]["name"]);
}

#[tokio::test]
async fn a_collision_still_routes_each_call_to_its_own_tool() {
    let tools = [definition("issues:search"), definition("issues_search")];
    let answer = echoed(&tools, 1, "{}").await.unwrap();
    assert_eq!(answer.call.unwrap().name, "issues_search");
}

// --- refusing before the request ----------------------------------------

fn incapable(server: &Arc<FakeServer>) -> OpenAICompatibleChat {
    let config = ChatConfig {
        provides: Some(CHAT_ONLY.into()),
        ..config(Stage::Route)
    };
    OpenAICompatibleChat::new(server.endpoint(), config).unwrap()
}

async fn is_refused_unsent(tools: &[ToolDefinition]) {
    let server = Arc::new(FakeServer::default());
    let chat = incapable(&server);
    let message = refusal(chat.complete_with_tools("sys", "q", tools).await);
    assert!(message.contains("tool_calling"), "{message}");
    assert_eq!(server.calls(), 0);
}

#[tokio::test]
async fn a_model_without_tool_calling_is_refused_before_anything_is_sent() {
    is_refused_unsent(&[definition("wiki:search")]).await;
}

/// Otherwise the misconfiguration surfaces on the first question that happens to route a tool.
#[tokio::test]
async fn the_capability_is_checked_even_when_no_tool_was_routed() {
    is_refused_unsent(&[]).await;
}

#[test]
fn the_tool_calling_handle_refuses_to_be_built_on_an_incapable_model() {
    let refused = incapable(&Arc::default()).tool_caller();
    let message = refused.err().unwrap().to_string();
    for named in ["tool_calling", "federated_tools", "local-qwen3"] {
        assert!(message.contains(named), "{message}");
    }
}

#[tokio::test]
async fn the_tool_calling_handle_shares_the_client_and_the_model() {
    let server = FakeServer::answering(&saying("ok"));
    let caller = chat(&server, Stage::Synthesize).tool_caller().unwrap();
    caller.complete_text("sys", "q").await.unwrap();
    assert_eq!(server.bodies()[0]["model"], "local-qwen3");
}

// --- a schema for every tool --------------------------------------------

#[test]
fn an_offered_tool_becomes_a_definition_under_its_qualified_name() {
    let offered = ExternalTool {
        description: "the github:search_issues tool".into(),
        input_schema: search_schema(),
        ..ExternalTool::new("github:search_issues", "github")
    };
    assert_eq!(offered.definition(), definition("github:search_issues"));
}

/// An empty schema is one nobody stated, which goes out as an unconstrained object.
#[test]
fn a_tool_nobody_described_defaults_to_no_schema_rather_than_to_none() {
    assert!(
        ExternalTool::new("github:x", "github")
            .input_schema
            .is_empty()
    );
    assert!(read_tool("x", "").input_schema.is_empty());
}
