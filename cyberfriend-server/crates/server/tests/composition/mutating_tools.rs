//! Configuring a tool that changes something, and the gate that then fires.
//!
//! An operator can say "this tool writes, and I am enabling it"; saying so takes more than a typo,
//! and nothing else can say it for them. Such a deployment gets a confirmation prompt instead of a
//! call. Everything goes through `build_federation`, the function the bot calls: a test that puts its
//! own stack together cannot see a wiring defect. The gate itself is tested with the adapters.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        authorization::{ConfirmationPrompt, CredentialScope, InvocationRequest, ToolEffect},
        clock::fixed_clock,
        confirmation::{
            ConfirmationChannel, ConfirmationDesk, ConfirmationReply, ConfirmationSurface,
            DEFAULT_RESPONSE_WINDOW, Undeliverable, attending,
        },
        reasoning::ports::ToolOutcome,
    },
    domain::identity::PersonRef,
    testing::Shared,
};
use cyberfriend_server::composition::{
    FederatedTools, MUTATION_SUFFIX, READ_ONLY_SUFFIX, build_federation, parse_allowed_tool,
    parse_credential_holder,
};
use serde_json::json;

use crate::support::{
    ALICE, FakeSession, MALLORY, call, capture_logs, edges_with, events, logged, now, read_tool,
    settings, tool,
};

const QUALIFIED: &str = "issues:comment_issue";
const HOLDER: &str = "issues=discord:1001";
const QUESTION: &str = "post a comment on the deploy issue saying it is done";

fn commenting() -> Arc<FakeSession> {
    let description = "post a comment on an issue";
    FakeSession::offering([tool("comment_issue", description, ToolEffect::Mutating)])
}

/// One server, one allowlisted tool and the declared holders; and what connecting to it logged.
async fn deploy(
    allowed: &str,
    holders: &str,
    session: &Arc<FakeSession>,
) -> (Option<FederatedTools>, String) {
    let settings = settings(&[
        ("FEDERATION_SERVERS", "issues=inproc://issues"),
        ("FEDERATION_TOOL_ALLOWLIST", allowed),
        ("FEDERATION_CREDENTIAL_HOLDERS", holders),
    ]);
    capture_logs();
    let tools = build_federation(&settings, &edges_with("issues", session), None, None).await;
    (tools.unwrap(), logged())
}

fn enabled() -> String {
    format!("{QUALIFIED}:{MUTATION_SUFFIX}")
}

async fn a_mutating_deployment() -> (FederatedTools, Arc<FakeSession>) {
    let session = commenting();
    let (tools, _) = deploy(&enabled(), HOLDER, &session).await;
    (tools.expect("it did not federate"), session)
}

#[derive(Clone, Copy, Debug)]
enum Reply {
    Yes,
    No,
    Silence,
    ClosedDoor,
    SomebodyElsesYes,
}

/// A person at a keyboard, answering the prompts they are shown, and keeping what they saw.
struct Answering {
    reply: Reply,
    seen: Shared<Vec<ConfirmationPrompt>>,
}

#[async_trait]
impl ConfirmationSurface for Answering {
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        _window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>> {
        self.seen.lock().push(prompt.clone());
        let from = |responder: &PersonRef, granted| ConfirmationReply {
            responder: responder.clone(),
            granted,
        };
        Ok(match self.reply {
            Reply::Yes => Some(from(&prompt.requester, true)),
            Reply::No => Some(from(&prompt.requester, false)),
            Reply::Silence => None,
            Reply::ClosedDoor => {
                anyhow::bail!(Undeliverable("no private channel with this person".into()))
            }
            Reply::SomebodyElsesYes => Some(from(&MALLORY, true)),
        })
    }
}

/// Puts Alice's call through the surface the loop holds while they attend and `reply`.
///
/// The desk is over the federation's own ledger, which is what makes an approval collected here the
/// approval the gate reads.
async fn attended(
    tools: &FederatedTools,
    reply: Reply,
    request: InvocationRequest,
) -> (ToolOutcome, Vec<ConfirmationPrompt>) {
    let person = Arc::new(Answering {
        reply,
        seen: Shared::default(),
    });
    let channel = ConfirmationChannel {
        desk: ConfirmationDesk::new(
            tools.confirmations.clone(),
            DEFAULT_RESPONSE_WINDOW,
            fixed_clock(now()),
        ),
        surface: person.clone(),
        requester: ALICE.clone(),
    };
    let outcome = attending(channel, tools.surface.invoke(request)).await;
    (outcome.unwrap(), person.seen.get())
}

fn comment() -> InvocationRequest {
    let arguments = json!({"issue": 7, "comment": "done"});
    call(&ALICE, QUESTION, QUALIFIED, arguments)
}

// --- the grammar --------------------------------------------------------------------------------

#[test]
fn read_only_is_what_an_entry_means_when_it_says_nothing() {
    let entry = parse_allowed_tool(&format!("{QUALIFIED}:{READ_ONLY_SUFFIX}")).unwrap();
    assert_eq!(entry.effect, Some(ToolEffect::ReadOnly));
    assert!(!entry.mutation_enabled);
    assert_eq!(entry.credential, CredentialScope::NarrowReadOnly);
}

/// A typo costs a refusal, never a write.
#[test]
fn an_undeclared_effect_is_mutating_and_not_enabled() {
    let entry = parse_allowed_tool(QUALIFIED).unwrap();
    assert_eq!(entry.effect, None);
    assert!(!entry.mutation_enabled);
}

/// Per requester, and not by choice: a write carries the authority of the person who asked for it.
#[test]
fn an_operator_can_declare_a_tool_state_changing_and_enable_it() {
    let entry = parse_allowed_tool(&enabled()).unwrap();
    assert_eq!(entry.effect, Some(ToolEffect::Mutating));
    assert!(entry.mutation_enabled);
    assert_eq!(entry.credential, CredentialScope::PerRequester);
}

/// Two letters to keep the safe default; a phrase to leave it. A near miss enables nothing and does
/// not silently mean "read-only" either: it stops the deployment.
#[test]
fn enabling_mutation_costs_more_than_enabling_read_only() {
    assert!(MUTATION_SUFFIX.len() > 4 * READ_ONLY_SUFFIX.len());
    for near_miss in [
        "rw",
        "mutate",
        "mutating",
        "enable_mutation",
        "enable-mutations",
    ] {
        let spec = format!("{QUALIFIED}:{near_miss}");
        assert!(parse_allowed_tool(&spec).is_err(), "{near_miss}");
    }
}

#[test]
fn a_credential_holder_names_one_person_on_one_server() {
    let (server, person) = parse_credential_holder(HOLDER).unwrap();
    assert_eq!(server, "issues");
    assert_eq!(person, *ALICE);
}

#[test]
fn a_malformed_credential_holder_is_refused_at_load() {
    for spec in [
        "issues",
        "issues=",
        "issues=alice",
        "=discord:1",
        "issues=discord:alice",
    ] {
        assert!(parse_credential_holder(spec).is_err(), "{spec}");
    }
}

// --- what the composition root builds -----------------------------------------------------------

/// Half a grant is refused out loud at startup. Without a holder every call would be refused, which
/// is safe and looks like a working configuration until somebody tries it.
#[tokio::test]
async fn enabling_a_mutation_nobody_may_spend_stops_the_deployment() {
    let (tools, log) = deploy(&enabled(), "", &commenting()).await;
    assert!(tools.is_none());
    let misconfigured = events(&log, "composition.federation.misconfigured");
    let error = misconfigured[0]["error"].as_str().unwrap();
    for part in [QUALIFIED, "FEDERATION_CREDENTIAL_HOLDERS"] {
        assert!(error.contains(part), "{error}");
    }
}

#[tokio::test]
async fn a_holder_on_a_server_nobody_configured_stops_the_deployment() {
    // With a holder for the enabled tool too, so that the stale entry is what stops it.
    for holders in ["docs=discord:1001", "issues=discord:1001 docs=discord:1001"] {
        let (tools, log) = deploy(&enabled(), holders, &commenting()).await;
        assert!(tools.is_none(), "{holders}");
        assert_eq!(
            events(&log, "composition.federation.misconfigured").len(),
            1
        );
    }
}

#[tokio::test]
async fn startup_says_out_loud_that_the_agent_may_change_something() {
    let (tools, log) = deploy(&enabled(), HOLDER, &commenting()).await;
    assert!(tools.is_some());

    let granted = events(&log, "composition.federation.mutation_enabled");
    let [granted] = &granted[..] else {
        panic!("an operator cannot see that they granted a write: {log}")
    };
    assert_eq!(granted["tools"], format!("{{{QUALIFIED:?}}}"));
    assert_eq!(granted["holders"], format!("[{:?}]", ALICE.to_string()));
    assert_eq!(granted["level"], "WARN");

    let registered = &events(&log, "composition.federation.registered")[0];
    assert_eq!(registered["mutating"], format!("{{{QUALIFIED:?}}}"));
    assert_eq!(registered["read_only"], "[]");
}

#[tokio::test]
async fn a_read_only_deployment_reports_no_mutation() {
    let read_only = format!("{QUALIFIED}:{READ_ONLY_SUFFIX}");
    let (tools, log) = deploy(&read_only, "", &commenting()).await;
    assert!(tools.is_some());
    assert!(events(&log, "composition.federation.mutation_enabled").is_empty());
    let registered = &events(&log, "composition.federation.registered")[0];
    assert_eq!(registered["read_only"], format!("[{QUALIFIED:?}]"));
    assert_eq!(
        registered["mutating"],
        format!("{:?}", BTreeSet::<String>::new())
    );
}

// --- through the surface the reasoning loop holds -----------------------------------------------

/// The whole path of a question: `build_federation`, the surface, the desk that is attended, and the
/// ledger the gate reads. Every other test could pass with the surface wired to nothing.
#[tokio::test]
async fn the_loop_surface_asks_the_person_and_then_calls() {
    let (tools, session) = a_mutating_deployment().await;
    let (outcome, seen) = attended(&tools, Reply::Yes, comment()).await;
    assert_eq!(seen.len(), 1, "the surface proposed to nobody");
    assert_eq!(
        seen[0].arguments_rendered,
        r#"{"comment":"done","issue":7}"#
    );
    assert!(outcome.invoked);
    assert_eq!(session.call_names(), ["comment_issue"]);
}

#[tokio::test]
async fn the_loop_surface_calls_nothing_when_the_person_declines() {
    let (tools, session) = a_mutating_deployment().await;
    let (outcome, seen) = attended(&tools, Reply::No, comment()).await;
    assert_eq!(seen.len(), 1);
    assert!(!outcome.invoked);
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn silence_and_a_closed_door_are_both_refusals() {
    for how in [Reply::Silence, Reply::ClosedDoor] {
        let (tools, session) = a_mutating_deployment().await;
        let (outcome, _) = attended(&tools, how, comment()).await;
        assert!(!outcome.invoked, "{how:?}");
        assert!(session.call_names().is_empty(), "{how:?}");
    }
}

/// A background path, or a deployment that wired no surface.
#[tokio::test]
async fn a_run_with_nobody_attending_changes_nothing() {
    let (tools, session) = a_mutating_deployment().await;
    let outcome = tools.surface.invoke(comment()).await.unwrap();
    assert!(!outcome.invoked);
    assert!(session.call_names().is_empty());
}

#[tokio::test]
async fn a_reply_from_someone_other_than_the_requester_changes_nothing() {
    let (tools, session) = a_mutating_deployment().await;
    let (outcome, _) = attended(&tools, Reply::SomebodyElsesYes, comment()).await;
    assert!(!outcome.invoked);
    assert!(session.call_names().is_empty());
}

/// The gate is for mutations. Read-only answers must not grow a prompt.
#[tokio::test]
async fn a_read_only_tool_is_called_without_asking_anyone() {
    let session = FakeSession::offering([read_tool("search", "search the issues")]);
    let (tools, _) = deploy("issues:search:ro", "", &session).await;
    let question = "search the issues for the deploy";
    let request = call(
        &ALICE,
        question,
        "issues:search",
        json!({"query": question}),
    );
    let (outcome, seen) = attended(&tools.unwrap(), Reply::Yes, request).await;
    assert!(outcome.invoked);
    assert!(seen.is_empty());
}
