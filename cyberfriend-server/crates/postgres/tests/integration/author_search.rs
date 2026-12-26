//! Author-scoped retrieval, name resolution and the fused search over a real database.
//!
//! Another channel, another author, a tombstone and a message outside the span each stay out, and a
//! name only resolves to people who speak where the viewer can read. Each of those is a predicate
//! of the statement, not a filter afterwards.
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{Message, Window},
        search::{RelevanceSource, SearchHit, SearchQuery},
    },
    ports::{
        sources::EmbeddingClient,
        store::{PEOPLE_NAMED_LIMIT, SearchBackend, Store},
    },
};
use cyberfriend_postgres::postgres::{AUTHOR_CANDIDATES, HybridSearch, PostgresStore};

use super::support::{DIMENSIONS, TestDatabase, moment, viewer};

const GENERAL: i64 = 100;
const LEADERSHIP: i64 = 300;

const LEO: i64 = 910_001;
const BEA: i64 = 910_002;
const LIA: i64 = 910_003;
const JOAO_SILVA: i64 = 910_004;
const JOAO_PEREIRA: i64 = 910_005;
const JOAO_COSTA: i64 = 910_006;

fn person(id: i64) -> PersonRef {
    PersonRef::new("discord", id)
}

fn t0() -> DateTime<Utc> {
    moment("2026-09-14T12:00:00Z")
}

/// A vector derived from the text, so the same words are the same vector. Counts its calls.
#[derive(Default)]
struct FakeEmbeddings {
    calls: AtomicUsize,
}

fn vector(text: &str) -> Vec<f32> {
    let seed = text.bytes().fold(7_u32, |seed, byte| {
        seed.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    let mut state = seed;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 16) as u8
    };
    (0..DIMENSIONS)
        .map(|_| f32::from(next()) / 255.0 + 0.01)
        .collect()
}

#[async_trait]
impl EmbeddingClient for FakeEmbeddings {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(texts.iter().map(|text| vector(text)).collect())
    }

    fn dimensions(&self) -> usize {
        DIMENSIONS
    }
}

/// Author, display name, words and time of one message.
type Line<'a> = (i64, &'a str, &'a str, DateTime<Utc>);

struct Corpus {
    db: TestDatabase,
    store: PostgresStore,
    next_id: i64,
}

impl Corpus {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let store = PostgresStore::new(db.pool(), None);
        Self {
            db,
            store,
            next_id: 5_000_000,
        }
    }

    /// One conversation window of these lines; returns the message ids.
    async fn window(&mut self, channel: i64, lines: &[Line<'_>]) -> Vec<i64> {
        let channel = ChannelRef::new("discord", channel);
        let mut messages = Vec::new();
        for (author, display, body, at) in lines {
            messages.push(Message {
                author_display: (*display).into(),
                ..Message::new(self.next_id, channel.clone(), person(*author), *body, *at)
            });
            self.next_id += 1;
        }
        self.store.upsert_messages(&messages).await.unwrap();
        let rendered = messages.iter();
        let rendered = rendered.map(|m| format!("{}: {}", m.author_display, m.content));
        let message_ids: Vec<_> = messages.iter().map(|m| m.platform_message_id).collect();
        let window = Window {
            channel: channel.clone(),
            message_ids: message_ids.clone(),
            text: rendered.collect::<Vec<_>>().join("\n"),
            starts_at: messages[0].created_at,
            ends_at: messages[messages.len() - 1].created_at,
            thread_id: None,
            window_id: None,
        };
        self.store
            .replace_windows(&channel, &[window])
            .await
            .unwrap();
        message_ids
    }

    async fn embed_all(&self) {
        for window in self.store.windows_missing_embeddings(100).await.unwrap() {
            let id = window.window_id.unwrap();
            let vector = vector(&window.text);
            self.store.store_embedding(id, &vector).await.unwrap();
        }
    }

    fn backend(&self) -> HybridSearch {
        HybridSearch::new(self.db.pool(), Arc::new(FakeEmbeddings::default()))
    }

    async fn search(&self, channels: &[i64], query: &SearchQuery) -> Vec<SearchHit> {
        let who = viewer(&person(1), channels);
        self.backend().search(&who, query).await.unwrap()
    }

    /// Who a name may mean to a viewer of these channels.
    async fn named(&self, channels: &[i64], name: &str) -> BTreeSet<i64> {
        let who = viewer(&person(1), channels);
        let found = self.backend();
        let found = found.people_named(&who, name, PEOPLE_NAMED_LIMIT).await;
        let ids = found.unwrap().into_iter();
        ids.map(|c| c.ref_.platform_user_id).collect()
    }
}

/// The seeded messages the tests refer to.
struct Seeded {
    corpus: Corpus,
    leo_general: i64,
    bea_general: i64,
    leo_private: i64,
    leo_old: i64,
    leo_deleted: i64,
}

async fn seeded() -> Seeded {
    let mut corpus = Corpus::new().await;
    let hour = TimeDelta::hours(1);
    let shared = [
        (LEO, "Leo", "the deploy goes out on thursday", t0()),
        (
            BEA,
            "Bea",
            "the deploy needs a rollback plan first",
            t0() + TimeDelta::minutes(1),
        ),
    ];
    let ids = corpus.window(GENERAL, &shared).await;
    let (leo_general, bea_general) = (ids[0], ids[1]);
    let private = [(LEO, "Leo", "the deploy delays the reorg", t0())];
    let leo_private = corpus.window(LEADERSHIP, &private).await[0];
    let old = [(
        LEO,
        "Leo",
        "the deploy was planned",
        t0() - TimeDelta::days(20),
    )];
    let leo_old = corpus.window(GENERAL, &old).await[0];
    let deleted = [(LEO, "Leo", "the deploy password is hunter2", t0() + hour)];
    let leo_deleted = corpus.window(GENERAL, &deleted).await[0];
    corpus
        .store
        .tombstone_message(leo_deleted, t0() + hour * 2)
        .await
        .unwrap();
    for (channel, line) in [
        (LEADERSHIP, (LIA, "Lia", "layoffs are planned", t0())),
        (GENERAL, (JOAO_SILVA, "João Silva", "hello", t0())),
        (GENERAL, (JOAO_PEREIRA, "Joao Pereira", "hello", t0())),
        (
            LEADERSHIP,
            (JOAO_COSTA, "João Costa", "private hello", t0()),
        ),
    ] {
        corpus.window(channel, &[line]).await;
    }
    corpus.embed_all().await;
    Seeded {
        corpus,
        leo_general,
        bea_general,
        leo_private,
        leo_old,
        leo_deleted,
    }
}

fn by_leo(text: &str) -> SearchQuery {
    SearchQuery {
        authors: Some([person(LEO)].into()),
        ..SearchQuery::new(text)
    }
}

fn cited(hits: &[SearchHit]) -> BTreeSet<i64> {
    hits.iter()
        .flat_map(|hit| hit.message_ids.clone())
        .collect()
}

#[tokio::test]
async fn only_the_authors_lines_from_readable_channels_come_back() {
    let seeded = seeded().await;
    let hits = seeded.corpus.search(&[GENERAL], &by_leo("deploy")).await;
    let cited = cited(&hits);
    assert!(cited.contains(&seeded.leo_general) && cited.contains(&seeded.leo_old));
    for (id, why) in [
        (seeded.bea_general, "another author's line in the window"),
        (seeded.leo_private, "a channel the viewer cannot read"),
        (seeded.leo_deleted, "a tombstoned message"),
    ] {
        assert!(!cited.contains(&id), "{why}");
    }
    for hit in &hits {
        for word in ["rollback", "reorg", "hunter2"] {
            assert!(!hit.text.contains(word), "{word}");
        }
        assert_eq!(hit.author_display, "Leo");
        assert_eq!(hit.channel, ChannelRef::new("discord", GENERAL));
    }
}

#[tokio::test]
async fn the_span_is_half_open_and_applied_in_the_statement() {
    let seeded = seeded().await;
    let until = |until| SearchQuery {
        since: Some(t0() - TimeDelta::days(1)),
        until: Some(until),
        ..by_leo("")
    };
    let inside = until(t0() + TimeDelta::minutes(1));
    let inside = seeded.corpus.search(&[GENERAL, LEADERSHIP], &inside).await;
    let expected = [seeded.leo_general, seeded.leo_private].into();
    assert_eq!(cited(&inside), expected);
    let at_the_end = seeded.corpus.search(&[GENERAL], &until(t0())).await;
    assert!(at_the_end.is_empty(), "a message at `until` is outside");
}

/// The topic is ranked over all of a person's messages, then capped. Taking the newest first and
/// ranking only those found nothing for anyone who had since written more about something else.
#[tokio::test]
async fn an_old_on_topic_message_beats_more_newer_ones_than_the_cap() {
    let mut corpus = Corpus::new().await;
    let long_ago = t0() - TimeDelta::days(90);
    let line = [(LEO, "Leo", "the migration runs overnight", long_ago)];
    let on_topic = corpus.window(GENERAL, &line).await;
    let count = i64::try_from(AUTHOR_CANDIDATES).unwrap() + 5;
    let chatter: Vec<_> = (0..count)
        .map(|n| (format!("lunch chatter {n}"), t0() + TimeDelta::minutes(n)))
        .collect();
    let chatter: Vec<Line<'_>> = chatter
        .iter()
        .map(|(body, at)| (LEO, "Leo", body.as_str(), *at))
        .collect();
    corpus.window(GENERAL, &chatter).await;
    corpus.embed_all().await;

    // The window's own text is its exact topic.
    let query = by_leo("Leo: the migration runs overnight");
    let hits = corpus.search(&[GENERAL], &query).await;
    assert_eq!(hits[0].message_ids, on_topic);
}

#[tokio::test]
async fn no_topic_costs_no_embedding() {
    let seeded = seeded().await;
    let embeddings = Arc::new(FakeEmbeddings::default());
    let hits = HybridSearch::new(seeded.corpus.db.pool(), embeddings.clone())
        .search(&viewer(&person(1), &[GENERAL]), &by_leo("  "))
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(embeddings.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_empty_author_set_finds_nothing() {
    let seeded = seeded().await;
    let nobody = SearchQuery {
        authors: Some(BTreeSet::new()),
        ..SearchQuery::new("deploy")
    };
    assert!(seeded.corpus.search(&[GENERAL], &nobody).await.is_empty());
}

#[tokio::test]
async fn a_viewer_with_no_channels_finds_nothing() {
    let seeded = seeded().await;
    for query in [by_leo("deploy"), SearchQuery::new("deploy")] {
        assert!(seeded.corpus.search(&[], &query).await.is_empty());
    }
}

#[tokio::test]
async fn a_name_resolves_only_among_people_the_viewer_sees_speak() {
    let corpus = seeded().await.corpus;
    let general = corpus.named(&[GENERAL], "joao").await;
    assert_eq!(general, [JOAO_SILVA, JOAO_PEREIRA].into());
    let wider = corpus.named(&[GENERAL, LEADERSHIP], "João").await;
    assert_eq!(wider, [JOAO_SILVA, JOAO_PEREIRA, JOAO_COSTA].into());

    assert!(corpus.named(&[GENERAL], "Lia").await.is_empty());
    let found = corpus.backend();
    let found = found
        .people_named(&viewer(&person(1), &[LEADERSHIP]), "lia", 6)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((&found[0].ref_, &*found[0].display), (&person(LIA), "Lia"));
}

#[tokio::test]
async fn a_full_name_beats_a_first_name() {
    let corpus = seeded().await.corpus;
    let found = corpus.named(&[GENERAL], "Joao Silva").await;
    assert_eq!(found, [JOAO_SILVA].into());
}

#[tokio::test]
async fn a_person_whose_only_visible_message_was_deleted_is_no_candidate() {
    let mut corpus = Corpus::new().await;
    let line = [(910_099, "Gustavo", "bye", t0())];
    let id = corpus.window(GENERAL, &line).await[0];
    assert_eq!(corpus.named(&[GENERAL], "Gustavo").await, [910_099].into());
    let at = t0() + TimeDelta::minutes(1);
    corpus.store.tombstone_message(id, at).await.unwrap();
    assert!(corpus.named(&[GENERAL], "Gustavo").await.is_empty());
}

// --- without an author --------------------------------------------------
//
// The Python suite reaches this path only through the catch-up and indexing services.

/// Channel, period and tombstones hold for the fused result, and each hit cites its messages.
#[tokio::test]
async fn the_fused_search_keeps_to_the_viewers_channels_and_the_period() {
    let seeded = seeded().await;
    let query = SearchQuery {
        since: Some(t0() - TimeDelta::days(1)),
        ..SearchQuery::new("deploy")
    };
    let hits = seeded.corpus.search(&[GENERAL], &query).await;
    let conversation = &hits[0];
    assert_eq!(
        conversation.message_ids,
        [seeded.leo_general, seeded.bea_general]
    );
    assert_eq!(conversation.relevance_source, RelevanceSource::FusedRrf);
    let cited = cited(&hits);
    for (id, why) in [
        (seeded.leo_private, "a channel the viewer cannot read"),
        (seeded.leo_old, "before the period"),
        (seeded.leo_deleted, "a tombstoned message"),
    ] {
        assert!(!cited.contains(&id), "{why}");
    }
    let limited = SearchQuery { limit: 1, ..query };
    let found = seeded.corpus.search(&[GENERAL], &limited).await;
    assert_eq!(found.len(), 1);
}

/// The scan settings are for one search; the connection goes back to the pool without them.
#[tokio::test]
async fn a_search_leaves_no_setting_on_its_connection() {
    let seeded = seeded().await;
    let setting = "SELECT current_setting('hnsw.iterative_scan', true)";
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*seeded.corpus.db.pool().connect_options()).clone())
        .await
        .unwrap();
    // Loads the extension, whose default is what must be found again afterwards.
    sqlx::query("SELECT '[1]'::vector")
        .execute(&pool)
        .await
        .unwrap();
    let before: Option<String> = sqlx::query_scalar(setting).fetch_one(&pool).await.unwrap();
    HybridSearch::new(pool.clone(), Arc::new(FakeEmbeddings::default()))
        .search(&viewer(&person(1), &[GENERAL]), &SearchQuery::new("deploy"))
        .await
        .unwrap();
    let after: Option<String> = sqlx::query_scalar(setting).fetch_one(&pool).await.unwrap();
    assert_eq!(after, before);
    pool.close().await;
}

#[tokio::test]
async fn thread_context_and_channels_are_the_viewers_own() {
    let seeded = seeded().await;
    let backend = seeded.corpus.backend();
    let reader = viewer(&person(1), &[GENERAL]);
    let around = |id| backend.thread_context(&reader, id, 5);
    let ids: Vec<_> = around(seeded.leo_general).await.unwrap();
    assert!(
        ids.iter()
            .any(|m| m.platform_message_id == seeded.bea_general)
    );
    for hidden in [seeded.leo_private, seeded.leo_deleted] {
        assert!(around(hidden).await.unwrap().is_empty(), "{hidden}");
    }
    seeded
        .corpus
        .db
        .run("UPDATE channel SET is_indexed = TRUE")
        .await;
    let listed = backend.list_channels(&reader).await.unwrap();
    assert_eq!(listed, [ChannelRef::new("discord", GENERAL)]);
}
