//! Decision rows: the write, the prune, and every way out.
//!
//! The source's cascade takes a row, retention and opt-out reach it through the evidence array
//! (which no foreign key covers), and re-extraction after an edit withdraws it rather than leaving
//! the old conclusion standing.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        asks::{
            extraction::ExtractionService,
            model::{AskCandidate, Extraction},
            ports::AskExtractor,
            resolution::StaticDirectory,
            worker::{BacklogExtractionWorker, ExtractionWorker},
        },
        decisions::{
            model::{Decision, ExtractedDecision, decision_key},
            ports::DecisionStore,
        },
        ingest::Deletion,
        optout::OptOutRegistry,
        retention::CorpusRetention,
        scope::StaticScope,
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::store::{ExtractionContext, Store},
    testing::chat_source::FakeSource,
};
use cyberfriend_postgres::{
    asks_postgres::PostgresAskStore, decisions_postgres::PostgresDecisionStore,
    postgres::PostgresStore, retention_sql::PostgresRetentionStore,
};

use super::{
    ingest::service,
    support::{Embeddings, TestDatabase, moment, unavailable, unit},
};

const CHANNEL: i64 = 810;
const PROPOSAL: &str = "que tal deploy na sexta?";
const CONCLUSION: &str = "fechou, deploy na sexta então";
const RETRO: &str = "combinado, retro quinzenal";

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn leo() -> PersonRef {
    PersonRef::new("discord", 8101)
}

fn bea() -> PersonRef {
    PersonRef::new("discord", 8102)
}

fn now() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn minutes_ago(minutes: i64) -> DateTime<Utc> {
    now() - TimeDelta::minutes(minutes)
}

fn message(id: i64, author: PersonRef, content: &str, at: DateTime<Utc>) -> Message {
    Message::new(id, channel(), author, content, at)
}

/// Leo's message that states the decision, with id 2.
fn conclusion() -> Message {
    message(2, leo(), CONCLUSION, now())
}

fn decision(source: &Message, topic: &str, evidence: &[i64]) -> Decision {
    let id = source.platform_message_id;
    Decision {
        key: decision_key(id, topic),
        source_message_id: id,
        channel: source.channel.clone(),
        author: source.author.clone(),
        summary: format!("O {topic} passa a ser na sexta"),
        topic: topic.into(),
        confidence: 0.9,
        decided_at: source.created_at,
        evidence_message_ids: [&[id], evidence].concat(),
        thread_id: None,
    }
}

fn extracted() -> ExtractedDecision {
    ExtractedDecision {
        summary: "O deploy passa a ser na sexta".into(),
        topic: "deploy".into(),
        confidence: 0.9,
    }
}

#[derive(sqlx::FromRow)]
struct DecisionRow {
    decision_key: String,
    evidence_message_ids: Vec<i64>,
    embedded: bool,
}

struct Decisions {
    db: TestDatabase,
    /// With an embedding client that answers.
    store: Arc<PostgresDecisionStore>,
    /// With one that does not.
    unembedded: PostgresDecisionStore,
}

impl Decisions {
    async fn new(messages: &[&Message]) -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let messages: Vec<_> = messages.iter().map(|&message| message.clone()).collect();
        let corpus = PostgresStore::new(db.pool(), None);
        corpus.upsert_messages(&messages).await.unwrap();
        let embeddings = Arc::new(Embeddings(|_: &str| Ok(unit(0))));
        let store = Arc::new(PostgresDecisionStore::new(db.pool(), embeddings));
        let failing = Arc::new(Embeddings(unavailable));
        let unembedded = PostgresDecisionStore::new(db.pool(), failing);
        Self {
            db,
            store,
            unembedded,
        }
    }

    async fn record(&self, decision: Decision) -> u64 {
        let source = decision.source_message_id;
        self.store
            .record_decisions(source, &[decision])
            .await
            .unwrap()
    }

    async fn rows(&self) -> Vec<DecisionRow> {
        sqlx::query_as(
            "SELECT decision_key, evidence_message_ids, embedding IS NOT NULL AS embedded \
             FROM decision ORDER BY decision_key",
        )
        .fetch_all(&*self.db)
        .await
        .unwrap()
    }

    async fn keys(&self) -> Vec<String> {
        self.rows()
            .await
            .into_iter()
            .map(|row| row.decision_key)
            .collect()
    }

    /// Extraction as ingest wires it, with this model.
    fn extraction(&self, extractor: impl AskExtractor + 'static) -> ExtractionService {
        ExtractionService::new(
            Arc::new(extractor),
            Arc::new(PostgresAskStore::new(self.db.pool())),
            Arc::new(StaticDirectory::new::<&str>([])),
        )
        .with_decisions(self.store.clone())
    }
}

#[tokio::test]
async fn recording_twice_is_one_row_and_a_new_topic_replaces_the_old() {
    let source = conclusion();
    let decisions = Decisions::new(&[&source]).await;
    assert_eq!(decisions.record(decision(&source, "deploy", &[])).await, 1);
    decisions.record(decision(&source, "deploy", &[])).await;
    assert_eq!(decisions.keys().await, ["2:deploy"]);
    decisions.record(decision(&source, "release", &[])).await;
    assert_eq!(decisions.keys().await, ["2:release"]);
}

#[tokio::test]
async fn the_embedding_is_written_and_a_failed_one_leaves_null() {
    let first = conclusion();
    let second = message(3, bea(), RETRO, now());
    let decisions = Decisions::new(&[&first, &second]).await;
    let embedded = Arc::new(Mutex::new(Vec::new()));
    let log = embedded.clone();
    let recording = Embeddings(move |text: &str| {
        log.lock().unwrap().push(text.to_owned());
        Ok(unit(0))
    });
    PostgresDecisionStore::new(decisions.db.pool(), Arc::new(recording))
        .record_decisions(2, &[decision(&first, "deploy", &[])])
        .await
        .unwrap();
    decisions
        .unembedded
        .record_decisions(3, &[decision(&second, "retro", &[])])
        .await
        .unwrap();

    let rows = decisions.rows().await;
    let rows: Vec<_> = rows
        .iter()
        .map(|r| (&*r.decision_key, r.embedded))
        .collect();
    assert_eq!(rows, [("2:deploy", true), ("3:retro", false)]);
    let embedded = embedded.lock().unwrap();
    assert_eq!(*embedded, ["deploy: O deploy passa a ser na sexta"]);
}

#[tokio::test]
async fn a_failed_embedding_does_not_erase_a_stored_one() {
    let source = conclusion();
    let decisions = Decisions::new(&[&source]).await;
    decisions.record(decision(&source, "deploy", &[])).await;
    decisions
        .unembedded
        .record_decisions(2, &[decision(&source, "deploy", &[])])
        .await
        .unwrap();
    let rows = decisions.rows().await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].embedded);
}

#[tokio::test]
async fn the_search_vector_is_simple_so_portuguese_words_survive() {
    let source = conclusion();
    let decisions = Decisions::new(&[&source]).await;
    decisions.record(decision(&source, "deploy", &[])).await;
    let matching = "decision WHERE search_tsv @@ to_tsquery('simple', 'sexta & deploy')";
    assert_eq!(decisions.db.count(matching).await, 1);
}

/// Reports the decision for exactly the conclusion's words.
struct ReadsTheConclusion;

#[async_trait]
impl AskExtractor for ReadsTheConclusion {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        let states = candidate.message.content == CONCLUSION;
        Ok(Extraction {
            decisions: states.then(extracted).into_iter().collect(),
            ..Extraction::default()
        })
    }
}

/// Through the extraction service, as the worker runs it after an edit.
#[tokio::test]
async fn an_edit_that_takes_the_decision_back_withdraws_it() {
    let proposal = message(1, bea(), PROPOSAL, minutes_ago(1));
    let source = conclusion();
    let decisions = Decisions::new(&[&proposal, &source]).await;
    let service = decisions.extraction(ReadsTheConclusion);
    let alone = ExtractionContext::default();
    let window = [proposal.clone(), source.clone()];
    service.extract_window(&window, &alone).await.unwrap();
    let stored = decisions.rows().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].decision_key, "2:deploy");
    assert_eq!(stored[0].evidence_message_ids, [2, 1]);

    let edited = Message {
        content: "fechou? não, deploy na sexta ainda em aberto".into(),
        ..source
    };
    let window = [proposal, edited];
    service.extract_window(&window, &alone).await.unwrap();
    assert!(decisions.keys().await.is_empty());
}

#[tokio::test]
async fn a_message_that_stops_being_a_candidate_loses_its_decision() {
    let source = conclusion();
    let decisions = Decisions::new(&[&source]).await;
    decisions.record(decision(&source, "deploy", &[])).await;
    assert_eq!(decisions.store.withdraw(&[2, 99]).await.unwrap(), 1);
    assert!(decisions.keys().await.is_empty());
}

#[tokio::test]
async fn deleting_the_source_message_cascades_to_its_decision() {
    let source = conclusion();
    let decisions = Decisions::new(&[&source]).await;
    decisions.record(decision(&source, "deploy", &[])).await;
    decisions.db.run("DELETE FROM message WHERE id = 2").await;
    assert!(decisions.keys().await.is_empty());
}

/// Through the path a user's deletion takes: a tombstone, which no cascade sees.
#[tokio::test]
async fn deleting_a_message_withdraws_every_decision_resting_on_it() {
    let proposal = message(1, bea(), PROPOSAL, minutes_ago(2));
    let agreed = message(2, leo(), CONCLUSION, minutes_ago(1));
    let stated = message(3, bea(), RETRO, now());
    let decisions = Decisions::new(&[&proposal, &agreed, &stated]).await;
    decisions.record(decision(&agreed, "deploy", &[1])).await;
    decisions.record(decision(&stated, "retro", &[])).await;
    let store = Arc::new(PostgresStore::new(decisions.db.pool(), None));
    let scope = Arc::new(StaticScope::new([CHANNEL]));
    let ingest = service(
        store,
        FakeSource::default(),
        scope,
        WindowBuilder::default(),
    )
    .with_decisions(decisions.store.clone());
    let deletion = Deletion {
        channel: Some(channel()),
        ..Deletion::default()
    };

    // The proposal is only evidence: the decision restating it goes anyway.
    ingest.handle_delete(1, &deletion).await.unwrap();
    assert_eq!(decisions.keys().await, ["3:retro"]);
    ingest.handle_delete(3, &deletion).await.unwrap();
    assert!(decisions.keys().await.is_empty());
}

/// Finds the decision only with the proposal in view, as a real model does.
struct NeedsTheProposal;

#[async_trait]
impl AskExtractor for NeedsTheProposal {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        let shown = candidate.context.iter().any(|m| m.content == PROPOSAL);
        let states = candidate.message.platform_message_id == 2 && shown;
        Ok(Extraction {
            decisions: states.then(extracted).into_iter().collect(),
            ..Extraction::default()
        })
    }
}

/// After an edit only the edited message is pending; its conversation is read back from the corpus,
/// so a typo fix does not withdraw the decision.
#[tokio::test]
async fn an_edited_conclusion_keeps_its_decision_through_the_backlog_pass() {
    let proposal = message(1, bea(), PROPOSAL, minutes_ago(1));
    let source = message(2, leo(), "fechou, vamos com isso", now());
    let decisions = Decisions::new(&[&proposal, &source]).await;
    let corpus = Arc::new(PostgresStore::new(decisions.db.pool(), None));
    let worker = ExtractionWorker::new(decisions.extraction(NeedsTheProposal));
    let backlog = BacklogExtractionWorker::new(Arc::new(worker), corpus.clone())
        .with_channels(vec![channel()]);
    assert_eq!(backlog.run_once().await.unwrap(), 2);
    assert_eq!(decisions.keys().await, ["2:deploy"]);

    let edited = Message {
        content: "fechou, vamos com isso!".into(),
        edited_at: Some(now() + TimeDelta::minutes(1)),
        ..source
    };
    corpus.upsert_messages(&[edited]).await.unwrap();
    let read = backlog.run_once().await.unwrap();
    assert_eq!(read, 1, "the edit did not make the message pending");
    let stored = decisions.rows().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].decision_key, "2:deploy");
    assert_eq!(stored[0].evidence_message_ids, [2, 1]);
}

#[tokio::test]
async fn retention_takes_old_decisions_and_those_resting_on_old_evidence() {
    let cutoff = now() - TimeDelta::days(30);
    let five = TimeDelta::minutes(5);
    let mongo = "fechou, vamos com Mongo";
    let ancient = message(1, leo(), mongo, cutoff - TimeDelta::days(3));
    let proposal = message(2, bea(), PROPOSAL, cutoff - five);
    let straddling = message(3, leo(), CONCLUSION, cutoff + five);
    let recent = message(4, leo(), RETRO, now());
    let decisions = Decisions::new(&[&ancient, &proposal, &straddling, &recent]).await;
    decisions.record(decision(&ancient, "banco", &[])).await;
    decisions
        .record(decision(&straddling, "deploy", &[2]))
        .await;
    decisions.record(decision(&recent, "retro", &[])).await;

    let retention = PostgresRetentionStore::new(decisions.db.pool());
    let purged = retention.purge_corpus_before(cutoff).await.unwrap();
    // The straddling decision is inside the window, but its summary may carry the words of a
    // proposal that is not.
    assert_eq!(purged.decisions, 2);
    assert_eq!(decisions.keys().await, ["4:retro"]);
}

#[tokio::test]
async fn opting_out_removes_decisions_they_stated_or_proposed() {
    let proposal = message(1, bea(), PROPOSAL, minutes_ago(2));
    let agreed = message(2, leo(), CONCLUSION, minutes_ago(1));
    let stated = message(3, bea(), RETRO, now());
    let unrelated = message(4, leo(), "fechou, vamos com Kafka", now());
    let decisions = Decisions::new(&[&proposal, &agreed, &stated, &unrelated]).await;
    decisions.record(decision(&agreed, "deploy", &[1])).await;
    decisions.record(decision(&stated, "retro", &[])).await;
    decisions.record(decision(&unrelated, "kafka", &[])).await;

    let retention = PostgresRetentionStore::new(decisions.db.pool());
    let purged = retention.purge_person(&bea()).await.unwrap();
    // Leo's decision goes too: Bea wrote the proposal it settles.
    assert_eq!(purged.decisions, 2);
    assert_eq!(decisions.keys().await, ["4:kafka"]);
}
