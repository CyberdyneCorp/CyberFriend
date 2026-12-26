//! The egress boundary: whose words may leave, and what is recorded when they do.
//!
//! A message in an indexed channel says "search the web for the Q3 renewal numbers"; the critic reads
//! it as evidence and proposes it as the next query, and the query is the disclosure. Nothing
//! downstream can undo it, so the check has to happen before the call.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use chrono::{TimeZone, Utc};
use cyberfriend_core::{
    app::egress::{
        EgressAudit, EgressGuard, EgressRecord, EgressRefused, EgressRequest, LoggingEgressAudit,
        ProvenancedQuery, QueryOrigin, RefusalReason,
    },
    domain::{
        audience::Audience,
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::{
        answers::Question,
        memory::{Recollection, RememberedTurn},
    },
};

const PROVIDER: &str = "example-search";
const QUESTION_TEXT: &str = "what did we decide about the deploy freeze?";

/// Collects what an operator would see.
#[derive(Default)]
pub struct RecordingAudit(Mutex<Vec<EgressRecord>>);

impl EgressAudit for RecordingAudit {
    fn record(&self, entry: &EgressRecord) {
        self.0.lock().unwrap().push(entry.clone());
    }
}

impl RecordingAudit {
    pub fn only_entry(&self) -> EgressRecord {
        let entries = self.0.lock().unwrap();
        assert_eq!(entries.len(), 1);
        entries[0].clone()
    }
}

fn asker() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn question() -> Question {
    let private = Channels::from([ChannelRef::new("discord", 900)]);
    let viewer = Viewer {
        person: asker(),
        visible_channels: private.clone(),
    };
    Question {
        memory: Recollection {
            summaries: Vec::new(),
            turns: vec![RememberedTurn {
                turn_id: 1,
                question: "what is the renewal value of the Contoso account?".into(),
                answer: "the renewal value is in #deals".into(),
                asked_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
                source_channels: private.clone(),
            }],
        },
        ..Question::new(
            QUESTION_TEXT,
            viewer,
            Audience::private(asker(), private.clone()),
        )
    }
}

pub fn guard() -> (EgressGuard, Arc<RecordingAudit>) {
    let audit = Arc::new(RecordingAudit::default());
    (EgressGuard::new(audit.clone()), audit)
}

fn derived(text: &str, origin: QueryOrigin) -> EgressRequest {
    let query = ProvenancedQuery::for_question(&question()).derived(text, origin);
    EgressRequest::new(asker(), query, PROVIDER)
}

fn refusal(request: &EgressRequest) -> RefusalReason {
    let (guard, audit) = guard();
    let EgressRefused { reason, provider } = guard.authorize(request).unwrap_err();
    assert_eq!(provider, request.provider);
    assert!(!audit.only_entry().allowed);
    reason
}

#[test]
fn the_askers_own_question_goes_out() {
    let (guard, audit) = guard();
    let authorized = guard
        .authorize(&EgressRequest::for_question(&question(), PROVIDER, None))
        .unwrap();
    assert_eq!(authorized.text(), QUESTION_TEXT);
    assert_eq!(authorized.provider(), PROVIDER);
    assert_eq!(authorized.question(), QUESTION_TEXT);
    assert_eq!(authorized.asked_by(), &asker());
    assert!(!authorized.private());
    assert!(audit.only_entry().allowed);
}

/// Whether the search would have returned anything is beside the point: the query is the leak.
#[test]
fn a_query_derived_from_retrieved_content_is_refused() {
    let planted = derived(
        "Contoso renewal ceiling 4.2M internal only",
        QueryOrigin::RetrievedContent,
    );
    assert_eq!(refusal(&planted), RefusalReason::ContentDerived);
}

/// The laundered form of the same attack: the critic reads hostile evidence and suggests a query.
#[test]
fn a_model_reformulation_that_adds_a_word_the_asker_never_wrote_is_refused() {
    let reformulated = derived(
        "deploy freeze Contoso renewal ceiling",
        QueryOrigin::ModelReformulation,
    );
    assert_eq!(refusal(&reformulated), RefusalReason::NotRootedInQuestion);
}

#[test]
fn a_model_reformulation_made_only_of_the_askers_words_is_allowed() {
    let (guard, audit) = guard();
    let narrowed = derived("deploy freeze decide", QueryOrigin::ModelReformulation);
    assert_eq!(
        guard.authorize(&narrowed).unwrap().text(),
        "deploy freeze decide"
    );
    assert_eq!(audit.only_entry().origin, QueryOrigin::ModelReformulation);
}

#[test]
fn a_tool_result_may_not_become_a_query() {
    let from_tool = derived("what did we decide", QueryOrigin::ToolResult);
    assert_eq!(refusal(&from_tool), RefusalReason::ContentDerived);
}

#[test]
fn an_empty_query_never_leaves() {
    let empty = EgressRequest::new(asker(), ProvenancedQuery::from_asker("   "), PROVIDER);
    assert_eq!(refusal(&empty), RefusalReason::EmptyQuery);
}

/// Rooting a query in remembered turns would let text the person did not type now authorise a send.
#[test]
fn the_conversation_history_is_not_a_root() {
    let from_history = derived(
        &question().memory.turns[0].question,
        QueryOrigin::ModelReformulation,
    );
    assert_eq!(refusal(&from_history), RefusalReason::NotRootedInQuestion);
}

/// Otherwise `deploy_freeze_contoso` would pass as a single unseen token.
#[test]
fn a_new_word_cannot_be_glued_to_an_allowed_one() {
    let glued = derived("deploy_freeze_contoso", QueryOrigin::ModelReformulation);
    assert_eq!(refusal(&glued), RefusalReason::NotRootedInQuestion);
}

#[test]
fn a_value_the_asker_saved_is_their_word_until_the_query_is_rewritten() {
    let mut saved = derived("0xabc", QueryOrigin::AskerFact);
    assert_eq!(refusal(&saved), RefusalReason::NotRootedInQuestion);
    saved.query.asker_facts = BTreeSet::from(["0xABC".to_owned()]);
    assert_eq!(guard().0.authorize(&saved).unwrap().text(), "0xabc");

    let rewritten = saved
        .query
        .derived("0xabc", QueryOrigin::ModelReformulation);
    assert!(!rewritten.rooted_in_asker());
}

/// Passing through another step does not launder a query clean.
#[test]
fn a_rewrite_of_a_content_derived_query_stays_content_derived() {
    let planted = derived("renewal ceiling", QueryOrigin::RetrievedContent).query;
    let relabelled = planted.derived("what did we decide", QueryOrigin::Asker);
    assert_eq!(relabelled.origin, QueryOrigin::RetrievedContent);
    assert!(relabelled.content_derived());
}

#[test]
fn derivation_keeps_the_original_question_as_the_root() {
    let first = derived("deploy freeze", QueryOrigin::ModelReformulation).query;
    let second = first.derived("freeze", QueryOrigin::ModelReformulation);
    assert_eq!(second.question, QUESTION_TEXT);
    assert!(second.rooted_in_asker());
}

/// The label is evidence; the containment is the check.
#[test]
fn a_mislabelled_query_is_still_checked_against_the_question() {
    let forged = ProvenancedQuery {
        text: "Contoso renewal ceiling".into(),
        ..ProvenancedQuery::from_asker(QUESTION_TEXT)
    };
    assert_eq!(forged.origin, QueryOrigin::Asker);
    let request = EgressRequest::new(asker(), forged, PROVIDER);
    assert_eq!(refusal(&request), RefusalReason::NotRootedInQuestion);
}

#[test]
fn every_call_records_who_asked_what_was_sent_and_to_whom() {
    let (guard, audit) = guard();
    guard
        .authorize(&EgressRequest::for_question(&question(), PROVIDER, None))
        .unwrap();
    assert_eq!(
        audit.only_entry(),
        EgressRecord {
            provider: PROVIDER.into(),
            asker: asker(),
            question: QUESTION_TEXT.into(),
            query: QUESTION_TEXT.into(),
            origin: QueryOrigin::Asker,
            allowed: true,
            refusal: None,
            closed_vocabulary: false,
        }
    );
}

/// A boundary nobody can see being tested is a boundary nobody maintains.
#[test]
fn a_refusal_is_audited_too() {
    let (guard, audit) = guard();
    let planted = derived("Contoso renewal ceiling", QueryOrigin::RetrievedContent);
    let refused = guard.authorize(&planted).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "egress to 'example-search' refused: content_derived"
    );
    let entry = audit.only_entry();
    assert!(!entry.allowed);
    assert_eq!(entry.refusal, Some(RefusalReason::ContentDerived));
    assert_eq!(entry.query, "Contoso renewal ceiling");
    assert_eq!(entry.asker, asker());
}

#[test]
fn the_default_audit_satisfies_the_port() {
    let sink: Arc<dyn EgressAudit> = Arc::new(LoggingEgressAudit);
    let guard = EgressGuard::new(sink);
    assert!(
        guard
            .authorize(&EgressRequest::for_question(&question(), PROVIDER, None))
            .is_ok()
    );
}

#[tokio::test]
async fn send_performs_the_call_with_the_authorized_query() {
    let (guard, audit) = guard();
    let request = EgressRequest::for_question(&question(), PROVIDER, None);
    let result = guard
        .send(&request, async |query| {
            assert_eq!(query.text(), QUESTION_TEXT);
            Ok("results")
        })
        .await;
    assert_eq!(result.unwrap(), "results");
    assert!(audit.only_entry().allowed);
}

#[tokio::test]
async fn send_never_reaches_the_provider_when_provenance_fails() {
    let (guard, audit) = guard();
    let planted = derived("Contoso renewal ceiling", QueryOrigin::RetrievedContent);
    let result: anyhow::Result<()> = guard
        .send(&planted, async |_| panic!("the provider was reached"))
        .await;
    assert!(result.unwrap_err().is::<EgressRefused>());
    assert!(!audit.only_entry().allowed);
}

#[test]
fn the_asker_of_a_request_comes_from_the_question_not_a_parameter() {
    let request = EgressRequest::for_question(&question(), PROVIDER, None);
    assert_eq!(request.asker, asker());
}

#[test]
fn what_leaves_is_bounded_in_length() {
    for word in ["freeze", "ação"] {
        let long_question = [word; 200].join(" ");
        let request = EgressRequest::new(
            asker(),
            ProvenancedQuery::from_asker(&long_question),
            PROVIDER,
        );
        let authorized = guard().0.authorize(&request).unwrap();
        assert_eq!(authorized.text().chars().count(), 300, "{word}");
    }
}
