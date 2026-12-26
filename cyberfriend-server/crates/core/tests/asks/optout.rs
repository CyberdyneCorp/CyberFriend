//! Per-person opt-out: what it covers, and the order it does it in.
//!
//! Two of these are about sequencing rather than about outcomes, because the failures they describe
//! leave a corpus that looks purged and is not.
use std::sync::Arc;

use cyberfriend_core::{
    app::optout::{OptOutReport, OptOutService},
    domain::{identity::PersonRef, messages::Message},
    testing::{
        builders::{alice, bob, message},
        optout_registry::FakeRegistry,
    },
};

const REASON: &str = "asked to leave";

fn msg(id: i64, author: PersonRef) -> Message {
    message(id, author, "hello")
}

/// A service with every half wired, and what it is wired to.
fn wired() -> (OptOutService, Arc<FakeRegistry>) {
    let registry = Arc::new(FakeRegistry::default());
    let documents = Some(registry.clone() as Arc<_>);
    let traces = Some(registry.clone() as Arc<_>);
    let service = OptOutService::new(registry.clone(), documents, traces);
    (service, registry)
}

async fn opted_out(service: &OptOutService) -> OptOutReport {
    service.opt_out(&alice(), REASON).await.unwrap()
}

/// In the other order there is a window between the delete and the flag in which a backfill page
/// re-imports exactly what was just removed, and the opt-out still reports success.
#[tokio::test]
async fn the_exclusion_is_recorded_before_the_purge() {
    let registry = Arc::new(FakeRegistry::default());
    let service = OptOutService::new(registry.clone(), Some(registry.clone()), None);

    opted_out(&service).await;

    let expected = ["exclude:asked to leave", "purge", "documents"];
    assert_eq!(registry.calls.get(), expected);
}

/// The quoting traces are found through the person's message rows, so marking them after the purge
/// would find none.
#[tokio::test]
async fn traces_are_marked_after_the_flag_and_before_the_purge() {
    let (service, registry) = wired();

    let report = opted_out(&service).await;

    let expected = ["exclude:asked to leave", "traces", "purge", "documents"];
    assert_eq!(registry.calls.get(), expected);
    assert_eq!(report.traces, 3);
    // Scheduled, not removed: not counted as purged.
    assert_eq!(report.total(), 22);
}

/// An opt-out that withdraws the message and leaves the attached PDF searchable has removed the index
/// entry and kept the content.
#[tokio::test]
async fn it_covers_uploads_and_not_only_messages() {
    let (service, _) = wired();
    let report = opted_out(&service).await;
    assert_eq!(report.documents, 5);
    assert_eq!(report.total(), 22);
}

#[tokio::test]
async fn without_a_document_store_the_report_shows_the_gap() {
    let service = OptOutService::new(Arc::new(FakeRegistry::default()), None, None);
    let report = opted_out(&service).await;
    assert_eq!(report.documents, 0);
    assert_eq!(report.corpus.messages, 7);
}

/// Purged is purged; only a later backfill of what the platform still holds can bring anything back,
/// and that is a new decision.
#[tokio::test]
async fn opting_back_in_clears_the_exclusion_and_restores_nothing() {
    let (service, registry) = wired();

    opted_out(&service).await;
    service.opt_in(&alice()).await.unwrap();

    assert!(!service.excludes(&alice()).await.unwrap());
    assert_eq!(registry.purged.get(), [alice()]);
    let calls = registry.calls.get();
    assert_eq!(calls[4..], ["clear"]);
}

#[tokio::test]
async fn an_opted_out_author_is_dropped_before_storage() {
    let (service, _) = wired();
    opted_out(&service).await;

    let page = vec![msg(1, alice()), msg(2, bob()), msg(3, alice())];
    let kept = service.filter_messages(page).await.unwrap();

    assert_eq!(kept, [msg(2, bob())]);
}

#[tokio::test]
async fn filtering_nobody_returns_the_page_unchanged() {
    let (service, _) = wired();
    let page = vec![msg(1, alice()), msg(2, bob())];

    let kept = service.filter_messages(page.clone()).await.unwrap();
    assert_eq!(kept, page);
    let none = service.filter_messages(Vec::new()).await.unwrap();
    assert!(none.is_empty());
}
