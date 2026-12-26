//! Platform and model ports.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::stream::BoxStream;

use crate::domain::{identity::ChannelRef, messages::Message};

/// The platform could not be asked, so nothing can be concluded. Found with `downcast_ref`.
///
/// Distinct from an empty page, which means the history is exhausted: treating the two alike marks
/// a channel fully imported when it was never read at all.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SourceUnavailable(pub String);

/// One page of a channel's history.
///
/// `messages` leaves out what is never ingested, a bot's messages for one, so neither its length nor
/// its last message says where the page ended. The other fields do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryPage {
    /// Newest first.
    pub messages: Vec<Message>,
    /// The oldest message on the page, ingested or not: the next page is what came before it.
    /// `None` when there was no message at all.
    pub oldest: Option<OldestSeen>,
    /// Nothing older is left.
    pub is_last: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OldestSeen {
    pub message_id: i64,
    pub created_at: DateTime<Utc>,
}

/// A platform we ingest from. Nothing here names Discord.
#[async_trait]
pub trait ChatSource: Send + Sync {
    /// A page of history older than `before_message_id`, newest first, so that recent history,
    /// which is what people ask about, becomes queryable while older history is still importing.
    async fn backfill(
        &self,
        channel: &ChannelRef,
        before_message_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<HistoryPage>;

    /// The message as it stands now. `None` when the platform says that it no longer exists, or when
    /// it is one we do not keep.
    ///
    /// Anything else, a lost permission for one, is an error: it is no evidence of a deletion.
    async fn message(
        &self,
        channel: &ChannelRef,
        message_id: i64,
    ) -> anyhow::Result<Option<Message>>;

    /// Messages as they are posted.
    fn stream(&self) -> BoxStream<'_, Message>;
}

#[async_trait]
pub trait EmbeddingClient: Send + Sync {
    /// One vector per text, in the same order.
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;

    fn dimensions(&self) -> usize;
}
