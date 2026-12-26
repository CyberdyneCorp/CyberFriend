//! Ingestion over the real store: `IngestService`, and the two loops around it that live outside
//! the core.
use std::{collections::BTreeMap, sync::Arc};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        ingest::{Deletion, IngestService},
        scope::{ScopeProvider, StaticScope},
        windowing::WindowBuilder,
    },
    domain::{identity::ChannelRef, messages::Message},
    ports::store::{DIRTY_CHANNELS_LIMIT, Store},
    testing::chat_source::FakeSource,
};
use cyberfriend_postgres::postgres::PostgresStore;
use sqlx::PgPool;

/// How far before a change windows are re-formed.
const LOOKBACK: TimeDelta = TimeDelta::minutes(30);

/// Ingestion of the channels in `scope`, whose history is `source`.
pub fn service(
    store: Arc<PostgresStore>,
    source: FakeSource,
    scope: Arc<dyn ScopeProvider>,
    windows: WindowBuilder,
) -> IngestService {
    IngestService::new(Arc::new(source), store.clone(), windows, scope).with_rewinder(store)
}

pub struct Ingest {
    pub service: IngestService,
    pub store: Arc<PostgresStore>,
}

impl Ingest {
    pub fn new(pool: PgPool, channel_id: i64) -> Self {
        let store = PostgresStore::new(pool, None);
        Self::over(store, channel_id, WindowBuilder::default())
    }

    /// Ingestion of one channel into this store.
    pub fn over(store: PostgresStore, channel_id: i64, windows: WindowBuilder) -> Self {
        let store = Arc::new(store);
        let scope = Arc::new(StaticScope::new([channel_id]));
        let service = service(store.clone(), FakeSource::default(), scope, windows);
        Self { service, store }
    }

    pub async fn capture(&self, message: &Message) {
        assert!(self.service.capture(message).await.unwrap());
    }

    /// A deletion the gateway reported, which names the channel.
    pub async fn delete(
        &self,
        id: i64,
        at: DateTime<Utc>,
        channel: &ChannelRef,
        created_at: DateTime<Utc>,
    ) {
        let deletion = Deletion {
            at: Some(at),
            channel: Some(channel.clone()),
            created_at: Some(created_at),
        };
        self.service.handle_delete(id, &deletion).await.unwrap();
    }

    pub async fn rewindow(&self, channel: &ChannelRef, since: DateTime<Utc>) -> u64 {
        let from = since - LOOKBACK;
        self.service.rewindow(channel, from).await.unwrap()
    }

    /// One pass of the ingest process's window loop; returns how many windows it wrote.
    pub async fn rebuild(&self) -> u64 {
        let mut rebuilt = 0;
        let dirty = self.store.dirty_channels(DIRTY_CHANNELS_LIMIT).await;
        for entry in dirty.unwrap() {
            rebuilt += self.rewindow(&entry.channel, entry.since).await;
            self.store
                .clear_windows_dirty(&entry.channel, entry.generation)
                .await
                .unwrap();
        }
        if rebuilt > 0 {
            return rebuilt;
        }
        // The safety net for messages that no watermark covers.
        let mut by_channel: BTreeMap<ChannelRef, Vec<Message>> = BTreeMap::new();
        for message in self.store.messages_without_window(100).await.unwrap() {
            let messages = by_channel.entry(message.channel.clone()).or_default();
            messages.push(message);
        }
        for (channel, messages) in by_channel {
            let windows = self.service.rebuild_windows(&channel, &messages).await;
            rebuilt += windows.unwrap();
        }
        rebuilt
    }

    /// The window loop until it has nothing to do.
    pub async fn settle(&self) {
        while self.rebuild().await > 0 {}
    }

    /// What the Discord adapter's reconciler does when `live` is what the platform holds now.
    /// Returns how many messages were written and how many deleted.
    ///
    /// A deletion found this way names only the message, not its channel.
    pub async fn reconcile(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
        live: &[Message],
        at: DateTime<Utc>,
    ) -> (usize, usize) {
        let stored = self.store.stored_revisions(channel, since).await.unwrap();
        let changed = live.iter().filter(|message| {
            message.created_at >= since
                && stored.get(&message.platform_message_id) != Some(&message.revision())
        });
        let mut updated = 0;
        for message in changed {
            self.service.handle_edit(message).await.unwrap();
            updated += 1;
        }
        let gone = stored
            .keys()
            .filter(|id| !live.iter().any(|m| m.platform_message_id == **id));
        let mut deleted = 0;
        for id in gone {
            let deletion = Deletion {
                at: Some(at),
                ..Deletion::default()
            };
            self.service.handle_delete(*id, &deletion).await.unwrap();
            deleted += 1;
        }
        (updated, deleted)
    }
}
