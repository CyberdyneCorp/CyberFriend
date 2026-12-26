//! Decisions, read in the ask pass: which messages reach the model, what is stored.
//!
//! The candidate filter is English-only for asks, so the decision markers are the only way a
//! Portuguese conclusion nobody was addressed in is ever read. They are tested here against the way
//! people in this server actually write.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        asks::{
            candidates::CandidateFilter,
            extraction::{ExtractionReport, ExtractionService},
            model::AddresseeSignal,
            resolution::StaticDirectory,
        },
        decisions::model::{ExtractedDecision, decision_key},
    },
    domain::messages::Message,
    ports::store::ExtractionContext,
    testing::{
        ask_extractor::StubExtractor,
        ask_store::FakeAskStore,
        builders::{alice, bob, extracted, mentioning, message, reply},
        decision_store::FakeDecisionStore,
    },
};

fn deploy() -> ExtractedDecision {
    ExtractedDecision {
        summary: "O deploy passa a ser na sexta".into(),
        topic: "deploy".into(),
        confidence: 0.9,
    }
}

fn service(extractor: impl Into<Arc<StubExtractor>>) -> ExtractionService {
    let directory = StaticDirectory::new([("alice", alice()), ("bob", bob())]);
    let store = Arc::new(FakeAskStore::default());
    ExtractionService::new(extractor.into(), store, Arc::new(directory))
}

async fn extract(
    extractor: impl Into<Arc<StubExtractor>>,
    decisions: &Arc<FakeDecisionStore>,
    messages: &[Message],
) -> ExtractionReport {
    service(extractor)
        .with_decisions(decisions.clone())
        .extract_window(messages, &ExtractionContext::default())
        .await
        .unwrap()
}

fn evidence_of_deploy(decisions: &FakeDecisionStore) -> Vec<i64> {
    let stored = decisions.decisions.lock();
    stored[&decision_key(10, "deploy")]
        .evidence_message_ids
        .clone()
}

fn signal(content: &str) -> Option<AddresseeSignal> {
    CandidateFilter::default().signal(&message(1, alice(), content))
}

// --- the signal -------------------------------------------------------------

#[test]
fn a_conclusion_is_a_candidate_in_either_language() {
    for content in [
        "fechou, vamos com Postgres então",
        "fechado! deploy na sexta",
        "bora de Vercel mesmo",
        "ficou decidido: o deploy passa pra sexta",
        "tá decidido, sem reunião na segunda",
        "ta decidido entao",
        "decidimos manter o Redis",
        "combinado, eu subo amanhã",
        "vamos seguir com o plano B",
        "então fica assim, release quinzenal",
        "ficou definido que o onboarding é remoto",
        "we decided to ship on friday",
        "ok, let's go with the managed database",
        "lets go with option 2",
        "agreed, final call is monday",
        // Alone, so removing it from the markers fails here: "agreed" above would otherwise carry
        // the case.
        "final call: we ship monday",
    ] {
        assert_eq!(
            signal(content),
            Some(AddresseeSignal::Decision),
            "{content}"
        );
    }
}

/// Silent outside its signals: these reach no model at all.
#[test]
fn a_proposal_or_a_status_carries_no_decision_signal() {
    for content in [
        "que tal usar Postgres?",
        "acho que devíamos trocar de provedor",
        "o deploy quebrou de novo",
        "decididamente não gosto disso",
        "they disagreed about the schema",
        // Forms left out of the markers because they are mostly something else, and every match is
        // a model call.
        "a loja tá fechada hoje",
        "vamos de carro ou de metrô?",
        "I am going with my family this weekend",
    ] {
        assert_eq!(signal(content), None, "{content}");
    }
}

/// The stronger addressee signal is kept; the message is read either way.
#[test]
fn a_mention_still_wins_over_the_decision_signal() {
    let source = mentioning(1, alice(), "@bob fechou, vamos com Postgres", [bob()]);
    let found = CandidateFilter::default().signal(&source);
    assert_eq!(found, Some(AddresseeSignal::Mention));
}

// --- recording --------------------------------------------------------------

#[tokio::test]
async fn a_decision_is_stored_against_the_message_that_concluded_it() {
    let decisions = Arc::new(FakeDecisionStore::default());
    let source = message(10, alice(), "fechou, deploy na sexta");
    let window = [
        message(9, bob(), "que tal deploy na sexta?"),
        source.clone(),
    ];
    let report = extract(StubExtractor::decisions([deploy()]), &decisions, &window).await;

    assert_eq!(report.decisions, 1);
    let stored = decisions.decisions.get()[&decision_key(10, "deploy")].clone();
    assert_eq!(stored.source_message_id, 10);
    assert_eq!(stored.author, alice());
    assert_eq!(stored.decided_at, source.created_at);
    assert_eq!(stored.summary, deploy().summary);
    // The proposal was shown to the model, so it is evidence the decision rests on: deleting it or
    // opting out of it has to reach this row.
    assert_eq!(stored.evidence_message_ids, [10, 9]);
}

#[tokio::test]
async fn the_reply_parent_is_evidence_too() {
    let decisions = Arc::new(FakeDecisionStore::default());
    let around = ExtractionContext {
        parents: [(9, message(9, bob(), "deploy na sexta?"))].into(),
        ..ExtractionContext::default()
    };
    service(StubExtractor::decisions([deploy()]))
        .with_decisions(decisions.clone())
        .extract_window(&[reply(10, alice(), "fechado", 9)], &around)
        .await
        .unwrap();
    assert_eq!(evidence_of_deploy(&decisions), [10, 9]);
}

/// How an edit that takes a decision back removes it.
#[tokio::test]
async fn a_re_run_that_finds_nothing_withdraws_the_decision() {
    let decisions = Arc::new(FakeDecisionStore::default());
    let source = message(10, alice(), "fechou, deploy na sexta");
    extract(StubExtractor::decisions([deploy()]), &decisions, &[source]).await;
    assert_eq!(decisions.decisions.lock().len(), 1);

    let content = "fechou? deploy na sexta ainda está em aberto";
    let edited = message(10, alice(), content);
    extract(StubExtractor::default(), &decisions, &[edited]).await;
    assert!(decisions.decisions.lock().is_empty());
}

/// The edited message is no longer a candidate, so no model call prunes it.
#[tokio::test]
async fn an_edit_that_removes_every_signal_still_withdraws_the_decision() {
    let decisions = Arc::new(FakeDecisionStore::default());
    let source = message(10, alice(), "fechou, deploy na sexta");
    extract(StubExtractor::decisions([deploy()]), &decisions, &[source]).await;

    let edited = message(10, alice(), "deploy talvez na sexta");
    let extractor = Arc::new(StubExtractor::default());
    extract(extractor.clone(), &decisions, &[edited]).await;

    assert_eq!(extractor.calls.get(), []);
    assert!(decisions.decisions.lock().is_empty());
    assert_eq!(decisions.withdrawn.get(), [10]);
}

#[tokio::test]
async fn the_same_topic_twice_in_one_message_is_one_decision() {
    let decisions = Arc::new(FakeDecisionStore::default());
    let again = ExtractedDecision {
        summary: "Deploy on Friday".into(),
        topic: "Deploy".into(),
        confidence: 0.8,
    };
    let source = message(10, alice(), "fechou, deploy na sexta");
    let twice = StubExtractor::decisions([deploy(), again]);
    let report = extract(twice, &decisions, &[source]).await;
    assert_eq!(report.decisions, 1);
    assert_eq!(decisions.decisions.lock().len(), 1);
}

#[tokio::test]
async fn a_decision_store_failure_does_not_cost_the_asks() {
    let decisions = Arc::new(FakeDecisionStore::failing());
    let source = mentioning(10, alice(), "@bob fechou, pode revisar?", [bob()]);
    let both = StubExtractor::returning([extracted()], [deploy()]);
    let report = extract(both, &decisions, &[source]).await;
    assert_eq!(report.recorded, 1);
    assert_eq!(report.decisions_failed, 1);
}

#[tokio::test]
async fn without_a_decision_store_decisions_are_dropped_quietly() {
    let source = message(10, alice(), "fechou, deploy na sexta");
    let report = service(StubExtractor::decisions([deploy()]))
        .extract_window(&[source], &ExtractionContext::default())
        .await
        .unwrap();
    let expected = ExtractionReport {
        candidates: 1,
        ..ExtractionReport::default()
    };
    assert_eq!(report, expected);
}
