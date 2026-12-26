//! Putting already-extracted history back in the extraction queue, for decisions.
//!
//! History the ask pass read before decisions existed is recorded as extracted, so the backlog
//! worker never revisits it and every decision in it stays unanswerable. Resetting the whole
//! watermark would fix that by re-paying the entire ask history, one model call per candidate
//! message. This resets it only for the messages that could hold a decision: live, inside the
//! window the operator names, in a channel in indexing scope, and carrying one of the candidate
//! filter's [`DECISION_MARKERS`].
//!
//! The matching is done here, with the filter's own compiled pattern rather than a Postgres regex
//! built from it. The two dialects disagree on `\b` and on case folding outside ASCII, so a
//! translated pattern would reset a set of messages the filter then declines to send to the model,
//! or miss ones it would have sent.
//!
//! Nothing is extracted here. The reset messages are pending again, and the backlog worker already
//! running in ingest drains them at its rate bound, through the same pipeline as everything else.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::app::asks::candidates::DECISION_MARKERS;

/// How many messages one scan reads. Only ids and text come back, and the backfill is a one-off, so
/// this bounds memory rather than time.
pub const SCAN_PAGE: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedMessage {
    pub platform_message_id: i64,
    pub content: String,
}

/// The part of the history a backfill reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackfillWindow {
    pub since: DateTime<Utc>,
    /// Exclusive. `None` leaves the window open to now, which also resets what the pass has read
    /// for decisions since the decision log shipped.
    pub until: Option<DateTime<Utc>>,
    pub channel_ids: BTreeSet<i64>,
}

#[async_trait]
pub trait BackfillLedger: Send + Sync {
    /// Live messages said in `window`, by id, after `after_id`.
    async fn live_messages_since(
        &self,
        window: &BackfillWindow,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<ScannedMessage>>;

    /// Marks these messages pending extraction again; returns how many changed.
    ///
    /// A message already pending, or deleted since it was scanned, is left alone and not counted.
    async fn reset_extraction(&self, message_ids: &[i64]) -> anyhow::Result<u64>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub scanned: u64,
    pub matched: u64,
    pub reset: u64,
}

impl BackfillReport {
    pub fn already_pending(&self) -> u64 {
        self.matched.saturating_sub(self.reset)
    }
}

/// Resets the extraction watermark of marker-bearing messages in a window.
pub struct DecisionBackfill {
    ledger: Arc<dyn BackfillLedger>,
    page: usize,
}

impl DecisionBackfill {
    pub fn new(ledger: Arc<dyn BackfillLedger>) -> Self {
        Self {
            ledger,
            page: SCAN_PAGE,
        }
    }

    pub fn with_page(mut self, page: usize) -> Self {
        self.page = page;
        self
    }

    /// Scans the window page by page and resets each page's matches.
    ///
    /// An empty scope resets nothing, rather than everything: indexing is opt-in, and the worker
    /// would not read an unscoped message anyway.
    pub async fn run(&self, window: &BackfillWindow) -> anyhow::Result<BackfillReport> {
        let mut report = BackfillReport::default();
        if window.channel_ids.is_empty() {
            return Ok(report);
        }
        let mut after = 0;
        loop {
            let ledger = &self.ledger;
            let page = ledger.live_messages_since(window, after, self.page).await?;
            let Some(last) = page.last() else {
                return Ok(report);
            };
            after = last.platform_message_id;
            report.scanned += page.len() as u64;
            let matched = page
                .iter()
                .filter(|m| DECISION_MARKERS.is_match(&m.content));
            let matched: Vec<_> = matched.map(|m| m.platform_message_id).collect();
            if !matched.is_empty() {
                report.matched += matched.len() as u64;
                report.reset += ledger.reset_extraction(&matched).await?;
            }
        }
    }
}
