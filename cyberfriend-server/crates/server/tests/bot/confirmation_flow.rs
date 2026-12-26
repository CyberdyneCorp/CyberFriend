//! From the call a run wants to make to the approval the gate reads.
//!
//! The surface and the ask service are the ones the composition builds: a desk over a ledger of its
//! own would collect approvals that nothing reads, and look like success from inside.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest},
        authorization::{
            ConfirmationLedger, ConfirmationPrompt, ConfirmationState, CredentialScope,
            InvocationRequest, ToolEffect, ToolPermit,
        },
        clock::fixed_clock,
        confirmation::{
            ConfirmationChannel, ConfirmationDesk, ConfirmationReply, ConfirmationSurface,
            ConfirmationVerdict, DEFAULT_RESPONSE_WINDOW, attending, seek_confirmation,
        },
        reasoning::ports::ToolOutcome,
    },
    ports::answers::{Answer, AnswerService, Question},
    testing::Shared,
};
use cyberfriend_server::composition::{
    AskParts, FederatedTools, build_ask_service, build_federation,
};
use serde_json::{Value, json};

use crate::support::{
    ALICE, FakeSession, GENERAL, LEAD, arguments, call, channel, edges_with, now, person, readers,
    settings, tool,
};

const TOOL: &str = "issues:close";
const QUESTION: &str = "close issue 42 please";

/// Approves everything it is shown, as the person who asked.
#[derive(Default)]
struct Approving(Shared<Vec<ConfirmationPrompt>>);

#[async_trait]
impl ConfirmationSurface for Approving {
    async fn ask(
        &self,
        prompt: &ConfirmationPrompt,
        _window: Duration,
    ) -> anyhow::Result<Option<ConfirmationReply>> {
        self.0.lock().push(prompt.clone());
        Ok(Some(ConfirmationReply {
            responder: prompt.requester.clone(),
            granted: true,
        }))
    }
}

// --- the surface the loop holds -----------------------------------------------------------------

/// One enabled tool that changes something, on a server Alice has a credential for.
async fn mutating() -> (FederatedTools, Arc<FakeSession>) {
    let session = FakeSession::offering([tool("close", "close an issue", ToolEffect::Mutating)]);
    let settings = settings(&[
        ("FEDERATION_SERVERS", "issues=inproc://issues"),
        ("FEDERATION_TOOL_ALLOWLIST", "issues:close:enable-mutation"),
        ("FEDERATION_CREDENTIAL_HOLDERS", "issues=discord:1001"),
    ]);
    let tools = build_federation(&settings, &edges_with("issues", &session), None, None).await;
    (tools.unwrap().expect("it did not federate"), session)
}

/// Makes Alice's call while she approves everything.
async fn attended(tools: &FederatedTools, sent: Value) -> (ToolOutcome, Vec<ConfirmationPrompt>) {
    let surface = Arc::new(Approving::default());
    let ledger = tools.confirmations.clone();
    let desk = ConfirmationDesk::new(ledger, DEFAULT_RESPONSE_WINDOW, fixed_clock(now()));
    let channel = ConfirmationChannel {
        desk,
        surface: surface.clone(),
        requester: ALICE.clone(),
    };
    let request = call(&ALICE, QUESTION, TOOL, sent);
    let outcome = attending(channel, tools.surface.invoke(request)).await;
    (outcome.unwrap(), surface.0.get())
}

#[tokio::test]
async fn the_surface_the_loop_holds_puts_the_mutation_to_the_person() {
    let (tools, session) = mutating().await;
    let (outcome, asked) = attended(&tools, json!({"issue": 42})).await;
    assert_eq!(asked.len(), 1, "nobody was asked");
    assert!(outcome.invoked);
    assert_eq!(session.call_names(), ["close"]);
}

#[tokio::test]
async fn the_same_surface_calls_nothing_when_nobody_is_attending() {
    let (tools, session) = mutating().await;
    let request = call(&ALICE, QUESTION, TOOL, json!({"issue": 42}));
    let outcome = tools.surface.invoke(request).await.unwrap();
    assert!(!outcome.invoked);
    assert!(session.calls.get().is_empty());
}

/// What a person approves is the call, not the name of the tool.
#[tokio::test]
async fn the_surface_shows_the_arguments_it_is_about_to_send() {
    let (tools, session) = mutating().await;
    let sent = json!({"issue": 7, "comment": "done"});
    let (_, asked) = attended(&tools, sent.clone()).await;
    assert_eq!(
        asked[0].arguments_rendered,
        r#"{"comment":"done","issue":7}"#
    );
    assert_eq!(session.calls.get(), [("close".to_owned(), arguments(sent))]);
}

// --- the ask service ----------------------------------------------------------------------------

/// An answer that wants to change something, as a run would.
struct Mutating {
    prompt: ConfirmationPrompt,
    verdicts: Shared<Vec<ConfirmationVerdict>>,
}

#[async_trait]
impl AnswerService for Mutating {
    async fn answer(&self, _: &Question) -> anyhow::Result<Answer> {
        let verdict = seek_confirmation(&self.prompt).await?;
        self.verdicts.lock().push(verdict);
        Ok(Answer::new("done"))
    }
}

struct Asked {
    ledger: Arc<ConfirmationLedger>,
    request: InvocationRequest,
    prompts: usize,
    verdicts: Vec<ConfirmationVerdict>,
}

/// The lead asks for the change, over an ask service that was given the ledger or was not.
async fn asked(with_ledger: bool) -> Asked {
    let ledger = Arc::new(ConfirmationLedger::default());
    let permit = ToolPermit {
        qualified_name: TOOL.into(),
        server: "issues".into(),
        tool: "close".into(),
        effect: ToolEffect::Mutating,
        credential: CredentialScope::PerRequester,
        mutation_enabled: true,
        personal: false,
    };
    let request = call(&person(LEAD), QUESTION, TOOL, json!({"issue": 42}));
    let answers = Arc::new(Mutating {
        prompt: ledger.propose(&request, &permit, now()),
        verdicts: Shared::default(),
    });
    let parts = AskParts {
        confirmations: with_ledger.then(|| ledger.clone()),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers(), answers.clone(), parts, fixed_clock(now()));
    let surface = Arc::new(Approving::default());
    let options = AskOptions {
        confirm: Some(surface.clone()),
        ..AskOptions::default()
    };
    let question = AskRequest {
        asker: person(LEAD),
        text: QUESTION.into(),
        destination: Some(channel(GENERAL)),
        location_id: GENERAL,
    };
    asks.ask(&question, options).await.unwrap();
    Asked {
        ledger,
        request,
        prompts: surface.0.get().len(),
        verdicts: answers.verdicts.get(),
    }
}

#[tokio::test]
async fn a_composed_ask_service_writes_into_the_federations_own_ledger() {
    let asked = asked(true).await;
    assert_eq!(asked.prompts, 1);
    assert_eq!(asked.verdicts, [ConfirmationVerdict::Granted]);
    let state = asked.ledger.state_for(&asked.request, now());
    assert_eq!(state, ConfirmationState::Granted);
}

/// No federation means no tool that changes anything, and so no desk.
#[tokio::test]
async fn a_composed_ask_service_without_a_ledger_confirms_nothing() {
    let asked = asked(false).await;
    assert_eq!(asked.verdicts, [ConfirmationVerdict::NotAttended]);
    assert_eq!(asked.prompts, 0);
}
