//! Who may see a decision, and when.
//!
//! A decision in a channel the viewer cannot read is never returned, nor is one whose source or any
//! evidence message is deleted or outside the viewer's channels. Tombstones are applied without the
//! withdrawal a deletion also triggers, so what is tested is the read predicate on its own: the
//! guard for a deletion that lands between the extraction and the question.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::decisions::{
        model::{Decision, DecisionRequest, ReportedDecision, decision_key},
        ports::{DecisionSearch, DecisionStore},
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::{sources::EmbeddingClient, store::Store},
};
use cyberfriend_postgres::{decisions_postgres::PostgresDecisionStore, postgres::PostgresStore};

use super::support::{Embeddings, TestDatabase, moment, unavailable, unit, viewer};

const GENERAL: i64 = 820;
const LEADERSHIP: i64 = 821;

const FRIDAY: &str = "O deploy passa a ser na sexta";

fn now() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn days_ago(days: i64) -> DateTime<Utc> {
    now() - TimeDelta::days(days)
}

fn hours_ago(hours: i64) -> DateTime<Utc> {
    now() - TimeDelta::hours(hours)
}

/// A unit vector on the axis of the first subject the text names, so a similarity is exactly 1 or
/// 0.
fn axis(text: &str) -> Vec<f32> {
    let text = text.to_lowercase();
    let subjects = ["deploy", "café", "postgres"];
    let named = subjects.iter().position(|subject| text.contains(subject));
    unit(named.unwrap_or(subjects.len()))
}

fn request(topic: &str) -> DecisionRequest {
    DecisionRequest {
        topic: topic.into(),
        since: None,
        until: None,
        min_confidence: 0.7,
        min_similarity: 0.4,
        limit: 5,
    }
}

fn message(id: i64, channel: i64, content: &str, at: DateTime<Utc>) -> Message {
    let author = PersonRef::new("discord", 8201);
    Message {
        author_display: "Leo".into(),
        ..Message::new(id, ChannelRef::new("discord", channel), author, content, at)
    }
}

/// A decision about the deploy, resting on its source alone.
fn decision(source: &Message, summary: &str) -> Decision {
    about("deploy", source, summary)
}

fn about(topic: &str, source: &Message, summary: &str) -> Decision {
    Decision {
        key: decision_key(source.platform_message_id, topic),
        source_message_id: source.platform_message_id,
        channel: source.channel.clone(),
        author: source.author.clone(),
        summary: summary.into(),
        topic: topic.into(),
        confidence: 0.9,
        decided_at: source.created_at,
        evidence_message_ids: vec![source.platform_message_id],
        thread_id: None,
    }
}

/// The same, resting on another message too.
fn resting_on(evidence: i64, mut decision: Decision) -> Decision {
    decision.evidence_message_ids.push(evidence);
    decision
}

struct Decisions {
    db: TestDatabase,
    store: PostgresDecisionStore,
}

impl Decisions {
    async fn new(messages: &[&Message], decisions: &[Decision]) -> Self {
        Self::embedded(
            Arc::new(Embeddings(|text: &str| Ok(axis(text)))),
            messages,
            decisions,
        )
        .await
    }

    async fn embedded(
        embeddings: Arc<dyn EmbeddingClient>,
        messages: &[&Message],
        decisions: &[Decision],
    ) -> Self {
        let db = TestDatabase::new().await;
        for channel in [GENERAL, LEADERSHIP] {
            db.channel(channel).await;
        }
        let messages: Vec<_> = messages.iter().map(|&message| message.clone()).collect();
        let corpus = PostgresStore::new(db.pool(), None);
        corpus.upsert_messages(&messages).await.unwrap();
        let store = PostgresDecisionStore::new(db.pool(), embeddings);
        for decision in decisions {
            store
                .record_decisions(decision.source_message_id, std::slice::from_ref(decision))
                .await
                .unwrap();
        }
        assert_eq!(db.count("decision").await, decisions.len() as i64);
        Self { db, store }
    }

    async fn found(&self, channels: &[i64], asked: &DecisionRequest) -> Vec<ReportedDecision> {
        let who = viewer(&PersonRef::new("discord", 8202), channels);
        let vector = (!asked.topic.is_empty()).then(|| axis(&asked.topic));
        self.store
            .search(&who, asked, vector.as_deref())
            .await
            .unwrap()
    }

    async fn search(&self, channels: &[i64], asked: &DecisionRequest) -> Vec<String> {
        let found = self.found(channels, asked).await;
        found.into_iter().map(|decision| decision.summary).collect()
    }

    /// What is found about the deploy.
    async fn deploy(&self, channels: &[i64]) -> Vec<String> {
        self.search(channels, &request("deploy")).await
    }

    async fn tombstone(&self, message_id: i64) {
        let corpus = PostgresStore::new(self.db.pool(), None);
        corpus.tombstone_message(message_id, now()).await.unwrap();
    }
}

#[tokio::test]
async fn a_decision_is_visible_only_from_its_own_channel() {
    let public = message(1, GENERAL, "fechou, deploy na sexta", days_ago(2));
    let private = message(2, LEADERSHIP, "fechado: deploy congelado", days_ago(1));
    let frozen = "O deploy fica congelado";
    let decisions = Decisions::new(
        &[&public, &private],
        &[decision(&public, FRIDAY), decision(&private, frozen)],
    )
    .await;
    assert_eq!(decisions.deploy(&[GENERAL]).await, [FRIDAY]);
    let both = decisions.deploy(&[GENERAL, LEADERSHIP]).await;
    assert_eq!(both, [frozen, FRIDAY]);
    assert!(decisions.deploy(&[]).await.is_empty());
}

/// The summary may restate the private message; so it is not shown.
#[tokio::test]
async fn evidence_in_an_unreadable_channel_withholds_the_decision() {
    let proposal = message(1, LEADERSHIP, "que tal deploy na sexta?", hours_ago(2));
    let conclusion = message(2, GENERAL, "fechou, deploy na sexta", hours_ago(1));
    let decisions = Decisions::new(
        &[&proposal, &conclusion],
        &[resting_on(1, decision(&conclusion, FRIDAY))],
    )
    .await;
    assert!(decisions.deploy(&[GENERAL]).await.is_empty());
    let both = decisions.deploy(&[GENERAL, LEADERSHIP]).await;
    assert_eq!(both, [FRIDAY]);
}

#[tokio::test]
async fn a_deleted_source_or_evidence_message_withholds_the_decision() {
    let proposal = message(1, GENERAL, "que tal deploy na sexta?", hours_ago(3));
    let conclusion = message(2, GENERAL, "fechou, deploy na sexta", hours_ago(2));
    let other = message(
        3,
        GENERAL,
        "combinado, deploy com feature flag",
        hours_ago(1),
    );
    let flag = "O deploy sai com feature flag";
    let decisions = Decisions::new(
        &[&proposal, &conclusion, &other],
        &[
            resting_on(1, decision(&conclusion, FRIDAY)),
            decision(&other, flag),
        ],
    )
    .await;
    assert_eq!(decisions.deploy(&[GENERAL]).await.len(), 2);

    // The proposal, evidence of the first decision.
    decisions.tombstone(1).await;
    assert_eq!(decisions.deploy(&[GENERAL]).await, [flag]);
    // The second decision's own source.
    decisions.tombstone(3).await;
    assert!(decisions.deploy(&[GENERAL]).await.is_empty());
}

/// A purged evidence row reads as missing, not as fine.
#[tokio::test]
async fn evidence_the_corpus_never_stored_withholds_the_decision() {
    let conclusion = message(2, GENERAL, "fechou, deploy na sexta", now());
    let missing = resting_on(999, decision(&conclusion, FRIDAY));
    let decisions = Decisions::new(&[&conclusion], &[missing]).await;
    assert!(decisions.deploy(&[GENERAL]).await.is_empty());
}

#[tokio::test]
async fn confidence_period_and_similarity_bound_what_is_listed() {
    let weak = message(1, GENERAL, "bora de deploy na sexta", days_ago(10));
    let old = message(2, GENERAL, "fechou, deploy na quinta", days_ago(40));
    let recent = message(3, GENERAL, "fechou, deploy na sexta", days_ago(1));
    let coffee = message(4, GENERAL, "combinado, café novo", days_ago(2));
    let (thursday, machine) = ("O deploy passa a ser na quinta", "Trocar a máquina de café");
    let unsure = Decision {
        confidence: 0.5,
        ..decision(&weak, "Talvez deploy na sexta")
    };
    let decisions = Decisions::new(
        &[&weak, &old, &recent, &coffee],
        &[
            unsure,
            decision(&old, thursday),
            decision(&recent, FRIDAY),
            about("café", &coffee, machine),
        ],
    )
    .await;

    assert_eq!(decisions.deploy(&[GENERAL]).await, [FRIDAY, thursday]);
    let this_month = DecisionRequest {
        since: Some(days_ago(30)),
        until: Some(now()),
        ..request("deploy")
    };
    let found = decisions.search(&[GENERAL], &this_month).await;
    assert_eq!(found, [FRIDAY]);
    // Nothing clears the floor: the caller falls through to retrieval.
    let found = decisions.search(&[GENERAL], &request("postgres")).await;
    assert!(found.is_empty());
    // No topic lists the period's decisions, whatever they are about.
    let these_days = DecisionRequest {
        since: Some(days_ago(5)),
        ..request("")
    };
    let found = decisions.search(&[GENERAL], &these_days).await;
    assert_eq!(found, [FRIDAY, machine]);
}

#[tokio::test]
async fn an_unembedded_decision_is_found_by_its_words_only() {
    let conclusion = message(1, GENERAL, "fechou, postgres no lugar do mysql", now());
    let summary = "Trocar o MySQL por Postgres";
    let decisions = Decisions::embedded(
        Arc::new(Embeddings(unavailable)),
        &[&conclusion],
        &[about("banco", &conclusion, summary)],
    )
    .await;
    let found = decisions.search(&[GENERAL], &request("o postgres")).await;
    assert_eq!(found, [summary]);
    assert!(decisions.deploy(&[GENERAL]).await.is_empty());
}

#[tokio::test]
async fn the_best_matches_are_listed_newest_first() {
    let older = message(1, GENERAL, "fechou, deploy na sexta", days_ago(3));
    let newer = message(2, GENERAL, "fechou, deploy na quinta", days_ago(1));
    let coffee = message(3, GENERAL, "combinado, café novo", now());
    let thursday = "O deploy volta para quinta";
    let decisions = Decisions::new(
        &[&older, &newer, &coffee],
        &[
            decision(&older, FRIDAY),
            decision(&newer, thursday),
            about("café", &coffee, "Trocar a máquina de café"),
        ],
    )
    .await;
    let one = DecisionRequest {
        limit: 1,
        ..request("deploy")
    };
    assert_eq!(decisions.search(&[GENERAL], &one).await, [thursday]);
    assert_eq!(decisions.deploy(&[GENERAL]).await, [thursday, FRIDAY]);

    let found = decisions.found(&[GENERAL], &request("deploy")).await;
    let expected = ReportedDecision {
        source_message_id: 2,
        channel: ChannelRef::new("discord", GENERAL),
        summary: thursday.into(),
        topic: "deploy".into(),
        decided_at: newer.created_at,
        author_display: "Leo".into(),
        source_excerpt: newer.content,
    };
    assert_eq!(found[0], expected);
}
