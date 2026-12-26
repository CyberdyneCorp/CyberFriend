use std::collections::BTreeMap;

use anyhow::bail;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::{
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{DirtyChannel, Message, Window},
    },
    ports::store::{ExtractionContext, PendingExtraction, Revisions, Store},
};

/// In-memory `Store` that keeps its identity rules: upsert by id, and the revision decides writes.
///
/// It does not track extraction; `extraction_ledger::FakeLedger` does.
#[derive(Debug, Default)]
pub struct FakeStore {
    pub messages: Shared<BTreeMap<i64, Message>>,
    pub cursors: Shared<BTreeMap<ChannelRef, i64>>,
    pub tombstoned: Shared<Vec<i64>>,
    pub purged: Shared<Vec<ChannelRef>>,
    pub windows: Shared<BTreeMap<ChannelRef, Vec<Window>>>,
    /// Windows without an embedding yet; storing one takes its window out.
    pub pending_windows: Shared<Vec<Window>>,
    pub embeddings: Shared<BTreeMap<i64, Vec<f32>>>,
    pub dirty: Shared<BTreeMap<ChannelRef, DirtyChannel>>,
}

#[async_trait]
impl Store for FakeStore {
    async fn upsert_messages(&self, messages: &[Message]) -> anyhow::Result<u64> {
        let mut held = self.messages.lock();
        let mut written = 0;
        for message in messages {
            let id = message.platform_message_id;
            let previous = held.get(&id).map(Message::revision);
            if previous != Some(message.revision()) {
                held.insert(id, message.clone());
                written += 1;
            }
        }
        Ok(written)
    }

    async fn tombstone_message(
        &self,
        platform_message_id: i64,
        _at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.tombstoned.lock().push(platform_message_id);
        Ok(())
    }

    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions> {
        let held = self.messages.lock();
        let recent = held
            .values()
            .filter(|m| m.channel == *channel && m.created_at >= since && m.thread_id.is_none());
        Ok(recent
            .map(|m| (m.platform_message_id, m.revision()))
            .collect())
    }

    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
        let mut threads: BTreeMap<i64, Revisions> = BTreeMap::new();
        for m in self.messages.lock().values() {
            let Some(thread) = m.thread_id else { continue };
            if m.channel == *channel && m.created_at >= since {
                let revisions = threads.entry(thread).or_default();
                revisions.insert(m.platform_message_id, m.revision());
            }
        }
        Ok(threads)
    }

    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        self.purged.lock().push(channel.clone());
        Ok(1)
    }

    async fn resolve_person(&self, person: &PersonRef, _display_name: &str) -> anyhow::Result<i64> {
        Ok(person.platform_user_id)
    }

    async fn get_cursor(&self, channel: &ChannelRef) -> anyhow::Result<Option<i64>> {
        Ok(self.cursors.lock().get(channel).copied())
    }

    async fn set_cursor(&self, channel: &ChannelRef, oldest_message_id: i64) -> anyhow::Result<()> {
        let mut cursors = self.cursors.lock();
        let cursor = cursors.entry(channel.clone()).or_insert(oldest_message_id);
        *cursor = oldest_message_id.min(*cursor);
        Ok(())
    }

    async fn messages_without_window(&self, _limit: usize) -> anyhow::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn mark_windows_dirty(
        &self,
        channel: &ChannelRef,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let mut dirty = self.dirty.lock();
        let mark = dirty.entry(channel.clone()).or_insert(DirtyChannel {
            channel: channel.clone(),
            since: at,
            generation: 0,
        });
        mark.since = at.min(mark.since);
        mark.generation += 1;
        Ok(())
    }

    async fn dirty_channels(&self, limit: usize) -> anyhow::Result<Vec<DirtyChannel>> {
        let mut dirty: Vec<_> = self.dirty.lock().values().cloned().collect();
        dirty.sort_by_key(|mark| mark.since);
        dirty.truncate(limit);
        Ok(dirty)
    }

    async fn clear_windows_dirty(
        &self,
        channel: &ChannelRef,
        generation: i64,
    ) -> anyhow::Result<()> {
        let mut dirty = self.dirty.lock();
        dirty.retain(|_, mark| mark.channel != *channel || mark.generation != generation);
        Ok(())
    }

    async fn replace_windows(
        &self,
        channel: &ChannelRef,
        windows: &[Window],
    ) -> anyhow::Result<u64> {
        let mut held = self.windows.lock();
        held.insert(channel.clone(), windows.to_vec());
        Ok(windows.len() as u64)
    }

    async fn messages_pending_extraction(
        &self,
        _limit: usize,
        _channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        bail!("this store does not track extraction")
    }

    async fn record_extraction(&self, _entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        bail!("this store does not track extraction")
    }

    async fn extraction_context(
        &self,
        _messages: &[Message],
        _limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        bail!("this store does not track extraction")
    }

    async fn pending_extraction_count(
        &self,
        _cap: usize,
        _channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        bail!("this store does not track extraction")
    }

    async fn windows_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<Window>> {
        let pending = self.pending_windows.lock();
        Ok(pending.iter().take(limit).cloned().collect())
    }

    async fn store_embedding(&self, window_id: i64, embedding: &[f32]) -> anyhow::Result<()> {
        self.embeddings.lock().insert(window_id, embedding.to_vec());
        let is_other = |window: &Window| window.window_id != Some(window_id);
        self.pending_windows.lock().retain(is_other);
        Ok(())
    }
}
