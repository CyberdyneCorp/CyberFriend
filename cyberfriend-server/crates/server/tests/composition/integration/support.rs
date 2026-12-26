//! The ingest process as it is composed, over a database, with a scripted model. Holds no tests.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{clock::fixed_clock, configuration::Environment},
    domain::{
        identity::{PersonRef, Viewer},
        messages::Message,
    },
    testing::ask_extractor::StubExtractor,
};
use cyberfriend_server::{
    entrypoints::ingest::{Ingest, IngestEdges},
    health::HealthState,
};

pub use super::database::{Embeddings, TestDatabase, moment, unit};
use crate::{
    ingesting::ingest_edges,
    support::{channel, person, settings},
};

pub const ALICE: i64 = 1;
pub const BOB: i64 = 2;
pub const CARA: i64 = 3;

pub fn viewer(who: i64, channel_ids: &[i64]) -> Viewer {
    super::database::viewer(&person(who), channel_ids)
}

pub fn assembled(edges: IngestEdges, changes: &[(&str, &str)]) -> Ingest {
    // One message is a batch, so nothing waits for a second one.
    let changes = [&[("ASK_EXTRACTION_WINDOW_MESSAGES", "1")], changes].concat();
    let environ = Environment::default();
    Ingest::build(settings(&changes), edges, &environ, HealthState::default()).unwrap()
}

/// Ingest, whose clock stands at `at` and whose model finds what `extractor` says.
pub fn process(db: &TestDatabase, extractor: &Arc<StubExtractor>, at: DateTime<Utc>) -> Ingest {
    let edges = IngestEdges {
        clock: fixed_clock(at),
        ..ingest_edges(db.pool(), extractor.clone())
    };
    assembled(edges, &[])
}

/// What the live loop does with each: stored, then offered to extraction.
pub async fn capture(process: &Ingest, messages: impl IntoIterator<Item = Message>) {
    let worker = &process.asks.as_ref().unwrap().worker;
    for message in messages {
        assert!(process.service.capture(&message).await.unwrap());
        worker.submit(message);
    }
    worker.flush_all().await;
}

pub fn message(id: i64, author: i64, content: &str, place: i64, at: DateTime<Utc>) -> Message {
    let mentions: Vec<PersonRef> = content
        .contains("@bob")
        .then(|| person(BOB))
        .into_iter()
        .collect();
    Message {
        mentions: mentions.into_iter().collect(),
        author_display: if author == ALICE { "alice" } else { "bob" }.into(),
        ..Message::new(id, channel(place), person(author), content, at)
    }
}

/// Embeddings that are a function of the text.
pub type TextVectors = Arc<Embeddings<fn(&str) -> anyhow::Result<Vec<f32>>>>;
