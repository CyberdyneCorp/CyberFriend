//! Ports the ask pipeline is written against.
//!
//! Writes take what they need, but every method that *returns* an ask takes a [`Viewer`]. An ask is
//! a summary of a conversation, and summaries travel further than quotes do, so an unfiltered read
//! must be unrepresentable here too.
//!
//! There is deliberately no method for reading someone else's obligations: the person whose asks
//! are returned is taken from the viewer inside the adapter.
use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::model::{
    Ask, AskCandidate, Correction, CorrectionOutcome, Extraction, ObligationRequest, ReportedAsk,
    StateRefresh,
};
use crate::domain::identity::{PersonRef, Viewer};

/// A model that reads one candidate message and reports what it asks and decides.
#[async_trait]
pub trait AskExtractor: Send + Sync {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction>;
}

#[async_trait]
pub trait AskStore: Send + Sync {
    /// Replaces the asks extracted from one message. Idempotent.
    ///
    /// Scoped to a single source message so reprocessing a window cannot duplicate obligations, and
    /// so a re-run that no longer finds an ask withdraws it, except where the addressee has
    /// corrected it, which outranks anything extraction concludes.
    async fn record_asks(&self, source_message_id: i64, asks: &[Ask]) -> anyhow::Result<u64>;

    /// The viewer's own asks, from channels they may read.
    async fn obligations(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<Vec<ReportedAsk>>;

    /// How many the viewer has. Asks they may not read are not counted.
    async fn count_outstanding(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<i64>;

    async fn apply_correction(
        &self,
        viewer: &Viewer,
        correction: &Correction,
    ) -> anyhow::Result<CorrectionOutcome>;

    /// Records a reaction, and closes what it answers. Returns asks closed.
    async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64>;

    /// Withdraws a reaction, and reopens what it closed. Returns asks reopened.
    async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64>;

    /// Applies every observable state transition. Makes no model call.
    async fn refresh_state(
        &self,
        now: DateTime<Utc>,
        stale_after: TimeDelta,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<StateRefresh>;
}
