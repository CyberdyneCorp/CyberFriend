//! Retention and opt-out: what was purged is gone from every path that returns content, and what is
//! excluded cannot come back.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        optout::OptOutRegistry,
        retention::{CorpusRetention, RetentionPolicy, RetentionService},
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{Message, Window},
    },
    ports::store::{DIRTY_CHANNELS_LIMIT, Store},
};
use cyberfriend_postgres::{postgres::PostgresStore, retention_sql::PostgresRetentionStore};

use super::support::{TestDatabase, moment};

const CHANNEL: i64 = 700;
const ALICES: &str = "alice said something";

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn alice() -> PersonRef {
    PersonRef::new("discord", 7001)
}

fn bob() -> PersonRef {
    PersonRef::new("discord", 7002)
}

fn now() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn cutoff() -> DateTime<Utc> {
    now() - TimeDelta::days(30)
}

fn message(id: i64, author: PersonRef, content: &str, at: DateTime<Utc>) -> Message {
    Message::new(id, channel(), author, content, at)
}

fn alices(id: i64) -> Message {
    message(id, alice(), ALICES, now() - TimeDelta::hours(2))
}

struct Corpus {
    db: TestDatabase,
    store: PostgresStore,
    retention: PostgresRetentionStore,
}

impl Corpus {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let store = PostgresStore::new(db.pool(), None);
        let retention = PostgresRetentionStore::new(db.pool());
        Self {
            db,
            store,
            retention,
        }
    }

    /// One long expired message and one of yesterday, each in its own window.
    async fn old_and_recent() -> Self {
        let corpus = Self::new().await;
        let old = cutoff() - TimeDelta::days(5);
        let yesterday = now() - TimeDelta::days(1);
        for message in [
            message(1, alice(), "ancient secret", old),
            message(2, alice(), "current business", yesterday),
        ] {
            corpus.windowed(&[message]).await;
        }
        corpus
    }

    /// Two messages in one window, an hour before and after the cutoff.
    async fn straddling() -> Self {
        let corpus = Self::new().await;
        let hour = TimeDelta::hours(1);
        let before = message(1, alice(), "ancient secret", cutoff() - hour);
        let after = message(2, alice(), "still current", cutoff() + hour);
        corpus.windowed(&[before, after]).await;
        corpus
    }

    /// Stores messages, and one window over them.
    async fn windowed(&self, messages: &[Message]) {
        self.write(messages).await;
        let lines: Vec<_> = messages.iter().map(|m| m.content.as_str()).collect();
        let window = Window {
            channel: channel(),
            message_ids: messages.iter().map(|m| m.platform_message_id).collect(),
            text: lines.join(" | "),
            starts_at: messages[0].created_at,
            ends_at: messages[messages.len() - 1].created_at,
            thread_id: None,
            window_id: None,
        };
        self.store
            .replace_windows(&channel(), &[window])
            .await
            .unwrap();
    }

    async fn write(&self, messages: &[Message]) {
        self.store.upsert_messages(messages).await.unwrap();
    }

    async fn message_ids(&self) -> Vec<i64> {
        self.db.values("SELECT id FROM message ORDER BY id").await
    }

    async fn live_windows(&self) -> Vec<String> {
        self.db
            .values(
                "SELECT text FROM conversation_window WHERE deleted_at IS NULL ORDER BY starts_at",
            )
            .await
    }

    /// What a viewer of the channel can retrieve.
    async fn found(&self, query: &str) -> Vec<String> {
        let found = self.db.lexical(query, &[CHANNEL], None, 50).await;
        found.into_iter().map(|window| window.text).collect()
    }
}

// --- retention ---------------------------------------------------------

/// A message deleted while its window survives is still returned by search, which reads the
/// window's text and never re-derives it.
#[tokio::test]
async fn retention_removes_old_content_from_every_path() {
    let corpus = Corpus::old_and_recent().await;
    let purged = corpus
        .retention
        .purge_corpus_before(cutoff())
        .await
        .unwrap();
    assert_eq!((purged.messages, purged.windows), (1, 1));
    assert_eq!(corpus.message_ids().await, [2]);
    assert_eq!(corpus.live_windows().await, ["current business"]);
    assert!(corpus.found("ancient secret").await.is_empty());
    let kept = corpus.found("current business").await;
    assert_eq!(kept, ["current business"]);
}

/// A window that begins before the cutoff carries older text however recently it ends.
#[tokio::test]
async fn a_window_straddling_the_cutoff_goes_with_its_oldest_content() {
    let corpus = Corpus::straddling().await;
    corpus
        .retention
        .purge_corpus_before(cutoff())
        .await
        .unwrap();
    assert!(corpus.live_windows().await.is_empty());
    // The surviving message stays, to be re-formed into a window of its own.
    assert_eq!(corpus.message_ids().await, [2]);
    assert!(corpus.found("ancient secret").await.is_empty());
}

/// The cascade drops membership rows and leaves the window: live, searchable text with nothing
/// behind it.
#[tokio::test]
async fn a_purge_leaves_no_window_without_messages() {
    let corpus = Corpus::new().await;
    let old = cutoff() - TimeDelta::days(5);
    let expired = message(1, alice(), "ancient secret", old);
    corpus.windowed(&[expired]).await;
    // Starts after the cutoff although its only message does not.
    sqlx::query("UPDATE conversation_window SET starts_at = $1, ends_at = $1")
        .bind(now())
        .execute(&*corpus.db)
        .await
        .unwrap();
    corpus
        .retention
        .purge_corpus_before(cutoff())
        .await
        .unwrap();
    assert!(corpus.live_windows().await.is_empty());
}

#[tokio::test]
async fn retention_is_re_runnable() {
    let corpus = Corpus::old_and_recent().await;
    let store = PostgresRetentionStore::new(corpus.db.pool());
    let policy = RetentionPolicy::from_days(Some(30)).unwrap();
    let service = RetentionService::new(Arc::new(store), policy, None);
    assert!(service.run_once(now()).await.unwrap().total() > 0);
    assert_eq!(service.run_once(now()).await.unwrap().total(), 0);
    assert_eq!(corpus.message_ids().await, [2]);
    assert_eq!(corpus.live_windows().await, ["current business"]);
}

/// Deleting a window takes its surviving neighbours out of retrieval until they are re-formed; the
/// watermark is what makes that prompt.
#[tokio::test]
async fn a_purge_schedules_the_survivors_to_be_rewindowed() {
    let corpus = Corpus::straddling().await;
    corpus
        .retention
        .purge_corpus_before(cutoff())
        .await
        .unwrap();
    let dirty = corpus.store.dirty_channels(DIRTY_CHANNELS_LIMIT).await;
    let dirty: Vec<_> = dirty.unwrap().into_iter().map(|d| d.channel).collect();
    assert_eq!(dirty, [channel()]);
}

// --- opt-out -----------------------------------------------------------

#[tokio::test]
async fn opting_out_removes_their_messages_and_the_windows_holding_them() {
    let corpus = Corpus::new().await;
    let reply = message(2, bob(), "bob replied", now() - TimeDelta::hours(1));
    corpus.windowed(&[alices(1), reply]).await;
    let purged = corpus.db.opt_out(&alice()).await;
    assert_eq!(purged.messages, 1);
    // One block of text: her words cannot be taken out of it without taking it out.
    assert!(corpus.live_windows().await.is_empty());
    assert_eq!(corpus.message_ids().await, [2]);
    assert!(corpus.found(ALICES).await.is_empty());
}

/// Discord still holds her messages, and backfill re-reads history from Discord.
#[tokio::test]
async fn a_backfill_cannot_resurrect_an_opted_out_persons_messages() {
    let corpus = Corpus::new().await;
    corpus.write(&[alices(1)]).await;
    corpus.db.opt_out(&alice()).await;
    let again = message(3, alice(), "and again", now());
    corpus.write(&[alices(1), again]).await;
    assert!(corpus.message_ids().await.is_empty());
}

#[tokio::test]
async fn opting_back_in_stops_excluding_without_restoring() {
    let corpus = Corpus::new().await;
    corpus.write(&[alices(1)]).await;
    corpus.db.opt_out(&alice()).await;
    assert!(corpus.retention.is_opted_out(&alice()).await.unwrap());
    corpus.retention.clear_opt_out(&alice()).await.unwrap();

    assert!(!corpus.retention.is_opted_out(&alice()).await.unwrap());
    assert!(corpus.message_ids().await.is_empty());
    corpus.write(&[alices(1)]).await;
    assert_eq!(corpus.message_ids().await, [1]);
}

/// If a purge fails part-way, the rows it left must still be tombstonable.
#[tokio::test]
async fn a_withdrawal_is_never_blocked_by_the_guard() {
    let corpus = Corpus::new().await;
    corpus.write(&[alices(1)]).await;
    // Excluded without a purge, which is the half-applied state.
    corpus.retention.record_opt_out(&alice(), "").await.unwrap();
    corpus.store.tombstone_message(1, now()).await.unwrap();
    let live = corpus.db.count("message WHERE deleted_at IS NULL").await;
    assert_eq!(live, 0);
    assert!(corpus.found(ALICES).await.is_empty());
}

/// An opt-out that leaves the attached file searchable has withdrawn the index entry and kept the
/// content.
#[tokio::test]
async fn an_opted_out_uploader_cannot_re_enter_a_document() {
    let corpus = Corpus::new().await;
    let id = corpus.db.person(&alice(), "alice").await;
    corpus
        .db
        .run(
            "INSERT INTO document (identity_key, content_hash, origin, media_type) \
             VALUES ('k', 'h', 'attachment', 'pdf')",
        )
        .await;
    let enter = |message: i64| {
        corpus.db.run(format!(
            "INSERT INTO document_entry \
             (document_id, channel_id, message_id, uploader_person_id, entered_at) \
             SELECT id, {CHANNEL}, {message}, {id}, now() FROM document"
        ))
    };
    enter(1).await;
    corpus.retention.record_opt_out(&alice(), "").await.unwrap();
    enter(2).await;
    // The share from before is still there for the purge to remove; the re-entry never landed.
    let entries: Vec<i64> = corpus
        .db
        .values("SELECT message_id FROM document_entry ORDER BY message_id")
        .await;
    assert_eq!(entries, [1]);
}
