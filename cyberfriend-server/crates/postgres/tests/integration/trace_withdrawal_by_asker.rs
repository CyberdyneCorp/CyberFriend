//! An opt-out withdraws the traces of what the person asked and wrote, and queues a search at the
//! trace store for those exported before the asker was recorded.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::optout::OptOutService, domain::identity::PersonRef, ports::tracing::TraceIndex,
};
use cyberfriend_postgres::{
    retention_sql::PostgresRetentionStore, trace_postgres::PostgresTraceIndex,
};

use super::support::TestDatabase;

const ALICE: i64 = 8101;
const ALICE_SLACK: i64 = 8201;

fn alice() -> PersonRef {
    PersonRef::new("discord", ALICE)
}

fn bob() -> PersonRef {
    PersonRef::new("discord", 8102)
}

struct Traces {
    db: TestDatabase,
    index: PostgresTraceIndex,
}

impl Traces {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let index = PostgresTraceIndex::new(db.pool());
        Self { db, index }
    }

    async fn export(&self, trace: &str, messages: &[i64], asker: &PersonRef) {
        self.index.record_export(trace, messages, Some(asker)).await;
    }

    fn opt_outs(&self) -> OptOutService {
        let registry = PostgresRetentionStore::new(self.db.pool());
        let traces = PostgresTraceIndex::new(self.db.pool());
        OptOutService::new(Arc::new(registry), None, Some(Arc::new(traces)))
    }

    /// Opts alice out; returns how many traces were marked.
    async fn opt_out(&self) -> i64 {
        let report = self.opt_outs().opt_out(&alice(), "").await;
        report.unwrap().traces
    }

    async fn found(&self, traces: &[&str], started: DateTime<Utc>) {
        let traces: Vec<_> = traces.iter().map(|&trace| trace.to_owned()).collect();
        self.index
            .record_found_traces(ALICE, &traces, started)
            .await
            .unwrap();
    }

    async fn pending(&self) -> BTreeSet<String> {
        let pending = self.index.pending_deletions(10).await.unwrap();
        pending.into_iter().collect()
    }

    async fn open_searches(&self) -> Vec<i64> {
        self.index.open_asker_searches(10).await.unwrap()
    }
}

fn set(traces: &[&str]) -> BTreeSet<String> {
    traces.iter().map(|&trace| trace.to_owned()).collect()
}

#[tokio::test]
async fn opting_out_marks_asked_and_quoting_traces() {
    let traces = Traces::new().await;
    let alice_id = traces.db.person(&alice(), "Alice").await;
    let bob_id = traces.db.person(&bob(), "Bob").await;
    traces.db.channel(810).await;
    traces
        .db
        .run(format!(
            "INSERT INTO message (id, channel_id, author_person_id, content, created_at) \
             VALUES (91, 810, {alice_id}, 'x', now()), (92, 810, {bob_id}, 'x', now())"
        ))
        .await;
    traces.export("alice-asked", &[92], &alice()).await;
    traces.export("bob-quotes-alice", &[91], &bob()).await;
    traces.export("bob-asked", &[92], &bob()).await;
    traces.index.record_export("web-only", &[], None).await;

    assert_eq!(traces.opt_out().await, 2);
    assert_eq!(
        traces.pending().await,
        set(&["alice-asked", "bob-quotes-alice"])
    );
    assert_eq!(traces.open_searches().await, [ALICE]);
}

#[tokio::test]
async fn every_platform_id_of_the_person_is_covered() {
    let traces = Traces::new().await;
    let id = traces.db.person(&alice(), "Alice").await;
    traces
        .db
        .run(format!(
            "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
             VALUES ('slack', {ALICE_SLACK}, {id})"
        ))
        .await;
    let on_slack = PersonRef::new("slack", ALICE_SLACK);
    traces.export("asked-on-slack", &[], &on_slack).await;
    traces.opt_out().await;
    assert_eq!(traces.pending().await, set(&["asked-on-slack"]));
    assert_eq!(traces.open_searches().await, [ALICE, ALICE_SLACK]);
}

/// A run already answering when the opt-out landed exports afterwards.
#[tokio::test]
async fn a_trace_exported_after_the_opt_out_is_born_pending() {
    let traces = Traces::new().await;
    traces.db.person(&alice(), "Alice").await;
    traces.opt_out().await;
    traces.export("late", &[], &alice()).await;
    traces.export("bob", &[], &bob()).await;
    assert_eq!(traces.pending().await, set(&["late"]));
}

#[tokio::test]
async fn a_found_trace_is_recorded_pending_and_the_search_closed() {
    let traces = Traces::new().await;
    traces.db.person(&alice(), "Alice").await;
    traces.opt_out().await;
    traces.found(&["unindexed"], Utc::now()).await;
    assert_eq!(traces.pending().await, set(&["unindexed"]));
    let asked = format!("trace_export WHERE asker_platform_user_id = {ALICE}");
    assert_eq!(traces.db.count(&asked).await, 1);
    assert!(traces.open_searches().await.is_empty());
}

/// Langfuse deletes asynchronously and may still list a deleted trace.
#[tokio::test]
async fn a_trace_already_deleted_is_not_reopened() {
    let traces = Traces::new().await;
    traces.export("gone", &[], &alice()).await;
    let marked = traces.index.request_deletion_for_asker(&[ALICE]).await;
    assert_eq!(marked.unwrap(), ["gone"]);
    let gone = ["gone".to_owned()];
    traces.index.confirm_deleted(&gone).await.unwrap();
    traces.found(&["gone"], Utc::now()).await;
    assert!(traces.pending().await.is_empty());
}

#[tokio::test]
async fn a_search_requested_again_meanwhile_stays_open() {
    let traces = Traces::new().await;
    traces.db.person(&alice(), "Alice").await;
    let started = Utc::now() - TimeDelta::minutes(1);
    traces.opt_out().await;
    traces.found(&[], started).await;
    assert_eq!(traces.open_searches().await, [ALICE]);
}

/// Between opting back in and out again the person may have been traced.
#[tokio::test]
async fn opting_out_again_reopens_a_finished_search() {
    let traces = Traces::new().await;
    traces.db.person(&alice(), "Alice").await;
    traces.opt_out().await;
    traces.found(&[], Utc::now()).await;
    assert!(traces.open_searches().await.is_empty());
    traces.opt_outs().opt_in(&alice()).await.unwrap();
    traces.opt_out().await;
    assert_eq!(traces.open_searches().await, [ALICE]);
}
