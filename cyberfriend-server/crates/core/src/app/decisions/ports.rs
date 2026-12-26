//! The ports decisions are written and read through.
//!
//! The read takes a [`Viewer`]: a decision is a summary of a conversation, and an unfiltered read
//! of summaries must be unrepresentable. Two traits because the halves live in different processes:
//! ingest writes, the bot reads.
use async_trait::async_trait;

use super::model::{Decision, DecisionRequest, ReportedDecision};
use crate::domain::identity::Viewer;

#[async_trait]
pub trait DecisionStore: Send + Sync {
    /// Replaces the decisions extracted from one message. Idempotent.
    ///
    /// A re-run upserts the same keys and withdraws what it no longer finds, which is how an edit
    /// that takes a decision back removes it.
    async fn record_decisions(
        &self,
        source_message_id: i64,
        decisions: &[Decision],
    ) -> anyhow::Result<u64>;

    /// Removes every decision extracted from these messages.
    ///
    /// For messages a pass read and did not send to the model at all: an edit that removes the
    /// decision marker makes the message stop being a candidate, and without this the decision it
    /// used to carry would stay.
    async fn withdraw(&self, source_message_ids: &[i64]) -> anyhow::Result<u64>;

    /// Removes every decision stated in or resting on a deleted message.
    ///
    /// A user's deletion is a tombstone, so the source's cascade never fires, and it does not bump
    /// the extraction revision, so no re-run prunes either. The summary may restate the retracted
    /// words, so it goes now.
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64>;
}

#[async_trait]
pub trait DecisionSearch: Send + Sync {
    /// The decisions the viewer may read that answer `request`, newest first.
    ///
    /// Scoped in the statement: a decision from a channel outside the viewer's set, or resting on a
    /// message that is deleted or outside that set, is never returned. With a topic, only decisions
    /// that clear `request.min_similarity` (or match its words, when a decision has no vector) are
    /// returned; `query_embedding` is `None` when there is no topic.
    async fn search(
        &self,
        viewer: &Viewer,
        request: &DecisionRequest,
        query_embedding: Option<&[f32]>,
    ) -> anyhow::Result<Vec<ReportedDecision>>;
}
