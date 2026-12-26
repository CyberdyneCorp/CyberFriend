//! A search returns the messages behind each window, which is what a citation links to.
//!
//! The statement that resolves them was once executed nowhere, and every citation pointed at a
//! channel.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{Message, Window},
        search::{SearchHit, SearchQuery},
    },
    ports::store::{SearchBackend, Store},
};
use cyberfriend_postgres::postgres::{HybridSearch, PostgresStore};

use super::support::{Embeddings, TestDatabase, moment, unit, viewer};

const GENERAL: i64 = 100;

fn asker() -> PersonRef {
    PersonRef::new("discord", 1)
}

fn channel() -> ChannelRef {
    ChannelRef::new("discord", GENERAL)
}

fn noon() -> DateTime<Utc> {
    moment("2026-03-01T12:00:00Z")
}

struct Corpus {
    db: TestDatabase,
    search: HybridSearch,
}

impl Corpus {
    /// One window over each of these runs of messages, an hour apart.
    async fn windows(runs: &[&[i64]]) -> Self {
        let db = TestDatabase::new().await;
        db.channel(GENERAL).await;
        let store = PostgresStore::new(db.pool(), None);
        let mut windows = Vec::new();
        for (hour, ids) in (0..).zip(runs) {
            let at = noon() + TimeDelta::hours(hour);
            let messages = ids
                .iter()
                .map(|&id| Message::new(id, channel(), asker(), "we rolled it back", at));
            let messages: Vec<_> = messages.collect();
            store.upsert_messages(&messages).await.unwrap();
            windows.push(Window {
                channel: channel(),
                message_ids: ids.to_vec(),
                text: "we rolled the deploy back at noon".into(),
                starts_at: at,
                ends_at: at,
                thread_id: None,
                window_id: None,
            });
        }
        if !windows.is_empty() {
            let written = store.replace_windows(&channel(), &windows).await.unwrap();
            assert_eq!(written, runs.len() as u64);
        }
        let embeddings = Arc::new(Embeddings(|_: &str| Ok(unit(0))));
        let search = HybridSearch::new(db.pool(), embeddings);
        Self { db, search }
    }

    async fn searched(&self) -> anyhow::Result<Vec<SearchHit>> {
        let viewer = viewer(&asker(), &[GENERAL]);
        let query = SearchQuery::new("the deploy");
        self.search.search(&viewer, &query).await
    }

    /// The messages of each window found, in the order the windows were said.
    async fn message_ids(&self) -> Vec<Vec<i64>> {
        let mut hits = self.searched().await.unwrap();
        hits.sort_by_key(|hit| hit.starts_at);
        hits.into_iter().map(|hit| hit.message_ids).collect()
    }
}

#[tokio::test]
async fn the_backend_resolves_the_messages_behind_every_hit() {
    let corpus = Corpus::windows(&[&[11, 12], &[21]]).await;
    assert_eq!(corpus.message_ids().await, [vec![11, 12], vec![21]]);
}

/// The order they have in the window, not that of their ids.
#[tokio::test]
async fn message_order_within_a_window_is_preserved() {
    let corpus = Corpus::windows(&[&[300, 100, 200]]).await;
    assert_eq!(corpus.message_ids().await, [[300, 100, 200]]);
}

/// A hit with no resolvable messages is worth less, not nothing.
#[tokio::test]
async fn a_window_whose_membership_is_missing_is_still_returned() {
    let corpus = Corpus::windows(&[&[11]]).await;
    corpus
        .db
        .run("DELETE FROM conversation_window_message")
        .await;
    assert_eq!(corpus.message_ids().await, [[0; 0]]);
}

/// Without the table, a search that asks for memberships fails and one that finds nothing does not.
#[tokio::test]
async fn no_membership_query_is_issued_when_nothing_was_found() {
    let without_table = "DROP TABLE conversation_window_message CASCADE";
    let found = Corpus::windows(&[&[11]]).await;
    found.db.run(without_table).await;
    assert!(found.searched().await.is_err());

    let empty = Corpus::windows(&[]).await;
    empty.db.run(without_table).await;
    assert!(empty.searched().await.unwrap().is_empty());
}
