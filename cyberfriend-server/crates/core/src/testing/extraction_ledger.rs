use std::collections::BTreeMap;

use async_trait::async_trait;

use super::Shared;
use crate::{
    app::asks::worker::ExtractionLedger,
    domain::{identity::ChannelRef, messages::Message},
    ports::store::{ExtractionContext, PendingExtraction},
};

/// In-memory `ExtractionLedger` that keeps the rules the SQL keeps.
///
/// Pending is "the revision recorded differs from the revision stored". `edit` bumps the revision
/// the way the upsert's conflict clause does, so a mark naming the revision that was read leaves an
/// edited message pending.
#[derive(Debug, Default)]
pub struct FakeLedger {
    pub corpus: Shared<Corpus>,
}

#[derive(Debug, Default)]
pub struct Corpus {
    pub messages: BTreeMap<i64, Message>,
    revision: BTreeMap<i64, i64>,
    extracted: BTreeMap<i64, i64>,
    pub reads: usize,
    pub counts: usize,
    pub fail_records: bool,
    pub fail_context: bool,
}

impl Corpus {
    fn is_pending(&self, message_id: i64) -> bool {
        self.extracted.get(&message_id) != self.revision.get(&message_id)
    }

    fn before(&self, target: &Message, limit: usize) -> Vec<Message> {
        let position = |message: &Message| (message.created_at, message.platform_message_id);
        let earlier = |message: &&Message| {
            message.is_visible()
                && message.channel == target.channel
                && position(message) < position(target)
        };
        let mut found: Vec<_> = self.messages.values().filter(earlier).cloned().collect();
        found.sort_by_key(position);
        found.split_off(found.len().saturating_sub(limit))
    }

    fn parent_of(&self, message: &Message) -> Option<(i64, Message)> {
        let parent = self.messages.get(&message.reply_to_id?)?;
        let is_visible = parent.is_visible();
        is_visible.then(|| (parent.platform_message_id, parent.clone()))
    }
}

impl FakeLedger {
    /// History arriving through backfill: written, submitted to nothing.
    pub fn import(&self, messages: impl IntoIterator<Item = Message>) {
        let mut corpus = self.corpus.lock();
        for message in messages {
            let id = message.platform_message_id;
            corpus.messages.insert(id, message);
            corpus.revision.entry(id).or_insert(0);
        }
    }

    /// Changes a stored message, which makes it a new revision.
    pub fn edit(&self, message_id: i64, content: &str) {
        let mut corpus = self.corpus.lock();
        if let Some(message) = corpus.messages.get_mut(&message_id) {
            message.content = content.to_owned();
        }
        *corpus.revision.entry(message_id).or_insert(0) += 1;
    }

    pub fn is_pending(&self, message_id: i64) -> bool {
        self.corpus.lock().is_pending(message_id)
    }
}

#[async_trait]
impl ExtractionLedger for FakeLedger {
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        let mut corpus = self.corpus.lock();
        corpus.reads += 1;
        let is_offered = |message: &&Message| {
            message.is_visible()
                && corpus.is_pending(message.platform_message_id)
                && (channels.is_empty() || channels.contains(&message.channel))
        };
        let entry = |message: &Message| PendingExtraction {
            message: message.clone(),
            generation: corpus.revision.get(&message.platform_message_id).copied(),
        };
        let offered = corpus.messages.values().filter(is_offered);
        let mut pending: Vec<_> = offered.map(entry).collect();
        pending.sort_by_key(|entry| std::cmp::Reverse(entry.message.created_at));
        pending.truncate(limit);
        Ok(pending)
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        let mut corpus = self.corpus.lock();
        anyhow::ensure!(!corpus.fail_records, "store unavailable");
        for entry in entries {
            let id = entry.message.platform_message_id;
            // A caller with no generation records whatever is current.
            let current = corpus.revision.get(&id).copied();
            if let Some(read) = entry.generation.or(current) {
                corpus.extracted.insert(id, read);
            }
        }
        Ok(entries.len() as u64)
    }

    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        let corpus = self.corpus.lock();
        anyhow::ensure!(!corpus.fail_context, "store unavailable");
        let preceding = messages
            .iter()
            .map(|target| (target.platform_message_id, corpus.before(target, limit)));
        let parents = messages.iter().filter_map(|m| corpus.parent_of(m));
        Ok(ExtractionContext {
            preceding: preceding.collect(),
            parents: parents.collect(),
        })
    }

    async fn pending_extraction_count(
        &self,
        cap: usize,
        _channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        let mut corpus = self.corpus.lock();
        corpus.counts += 1;
        let pending = corpus.messages.keys().filter(|id| corpus.is_pending(**id));
        Ok(pending.count().min(cap) as i64)
    }
}
