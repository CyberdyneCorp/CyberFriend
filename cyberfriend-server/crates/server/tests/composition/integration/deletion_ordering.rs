//! Reconciliation over the real store and the real source: what it leaves alone.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use chrono::TimeDelta;
use cyberfriend_adapters::discord::{
    model::{ChatMessage, Place},
    source::{DiscordChatSource, HistoryReader, Reconciler, StoredRevisions, to_message},
};
use cyberfriend_core::{
    app::clock::fixed_clock, domain::identity::ChannelRef, ports::sources::SourceUnavailable,
    testing::ask_extractor::StubExtractor,
};

use super::support::{ALICE, TestDatabase, moment, process};
use crate::{
    ingesting::posted,
    support::{GENERAL, channel},
};

const THREAD: i64 = 7719;

/// A channel and its thread, each with a history of its own.
struct Places(BTreeMap<i64, ChatMessage>);

#[async_trait]
impl HistoryReader for Places {
    async fn fetch(
        &self,
        place: &ChannelRef,
        before: Option<i64>,
        _: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        let held = self.0.get(&place.platform_channel_id);
        let held = held.ok_or_else(|| SourceUnavailable(place.to_string()))?;
        let older = before.is_none_or(|before| held.id < before);
        Ok(older.then(|| held.clone()).into_iter().collect())
    }

    async fn message(&self, _: &ChannelRef, _: i64) -> anyhow::Result<Option<ChatMessage>> {
        Ok(None)
    }
}

/// They are stored under the parent channel, whose history omits them. The loss was in how store and
/// source fit together: threaded messages were compared with a history that never lists them.
#[tokio::test]
async fn messages_in_a_public_thread_survive_reconciliation() {
    let db = TestDatabase::new().await;
    let start = moment("2026-09-13T12:00:00Z");
    let at = start + TimeDelta::hours(1);
    let ingest = process(&db, &Arc::new(StubExtractor::default()), at);
    let general = Place::channel(GENERAL);
    let thread = Place {
        id: THREAD,
        thread_of: Some(GENERAL),
        ..general
    };
    let in_channel = posted(1, ALICE, "the standup moved to nine", general, start);
    let in_thread = posted(2, ALICE, "and the room is booked", thread, start);
    for message in [&in_channel, &in_thread] {
        let message = to_message(message).unwrap();
        assert!(ingest.service.capture(&message).await.unwrap());
    }

    let places = Places([(GENERAL, in_channel), (THREAD, in_thread)].into());
    let source = Arc::new(DiscordChatSource::new(Arc::new(places)));
    let ledger = Arc::new(StoredRevisions(ingest.store.clone()));
    let reconciler = Reconciler::new(source, ledger, ingest.service.clone());
    let reconciler = reconciler.with_clock(fixed_clock(at));
    let since = start - TimeDelta::hours(1);
    let report = reconciler
        .reconcile(&channel(GENERAL), since)
        .await
        .unwrap();

    assert_eq!((report.scanned, report.updated, report.deleted), (2, 0, 0));
    let live = "SELECT count(*) FROM message WHERE deleted_at IS NULL";
    assert_eq!(db.value::<i64>(live).await, 2);
}
