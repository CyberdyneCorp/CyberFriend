//! Retention policy and the pass that applies it: that "no window configured" is distinguishable
//! from "nothing to purge", that the pass covers documents as well as conversation, and that
//! running it twice is not more destructive than running it once.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_core::app::retention::{
    CorpusPurge, CorpusRetention, DocumentRetention, RetentionPolicy, RetentionService,
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 13, 12, 0, 0).unwrap()
}

/// Records what a pass asked it to remove, and from when. A second pass finds the rows gone.
#[derive(Default)]
struct FakeStore {
    cutoffs: Mutex<Vec<DateTime<Utc>>>,
}

impl FakeStore {
    fn cutoffs(&self) -> Vec<DateTime<Utc>> {
        self.cutoffs.lock().unwrap().clone()
    }

    fn first_pass(&self, cutoff: DateTime<Utc>) -> bool {
        let mut cutoffs = self.cutoffs.lock().unwrap();
        cutoffs.push(cutoff);
        cutoffs.len() == 1
    }
}

#[async_trait]
impl CorpusRetention for FakeStore {
    async fn purge_corpus_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<CorpusPurge> {
        let removed = CorpusPurge {
            windows: 2,
            messages: 5,
            asks: 1,
            fetch_records: 3,
            decisions: 0,
        };
        let first = self.first_pass(cutoff);
        Ok(if first {
            removed
        } else {
            CorpusPurge::default()
        })
    }
}

#[async_trait]
impl DocumentRetention for FakeStore {
    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64> {
        Ok(if self.first_pass(cutoff) { 4 } else { 0 })
    }
}

fn policy(days: Option<i64>) -> RetentionPolicy {
    RetentionPolicy::from_days(days).unwrap()
}

fn service(days: Option<i64>) -> (Arc<FakeStore>, Arc<FakeStore>, RetentionService) {
    let (corpus, documents) = (
        Arc::new(FakeStore::default()),
        Arc::new(FakeStore::default()),
    );
    let service = RetentionService::new(corpus.clone(), policy(days), Some(documents.clone()));
    (corpus, documents, service)
}

#[test]
fn no_window_means_retain_indefinitely() {
    assert_eq!(policy(None).cutoff(now()), None);
}

#[test]
fn the_cutoff_is_the_window_before_now() {
    let expected = now() - TimeDelta::days(30);
    assert_eq!(policy(Some(30)).cutoff(now()), Some(expected));
}

/// `RETENTION_DAYS=0` is an unset variable far more often than a request to delete the entire
/// corpus on the next pass.
#[test]
fn a_non_positive_window_is_rejected_rather_than_clamped() {
    for days in [0, -1] {
        let error = RetentionPolicy::from_days(Some(days)).unwrap_err();
        assert!(error.to_string().contains("positive"), "{days}");
    }
}

/// Reported, not silently skipped: "not configured" and "found nothing" are different.
#[tokio::test]
async fn a_disabled_policy_purges_nothing_and_says_so() {
    let (corpus, _, service) = service(None);
    let report = service.run_once(now()).await.unwrap();
    assert!(!report.ran());
    assert_eq!(report.total(), 0);
    assert!(corpus.cutoffs().is_empty());
}

/// An upload outlives the message that carried it; retention that covers conversation and not
/// documents leaves the archive it was meant to remove.
#[tokio::test]
async fn a_pass_purges_both_corpora_at_the_same_cutoff() {
    let (corpus, documents, service) = service(Some(30));
    let report = service.run_once(now()).await.unwrap();
    let expected = now() - TimeDelta::days(30);
    assert_eq!(corpus.cutoffs(), [expected]);
    assert_eq!(documents.cutoffs(), [expected]);
    assert_eq!(report.cutoff, Some(expected));
    assert_eq!(report.corpus.messages, 5);
    assert_eq!(report.document_entries, 4);
    assert_eq!(report.total(), 15);
}

#[tokio::test]
async fn a_second_pass_is_a_no_op() {
    let (_, _, service) = service(Some(30));
    service.run_once(now()).await.unwrap();
    let second = service.run_once(now()).await.unwrap();
    assert!(second.ran());
    assert_eq!(second.total(), 0);
}

/// Without a document store the pass still runs, and the report shows the gap.
#[tokio::test]
async fn documents_are_not_silently_uncovered() {
    let corpus = Arc::new(FakeStore::default());
    let service = RetentionService::new(corpus, policy(Some(7)), None);
    let report = service.run_once(now()).await.unwrap();
    assert!(report.ran());
    assert_eq!(report.document_entries, 0);
    assert_eq!(report.corpus.messages, 5);
}
