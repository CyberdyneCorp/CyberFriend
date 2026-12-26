//! Retention: the corpus stops being a permanent record of everything said.
//!
//! How long a conversation is kept is a governance decision, so it is a policy with an explicit
//! window. Two properties decide whether a purge is worth anything:
//!
//! - **Complete.** Nothing may remain retrievable by any path. A message removed on its own but
//!   left inside a conversation window is still returned by search, so windows go by their start,
//!   the earliest content they carry. Documents are purged in the same pass, because an upload
//!   outlives the message that carried it.
//! - **Re-runnable.** Every statement is a delete keyed on a timestamp, so a pass that fails halfway
//!   leaves a smaller corpus rather than a corrupt one, and the next pass finishes the job.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

/// What one pass removed from the conversation corpus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CorpusPurge {
    pub windows: u64,
    pub messages: u64,
    pub asks: u64,
    pub fetch_records: u64,
    pub decisions: u64,
}

impl CorpusPurge {
    pub fn total(&self) -> u64 {
        self.windows + self.messages + self.asks + self.fetch_records + self.decisions
    }
}

/// What one pass removed, and the cutoff it ran against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// `None` when the policy retains indefinitely, which is a different operational state from
    /// "ran and found nothing".
    pub cutoff: Option<DateTime<Utc>>,
    pub corpus: CorpusPurge,
    pub document_entries: u64,
}

impl RetentionReport {
    pub fn ran(&self) -> bool {
        self.cutoff.is_some()
    }

    pub fn total(&self) -> u64 {
        self.corpus.total() + self.document_entries
    }
}

/// The conversation corpus's half of a retention pass.
#[async_trait]
pub trait CorpusRetention: Send + Sync {
    /// Removes every message, window, ask and fetch record older than `cutoff`.
    ///
    /// Must leave nothing retrievable: a window carrying text from before the cutoff is older than
    /// it, whenever the window ends.
    async fn purge_corpus_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<CorpusPurge>;
}

/// The document corpus's half. Returns how many entries were removed.
#[async_trait]
pub trait DocumentRetention: Send + Sync {
    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "retention window must be a positive number of days, got {0}; omit it entirely to retain \
     indefinitely"
)]
pub struct InvalidRetentionWindow(pub i64);

/// How long the corpus keeps what it captured.
///
/// No window means "for ever", and is the default: silently deleting a team's history would be the
/// worse failure of the two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub window: Option<TimeDelta>,
}

impl RetentionPolicy {
    /// From a configured number of days; `None` retains indefinitely.
    ///
    /// Zero and negatives are rejected rather than clamped: `RETENTION_DAYS=0` is far more likely
    /// to be an unset variable than a request to purge the entire corpus.
    pub fn from_days(days: Option<i64>) -> Result<Self, InvalidRetentionWindow> {
        let window = |days| {
            TimeDelta::try_days(days)
                .filter(|_| days > 0)
                .ok_or(InvalidRetentionWindow(days))
        };
        Ok(Self {
            window: days.map(window).transpose()?,
        })
    }

    /// The instant before which content is no longer retained.
    pub fn cutoff(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let window = self.window?;
        // A window longer than the calendar keeps everything.
        Some(
            now.checked_sub_signed(window)
                .unwrap_or(DateTime::<Utc>::MIN_UTC),
        )
    }
}

/// Applies a retention policy to both corpora.
///
/// `documents` is optional only because a deployment may not have the document tables; that is
/// logged at every pass, because a pass that silently covers conversation and not uploads reads as
/// compliance in a report.
pub struct RetentionService {
    corpus: Arc<dyn CorpusRetention>,
    policy: RetentionPolicy,
    documents: Option<Arc<dyn DocumentRetention>>,
}

impl RetentionService {
    pub fn new(
        corpus: Arc<dyn CorpusRetention>,
        policy: RetentionPolicy,
        documents: Option<Arc<dyn DocumentRetention>>,
    ) -> Self {
        Self {
            corpus,
            policy,
            documents,
        }
    }

    pub async fn run_once(&self, now: DateTime<Utc>) -> anyhow::Result<RetentionReport> {
        let Some(cutoff) = self.policy.cutoff(now) else {
            tracing::info!("retention.disabled");
            return Ok(RetentionReport::default());
        };
        let corpus = self.corpus.purge_corpus_before(cutoff).await?;
        let document_entries = match &self.documents {
            Some(documents) => documents.purge_documents_before(cutoff).await?,
            None => {
                tracing::warn!(
                    hint = "no document store wired; uploads are retained indefinitely",
                    "retention.documents_not_covered"
                );
                0
            }
        };
        tracing::info!(
            cutoff = cutoff.to_rfc3339(),
            windows = corpus.windows,
            messages = corpus.messages,
            asks = corpus.asks,
            fetch_records = corpus.fetch_records,
            decisions = corpus.decisions,
            document_entries,
            "retention.pass"
        );
        Ok(RetentionReport {
            cutoff: Some(cutoff),
            corpus,
            document_entries,
        })
    }
}
