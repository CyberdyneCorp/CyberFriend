//! The storage half of ingestion.
//!
//! These methods decide whether ingestion produces retrievable data at all: re-runnability,
//! tombstone containment, and a stored vector being reachable by a viewer-filtered search.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{ingest::Rewinder, windowing::WindowBuilder},
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{Message, Window},
    },
    ports::store::Store,
};
use cyberfriend_postgres::postgres::PostgresStore;

use super::{
    ingest::Ingest,
    support::{DIMENSIONS, TestDatabase, moment, texts},
};

const CHANNEL: i64 = 100;
const OTHER: i64 = 200;

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn author() -> PersonRef {
    PersonRef::new("discord", 4242)
}

fn after(minutes: i64) -> DateTime<Utc> {
    moment("2026-09-13T00:00:00Z") + TimeDelta::minutes(minutes)
}

fn message(id: i64, minutes: i64, content: &str) -> Message {
    Message::new(id, channel(), author(), content, after(minutes))
}

/// One window over these messages.
fn window(messages: &[Message]) -> Window {
    let lines: Vec<_> = messages.iter().map(|m| m.content.as_str()).collect();
    let (first, last) = (&messages[0], &messages[messages.len() - 1]);
    Window {
        channel: first.channel.clone(),
        message_ids: messages.iter().map(|m| m.platform_message_id).collect(),
        text: lines.join(" | "),
        starts_at: first.created_at,
        ends_at: last.created_at,
        thread_id: None,
        window_id: None,
    }
}

struct Corpus {
    db: TestDatabase,
    store: PostgresStore,
}

impl Corpus {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let store = PostgresStore::new(db.pool(), None);
        Self { db, store }
    }

    /// Two messages in one window.
    async fn windowed() -> (Self, [Message; 2]) {
        let corpus = Self::new().await;
        let messages = [message(1, 0, "hello"), message(2, 1, "hello")];
        corpus.store.upsert_messages(&messages).await.unwrap();
        corpus.replace(&[window(&messages)]).await;
        (corpus, messages)
    }

    async fn replace(&self, windows: &[Window]) -> u64 {
        let channel = &windows[0].channel;
        self.store.replace_windows(channel, windows).await.unwrap()
    }

    async fn pending(&self) -> Vec<i64> {
        let pending = self.store.messages_without_window(10).await.unwrap();
        pending.iter().map(|m| m.platform_message_id).collect()
    }

    async fn unembedded(&self) -> Vec<Window> {
        self.store.windows_missing_embeddings(10).await.unwrap()
    }

    async fn embed(&self, window: &Window, vector: &[f32]) {
        let id = window.window_id.unwrap();
        self.store.store_embedding(id, vector).await.unwrap();
    }

    /// Id, text and member count of every live window, oldest first.
    async fn windows(&self) -> Vec<(i64, String, i64)> {
        sqlx::query_as(
            "SELECT w.id, w.text, (SELECT count(*) FROM conversation_window_message wm \
             WHERE wm.window_id = w.id) \
             FROM conversation_window w WHERE w.deleted_at IS NULL ORDER BY w.starts_at, w.id",
        )
        .fetch_all(&*self.db)
        .await
        .unwrap()
    }

    async fn window_texts(&self) -> Vec<String> {
        self.windows().await.into_iter().map(|w| w.1).collect()
    }

    async fn embedding_of(&self, window_id: i64) -> Option<String> {
        self.db
            .value(format!(
                "SELECT CAST(embedding AS text) FROM conversation_window WHERE id = {window_id}"
            ))
            .await
    }
}

// --- resolve_person ----------------------------------------------------

#[tokio::test]
async fn resolve_person_creates_then_attaches() {
    let corpus = Corpus::new().await;
    let first = corpus.store.resolve_person(&author(), "ada").await.unwrap();
    let second = corpus.store.resolve_person(&author(), "ada").await.unwrap();
    assert_eq!(first, second);
    assert_eq!(corpus.db.count("person").await, 1);
}

/// Capture seeds the name from the account id; this path knows better.
#[tokio::test]
async fn resolve_person_writes_the_display_name_through() {
    let corpus = Corpus::new().await;
    let messages = [message(1, 0, "hello")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    corpus.store.resolve_person(&author(), "ada").await.unwrap();
    let names: Vec<String> = corpus.db.values("SELECT display_name FROM person").await;
    assert_eq!(names, ["ada"]);
}

/// A second person row for the same account would split its messages across identities, and every
/// "who said this" answer would be partial.
#[tokio::test]
async fn resolve_person_and_capture_agree_on_one_identity() {
    let corpus = Corpus::new().await;
    let resolved = corpus.store.resolve_person(&author(), "ada").await.unwrap();
    let messages = [message(1, 0, "hello")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    let authors: Vec<i64> = corpus
        .db
        .values("SELECT author_person_id FROM message")
        .await;
    assert_eq!(authors, [resolved]);
}

/// People backfilled before names were written kept their account id as a name for ever, so a
/// question about what they said found nobody.
#[tokio::test]
async fn people_known_only_by_account_id_are_listed_until_named() {
    let corpus = Corpus::new().await;
    let messages = [message(1, 0, "hello")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    let named = PersonRef::new("discord", 5151);
    corpus.store.resolve_person(&named, "bea").await.unwrap();
    assert_eq!(corpus.store.unnamed_people(10).await.unwrap(), [author()]);

    corpus.store.resolve_person(&author(), "ada").await.unwrap();
    assert!(corpus.store.unnamed_people(10).await.unwrap().is_empty());
}

// --- messages_without_window -------------------------------------------

#[tokio::test]
async fn pending_messages_come_back_oldest_first_and_bounded() {
    let corpus = Corpus::new().await;
    let messages = [(3, 20), (1, 0), (2, 10)].map(|(id, at)| message(id, at, "hello"));
    corpus.store.upsert_messages(&messages).await.unwrap();
    let pending = corpus.store.messages_without_window(2).await.unwrap();
    let ids: Vec<_> = pending.iter().map(|m| m.platform_message_id).collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(pending[0].author, author(), "the account, not the row id");
}

#[tokio::test]
async fn a_tombstoned_message_is_never_pending() {
    let corpus = Corpus::new().await;
    let messages = [message(1, 0, "hello"), message(2, 1, "retracted")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    corpus.store.tombstone_message(2, after(60)).await.unwrap();
    assert_eq!(corpus.pending().await, [1]);
}

#[tokio::test]
async fn a_windowed_message_stops_being_pending() {
    let (corpus, _) = Corpus::windowed().await;
    assert!(corpus.pending().await.is_empty());
}

/// Deleting one message withdraws the window holding it. Its neighbours must come back as pending,
/// or one deletion removes every message around it from retrieval for good.
#[tokio::test]
async fn a_deletion_returns_its_neighbours_for_rebuild() {
    let corpus = Corpus::new().await;
    let messages = [message(1, 0, "keep me"), message(2, 1, "retract me")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    corpus.replace(&[window(&messages)]).await;
    corpus.store.tombstone_message(2, after(60)).await.unwrap();
    assert_eq!(corpus.pending().await, [1]);

    let pending = corpus.store.messages_without_window(10).await.unwrap();
    let rebuilt = WindowBuilder::default().build(&channel(), &pending);
    corpus.replace(&rebuilt).await;
    let live = corpus.window_texts().await;
    assert_eq!(live.len(), 1);
    assert!(!live[0].contains("retract me"));
    assert!(corpus.pending().await.is_empty());
}

// --- replace_windows ---------------------------------------------------

#[tokio::test]
async fn replace_windows_run_twice_produces_no_duplicates() {
    let corpus = Corpus::new().await;
    let messages = [
        message(1, 0, "hello"),
        message(2, 1, "hello"),
        message(3, 40, "later"),
    ];
    corpus.store.upsert_messages(&messages).await.unwrap();
    let windows = WindowBuilder::default().build(&channel(), &messages);
    assert_eq!(windows.len(), 2, "the gap splits them");

    let mut seen = Vec::new();
    for _ in 0..2 {
        assert_eq!(corpus.replace(&windows).await, 2);
        let live = corpus.windows().await.into_iter();
        seen.push(live.map(|(_, text, n)| (text, n)).collect::<Vec<_>>());
    }
    assert_eq!(seen[1].len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(corpus.db.count("conversation_window_message").await, 3);
}

/// Windows are rebuilt a batch at a time. Clearing the whole channel would orphan every message
/// outside the batch and re-embed it on every pass, for ever.
#[tokio::test]
async fn replace_windows_leaves_other_batches_alone() {
    let corpus = Corpus::new().await;
    let messages = [message(1, 0, "earlier"), message(2, 600, "later")];
    corpus.store.upsert_messages(&messages).await.unwrap();
    for message in messages {
        corpus.replace(&[window(&[message])]).await;
    }
    assert_eq!(corpus.window_texts().await, ["earlier", "later"]);
    assert!(corpus.pending().await.is_empty());
}

/// Re-embedding text that did not change is the dominant cost here.
#[tokio::test]
async fn replace_windows_keeps_the_vector_of_unchanged_text() {
    let (corpus, messages) = Corpus::windowed().await;
    let pending = corpus.unembedded().await;
    assert_eq!(pending.len(), 1);
    corpus.embed(&pending[0], &[0.25; DIMENSIONS]).await;
    let old_id = pending[0].window_id.unwrap();
    let stored = corpus.embedding_of(old_id).await;
    assert!(stored.is_some());

    corpus.replace(&[window(&messages)]).await;
    assert!(corpus.unembedded().await.is_empty());
    // Another row with the same vector: replaced, and the vector carried across.
    let rebuilt = corpus.windows().await;
    assert_eq!(rebuilt.len(), 1);
    assert_ne!(rebuilt[0].0, old_id);
    assert_eq!(corpus.embedding_of(rebuilt[0].0).await, stored);
}

/// An edited window must not keep a vector describing the old text.
#[tokio::test]
async fn changed_text_drops_the_stale_vector() {
    let (corpus, messages) = Corpus::windowed().await;
    let pending = corpus.unembedded().await;
    corpus.embed(&pending[0], &[0.25; DIMENSIONS]).await;

    let edited = Window {
        text: "edited to say something else".into(),
        ..window(&messages)
    };
    corpus.replace(&[edited]).await;
    let again: Vec<_> = corpus.unembedded().await;
    let again: Vec<_> = again.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(again, ["edited to say something else"]);
}

/// A rebuild that fails must leave the old windows, never none at all.
#[tokio::test]
async fn replace_windows_is_atomic() {
    let (corpus, messages) = Corpus::windowed().await;
    let before = corpus.windows().await;
    // Refers to a message that does not exist, which violates the foreign key.
    let broken = Window {
        message_ids: vec![1, 2, 999_999],
        text: "rebuilt".into(),
        ..window(&messages)
    };
    let failed = corpus.store.replace_windows(&channel(), &[broken]).await;
    assert!(failed.is_err());
    assert_eq!(corpus.windows().await, before);
}

// --- windows_missing_embeddings and store_embedding --------------------

#[tokio::test]
async fn only_live_unembedded_windows_are_offered() {
    let (corpus, _) = Corpus::windowed().await;
    let withdrawn = [message(3, 600, "withdrawn")];
    corpus.store.upsert_messages(&withdrawn).await.unwrap();
    corpus.replace(&[window(&withdrawn)]).await;
    let deleted_at = after(20 * 60);
    corpus.store.tombstone_message(3, deleted_at).await.unwrap();

    let pending = corpus.unembedded().await;
    assert_eq!(pending.len(), 1);
    assert!(!pending[0].text.contains("withdrawn"));
    assert_eq!(pending[0].channel, channel());
    assert_eq!(pending[0].message_ids, [1, 2]);

    corpus.embed(&pending[0], &[0.1; DIMENSIONS]).await;
    assert!(corpus.unembedded().await.is_empty());
}

/// The point of the pipeline, end to end. The window in the channel the viewer cannot read is
/// embedded identically and must not appear.
#[tokio::test]
async fn store_embedding_makes_a_window_reachable_by_vector_search() {
    let corpus = Corpus::new().await;
    corpus.db.channel(OTHER).await;
    let mine = message(1, 0, "the deploy runbook lives in the wiki");
    let theirs = Message {
        platform_message_id: 2,
        channel: ChannelRef::new("discord", OTHER),
        ..mine.clone()
    };
    let messages = [mine.clone(), theirs];
    corpus.store.upsert_messages(&messages).await.unwrap();
    for message in messages {
        corpus.replace(&[window(&[message])]).await;
    }
    let vector = [0.05; DIMENSIONS];
    let pending = corpus.unembedded().await;
    assert_eq!(pending.len(), 2);
    for window in pending {
        corpus.embed(&window, &vector).await;
    }
    let found = corpus.db.nearest(&vector, &[CHANNEL], 10).await;
    assert_eq!(texts(&found), [mine.content]);
    assert_eq!(found[0].channel_id, CHANNEL);
}

/// The tsvector is written on insert, or lexical retrieval never matches.
#[tokio::test]
async fn a_rebuilt_window_is_reachable_by_lexical_search() {
    let corpus = Corpus::new().await;
    let content = "the postmortem is scheduled for friday";
    let messages = [message(1, 0, content)];
    corpus.store.upsert_messages(&messages).await.unwrap();
    corpus.replace(&[window(&messages)]).await;
    let found = corpus.db.lexical("postmortem friday", &[CHANNEL], None, 10);
    assert_eq!(texts(&found.await), [content]);
}

// --- the loop the entrypoint actually runs -----------------------------

/// A pass that keeps re-forming windows it already built never goes idle and re-embeds the same
/// text on every lap.
#[tokio::test]
async fn the_rebuild_loop_converges() {
    let corpus = Corpus::new().await;
    let messages: Vec<_> = (1..8)
        .map(|i| message(i, i * 2, &format!("message {i}")))
        .collect();
    corpus.store.upsert_messages(&messages).await.unwrap();
    let windows = WindowBuilder {
        max_messages: 3,
        ..WindowBuilder::default()
    };
    let ingest = Ingest::over(PostgresStore::new(corpus.db.pool(), None), CHANNEL, windows);

    assert!(ingest.rebuild().await > 0);
    let after_first = corpus.windows().await;
    assert_eq!(ingest.rebuild().await, 0);
    assert_eq!(corpus.windows().await, after_first);
}

/// A channel is discovered by ingesting from it, not configured in advance, and `message` carries a
/// foreign key to it.
#[tokio::test]
async fn ingesting_a_message_registers_its_channel() {
    let db = TestDatabase::new().await;
    let store = PostgresStore::new(db.pool(), None);
    let elsewhere = Message {
        channel: ChannelRef::new("discord", 987_654_321),
        ..message(555, 0, "the espresso machine is broken")
    };
    store.upsert_messages(&[elsewhere]).await.unwrap();
    assert_eq!(db.count("channel WHERE id = 987654321").await, 1);
}

/// Windowing reloads messages from SQL, so a name held only on the in-memory message would be lost
/// when a window is rebuilt, putting account ids into the embedded text and every citation.
#[tokio::test]
async fn a_rebuilt_window_keeps_the_author_name() {
    let corpus = Corpus::new().await;
    let named = Message {
        author: PersonRef::new("discord", 713_763_086_305_329_162),
        author_display: "leonardoaraujos".into(),
        ..message(9001, 0, "the espresso machine is broken")
    };
    corpus.store.upsert_messages(&[named]).await.unwrap();
    let rebuilt = corpus
        .store
        .rewindow_channel(&channel(), after(-60), &WindowBuilder::default())
        .await;
    assert_eq!(rebuilt.unwrap(), 1);
    let live = corpus.window_texts().await;
    assert!(live[0].contains("leonardoaraujos:"), "{live:?}");
    assert!(!live[0].contains("713763086305329162"), "{live:?}");
}

/// The store half of what chat indexing relies on. The cursor only ever moves older, so one left
/// behind by a purge would make a re-indexed channel resume before its oldest message and report
/// itself complete, its history gone.
#[tokio::test]
async fn purging_a_channel_forgets_its_backfill_cursor() {
    let (corpus, _) = Corpus::windowed().await;
    let store = &corpus.store;
    for (oldest, kept) in [(5, 5), (9, 5), (1, 1)] {
        store.set_cursor(&channel(), oldest).await.unwrap();
        let cursor = store.get_cursor(&channel()).await.unwrap();
        assert_eq!(cursor, Some(kept), "{oldest}");
    }
    assert!(store.purge_channel(&channel()).await.unwrap() > 0);
    assert_eq!(store.get_cursor(&channel()).await.unwrap(), None);
    for table in ["message", "conversation_window"] {
        assert_eq!(corpus.db.count(table).await, 0, "{table}");
    }
}
