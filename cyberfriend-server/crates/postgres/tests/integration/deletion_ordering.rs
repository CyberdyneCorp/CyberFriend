//! Deletion that outruns the write it retracts.
//!
//! Live messages are queued and written later, while a deletion goes straight to the database. The
//! losing order was the dangerous one: the tombstone matched no row, the insert landed afterwards,
//! and the retracted message was live for good. The tests force the delete strictly before the
//! insert, then ask every read path whether the content comes back.
//!
//! The second half covers reconciliation, the only thing that notices an edit or deletion that
//! happened while the process was down.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::store::{DIRTY_CHANNELS_LIMIT, Store},
};
use cyberfriend_postgres::{
    postgres::{PLATFORM, PostgresStore},
    sql,
};

use super::{
    ingest::Ingest,
    support::{DIMENSIONS, TestDatabase, moment, texts},
};

const CHANNEL: i64 = 7711;
const KEEP: i64 = 7_700_001;
const RETRACTED: i64 = 7_700_002;
const LATER: i64 = 7_700_003;

const SECRET: &str = "the production database password is hunter2";
const SECRET_TERMS: &str = "production database password hunter2";
const STANDUP: &str = "the standup moved to nine";

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn after(minutes: i64) -> DateTime<Utc> {
    t0() + TimeDelta::minutes(minutes)
}

fn deleted_at() -> DateTime<Utc> {
    after(60)
}

fn message(id: i64, minutes: i64, content: &str) -> Message {
    let author = PersonRef::new("discord", 7712);
    Message::new(id, channel(), author, content, after(minutes))
}

fn edited(id: i64, minutes: i64, content: &str, at: i64) -> Message {
    Message {
        edited_at: Some(after(at)),
        ..message(id, minutes, content)
    }
}

struct Corpus {
    db: TestDatabase,
    ingest: Ingest,
}

impl Corpus {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let ingest = Ingest::new(db.pool(), CHANNEL);
        Self { db, ingest }
    }

    fn store(&self) -> &PostgresStore {
        &self.ingest.store
    }

    async fn delete_retracted(&self) {
        self.ingest
            .delete(RETRACTED, deleted_at(), &channel(), t0())
            .await;
    }

    /// The lexical ranking for a viewer who reads the whole channel: a deletion that only holds
    /// for people with narrow access is not a deletion.
    async fn found(&self, query: &str) -> Vec<String> {
        let found = self.db.lexical(query, &[CHANNEL], None, 50).await;
        found.into_iter().map(|window| window.text).collect()
    }

    async fn live_windows(&self) -> Vec<String> {
        self.db
            .values(
                "SELECT text FROM conversation_window WHERE deleted_at IS NULL ORDER BY starts_at",
            )
            .await
    }

    async fn thread_context(&self, anchor: i64) -> Vec<i64> {
        let rows = sqlx::query(sql::THREAD_CONTEXT)
            .bind(anchor)
            .bind([CHANNEL])
            .bind(PLATFORM)
            .bind(50_i64)
            .fetch_all(&*self.db)
            .await
            .unwrap();
        rows.iter().map(|row| sqlx::Row::get(row, "id")).collect()
    }

    /// The retracted message is gone from every path that returns content.
    async fn assert_unreachable(&self) {
        let deleted: Option<DateTime<Utc>> = self
            .db
            .value(format!(
                "SELECT deleted_at FROM message WHERE id = {RETRACTED}"
            ))
            .await;
        assert!(deleted.is_some(), "landed live despite its tombstone");
        assert!(self.found(SECRET_TERMS).await.is_empty());
        let live = self.live_windows().await;
        assert!(live.iter().all(|text| !text.contains(SECRET)), "{live:?}");
        assert!(self.thread_context(RETRACTED).await.is_empty());
        let pending = self.store().messages_without_window(50).await.unwrap();
        assert!(pending.iter().all(|m| m.platform_message_id != RETRACTED));
        let unembedded = self.store().windows_missing_embeddings(50).await.unwrap();
        assert!(unembedded.iter().all(|w| !w.text.contains(SECRET)));
    }

    async fn dirty(&self) -> Vec<ChannelRef> {
        let dirty = self.store().dirty_channels(DIRTY_CHANNELS_LIMIT).await;
        dirty.unwrap().into_iter().map(|d| d.channel).collect()
    }
}

fn mentions(windows: &[String], word: &str) -> bool {
    windows.iter().any(|text| text.contains(word))
}

// --- the race ------------------------------------------------------------

/// Nothing has ever been stored under this id when the deletion is applied, so the tombstone
/// matches nothing. The insert that follows must still come out withdrawn.
#[tokio::test]
async fn a_delete_arriving_before_its_insert_is_never_retrievable() {
    let corpus = Corpus::new().await;
    corpus.delete_retracted().await;
    corpus.ingest.capture(&message(KEEP, 0, STANDUP)).await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    corpus.ingest.settle().await;

    corpus.assert_unreachable().await;
    // The deletion took only itself: the neighbour it would have been windowed with is there.
    assert!(mentions(&corpus.live_windows().await, "standup"));
}

/// Backfill and reconciliation both re-read history pages written before a deletion, so an edited
/// copy arriving after it is the ordinary case.
#[tokio::test]
async fn the_out_of_order_tombstone_survives_a_later_edit() {
    let corpus = Corpus::new().await;
    corpus.delete_retracted().await;
    let original = message(RETRACTED, 1, SECRET);
    corpus.ingest.capture(&original).await;
    let still = format!("{SECRET} (still secret)");
    corpus
        .ingest
        .capture(&edited(RETRACTED, 1, &still, 5))
        .await;
    corpus.ingest.capture(&original).await;
    corpus.ingest.settle().await;

    corpus.assert_unreachable().await;
    assert!(corpus.found("still secret").await.is_empty());
}

/// The retracted text must never reach a window that carries a vector: an approximate scan would
/// rank it, and only the tombstone predicate would stand between it and the asker.
#[tokio::test]
async fn a_window_embedded_before_the_rebuild_cannot_serve_it_either() {
    let corpus = Corpus::new().await;
    corpus.delete_retracted().await;
    corpus.ingest.capture(&message(KEEP, 0, STANDUP)).await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    corpus.ingest.settle().await;

    let vector = [0.05; DIMENSIONS];
    let pending = corpus.store().windows_missing_embeddings(50).await.unwrap();
    assert!(!pending.is_empty(), "nothing was windowed at all");
    for window in pending {
        let id = window.window_id.unwrap();
        corpus.store().store_embedding(id, &vector).await.unwrap();
    }
    let found = corpus.db.nearest(&vector, &[CHANNEL], 50).await;
    let found = texts(&found);
    assert!(!found.is_empty(), "the surviving conversation is findable");
    assert!(found.iter().all(|text| !text.contains(SECRET)));
}

/// Were the withdrawn message still reported, every reconciliation would delete it again, marking
/// the channel dirty and re-forming its windows for ever.
#[tokio::test]
async fn a_tombstone_for_an_unknown_id_is_not_reported_as_stored() {
    let corpus = Corpus::new().await;
    corpus.delete_retracted().await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    let revisions = corpus
        .store()
        .stored_revisions(&channel(), after(-60))
        .await;
    assert!(!revisions.unwrap().contains_key(&RETRACTED));
}

/// A deletion is visible on every read path the moment it is handled, with no rebuild in between.
#[tokio::test]
async fn the_usual_order_still_withdraws_the_window_immediately() {
    let corpus = Corpus::new().await;
    corpus.ingest.capture(&message(KEEP, 0, STANDUP)).await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    corpus.ingest.settle().await;
    assert!(!corpus.found(SECRET_TERMS).await.is_empty());

    corpus.delete_retracted().await;
    assert!(corpus.found(SECRET_TERMS).await.is_empty());

    corpus.ingest.settle().await;
    corpus.assert_unreachable().await;
    assert!(mentions(&corpus.live_windows().await, "standup"));
}

// --- reconciliation ------------------------------------------------------

/// Revisions, scoped to one channel and one window of time, never content.
#[tokio::test]
async fn stored_revisions_report_what_the_corpus_holds() {
    let corpus = Corpus::new().await;
    corpus.ingest.capture(&message(KEEP, 0, "first")).await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    corpus.ingest.capture(&edited(LATER, 2, "amended", 9)).await;

    let revisions = corpus.store().stored_revisions(&channel(), after(-1)).await;
    // An edit moves the revision, the only evidence that a message changed while nobody looked.
    let expected = [(KEEP, t0()), (RETRACTED, after(1)), (LATER, after(9))];
    assert_eq!(revisions.unwrap(), expected.into());

    // Absence before the lookback is not evidence of deletion, so older messages must not be
    // offered for comparison.
    let narrow = corpus.store().stored_revisions(&channel(), after(2)).await;
    assert!(narrow.unwrap().into_keys().eq([LATER]));
}

/// The gateway event for this deletion fired while the process was down and is not replayed.
#[tokio::test]
async fn a_deletion_missed_while_offline_is_repaired_by_reconciliation() {
    let corpus = Corpus::new().await;
    let keep = message(KEEP, 0, STANDUP);
    let later = message(LATER, 2, "and the room is booked");
    for message in [&keep, &message(RETRACTED, 1, SECRET), &later] {
        corpus.ingest.capture(message).await;
    }
    corpus.ingest.settle().await;
    assert!(!corpus.found(SECRET_TERMS).await.is_empty());
    assert!(corpus.dirty().await.is_empty(), "the rebuild left work");

    let repaired = corpus
        .ingest
        .reconcile(&channel(), after(-60), &[keep, later], deleted_at())
        .await;
    assert_eq!(repaired, (0, 1));
    // Marked by the store, from the message row: the deletion was given an id and nothing else, so
    // otherwise the neighbours would stay withdrawn along with the window they shared.
    assert_eq!(corpus.dirty().await, [channel()]);

    corpus.ingest.settle().await;
    corpus.assert_unreachable().await;
    let surviving = corpus.live_windows().await;
    assert!(mentions(&surviving, "standup") && mentions(&surviving, "room is booked"));
}

/// A second pass must find nothing, or every lap repairs the same deletion and re-embeds the
/// channel.
#[tokio::test]
async fn reconciliation_is_idempotent_once_it_has_repaired() {
    let corpus = Corpus::new().await;
    let keep = message(KEEP, 0, "first");
    corpus.ingest.capture(&keep).await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    corpus.ingest.settle().await;

    let live = [keep];
    let (channel, since) = (channel(), after(-60));
    let reconcile = || {
        corpus
            .ingest
            .reconcile(&channel, since, &live, deleted_at())
    };
    assert_eq!(reconcile().await, (0, 1));
    corpus.ingest.settle().await;
    assert_eq!(reconcile().await, (0, 0));
    assert!(corpus.dirty().await.is_empty());
}

/// The messages of a public thread are stored under its channel, whose history does not have them.
#[tokio::test]
async fn messages_in_threads_are_reported_apart_from_the_channel() {
    let corpus = Corpus::new().await;
    corpus
        .ingest
        .capture(&message(KEEP, 0, "in the channel"))
        .await;
    let threaded = Message {
        thread_id: Some(900),
        ..message(LATER, 1, "in the thread")
    };
    corpus.ingest.capture(&threaded).await;
    let store = corpus.store();
    let of_channel = store.stored_revisions(&channel(), t0()).await.unwrap();
    assert_eq!(of_channel, [(KEEP, t0())].into());
    let of_threads = store.stored_thread_revisions(&channel(), t0()).await;
    assert_eq!(
        of_threads.unwrap(),
        [(900, [(LATER, after(1))].into())].into()
    );
}

// --- writes that overlap ---------------------------------------------------

/// A rebuild read the message, and commits after the deletion that could not see its window.
#[tokio::test]
async fn a_deletion_during_a_rebuild_leaves_the_channel_marked() {
    let corpus = Corpus::new().await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    let dirty = corpus.store().dirty_channels(DIRTY_CHANNELS_LIMIT).await;
    let read = dirty.unwrap().remove(0);
    // As the gateway reports it: an id and no channel.
    let deleted = corpus.store().tombstone_message(RETRACTED, deleted_at());
    deleted.await.unwrap();
    corpus
        .store()
        .clear_windows_dirty(&channel(), read.generation)
        .await
        .unwrap();
    assert_eq!(
        corpus.dirty().await.len(),
        1,
        "the window is never re-formed"
    );
}

/// New messages and edits are written by different tasks, so the edit can be first.
#[tokio::test]
async fn an_original_written_late_does_not_undo_its_edit() {
    let corpus = Corpus::new().await;
    corpus
        .ingest
        .capture(&edited(KEEP, 0, "the password is gone", 9))
        .await;
    corpus.ingest.capture(&message(KEEP, 0, SECRET)).await;
    let content: String = corpus.db.value("SELECT content FROM message").await;
    assert_eq!(content, "the password is gone");
}

fn author() -> PersonRef {
    PersonRef::new("discord", 7712)
}

/// The opt-out must wait for a message that is being written, or it would never see it.
#[tokio::test]
async fn an_opt_out_waits_for_a_message_that_is_being_written() {
    let corpus = Corpus::new().await;
    let id = corpus.db.person(&author(), "ana").await;
    let mut writing = corpus.db.begin().await.unwrap();
    sqlx::query(sql::KEEP_PERSON)
        .bind(id)
        .execute(&mut *writing)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO message (id, channel_id, author_person_id, content, created_at) \
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(RETRACTED)
    .bind(CHANNEL)
    .bind(id)
    .bind(SECRET)
    .execute(&mut *writing)
    .await
    .unwrap();
    let opted_out = async {
        corpus.db.opt_out(&author()).await;
    };
    let written = async {
        corpus.db.until_blocked().await;
        writing.commit().await.unwrap();
    };
    tokio::join!(opted_out, written);
    assert_eq!(corpus.db.count("message").await, 0);
}

/// Beside a purge, a rebuild would publish the purged text in a new window.
#[tokio::test]
async fn a_rebuild_and_an_opt_out_never_overlap() {
    let corpus = Corpus::new().await;
    corpus.ingest.capture(&message(RETRACTED, 1, SECRET)).await;
    for (held, waits) in [(sql::LOCK_WINDOWS, true), (sql::LOCK_WINDOWS_SHARED, false)] {
        let mut other = corpus.db.begin().await.unwrap();
        sqlx::query(held).execute(&mut *other).await.unwrap();
        let first = async {
            if waits {
                corpus.ingest.rewindow(&channel(), t0()).await;
            } else {
                corpus.db.opt_out(&author()).await;
            }
        };
        let release = async {
            corpus.db.until_blocked().await;
            other.commit().await.unwrap();
        };
        tokio::join!(first, release);
    }
    assert!(corpus.live_windows().await.is_empty());
}
