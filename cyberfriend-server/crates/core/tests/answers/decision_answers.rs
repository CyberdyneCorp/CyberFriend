//! The decision answer path over fakes: what it asks for, and what it says.
//!
//! The store's half -- the ACL, the evidence predicate, the ranking -- is tested over Postgres.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::TimeDelta;
use chrono_tz::{America::Sao_Paulo, Tz};
use cyberfriend_core::{
    app::{
        asks::obligations::discord_message_url,
        clock::fixed_clock,
        decisions::{
            answering::DecisionAnswerService,
            model::{DecisionPolicy, DecisionRequest, ReportedDecision},
            ports::DecisionSearch,
        },
        reasoning::contract::Unrecorded,
    },
    domain::{audience::DeliveryMode, identity::Viewer},
    ports::{
        answers::{Answer, AnswerService, Question},
        sources::EmbeddingClient,
    },
    testing::Shared,
};

use crate::support::{
    corpus::{channel, channels, question_in},
    front::Recording,
    person, utc,
};

const TZ: Tz = Sao_Paulo;
/// Tuesday.
const NOW: &str = "2026-09-01T12:00:00Z";
const BOTH: [i64; 2] = [100, 300];
const FALLBACK: &str = "from retrieval";

type Searched = (Viewer, DecisionRequest, Option<Vec<f32>>);

struct Decisions {
    found: Vec<ReportedDecision>,
    calls: Shared<Vec<Searched>>,
}

#[async_trait]
impl DecisionSearch for Decisions {
    async fn search(
        &self,
        viewer: &Viewer,
        request: &DecisionRequest,
        query_embedding: Option<&[f32]>,
    ) -> anyhow::Result<Vec<ReportedDecision>> {
        let vector = query_embedding.map(<[f32]>::to_vec);
        let call = (viewer.clone(), request.clone(), vector);
        self.calls.lock().push(call);
        Ok(self.found.clone())
    }
}

/// Keeps each text it embeds.
#[derive(Default)]
struct Embeddings {
    texts: Shared<Vec<String>>,
    fail: bool,
}

#[async_trait]
impl EmbeddingClient for Embeddings {
    fn dimensions(&self) -> usize {
        3
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.texts.lock().extend_from_slice(texts);
        anyhow::ensure!(!self.fail, "embedding endpoint unavailable");
        Ok(vec![vec![1.0, 0.0, 0.0]; texts.len()])
    }
}

fn reported(id: i64, summary: &str, at: &str) -> ReportedDecision {
    ReportedDecision {
        source_message_id: id,
        channel: channel(100),
        summary: summary.into(),
        topic: "deploy".into(),
        decided_at: utc(at),
        author_display: "Leo".into(),
        source_excerpt: format!("original words {id}"),
    }
}

fn later() -> ReportedDecision {
    reported(2, "O deploy volta para quinta", "2026-08-28T01:30:00Z")
}

fn earlier() -> ReportedDecision {
    reported(1, "O deploy passa a ser na sexta", "2026-08-20T15:00:00Z")
}

fn question(text: &str, readable: &[i64]) -> Question {
    let mode = DeliveryMode::DirectMessage;
    question_in(mode, &person(7), text, &BOTH, readable)
}

struct Path {
    answers: DecisionAnswerService,
    decisions: Arc<Decisions>,
    embeddings: Arc<Embeddings>,
    fallback: Arc<Recording>,
}

impl Path {
    fn new(found: &[ReportedDecision], embeddings: Embeddings) -> Self {
        let decisions = Arc::new(Decisions {
            found: found.to_vec(),
            calls: Shared::default(),
        });
        let embeddings = Arc::new(embeddings);
        let fallback = Recording::saying(FALLBACK);
        let retrieval = Arc::new(Unrecorded(fallback.clone()));
        let policy = DecisionPolicy {
            min_confidence: 0.7,
            min_similarity: 0.4,
            limit: 5,
            ..DecisionPolicy::default()
        };
        let answers =
            DecisionAnswerService::new(decisions.clone(), embeddings.clone(), retrieval, TZ)
                .with_clock(fixed_clock(utc(NOW)))
                .with_policy(policy)
                .with_message_url(discord_message_url(555));
        Self {
            answers,
            decisions,
            embeddings,
            fallback,
        }
    }

    fn finding(found: &[ReportedDecision]) -> Self {
        Self::new(found, Embeddings::default())
    }

    async fn ask(&self, asked: &Question) -> Answer {
        self.answers.answer(asked).await.unwrap()
    }

    async fn answer(&self, text: &str) -> Answer {
        self.ask(&question(text, &BOTH)).await
    }

    fn searched(&self) -> Searched {
        let mut calls = self.decisions.calls.get();
        assert_eq!(calls.len(), 1);
        calls.remove(0)
    }

    /// Retrieval answered `text`, and it was not searched for in the log.
    fn untouched(&self, answer: &Answer, text: &str) {
        assert_eq!(answer.text, FALLBACK);
        assert_eq!(self.fallback.asked(), [text]);
        assert!(self.decisions.calls.get().is_empty());
    }
}

fn lines(answer: &Answer) -> Vec<&str> {
    answer.text.lines().collect()
}

#[tokio::test]
async fn a_portuguese_question_is_answered_dated_and_cited_in_portuguese() {
    let path = Path::finding(&[later(), earlier()]);
    let answer = path.answer("o que decidimos sobre o deploy?").await;
    let expected = [
        "Decisões sobre o deploy:",
        // Local dates: 01:30 UTC on the 28th is still the 27th in Sao Paulo.
        "1. 27/08/2026 — Leo: O deploy volta para quinta [1]",
        "2. 20/08/2026 — Leo: O deploy passa a ser na sexta [2]",
    ];
    assert_eq!(lines(&answer), expected);
    let urls: Vec<_> = answer.citations.iter().map(|c| c.url.as_str()).collect();
    let expected = [
        "https://discord.com/channels/555/100/2",
        "https://discord.com/channels/555/100/1",
    ];
    assert_eq!(urls, expected);
    // The citation quotes the original message, not the summary.
    assert_eq!(answer.citations[0].excerpt, "original words 2");
    assert_eq!(answer.consulted_channels, Some(channels(&[100])));
    // One embedding, of the topic.
    assert_eq!(path.embeddings.texts.get(), ["o deploy"]);
    assert!(path.fallback.seen().is_empty());
}

#[tokio::test]
async fn an_english_question_is_answered_in_english() {
    let path = Path::finding(&[later()]);
    let asked = "what did we decide about the deploy last week?";
    let expected = [
        "Decisions about the deploy from 24 Aug to 30 Aug:",
        "1. 27 Aug 2026 — Leo: O deploy volta para quinta [1]",
    ];
    assert_eq!(lines(&path.answer(asked).await), expected);
}

#[tokio::test]
async fn the_request_carries_the_span_and_the_policy_thresholds() {
    let path = Path::finding(&[later()]);
    path.answer("o que decidimos sobre o deploy semana passada?")
        .await;
    let (_, request, vector) = path.searched();
    let expected = DecisionRequest {
        topic: "o deploy".into(),
        since: Some(utc("2026-08-24T03:00:00Z")),
        until: Some(utc("2026-08-31T03:00:00Z")),
        min_confidence: 0.7,
        min_similarity: 0.4,
        limit: 5,
    };
    assert_eq!(request, expected);
    assert_eq!(vector, Some(vec![1.0, 0.0, 0.0]));
}

#[tokio::test]
async fn a_bare_question_lists_the_last_thirty_days_and_says_so() {
    let path = Path::finding(&[later()]);
    let answer = path.answer("o que foi decidido?").await;
    let (_, request, vector) = path.searched();
    assert_eq!(request.since, Some(utc(NOW) - TimeDelta::days(30)));
    assert_eq!(request.until, None);
    // Nothing to embed.
    assert!(vector.is_none() && path.embeddings.texts.get().is_empty());
    assert_eq!(lines(&answer)[0], "Decisões dos últimos 30 dias:");
}

#[tokio::test]
async fn a_period_without_a_topic_is_named_in_the_heading() {
    let path = Path::finding(&[later()]);
    let answer = path.answer("what did we decide last week?").await;
    assert_eq!(lines(&answer)[0], "Decisions from 24 Aug to 30 Aug:");
}

#[tokio::test]
async fn the_viewer_is_the_asker_intersected_with_the_audience() {
    let path = Path::finding(&[later()]);
    let asked = question("o que decidimos sobre o deploy?", &[100]);
    path.ask(&asked).await;
    let (viewer, _, _) = path.searched();
    assert_eq!(viewer.visible_channels, channels(&[100]));
}

#[tokio::test]
async fn nothing_found_falls_through_to_retrieval_never_to_nothing_decided() {
    let path = Path::finding(&[]);
    let asked = "o que decidimos sobre o deploy?";
    assert_eq!(path.answer(asked).await.text, FALLBACK);
    assert_eq!(path.fallback.asked(), [asked]);
}

#[tokio::test]
async fn a_failed_embedding_falls_through_without_searching() {
    let embeddings = Embeddings {
        fail: true,
        ..Embeddings::default()
    };
    let path = Path::new(&[later()], embeddings);
    let asked = "what did we decide about the deploy?";
    path.untouched(&path.answer(asked).await, asked);
}

#[tokio::test]
async fn no_readable_channel_searches_nothing() {
    let path = Path::finding(&[later()]);
    let asked = "what did we decide about the deploy?";
    path.untouched(&path.ask(&question(asked, &[])).await, asked);
    assert!(path.embeddings.texts.get().is_empty());
}

#[tokio::test]
async fn every_other_question_is_passed_through_untouched() {
    let path = Path::finding(&[later()]);
    let asked = "what did you decide about the deploy?";
    path.untouched(&path.answer(asked).await, asked);
    assert!(path.embeddings.texts.get().is_empty());
}
