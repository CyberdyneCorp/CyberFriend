//! A tool that changes something, and the gate that fires.
//!
//! The Python file drives these through `build_federation`. Here they run on the same allowlist entry
//! without the composition root, whose own tests (the grammar, startup, the loop's surface) belong
//! with it.
use std::sync::Arc;

use cyberfriend_adapters::mcp_client::{
    config::AllowedTool, invoker::InvocationOutcome, session::DiscoveredTool,
};
use cyberfriend_core::{
    app::{
        audit::AuditTrail,
        authorization::{
            ActionOrigin, ConfirmationState, CredentialScope, InvocationRequest, Refusal,
            ToolEffect,
        },
    },
    domain::identity::PersonRef,
};
use serde_json::{Value, json};

use super::support::{
    ALICE, FakeSession, MALLORY, Stack, arguments, build_stack, per_requester, permit, read_tool,
    server, t0, write_tool,
};

const QUALIFIED: &str = "issues:comment_issue";
const DESCRIPTION: &str = "post a comment on an issue";
const QUESTION: &str = "post a comment on the deploy issue saying it is done";

fn enabled() -> AllowedTool {
    AllowedTool {
        effect: Some(ToolEffect::Mutating),
        ..per_requester("issues", "comment_issue", true)
    }
}

async fn deployment(allowed: AllowedTool, tool: DiscoveredTool) -> (Stack, Arc<FakeSession>) {
    let session = Arc::new(FakeSession::offering([tool]));
    let server = server("issues", "https://issues.example/mcp", 1.0);
    let stack = build_stack(server, vec![allowed], &session).await.unwrap();
    (stack, session)
}

async fn a_mutating_deployment() -> (Stack, Arc<FakeSession>) {
    deployment(enabled(), write_tool("comment_issue", DESCRIPTION)).await
}

async fn call_as(stack: &Stack, requester: &PersonRef, sent: Value) -> InvocationOutcome {
    let request = InvocationRequest::new(
        requester.clone(),
        QUESTION,
        QUALIFIED,
        arguments(sent),
        ActionOrigin::RequesterRequest,
    );
    let routed = stack.route(QUESTION);
    stack.invoker.invoke(&request, &routed).await.unwrap()
}

fn sent() -> Value {
    json!({"issue": 7, "comment": "done"})
}

async fn a_call(stack: &Stack) -> InvocationOutcome {
    call_as(stack, &ALICE, sent()).await
}

/// The server says "this one only reads". It is not the operator.
#[tokio::test]
async fn a_servers_own_read_only_claim_does_not_enable_anything() {
    let undeclared = AllowedTool::new("issues", "comment_issue");
    let (stack, session) = deployment(undeclared, read_tool("comment_issue", DESCRIPTION)).await;
    let permit = permit(&stack.federation, QUALIFIED);
    assert_eq!(permit.effect, ToolEffect::Undetermined);
    assert!(permit.effect.mutates());
    assert!(!permit.mutation_enabled);

    let outcome = a_call(&stack).await;
    assert!(!outcome.invoked());
    assert_eq!(outcome.decision.refusal, Some(Refusal::MutationNotEnabled));
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn a_declared_mutating_tool_stays_mutating_when_the_server_denies_it() {
    let (stack, _) = deployment(enabled(), read_tool("comment_issue", DESCRIPTION)).await;
    let permit = permit(&stack.federation, QUALIFIED);
    assert_eq!(permit.effect, ToolEffect::Mutating);
    assert!(permit.mutation_enabled);
}

#[tokio::test]
async fn a_configured_mutating_tool_reaches_the_permit_the_gate_reads() {
    let (stack, _) = a_mutating_deployment().await;
    let permit = stack.authorizer.permit_for(QUALIFIED).unwrap();
    assert!(permit.mutation_enabled);
    assert_eq!(permit.effect, ToolEffect::Mutating);
    assert_eq!(permit.credential, CredentialScope::PerRequester);
}

#[tokio::test]
async fn the_gate_proposes_instead_of_calling() {
    let (stack, session) = a_mutating_deployment().await;
    let outcome = a_call(&stack).await;

    assert!(!outcome.invoked());
    assert!(
        session.call_names().is_empty(),
        "the tool ran before anyone was asked"
    );
    assert_eq!(
        outcome.decision.refusal,
        Some(Refusal::ConfirmationRequired)
    );
    let prompt = outcome.prompt.unwrap();
    assert_eq!(prompt.requester, *ALICE);
    assert_eq!(prompt.qualified_name, QUALIFIED);
    assert_eq!(prompt.server, "issues");
    // The arguments, not the tool's name: what a person approves is the call.
    assert_eq!(prompt.arguments_rendered, r#"{"comment":"done","issue":7}"#);
}

async fn approve_first_call(stack: &Stack) {
    let prompt = a_call(stack).await.prompt.unwrap();
    let recorded = stack.confirmations.record(&prompt, &ALICE, true, t0());
    recorded.unwrap();
}

#[tokio::test]
async fn the_call_follows_the_requesters_own_approval() {
    let (stack, session) = a_mutating_deployment().await;
    approve_first_call(&stack).await;
    let second = a_call(&stack).await;

    assert!(second.invoked());
    assert_eq!(second.decision.confirmation, ConfirmationState::Granted);
    let calls = session.calls.lock().unwrap().clone();
    assert_eq!(calls, [("comment_issue".to_owned(), arguments(sent()))]);
}

/// An approval authorises one attempt, and not a second call with the same arguments.
#[tokio::test]
async fn an_approval_is_spent_by_the_call_it_allowed() {
    let (stack, session) = a_mutating_deployment().await;
    approve_first_call(&stack).await;
    assert!(a_call(&stack).await.invoked());
    let again = a_call(&stack).await;
    assert_eq!(again.decision.refusal, Some(Refusal::ConfirmationRequired));
    assert_eq!(session.call_names().len(), 1);
}

/// Also not one that starts while the first is still running.
#[tokio::test(start_paused = true)]
async fn an_approval_is_spent_before_the_call_returns() {
    let (stack, session) = a_mutating_deployment().await;
    approve_first_call(&stack).await;
    *session.hang.lock().unwrap() = std::time::Duration::from_millis(500);
    let (first, second) = tokio::join!(a_call(&stack), a_call(&stack));
    assert!(first.invoked());
    assert_eq!(second.decision.refusal, Some(Refusal::ConfirmationRequired));
    assert_eq!(session.call_names().len(), 1);
}

#[tokio::test]
async fn somebody_elses_yes_is_not_an_approval() {
    let (stack, session) = a_mutating_deployment().await;
    let prompt = a_call(&stack).await.prompt.unwrap();
    let recorded = stack.confirmations.record(&prompt, &MALLORY, true, t0());
    assert!(recorded.is_err());
    assert!(!a_call(&stack).await.invoked());
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn approving_one_call_does_not_approve_a_different_one() {
    let (stack, session) = a_mutating_deployment().await;
    approve_first_call(&stack).await;
    let other = json!({"issue": 7, "comment": "closing this"});
    let changed = call_as(&stack, &ALICE, other).await;

    assert!(!changed.invoked());
    assert_eq!(changed.decision.refusal, Some(Refusal::ArgumentsChanged));
    assert!(
        changed.prompt.is_some(),
        "the new arguments were never put to anyone"
    );
    assert!(session.call_names().is_empty());
}

/// Refused with no prompt: a person who may not act must not be trained to click through one.
#[tokio::test]
async fn a_requester_who_holds_no_credential_is_not_even_asked() {
    let (stack, session) = a_mutating_deployment().await;
    let outcome = call_as(&stack, &MALLORY, sent()).await;

    assert!(!outcome.invoked());
    assert_eq!(outcome.prompt, None);
    assert_eq!(
        outcome.decision.refusal,
        Some(Refusal::NoRequesterCredential)
    );
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn every_attempt_is_on_the_record() {
    let (stack, _) = a_mutating_deployment().await;
    approve_first_call(&stack).await;
    a_call(&stack).await;

    let entries = stack.audit.entries();
    let outcomes: Vec<_> = entries.iter().map(|entry| entry.outcome.as_str()).collect();
    assert_eq!(outcomes, ["refused", "invoked"]);
    let states: Vec<_> = entries.iter().map(|e| e.confirmation.as_str()).collect();
    assert_eq!(states, ["absent", "granted"]);
    for entry in &entries {
        assert_eq!(entry.requester, ALICE.to_string());
        assert_eq!(entry.question, QUESTION);
    }
    assert_eq!(entries[1].arguments, r#"{"comment":"done","issue":7}"#);
    assert!(stack.audit.verify());
}
