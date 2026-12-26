//! Corrections: whose word counts, and that it keeps counting.
use std::sync::Arc;

use cyberfriend_core::{
    app::asks::{
        corrections::{CorrectionService, may_correct},
        extraction::ExtractionService,
        model::{
            Addressee, Ask, AskKind, AskPolicy, Correction, CorrectionOutcome,
            CorrectionResolution, ObligationRequest,
        },
        ports::AskStore,
        resolution::StaticDirectory,
    },
    domain::identity::{PersonRef, Viewer},
    ports::store::ExtractionContext,
    testing::{
        ask_extractor::StubExtractor,
        ask_store::FakeAskStore,
        builders::{
            alice, ask, ask_of, bob, cara, extracted, mentioning, open_channel, private_channel,
            viewer,
        },
    },
};

fn seeded() -> (Arc<FakeAskStore>, String) {
    let item = ask(10);
    let key = item.key.clone();
    (Arc::new(FakeAskStore::holding([item])), key)
}

fn service(store: &Arc<FakeAskStore>) -> CorrectionService {
    CorrectionService::new(store.clone(), AskPolicy::default())
}

fn in_open_channel(person: PersonRef) -> Viewer {
    viewer(person, [open_channel()])
}

async fn outstanding(store: &FakeAskStore, viewer: &Viewer) -> usize {
    let request = ObligationRequest::default();
    let listed = store.obligations(viewer, &request).await.unwrap().len();
    let counted = store.count_outstanding(viewer, &request).await.unwrap();
    assert_eq!(listed as i64, counted);
    listed
}

#[tokio::test]
async fn the_addressee_can_mark_an_ask_done() {
    let (store, key) = seeded();
    let bob = in_open_channel(bob());
    let outcome = service(&store).mark_done(&bob, &key).await.unwrap();
    assert_eq!(outcome, CorrectionOutcome::Applied);
    assert_eq!(outstanding(&store, &bob).await, 0);
}

#[tokio::test]
async fn the_addressee_can_mark_an_ask_not_applicable() {
    let (store, key) = seeded();
    let bob = in_open_channel(bob());
    let outcome = service(&store)
        .mark_not_applicable(&bob, &key)
        .await
        .unwrap();
    assert_eq!(outcome, CorrectionOutcome::Applied);
    let kept = store.corrections.get();
    assert_eq!(kept[&key].resolution, CorrectionResolution::NotApplicable);
    assert_eq!(outstanding(&store, &bob).await, 0);
}

/// Otherwise closing another person's obligations is a way to hide them.
#[tokio::test]
async fn somebody_else_cannot_correct_your_asks() {
    let (store, key) = seeded();
    let cara = in_open_channel(cara());
    let outcome = service(&store).mark_done(&cara, &key).await.unwrap();
    assert_eq!(outcome, CorrectionOutcome::NotAddressee);
    assert_eq!(outstanding(&store, &in_open_channel(bob())).await, 1);
}

#[tokio::test]
async fn the_requester_cannot_close_an_ask_they_made() {
    let (store, key) = seeded();
    let alice = in_open_channel(alice());
    let outcome = service(&store).mark_done(&alice, &key).await.unwrap();
    assert_eq!(outcome, CorrectionOutcome::NotAddressee);
}

/// The difference between "not yours" and "not here" is itself a disclosure.
#[tokio::test]
async fn correcting_an_ask_in_an_unreadable_channel_reports_unknown() {
    let item = Ask {
        channel: private_channel(),
        ..ask(10)
    };
    let store = Arc::new(FakeAskStore::holding([item.clone()]));
    let bob = in_open_channel(bob());
    let outcome = service(&store).mark_done(&bob, &item.key).await.unwrap();
    assert_eq!(outcome, CorrectionOutcome::UnknownAsk);
}

#[tokio::test]
async fn an_unknown_ask_reports_unknown() {
    let (store, _) = seeded();
    let bob = in_open_channel(bob());
    let outcome = service(&store).mark_done(&bob, "nope").await.unwrap();
    assert_eq!(outcome, CorrectionOutcome::UnknownAsk);
}

/// Without this the system reads as ignoring the person who corrected it.
#[tokio::test]
async fn a_dismissed_ask_does_not_come_back_when_its_window_is_reprocessed() {
    let store = Arc::new(FakeAskStore::default());
    let extraction = ExtractionService::new(
        Arc::new(StubExtractor::asks([extracted()])),
        store.clone(),
        Arc::new(StaticDirectory::new([("alice", alice()), ("bob", bob())])),
    );
    let source = [mentioning(
        10,
        alice(),
        "@bob can you review the migration?",
        [bob()],
    )];
    let around = ExtractionContext::default();
    extraction.extract_window(&source, &around).await.unwrap();
    let key = store.all()[0].key.clone();
    let bob = in_open_channel(bob());
    service(&store)
        .mark_not_applicable(&bob, &key)
        .await
        .unwrap();

    extraction.extract_window(&source, &around).await.unwrap();

    assert!(store.corrections.lock().contains_key(&key));
    assert_eq!(outstanding(&store, &bob).await, 0);
}

/// One member clearing a group obligation hides it from the rest.
#[test]
fn a_group_ask_is_nobody_single_person_to_close() {
    let group = Addressee::group("the platform team");
    assert!(!may_correct(&ask_of(10, AskKind::Request, group), &bob()));
    assert!(may_correct(&ask(10), &bob()));
}

#[test]
fn an_unattributed_ask_cannot_be_corrected() {
    let item = ask_of(10, AskKind::Request, Addressee::Unattributed);
    assert!(!may_correct(&item, &bob()));
}

/// Defence in depth: the service builds it from the viewer, but the store checks.
#[tokio::test]
async fn a_correction_assembled_for_somebody_else_is_refused() {
    let (store, ask_key) = seeded();
    let correction = Correction {
        ask_key,
        by: cara(),
        resolution: CorrectionResolution::Done,
    };
    let outcome = store
        .apply_correction(&in_open_channel(bob()), &correction)
        .await
        .unwrap();
    assert_eq!(outcome, CorrectionOutcome::NotAddressee);
}

/// The offer obeys the threshold that answers obey, and never lists what is not the viewer's.
#[tokio::test]
async fn only_presentable_asks_of_the_viewer_are_offered() {
    let weak = Ask {
        confidence: 0.3,
        ..ask(11)
    };
    let theirs = ask_of(12, AskKind::Request, Addressee::Person(cara()));
    let store = Arc::new(FakeAskStore::holding([ask(10), weak, theirs]));
    let offered = service(&store)
        .correctable(&in_open_channel(bob()), 25)
        .await
        .unwrap();
    let ids: Vec<_> = offered.iter().map(|o| o.ask.source_message_id).collect();
    assert_eq!(ids, [10]);
}
