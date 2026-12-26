//! Seeds the golden corpus and searches it, with the objects the bot runs.
//!
//! Capture, windows and vectors are the ingest process's own, and every measured search is
//! `HybridSearch`. A golden set that scored its own copy of the ranking would measure the copy.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::Utc;
use cyberfriend_core::{
    app::{
        evaluation::scoring::{
            DEFAULT_K, GoldenReport, Provenance, RankedResult, acl_breaches, score_question,
        },
        ingest::{EmbeddingWorker, IngestService},
        scope::StaticScope,
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
        search::{SearchHit, SearchQuery},
    },
    ports::{
        sources::{ChatSource, EmbeddingClient, HistoryPage},
        store::SearchBackend,
    },
};
use cyberfriend_postgres::postgres::{HybridSearch, PostgresStore};
use cyberfriend_server::entrypoints::ingest::loops::{WINDOW_BATCH, rebuild_pending_windows};
use futures_util::stream::BoxStream;

use crate::{
    database::{DIMENSIONS, TestDatabase},
    goldens::{Goldens, Leg, Question},
};

/// More than is scored. The rest is still checked for permission: a leak at rank 17 discloses as much
/// as one at rank 1.
const SEARCH_LIMIT: usize = 20;

/// Which half of the search could answer a question by itself.
pub struct LegOutcome {
    pub question_id: String,
    pub declared: Leg,
    pub lexical_found: bool,
    pub vector_found: bool,
}

pub struct Sweep {
    pub set: Goldens,
    pub report: GoldenReport,
    pub legs: Vec<LegOutcome>,
    pub messages: usize,
    pub windows: usize,
    pub embedded: usize,
}

/// The corpus is seeded by capture. A service that began to read history would seed something the
/// judgements do not describe.
struct UnusedSource;

#[async_trait]
impl ChatSource for UnusedSource {
    async fn backfill(
        &self,
        _: &ChannelRef,
        _: Option<i64>,
        _: usize,
    ) -> anyhow::Result<HistoryPage> {
        unreachable!()
    }

    async fn message(&self, _: &ChannelRef, _: i64) -> anyhow::Result<Option<Message>> {
        unreachable!()
    }

    fn stream(&self) -> BoxStream<'_, Message> {
        unreachable!()
    }
}

struct Seeded {
    db: TestDatabase,
    client: Arc<dyn EmbeddingClient>,
    messages: usize,
    windows: usize,
    embedded: usize,
}

/// The three jobs of the ingest process, in order.
async fn seed(set: &Goldens, client: Arc<dyn EmbeddingClient>) -> Seeded {
    let db = TestDatabase::new().await;
    for channel in &set.indexed {
        db.channel(*channel).await;
    }
    let store = Arc::new(PostgresStore::new(db.pool(), None));
    let scope = Arc::new(StaticScope::new(set.indexed.iter().copied()));
    let windows = WindowBuilder::default();
    let service = IngestService::new(Arc::new(UnusedSource), store.clone(), windows, scope);

    let mut messages = 0;
    for conversation in &set.conversations {
        for said in &conversation.messages {
            let channel = ChannelRef::new("discord", conversation.channel);
            let author = PersonRef::new("discord", said.author);
            let message = Message {
                author_display: set.member(said.author).name.clone(),
                ..Message::new(said.id, channel, author, &said.text, said.at)
            };
            messages += usize::from(service.capture(&message).await.unwrap());
        }
    }
    let mut windows = 0;
    loop {
        match rebuild_pending_windows(&service, &*store, WINDOW_BATCH)
            .await
            .unwrap()
        {
            0 => break,
            rebuilt => windows += usize::try_from(rebuilt).unwrap(),
        }
    }
    let worker = EmbeddingWorker::new(store, client.clone());
    let mut embedded = 0;
    loop {
        match worker.run_once().await.unwrap() {
            0 => break,
            done => embedded += done,
        }
    }
    Seeded {
        db,
        client,
        messages,
        windows,
        embedded,
    }
}

/// A result as scoring may see it: without the text, and without the score, which a metric could be
/// tuned to agree with.
fn ranked(hits: Vec<SearchHit>) -> Vec<RankedResult> {
    let ranked = hits.into_iter().map(|hit| RankedResult {
        window_id: hit.window_id,
        channel_id: hit.channel.platform_channel_id,
        message_ids: hit.message_ids,
    });
    ranked.collect()
}

/// Scores each question for its own asker, and checks it for every viewer: the question that leaks
/// is rarely the one somebody thought to ask as the wrong person.
pub async fn sweep(client: Arc<dyn EmbeddingClient>, model: &str) -> Sweep {
    let set = Goldens::load();
    let seeded = seed(&set, client).await;
    let search = HybridSearch::new(seeded.db.pool(), seeded.client.clone());
    let viewers = set.resolve_viewers().await;
    let said = set.conversations.iter().flat_map(|held| &held.messages);
    let channels = said
        .map(|said| (said.id, set.channel_of(said.id).unwrap()))
        .collect();
    let (mut scores, mut breaches, mut legs) = (Vec::new(), Vec::new(), Vec::new());
    for question in &set.questions {
        for (viewer, member) in viewers.iter().zip(&set.viewers) {
            let query = SearchQuery {
                limit: SEARCH_LIMIT,
                ..SearchQuery::new(&question.text)
            };
            let found = ranked(search.search(viewer, &query).await.unwrap());
            let id = &question.id;
            breaches.extend(acl_breaches(
                id,
                &member.name,
                &member.reads,
                &channels,
                &found,
            ));
            if member.id == question.asked_by {
                scores.push(score_question(id, &question.judgement(), &found, DEFAULT_K));
                legs.push(leg_outcome(&seeded, question, viewer).await);
            }
        }
    }
    let notes = format!(
        "searches: {} questions x {} viewers, limit={SEARCH_LIMIT}, scored at k={DEFAULT_K}",
        set.questions.len(),
        viewers.len()
    );
    let report = GoldenReport {
        k: DEFAULT_K,
        provenance: Provenance {
            measured_on: Utc::now().date_naive().to_string(),
            embedding_model: model.into(),
            embedding_dimensions: DIMENSIONS,
            corpus_messages: seeded.messages,
            corpus_windows: seeded.windows,
            viewers: viewers.len(),
        },
        scores,
        breaches,
        notes: vec![notes],
    };
    let Seeded {
        messages,
        windows,
        embedded,
        ..
    } = seeded;
    Sweep {
        set,
        report,
        legs,
        messages,
        windows,
        embedded,
    }
}

/// Asks each half of the search alone. What a question claims about how it can be answered stops
/// being true when somebody rewords a message.
async fn leg_outcome(seeded: &Seeded, question: &Question, viewer: &Viewer) -> LegOutcome {
    let channels = viewer.visible_channels.iter();
    let ids: Vec<_> = channels
        .map(|channel| channel.platform_channel_id)
        .collect();
    let texts = std::slice::from_ref(&question.text);
    let vector = seeded.client.embed(texts).await.unwrap();
    let limit = i64::try_from(DEFAULT_K).unwrap();
    let lexical = seeded.db.lexical(&question.text, &ids, None, limit).await;
    let nearest = seeded.db.nearest(&vector[0], &ids, limit).await;
    let mut found = [false, false];
    for (found, windows) in found.iter_mut().zip([lexical, nearest]) {
        for window in windows {
            // No two conversations have the same text.
            let text = window.text.replace('\'', "''");
            let held: BTreeSet<i64> = seeded
                .db
                .values(format!(
                    "SELECT held.message_id FROM conversation_window_message held
                     JOIN conversation_window w ON w.id = held.window_id WHERE w.text = '{text}'"
                ))
                .await
                .into_iter()
                .collect();
            *found |= !held.is_disjoint(&question.expected);
        }
    }
    LegOutcome {
        question_id: question.id.clone(),
        declared: question.leg,
        lexical_found: found[0],
        vector_found: found[1],
    }
}
