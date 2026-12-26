//! The decision backfill, and the asks it re-extracts.
//!
//! History the ask pass read before decisions existed is recorded as extracted, so only a reset
//! puts it back in front of the model. Which rows the reset reaches -- the window, the scope, the
//! tombstone and the marker -- is proven on real rows, and so is that the re-extraction leaves
//! every ask already on those messages as it was: the same key, the status observed since, and a
//! correction outranking a pass that no longer finds the ask.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::Utc;
use cyberfriend_core::{
    app::{
        asks::{
            extraction::ExtractionService,
            model::{AskCandidate, AskKind, ExtractedAsk, Extraction},
            ports::AskExtractor,
            resolution::ObservedDirectory,
            worker::{BacklogExtractionWorker, ExtractionWorker},
        },
        decisions::{
            backfill::{BackfillReport, BackfillWindow, DecisionBackfill},
            model::ExtractedDecision,
        },
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::store::{PENDING_COUNT_CAP, Store},
};
use cyberfriend_postgres::{
    asks_postgres::PostgresAskStore,
    decisions_postgres::{PostgresDecisionBackfill, PostgresDecisionStore},
    postgres::PostgresStore,
};

use super::support::{Embeddings, TestDatabase, moment, unit};

const INDEXED: i64 = 820;
const UNINDEXED: i64 = 821;
const SINCE: &str = "2026-06-01T00:00:00Z";
const IN_WINDOW: &str = "2026-07-10T09:00:00Z";
const BEFORE_WINDOW: &str = "2026-05-20T09:00:00Z";

/// Marker and ask: the ask is answered before the backfill.
const ANSWERED: &str = "we decided to ship friday, @bob can you review the migration?";
/// Marker and ask: Bob corrects the ask, and the second pass no longer finds it.
const CORRECTED: &str = "agreed, @bob can you rotate the keys?";

fn bob() -> PersonRef {
    PersonRef::new("discord", 8202)
}

fn channels() -> Vec<ChannelRef> {
    [INDEXED, UNINDEXED]
        .map(|id| ChannelRef::new("discord", id))
        .into()
}

fn history() -> [Message; 6] {
    [
        (1, ANSWERED, IN_WINDOW, INDEXED),
        (2, CORRECTED, IN_WINDOW, INDEXED),
        // An ask with no marker, inside the window: must not be paid for again.
        (3, "@bob can you check the logs?", IN_WINDOW, INDEXED),
        (4, "fechado, deploy na sexta", BEFORE_WINDOW, INDEXED),
        // A marker in a channel outside indexing scope.
        (5, "combinado, retro quinzenal", IN_WINDOW, UNINDEXED),
        // Deleted, in the tests that say so, since it was extracted.
        (
            6,
            "decidimos: @bob can you draft the post?",
            IN_WINDOW,
            INDEXED,
        ),
    ]
    .map(|(id, content, at, channel)| {
        let mentioned = content.contains("@bob").then(bob);
        Message {
            mentions: mentioned.into_iter().collect(),
            author_display: "alice".into(),
            ..Message::new(
                id,
                ChannelRef::new("discord", channel),
                PersonRef::new("discord", 8201),
                content,
                moment(at),
            )
        }
    })
}

/// The model. Before the feature it reports asks only. After it, decisions too, and it no longer
/// reads an ask into [`CORRECTED`]: a pass that disagrees with the first one, which is the case a
/// correction has to survive.
#[derive(Default)]
struct Model {
    /// What the pass after the feature calls every ask; before it, `None`.
    second_kind: Mutex<Option<AskKind>>,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl AskExtractor for Model {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        let content = &candidate.message.content;
        self.calls.lock().unwrap().push(content.clone());
        let second = *self.second_kind.lock().unwrap();
        let ask = ExtractedAsk {
            kind: second.unwrap_or(AskKind::Request),
            text: content.clone(),
            confidence: 0.9,
            addressee_hint: None,
            addressee_is_group: false,
        };
        if second.is_none() {
            return Ok(Extraction {
                asks: vec![ask],
                decisions: Vec::new(),
            });
        }
        let decision = ExtractedDecision {
            summary: format!("decided: {content}"),
            topic: "release".into(),
            confidence: 0.9,
        };
        Ok(Extraction {
            asks: (content != CORRECTED).then_some(ask).into_iter().collect(),
            decisions: vec![decision],
        })
    }
}

struct Corpus {
    db: TestDatabase,
    store: Arc<PostgresStore>,
    model: Arc<Model>,
}

impl Corpus {
    /// History as the ask pass left it: every message read, no decision stored.
    async fn extracted_before_the_feature() -> Self {
        let db = TestDatabase::new().await;
        let store = Arc::new(PostgresStore::new(db.pool(), None));
        store.upsert_messages(&history()).await.unwrap();
        let model = Arc::new(Model::default());
        let corpus = Self { db, store, model };
        corpus.extract().await;
        assert!(corpus.pending().await.is_empty());
        corpus
    }

    /// One pass over the backlog of both channels, so what it reads shows the backfill's scope and
    /// not the worker's.
    async fn extract(&self) -> usize {
        let directory = Arc::new(ObservedDirectory::new(5000));
        let embeddings = Arc::new(Embeddings(|_: &str| Ok(unit(0))));
        let decisions = PostgresDecisionStore::new(self.db.pool(), embeddings);
        let service = ExtractionService::new(
            self.model.clone(),
            Arc::new(PostgresAskStore::new(self.db.pool())),
            directory.clone(),
        )
        .with_decisions(Arc::new(decisions));
        let worker = ExtractionWorker::new(service).with_directory(directory);
        BacklogExtractionWorker::new(Arc::new(worker), self.store.clone())
            .with_channels(channels())
            .run_once()
            .await
            .unwrap()
    }

    async fn backfill(&self, scope: &[i64], since: &str, until: Option<&str>) -> BackfillReport {
        let window = BackfillWindow {
            since: moment(since),
            until: until.map(moment),
            channel_ids: scope.iter().copied().collect(),
        };
        let ledger = Arc::new(PostgresDecisionBackfill::new(self.db.pool()));
        // Two to a page, so that paging is part of every test.
        let backfill = DecisionBackfill::new(ledger).with_page(2);
        backfill.run(&window).await.unwrap()
    }

    /// What is waiting for the model, in either channel.
    async fn pending(&self) -> Vec<i64> {
        let count = self
            .store
            .pending_extraction_count(PENDING_COUNT_CAP, &channels())
            .await
            .unwrap();
        let pending = self
            .store
            .messages_pending_extraction(100, &channels())
            .await
            .unwrap();
        assert_eq!(count, pending.len() as i64);
        let ids = pending.iter().map(|p| p.message.platform_message_id);
        let mut ids: Vec<_> = ids.collect();
        ids.sort_unstable();
        ids
    }

    /// Source message and status of every ask, by key.
    async fn asks(&self) -> BTreeMap<String, (i64, String)> {
        let rows: Vec<(String, i64, String)> =
            sqlx::query_as("SELECT ask_key, source_message_id, status FROM ask")
                .fetch_all(&*self.db)
                .await
                .unwrap();
        rows.into_iter()
            .map(|(key, source, status)| (key, (source, status)))
            .collect()
    }

    async fn key_of(&self, source: i64) -> String {
        let asks = self.asks().await;
        let mut keys = asks.iter().filter(|(_, ask)| ask.0 == source);
        let key = keys.next().unwrap().0.clone();
        assert!(keys.next().is_none(), "one ask per message");
        key
    }

    /// What happened to the asks between the first pass and the backfill.
    async fn answer_and_correct(&self) {
        let (answered, corrected) = (self.key_of(1).await, self.key_of(2).await);
        self.db
            .run(format!(
                "UPDATE ask SET status = 'answered', closed_by = 'reply' \
                 WHERE ask_key = '{answered}'; \
                 INSERT INTO ask_correction (ask_key, by_person_id, resolution) \
                 SELECT '{corrected}', person_id, 'not_applicable' FROM person_platform_id \
                 WHERE platform_user_id = {}",
                bob().platform_user_id
            ))
            .await;
        self.store.tombstone_message(6, Utc::now()).await.unwrap();
    }

    /// From now on the model reports decisions, and calls every ask this.
    fn ship_the_feature(&self, kind: AskKind) {
        *self.model.second_kind.lock().unwrap() = Some(kind);
        self.model.calls.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn only_live_marker_bearing_messages_inside_the_window_are_reset() {
    let corpus = Corpus::extracted_before_the_feature().await;
    corpus.answer_and_correct().await;
    let done = corpus.backfill(&[INDEXED], SINCE, None).await;
    assert_eq!((done.matched, done.reset), (2, 2));
    assert_eq!(corpus.pending().await, [1, 2]);
}

#[tokio::test]
async fn a_second_run_resets_nothing_that_is_still_pending() {
    let corpus = Corpus::extracted_before_the_feature().await;
    // Nothing deleted in this one, so the three markers in the window match.
    for expected in [(3, 3, 0), (3, 0, 3)] {
        let done = corpus.backfill(&[INDEXED], SINCE, None).await;
        let found = (done.matched, done.reset, done.already_pending());
        assert_eq!(found, expected);
    }
}

#[tokio::test]
async fn an_empty_scope_resets_nothing() {
    let corpus = Corpus::extracted_before_the_feature().await;
    let done = corpus.backfill(&[], SINCE, None).await;
    assert_eq!((done.scanned, done.reset), (0, 0));
    assert!(corpus.pending().await.is_empty());
}

#[tokio::test]
async fn re_extraction_keeps_ask_keys_statuses_and_corrections() {
    let corpus = Corpus::extracted_before_the_feature().await;
    corpus.answer_and_correct().await;
    let before = corpus.asks().await;
    corpus.ship_the_feature(AskKind::Request);

    corpus.backfill(&[INDEXED], SINCE, None).await;
    assert_eq!(corpus.extract().await, 2);

    // Only the reset messages were paid for.
    let calls: BTreeSet<_> = corpus.model.calls.lock().unwrap().iter().cloned().collect();
    assert!(calls.iter().eq([CORRECTED, ANSWERED]), "{calls:?}");
    // The answered ask stays answered, and the corrected one survives a pass that no longer finds
    // it.
    assert_eq!(corpus.asks().await, before);
    let corrections: Vec<String> = corpus.db.values("SELECT ask_key FROM ask_correction").await;
    assert_eq!(corrections, [corpus.key_of(2).await]);
    let decided: Vec<i64> = corpus
        .db
        .values("SELECT source_message_id FROM decision ORDER BY source_message_id")
        .await;
    assert_eq!(decided, [1, 2]);
}

/// What the pass read after the decision log shipped is not paid for again.
#[tokio::test]
async fn the_window_can_end_where_decision_extraction_began() {
    let corpus = Corpus::extracted_before_the_feature().await;
    let done = corpus
        .backfill(&[INDEXED], "2026-05-01T00:00:00Z", Some(SINCE))
        .await;
    assert_eq!((done.matched, done.reset), (1, 1));
    assert_eq!(corpus.pending().await, [4]);
}

/// The limit docs/operations.md states: status is kept per key, and the key carries the kind, so an
/// uncorrected ask the new pass calls something else is replaced -- answered or not -- by an open
/// one.
#[tokio::test]
async fn a_reclassified_ask_comes_back_open_under_a_new_key() {
    let corpus = Corpus::extracted_before_the_feature().await;
    corpus.answer_and_correct().await;
    let answered = corpus.key_of(1).await;
    corpus.ship_the_feature(AskKind::Question);
    corpus.backfill(&[INDEXED], SINCE, None).await;
    corpus.extract().await;

    let key = corpus.key_of(1).await;
    assert_ne!(key, answered);
    let asks = corpus.asks().await;
    assert!(!asks.contains_key(&answered));
    assert_eq!(asks[&key].1, "open");
}
