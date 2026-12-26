//! The queue of messages to extract from. History is written as backfill writes it, and nothing is
//! submitted to the live worker: that nothing ever was is the defect this covers.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::worker::BacklogExtractionWorker,
    domain::messages::Message,
    ports::store::{PENDING_COUNT_CAP, PendingExtraction, Store},
    testing::{ask_extractor::StubExtractor, builders::extracted},
};
use cyberfriend_postgres::postgres::PostgresStore;
use cyberfriend_server::entrypoints::ingest::loops::ScopedExtractionLedger;

use super::support::{ALICE, BOB, TestDatabase, message, moment, process};
use crate::support::{GENERAL, LEADERSHIP, channel, person};

const ASKING: &str = "can you review the migration?";

fn long_ago() -> DateTime<Utc> {
    moment("2025-03-02T09:00:00Z")
}

fn old(id: i64) -> Message {
    message(id, ALICE, ASKING, GENERAL, long_ago())
}

struct Queue {
    _db: TestDatabase,
    store: PostgresStore,
}

/// A corpus that `messages` were imported into.
async fn holding(messages: &[Message]) -> Queue {
    let db = TestDatabase::new().await;
    let store = PostgresStore::new(db.pool(), None);
    store.upsert_messages(messages).await.unwrap();
    Queue { _db: db, store }
}

impl Queue {
    async fn pending(&self, limit: usize, channel_ids: &[i64]) -> Vec<PendingExtraction> {
        let channels: Vec<_> = channel_ids.iter().map(|&id| channel(id)).collect();
        let pending = self.store.messages_pending_extraction(limit, &channels);
        pending.await.unwrap()
    }

    async fn ids(&self, channel_ids: &[i64]) -> Vec<i64> {
        let pending = self.pending(10, channel_ids).await;
        pending
            .iter()
            .map(|entry| entry.message.platform_message_id)
            .collect()
    }

    async fn count(&self, cap: usize, channel_ids: &[i64]) -> i64 {
        let channels: Vec<_> = channel_ids.iter().map(|&id| channel(id)).collect();
        self.store
            .pending_extraction_count(cap, &channels)
            .await
            .unwrap()
    }

    async fn edit(&self, content: &str) {
        let edited = Message {
            content: content.into(),
            edited_at: Some(long_ago() + TimeDelta::minutes(5)),
            ..old(10)
        };
        self.store.upsert_messages(&[edited]).await.unwrap();
    }
}

#[tokio::test]
async fn backfilled_history_is_offered_for_extraction() {
    let asked = message(
        10,
        ALICE,
        "@bob can you review the migration?",
        GENERAL,
        long_ago(),
    );
    let queue = holding(&[asked]).await;
    let pending = queue.pending(10, &[GENERAL]).await;
    let [entry] = &pending[..] else {
        panic!("{pending:?}")
    };
    let offered = &entry.message;
    assert_eq!(
        (offered.platform_message_id, &offered.author),
        (10, &person(ALICE))
    );
    assert_eq!(offered.author_display, "alice");
    // Without the mention it reads as chatter, and the ask in it belongs to nobody.
    assert_eq!(offered.mentions, [person(BOB)].into());
}

#[tokio::test]
async fn a_recorded_message_stops_being_offered() {
    let queue = holding(&[old(10)]).await;
    let pending = queue.pending(10, &[GENERAL]).await;
    assert_eq!(queue.store.record_extraction(&pending).await.unwrap(), 1);
    assert!(queue.ids(&[GENERAL]).await.is_empty());
}

#[tokio::test]
async fn an_edit_puts_a_message_back_in_the_queue() {
    let queue = holding(&[old(10)]).await;
    let pending = queue.pending(10, &[GENERAL]).await;
    queue.store.record_extraction(&pending).await.unwrap();
    queue.edit("can you review the other one?").await;
    let pending = queue.pending(10, &[GENERAL]).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message.content, "can you review the other one?");
    assert_eq!(pending[0].generation, Some(1));
}

/// An edit that lands while the model is being asked is not cleared by the mark that follows.
#[tokio::test]
async fn a_mark_for_a_superseded_revision_leaves_the_message_pending() {
    let queue = holding(&[old(10)]).await;
    let read = queue.pending(10, &[GENERAL]).await;
    queue.edit("actually, never mind").await;
    queue.store.record_extraction(&read).await.unwrap();
    let pending = queue.pending(10, &[GENERAL]).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message.content, "actually, never mind");
}

/// The live worker is given a message and not a row, so it has no revision to name.
#[tokio::test]
async fn the_live_path_records_without_a_generation() {
    let queue = holding(&[old(10)]).await;
    let read = PendingExtraction {
        message: old(10),
        generation: None,
    };
    assert_eq!(queue.store.record_extraction(&[read]).await.unwrap(), 1);
    assert!(queue.ids(&[GENERAL]).await.is_empty());
}

#[tokio::test]
async fn a_deleted_message_is_never_offered() {
    let queue = holding(&[old(10)]).await;
    queue.store.tombstone_message(10, Utc::now()).await.unwrap();
    assert!(queue.ids(&[GENERAL]).await.is_empty());
    assert_eq!(queue.count(PENDING_COUNT_CAP, &[GENERAL]).await, 0);
}

/// Scope is what the operator configured. `channel.is_indexed` is never written again after a
/// channel is first seen, so it would exclude nothing.
#[tokio::test]
async fn a_channel_that_left_indexing_scope_is_not_read() {
    let elsewhere = message(11, ALICE, ASKING, LEADERSHIP, long_ago());
    let queue = holding(&[old(10), elsewhere]).await;
    assert_eq!(queue.ids(&[LEADERSHIP]).await, [11]);
    // Counted alike, or health reports a backlog that never drains.
    assert_eq!(queue.count(PENDING_COUNT_CAP, &[LEADERSHIP]).await, 1);
}

#[tokio::test]
async fn nothing_is_read_when_no_channel_is_configured() {
    let queue = holding(&[old(10)]).await;
    assert!(queue.ids(&[]).await.is_empty());
    assert_eq!(queue.count(PENDING_COUNT_CAP, &[]).await, 0);
}

/// It is probably still in the live worker's batch, and would be paid for twice.
#[tokio::test]
async fn a_message_said_moments_ago_is_left_to_the_live_pass() {
    let recent = message(10, ALICE, ASKING, GENERAL, Utc::now());
    let queue = holding(&[recent]).await;
    assert!(queue.ids(&[GENERAL]).await.is_empty());
    assert_eq!(queue.count(PENDING_COUNT_CAP, &[GENERAL]).await, 0);
}

fn spread(count: i64, apart: TimeDelta) -> Vec<Message> {
    let said = |n: i64| Message {
        created_at: long_ago() + apart * n as i32,
        ..old(1000 + n)
    };
    (0..count).map(said).collect()
}

#[tokio::test]
async fn the_backlog_count_is_capped() {
    let queue = holding(&spread(5, TimeDelta::minutes(1))).await;
    assert_eq!(queue.count(2, &[GENERAL]).await, 2);
    assert_eq!(queue.count(100, &[GENERAL]).await, 5);
}

#[tokio::test]
async fn the_newest_history_is_offered_first() {
    let queue = holding(&spread(2, TimeDelta::days(200))).await;
    let pending = queue.pending(1, &[GENERAL]).await;
    assert_eq!(pending[0].message.platform_message_id, 1001);
}

/// From the corpus to a row, with nothing streamed. What ingest composes, and once only.
#[tokio::test]
async fn history_becomes_an_ask_row_through_the_backlog_worker() {
    let db = TestDatabase::new().await;
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let ingest = process(&db, &extractor, Utc::now());
    let asked = message(
        10,
        ALICE,
        "@bob can you review the migration?",
        GENERAL,
        long_ago(),
    );
    ingest.store.upsert_messages(&[asked]).await.unwrap();
    let ledger = ScopedExtractionLedger::new(ingest.store.clone(), ingest.scope.clone());
    let live = ingest.asks.as_ref().unwrap().worker.clone();
    let worker = BacklogExtractionWorker::new(live, Arc::new(ledger));

    assert_eq!(worker.run_once().await.unwrap(), 1);
    let asks: Vec<i64> = db.values("SELECT source_message_id FROM ask").await;
    assert_eq!(asks, [10]);

    assert_eq!(worker.run_once().await.unwrap(), 0);
    assert_eq!(extractor.calls.lock().len(), 1);
    assert_eq!(worker.progress().pending, 0);
}
