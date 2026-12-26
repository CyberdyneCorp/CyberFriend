//! Every argument of a call is checked, not one named key.
use cyberfriend_adapters::mcp_client::invoker::{query_for, rooted_arguments};
use cyberfriend_core::{
    app::{
        authorization::{ActionOrigin, CredentialScope, InvocationRequest, ToolEffect, ToolPermit},
        egress::{EgressGuard, EgressRequest},
    },
    domain::identity::PersonRef,
};
use serde_json::{Value, json};

use super::support::{Logs, arguments};

fn permit(effect: ToolEffect) -> ToolPermit {
    ToolPermit {
        qualified_name: "wikipedia:search".into(),
        server: "wikipedia".into(),
        tool: "search".into(),
        effect,
        credential: CredentialScope::NarrowReadOnly,
        mutation_enabled: false,
        personal: false,
    }
}

fn request(question: &str, sent: Value) -> InvocationRequest {
    InvocationRequest::new(
        PersonRef::new("discord", 1),
        question,
        "wikipedia:search",
        arguments(sent),
        ActionOrigin::RequesterRequest,
    )
}

#[test]
fn a_read_only_call_is_rooted_across_every_argument() {
    let request = request(
        "who wrote Dune",
        json!({"query": "who wrote Dune", "context": "acme salary bands 2026"}),
    );
    assert!(!query_for(&request, &permit(ToolEffect::ReadOnly)).rooted_in_asker());
}

#[test]
fn a_missing_query_key_does_not_pass_trivially() {
    let request = request("who wrote Dune", json!({"q": "acme salary bands 2026"}));
    assert!(!query_for(&request, &permit(ToolEffect::ReadOnly)).rooted_in_asker());
}

/// The requester was shown these exact arguments and approved them.
#[test]
fn an_approved_mutating_call_is_not_word_rooted() {
    let request = request("close issue 7", json!({"issue": 7, "comment": "done"}));
    assert!(query_for(&request, &permit(ToolEffect::Mutating)).rooted_in_asker());
}

#[test]
fn a_query_made_only_of_the_models_words_is_not_sent_empty() {
    let request = request("who wrote Dune", json!({"query": "acme salary bands"}));
    assert_eq!(rooted_arguments(&request), None);
}

#[test]
fn trimmed_arguments_are_provably_rooted() {
    let mut request = request(
        "Who wrote the novel Dune ?",
        json!({"title": "Dune novel author", "count": 3}),
    );
    request.arguments = rooted_arguments(&request).unwrap();
    assert_eq!(request.arguments["count"], 3, "non-text is untouched");
    assert!(query_for(&request, &permit(ToolEffect::ReadOnly)).rooted_in_asker());
}

/// A text is sent wherever it stands in the arguments.
#[test]
fn a_text_inside_a_list_or_an_object_is_checked_and_trimmed_too() {
    let nested = json!({"query": "Dune", "filters": [{"about": "acme salary Dune"}], "count": 3});
    let mut request = request("who wrote Dune", nested);
    assert!(!query_for(&request, &permit(ToolEffect::ReadOnly)).rooted_in_asker());
    request.arguments = rooted_arguments(&request).unwrap();
    assert_eq!(request.arguments["filters"], json!([{"about": "Dune"}]));
    assert!(query_for(&request, &permit(ToolEffect::ReadOnly)).rooted_in_asker());
}

/// Erasing a person does not reach the logs.
#[test]
fn neither_the_question_nor_the_query_is_logged() {
    let logs = Logs::capture();
    let question = "what is in 0x52908400098527886E0F7030069857D2E4169EE7";
    let guard = EgressGuard::default();
    let request = EgressRequest {
        asker: PersonRef::new("discord", 1),
        query: query_for(
            &request(question, json!({"q": question})),
            &permit(ToolEffect::ReadOnly),
        ),
        provider: "chain".into(),
        private: true,
    };
    assert!(guard.authorize(&request).is_ok());
    let text = logs.text();
    assert!(
        text.contains("egress.query") && text.contains("question_chars=53"),
        "{text}"
    );
    assert!(!text.contains("0x5290"), "{text}");
}
