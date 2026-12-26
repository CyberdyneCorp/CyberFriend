//! The retention sweep's half of the trace index: rows past the cutoff become pending, and nothing
//! else does.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::ports::tracing::TraceIndex;
use cyberfriend_postgres::trace_postgres::PostgresTraceIndex;

use super::support::TestDatabase;

fn cutoff() -> DateTime<Utc> {
    Utc::now() - TimeDelta::days(90)
}

/// An index with one trace per given name and age in days.
async fn exported(traces: &[(&str, i64)]) -> (TestDatabase, PostgresTraceIndex) {
    let db = TestDatabase::new().await;
    let index = PostgresTraceIndex::new(db.pool());
    for (trace, days) in traces {
        index.record_export(trace, &[101], None).await;
        sqlx::query("UPDATE trace_export SET created_at = $1 WHERE trace_id = $2")
            .bind(Utc::now() - TimeDelta::days(*days))
            .bind(trace)
            .execute(&*db)
            .await
            .unwrap();
    }
    (db, index)
}

#[tokio::test]
async fn only_rows_past_the_cutoff_become_pending() {
    let (_db, index) = exported(&[("old", 91), ("recent", 89)]).await;
    let sweep = || index.request_deletion_before(cutoff());
    assert_eq!(sweep().await.unwrap(), ["old"]);
    assert_eq!(index.pending_deletions(10).await.unwrap(), ["old"]);
    // Already pending: a second sweep reports nothing new and loses nothing.
    assert!(sweep().await.unwrap().is_empty());
    assert_eq!(index.pending_deletions(10).await.unwrap(), ["old"]);
}

/// Langfuse deletes asynchronously and may still list a deleted trace.
#[tokio::test]
async fn a_confirmed_deletion_is_not_reopened_by_the_sweep() {
    let (_db, index) = exported(&[("old", 91)]).await;
    let old = ["old".to_owned()];
    index.request_deletion_before(cutoff()).await.unwrap();
    index.confirm_deleted(&old).await.unwrap();
    index.record_expired_traces(&old).await.unwrap();
    let swept = index.request_deletion_before(cutoff()).await.unwrap();
    assert!(swept.is_empty());
    assert!(index.pending_deletions(10).await.unwrap().is_empty());
}

/// The store half of the backstop: a trace the destination holds without a row here is queued.
#[tokio::test]
async fn an_expired_trace_that_was_never_indexed_is_queued() {
    let (_db, index) = exported(&[("indexed", 1)]).await;
    let held = ["unindexed".to_owned(), "indexed".to_owned()];
    index.record_expired_traces(&held).await.unwrap();
    let pending = index.pending_deletions(10).await.unwrap();
    assert_eq!(pending, ["indexed", "unindexed"]);
}
