//! The ingest process over fakes, and a corpus to run its loops on. Holds no tests.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::ensure;
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_adapters::discord::{
    client::{Connection, full_intents},
    model::{Author, ChatMessage, Place, User},
    source::{DiscordChatSource, HistoryReader},
};
use cyberfriend_core::{
    app::{
        clock::fixed_clock, configuration::Environment, ingest::IngestService,
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{DirtyChannel, Message, Window},
    },
    ports::store::{ExtractionContext, PendingExtraction, Revisions, Store},
    testing::{Shared, ask_extractor::StubExtractor, scope::FakeScope, store::FakeStore},
};
use cyberfriend_server::{
    entrypoints::ingest::{Ingest, IngestEdges},
    health::HealthState,
};
use sqlx::PgPool;

use crate::support::{
    Embeddings, GENERAL, GUILD, LEADERSHIP, SECRET, channel, no_database, now, person, sealed,
    settings,
};

pub fn ingest_edges(pool: PgPool, extractor: Arc<StubExtractor>) -> IngestEdges {
    IngestEdges {
        pool,
        http: sealed(),
        embeddings: Embeddings::of(1536),
        extractor,
        // Nothing listens on port 1. Discord itself is never asked.
        discord: Connection {
            rest_url: "http://127.0.0.1:1/api/v10".to_owned(),
            gateway_url: Some("ws://127.0.0.1:1".to_owned()),
            ..Connection::new(SECRET, full_intents())
        },
        clock: fixed_clock(now()),
    }
}

/// The process as `changes` compose it. Nothing in it runs.
pub fn assembled(changes: &[(&str, &str)]) -> Ingest {
    let edges = ingest_edges(no_database(), Arc::new(StubExtractor::default()));
    let environ = Environment::default();
    Ingest::build(settings(changes), edges, &environ, HealthState::default()).unwrap()
}

pub fn job_names(changes: &[(&str, &str)]) -> Vec<&'static str> {
    let jobs = assembled(changes).jobs().unwrap();
    jobs.iter().map(|job| job.name).collect()
}

/// What a deployment can switch off, switched off.
pub const EVERYTHING_OFF: [(&str, &str); 3] = [
    ("ASK_EXTRACTION_ENABLED", "false"),
    ("NOTIFICATIONS_ENABLED", "false"),
    ("TRACING_ENABLED", "false"),
];

/// A message as the gateway hands it over.
pub fn posted(id: i64, author: i64, content: &str, place: Place, at: DateTime<Utc>) -> ChatMessage {
    ChatMessage {
        id,
        place,
        guild_id: Some(GUILD),
        author: Author {
            user: User {
                id: author,
                name: format!("member-{author}"),
                ..User::default()
            },
            nick: None,
        },
        content: content.to_owned(),
        created_at: at,
        edited_at: None,
        mentions: Vec::new(),
        reply_to: None,
        voice: false,
        attachments: Vec::new(),
    }
}

/// Lets a loop that never ends run for `time`. With a paused clock that takes no time.
pub async fn run_for(time: Duration, job: impl Future<Output = ()>) {
    let ended = tokio::time::timeout(time, job).await;
    assert!(ended.is_err(), "the loop ended");
}

pub fn said(id: i64, content: &str, minutes: i64) -> Message {
    let start = Utc.with_ymd_and_hms(2026, 9, 13, 12, 0, 0).unwrap();
    let at = start + TimeDelta::minutes(minutes);
    Message::new(id, channel(GENERAL), person(7), content, at)
}

pub struct NoHistory;

#[async_trait]
impl HistoryReader for NoHistory {
    async fn fetch(
        &self,
        _: &ChannelRef,
        _: Option<i64>,
        _: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        Ok(Vec::new())
    }

    async fn message(&self, _: &ChannelRef, _: i64) -> anyhow::Result<Option<ChatMessage>> {
        Ok(None)
    }
}

pub fn live_source() -> Arc<DiscordChatSource> {
    Arc::new(DiscordChatSource::new(Arc::new(NoHistory)))
}

pub fn service_for(store: &Arc<ShakyStore>) -> Arc<IngestService> {
    let scope = Arc::new(FakeScope::new([GENERAL, LEADERSHIP]));
    let windows = WindowBuilder::default();
    let service = IngestService::new(live_source(), store.clone(), windows, scope);
    Arc::new(service)
}

/// A corpus whose next write can be made to fail, and which may hold messages without a window.
#[derive(Default)]
pub struct ShakyStore {
    pub inner: FakeStore,
    pub without_window: Shared<Vec<Message>>,
    pub fail_next_write: Shared<bool>,
}

impl ShakyStore {
    pub fn unwindowed(messages: impl IntoIterator<Item = Message>) -> Arc<Self> {
        Arc::new(Self {
            without_window: Shared::new(messages.into_iter().collect()),
            ..Self::default()
        })
    }
}

#[async_trait]
impl Store for ShakyStore {
    async fn upsert_messages(&self, messages: &[Message]) -> anyhow::Result<u64> {
        let fails = std::mem::take(&mut *self.fail_next_write.lock());
        ensure!(!fails, "database went away");
        self.inner.upsert_messages(messages).await
    }

    async fn messages_without_window(&self, limit: usize) -> anyhow::Result<Vec<Message>> {
        let mut pending = self.without_window.lock();
        let taken = limit.min(pending.len());
        Ok(pending.drain(..taken).collect())
    }

    // --- everything else is the fake's -------------------------------------------------------------

    async fn tombstone_message(
        &self,
        platform_message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.inner.tombstone_message(platform_message_id, at).await
    }

    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions> {
        self.inner.stored_revisions(channel, since).await
    }

    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
        self.inner.stored_thread_revisions(channel, since).await
    }

    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        self.inner.purge_channel(channel).await
    }

    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64> {
        self.inner.resolve_person(person, display_name).await
    }

    async fn get_cursor(&self, channel: &ChannelRef) -> anyhow::Result<Option<i64>> {
        self.inner.get_cursor(channel).await
    }

    async fn set_cursor(&self, channel: &ChannelRef, oldest_message_id: i64) -> anyhow::Result<()> {
        self.inner.set_cursor(channel, oldest_message_id).await
    }

    async fn mark_windows_dirty(
        &self,
        channel: &ChannelRef,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.inner.mark_windows_dirty(channel, at).await
    }

    async fn dirty_channels(&self, limit: usize) -> anyhow::Result<Vec<DirtyChannel>> {
        self.inner.dirty_channels(limit).await
    }

    async fn clear_windows_dirty(
        &self,
        channel: &ChannelRef,
        generation: i64,
    ) -> anyhow::Result<()> {
        self.inner.clear_windows_dirty(channel, generation).await
    }

    async fn replace_windows(
        &self,
        channel: &ChannelRef,
        windows: &[Window],
    ) -> anyhow::Result<u64> {
        self.inner.replace_windows(channel, windows).await
    }

    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        self.inner
            .messages_pending_extraction(limit, channels)
            .await
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        self.inner.record_extraction(entries).await
    }

    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        self.inner.extraction_context(messages, limit).await
    }

    async fn pending_extraction_count(
        &self,
        cap: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        self.inner.pending_extraction_count(cap, channels).await
    }

    async fn windows_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<Window>> {
        self.inner.windows_missing_embeddings(limit).await
    }

    async fn store_embedding(&self, window_id: i64, embedding: &[f32]) -> anyhow::Result<()> {
        self.inner.store_embedding(window_id, embedding).await
    }
}
