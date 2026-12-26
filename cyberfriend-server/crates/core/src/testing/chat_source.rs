use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};

use super::Shared;
use crate::{
    domain::{identity::ChannelRef, messages::Message},
    ports::sources::{ChatSource, HistoryPage, OldestSeen, SourceUnavailable},
};

/// History newest first, paginated backwards from a cursor. Its stream is empty.
#[derive(Debug, Default)]
pub struct FakeSource {
    pub history: Vec<Message>,
    /// As when the gateway cache is cold: it cannot answer.
    pub unavailable: bool,
    pub calls: Shared<usize>,
}

impl FakeSource {
    pub fn holding(history: Vec<Message>) -> Self {
        Self {
            history,
            ..Self::default()
        }
    }

    pub fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Self::default()
        }
    }
}

#[async_trait]
impl ChatSource for FakeSource {
    async fn backfill(
        &self,
        channel: &ChannelRef,
        before_message_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<HistoryPage> {
        *self.calls.lock() += 1;
        if self.unavailable {
            return Err(SourceUnavailable(channel.to_string()).into());
        }
        let is_older = |m: &&Message| {
            m.channel == *channel && before_message_id.is_none_or(|id| m.platform_message_id < id)
        };
        let mut page: Vec<_> = self.history.iter().filter(is_older).cloned().collect();
        page.sort_by_key(|m| std::cmp::Reverse(m.platform_message_id));
        page.truncate(limit);
        Ok(HistoryPage {
            oldest: page.last().map(|m| OldestSeen {
                message_id: m.platform_message_id,
                created_at: m.created_at,
            }),
            is_last: page.len() < limit,
            messages: page,
        })
    }

    async fn message(
        &self,
        channel: &ChannelRef,
        message_id: i64,
    ) -> anyhow::Result<Option<Message>> {
        if self.unavailable {
            return Err(SourceUnavailable(channel.to_string()).into());
        }
        let found = self
            .history
            .iter()
            .find(|m| m.platform_message_id == message_id);
        Ok(found.cloned())
    }

    fn stream(&self) -> BoxStream<'_, Message> {
        stream::empty().boxed()
    }
}
