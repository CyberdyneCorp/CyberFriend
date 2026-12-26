//! The durable half of "deleting a message deletes the traces quoting it".
use cyberfriend_core::ports::tracing::TraceIndex;
use cyberfriend_postgres::trace_postgres::PostgresTraceIndex;

use super::support::TestDatabase;

/// An index over a new database, with these exports.
async fn index(exports: &[(&str, &[i64])]) -> (TestDatabase, PostgresTraceIndex) {
    let db = TestDatabase::new().await;
    let index = PostgresTraceIndex::new(db.pool());
    for (trace, messages) in exports {
        index.record_export(trace, messages, None).await;
    }
    (db, index)
}

async fn delete(index: &PostgresTraceIndex, message: i64) -> Vec<String> {
    index.request_deletion_for_message(message).await.unwrap()
}

async fn pending(index: &PostgresTraceIndex) -> Vec<String> {
    index.pending_deletions(10).await.unwrap()
}

#[tokio::test]
async fn an_exported_trace_is_found_by_every_message_it_quotes() {
    let (_db, index) = index(&[("trace-a", &[101, 102])]).await;
    assert_eq!(delete(&index, 101).await, ["trace-a"]);
    // Already marked, and returned again rather than lost.
    assert_eq!(delete(&index, 102).await, ["trace-a"]);
}

#[tokio::test]
async fn a_message_nothing_quoted_marks_nothing() {
    let (_db, index) = index(&[("trace-a", &[101])]).await;
    assert!(delete(&index, 999).await.is_empty());
    assert!(pending(&index).await.is_empty());
}

#[tokio::test]
async fn a_marked_trace_stays_pending_until_the_destination_confirms() {
    let (_db, index) = index(&[("trace-a", &[101])]).await;
    delete(&index, 101).await;
    assert_eq!(pending(&index).await, ["trace-a"]);
    index.confirm_deleted(&["trace-a".into()]).await.unwrap();
    assert!(pending(&index).await.is_empty());
}

/// A message can be tombstoned twice: a delete, then a reconciliation noticing the same absence.
#[tokio::test]
async fn a_confirmed_deletion_is_not_reopened_by_a_later_request() {
    let (_db, index) = index(&[("trace-a", &[101])]).await;
    delete(&index, 101).await;
    index.confirm_deleted(&["trace-a".into()]).await.unwrap();
    assert!(delete(&index, 101).await.is_empty());
    assert!(pending(&index).await.is_empty());
}

#[tokio::test]
async fn recording_the_same_export_twice_is_harmless() {
    let exports: [(&str, &[i64]); 2] = [("trace-a", &[101, 101, 102]), ("trace-a", &[101, 102])];
    let (db, _index) = index(&exports).await;
    let quoted = "trace_export_message WHERE trace_id = 'trace-a'";
    assert_eq!(db.count(quoted).await, 2);
}

/// An answer from the web quotes no corpus message; its trace must still be countable.
#[tokio::test]
async fn a_trace_that_quotes_nothing_is_still_recorded() {
    let (db, _index) = index(&[("trace-web", &[])]).await;
    assert_eq!(
        db.count("trace_export WHERE trace_id = 'trace-web'").await,
        1
    );
}

#[tokio::test]
async fn pending_deletions_are_returned_oldest_first() {
    let (_db, index) = index(&[("trace-a", &[101]), ("trace-b", &[102])]).await;
    delete(&index, 101).await;
    delete(&index, 102).await;
    assert_eq!(pending(&index).await, ["trace-a", "trace-b"]);
    assert_eq!(index.pending_deletions(1).await.unwrap(), ["trace-a"]);
}

/// Neither an answer nor a deletion may fail because the index cannot be written.
#[tokio::test]
async fn an_unreachable_index_fails_neither_the_answer_nor_the_deletion() {
    let (db, index) = index(&[]).await;
    db.pool().close().await;
    index.record_export("trace-a", &[101], None).await;
    assert!(delete(&index, 101).await.is_empty());
    assert!(index.pending_deletions(10).await.is_err());
}

/// The answer was indexed after the message it quotes was deleted, so the deletion marked nothing.
#[tokio::test]
async fn a_trace_indexed_after_the_deletion_is_marked_by_the_sweep() {
    let (db, index) = index(&[("late", &[101]), ("other", &[102])]).await;
    db.run("INSERT INTO message_tombstone (message_id, deleted_at) VALUES (101, now())")
        .await;
    let sweep = || async { index.request_deletion_for_deleted_messages().await.unwrap() };
    assert_eq!(sweep().await, ["late"]);
    assert_eq!(pending(&index).await, ["late"]);
    assert!(sweep().await.is_empty());
}
