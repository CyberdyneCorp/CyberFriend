//! The composed answer stack over rows: what answers before retrieval does, and on whose clock.
//!
//! The clock of the edges stands months away from the wall clock, so "today" on the wrong one finds
//! nothing.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::TimeDelta;
use cyberfriend_adapters::http::HttpClient;
use cyberfriend_core::{
    app::{
        ask::AskService, clock::fixed_clock, decisions::model::ExtractedDecision, ingest::Deletion,
        schedules::TaskMessenger,
    },
    domain::identity::PersonRef,
    ports::{
        alerts::{
            AlertKind, AlertLanguage, AlertState, AlertStore, NewAlert, PriceDirection, PriceTarget,
        },
        facts::{FactKind, FactStore, PersonalFact},
        notifications::DeliveryResult,
    },
    testing::{Shared, ask_extractor::StubExtractor, builders::extracted},
};
use cyberfriend_postgres::{
    alerts_postgres::PostgresAlertStore, facts_postgres::PostgresFactStore,
};
use cyberfriend_server::composition::{
    AskParts, Edges, build_alert_runner, build_answer_stack, build_ask_service,
};
use serde_json::json;

use super::support::{
    ALICE, Embeddings, TestDatabase, TextVectors, assembled, capture, message, process, unit,
};
use crate::{
    ingesting::ingest_edges,
    support::{
        Chat, GENERAL, LEAD, STAFF, Web, ask, edges_on, now, person, readers, reply, settings,
    },
};

fn same_vector() -> TextVectors {
    Arc::new(Embeddings(|_| Ok(unit(0))))
}

/// The bot over `db`, and the model it holds.
async fn bot(db: &TestDatabase) -> (AskService, Arc<Chat>) {
    let chat = Arc::new(Chat::default());
    let edges = Edges {
        chat: chat.clone(),
        embeddings: same_vector(),
        ..edges_on(db.pool())
    };
    let stack = build_answer_stack(&settings(&[]), true, &edges)
        .await
        .unwrap();
    let clock = edges.clock.clone();
    (
        build_ask_service(readers(), stack.answers, AskParts::default(), clock),
        chat,
    )
}

/// Bob is the second member of the guild only in this file's messages, so the staff member asks.
#[tokio::test]
async fn the_answer_stack_puts_obligations_in_front_of_retrieval() {
    let db = TestDatabase::new().await;
    let extractor = Arc::new(StubExtractor::asks([extracted()]));
    let ingest = process(&db, &extractor, now());
    let mut asked = message(
        10,
        ALICE,
        "can you review this?",
        GENERAL,
        now() - TimeDelta::hours(2),
    );
    asked.mentions = [person(STAFF)].into();
    capture(&ingest, [asked]).await;

    let (asks, chat) = bot(&db).await;
    let answer = ask(&asks, STAFF, "what did people ask me today", Some(GENERAL)).await;

    let cited: Vec<_> = answer.citations.iter().map(|c| c.message_id).collect();
    assert_eq!(cited, [10], "{}", answer.text);
    assert!(chat.prompts().is_empty(), "a model was asked");
}

fn decided() -> StubExtractor {
    StubExtractor::decisions([ExtractedDecision {
        summary: "ship the release on friday".into(),
        topic: "release".into(),
        confidence: 0.9,
    }])
}

#[tokio::test]
async fn the_answer_stack_puts_decisions_behind_obligations() {
    let db = TestDatabase::new().await;
    let mut edges = ingest_edges(db.pool(), Arc::new(decided()));
    edges.embeddings = same_vector();
    let ingest = assembled(edges, &[]);
    let said = "we decided to ship the release on friday";
    let said = message(11, ALICE, said, GENERAL, now() - TimeDelta::hours(2));
    capture(&ingest, [said]).await;
    assert_eq!(db.count("decision").await, 1);

    let (asks, chat) = bot(&db).await;
    let question = "what did we decide about the release today?";
    let answer = ask(&asks, LEAD, question, Some(GENERAL)).await;

    assert!(
        answer.text.contains("ship the release on friday"),
        "{}",
        answer.text
    );
    assert!(chat.prompts().is_empty(), "a model was asked");
}

/// A deletion is a tombstone, which no cascade sees. Decisions recorded while extraction was on go
/// with their message after it is off, too.
#[tokio::test]
async fn ingest_gives_the_service_the_decision_log() {
    let db = TestDatabase::new().await;
    let mut edges = ingest_edges(db.pool(), Arc::new(decided()));
    edges.embeddings = same_vector();
    let said = message(11, ALICE, "we decided to ship on friday", GENERAL, now());
    capture(&assembled(edges.clone(), &[]), [said]).await;
    let restated = "decision WHERE summary LIKE '%friday%'";
    assert_eq!(db.count(restated).await, 1);

    let off = assembled(edges, &[("ASK_EXTRACTION_ENABLED", "false")]);
    assert!(off.asks.is_none());
    off.service
        .handle_delete(11, &Deletion::default())
        .await
        .unwrap();

    assert_eq!(db.count(restated).await, 0);
}

#[derive(Default)]
struct Messenger(Shared<Vec<String>>);

#[async_trait]
impl TaskMessenger for Messenger {
    async fn deliver(&self, _: &PersonRef, _: i64, text: &str) -> anyhow::Result<DeliveryResult> {
        self.0.lock().push(text.to_owned());
        Ok(DeliveryResult::Sent)
    }
}

/// The dollar figure, and beside it the currency its owner prefers, at the market tools' own rates.
#[tokio::test]
async fn the_alert_sweep_is_built_with_the_owners_currency() {
    let db = TestDatabase::new().await;
    let owner = person(ALICE);
    db.person(&owner, "Alice").await;
    let brl = PersonalFact::new(FactKind::PreferredCurrency, "BRL").unwrap();
    PostgresFactStore::new(db.pool())
        .set_fact(&owner, &brl)
        .await
        .unwrap();
    let alert = NewAlert {
        price: Some(PriceTarget {
            asset: "BTC".into(),
            direction: PriceDirection::Above,
            level: "70000".parse().unwrap(),
        }),
        state: AlertState::Below,
        ..NewAlert::new(owner, AlertKind::Price, AlertLanguage::English)
    };
    let store = PostgresAlertStore::new(db.pool());
    store
        .create(&alert, now() - TimeDelta::hours(1))
        .await
        .unwrap()
        .unwrap();

    let quoted_at = now().timestamp();
    let web = Web::new(move |request| match request.host() {
        "api.coingecko.com" => reply(
            200,
            &json!({
                "bitcoin": {"usd": 75_000, "last_updated_at": quoted_at},
                "ethereum": {"usd": 2_000, "last_updated_at": quoted_at},
            }),
        ),
        "api.frankfurter.dev" => reply(
            200,
            &json!({
                "base": "USD", "date": "2026-09-16", "rates": {"BRL": 5.0}
            }),
        ),
        _ => reply(500, &json!({})),
    });
    let messenger = Arc::new(Messenger::default());
    let changes = [
        ("ALERTS_ENABLED", "true"),
        ("INFURA_KEY", "k"),
        ("COINGECKO_API_KEY", "c"),
    ];
    let http: Arc<dyn HttpClient> = web.clone();
    let clock = fixed_clock(now());
    let runner = build_alert_runner(&settings(&changes), &db, messenger.clone(), &http, &clock);
    assert_eq!(runner.unwrap().unwrap().run_due(now()).await.unwrap(), 1);
    let sent = messenger.0.get();
    assert!(
        sent[0].contains("75,000") && sent[0].contains("R$"),
        "{sent:?}"
    );
}
