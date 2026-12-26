//! Who gets traced, and who does not.
//!
//! Kept apart from the answer service so the answering path does not acquire a dependency on the
//! opt-out registry to satisfy a rule about exporting.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::contract::{RunAnswerService, RunOutcome, RunTrace, RunTracer};
use crate::{
    app::{
        language::{Language, detect},
        optout::OptOutRegistry,
    },
    ports::{
        answers::Question,
        tracing::{ExpiredTraceFinder, TraceDeleter, TraceFinder, TraceIndex},
    },
};

/// The language an answer to `text` is given in, as a tag value. Answers are written in the
/// question's language, so the question decides.
pub fn language_code(text: &str) -> &'static str {
    match detect(text) {
        Language::English => "en",
        Language::Portuguese => "pt",
        Language::Unknown => "unknown",
    }
}

/// Answers through `inner`, then traces the run.
///
/// The tracer's seam, and the outermost answer service, so that every answer the chain gives is
/// traced once, named by the feature the service that answered it recorded. Catch-up and said-by
/// are answered before this chain and exported through the same [`export_run`].
pub struct TracedAnswerService {
    inner: Arc<dyn RunAnswerService>,
    tracer: Arc<dyn RunTracer>,
}

impl TracedAnswerService {
    pub fn new(inner: Arc<dyn RunAnswerService>, tracer: Arc<dyn RunTracer>) -> Self {
        Self { inner, tracer }
    }
}

#[async_trait]
impl RunAnswerService for TracedAnswerService {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        let outcome = self.inner.answer_run(question).await?;
        export_run(self.tracer.as_ref(), question, &outcome).await;
        Ok(outcome)
    }
}

/// Hands a finished run to `tracer`. The one way a run is traced; a failure is logged and never
/// costs a reply.
pub async fn export_run(tracer: &dyn RunTracer, question: &Question, outcome: &RunOutcome) {
    let trace = RunTrace {
        question: question.clone(),
        answer: outcome.answer.clone(),
        record: outcome.record.clone(),
        evidence: outcome.evidence.clone(),
        language: language_code(&question.text).into(),
    };
    if let Err(error) = tracer.trace(&trace).await {
        tracing::warn!(%error, "reasoning.trace_failed");
    }
}

/// Exports every run except one whose asker opted out of indexing.
///
/// Exporting their questions would put back, somewhere with no viewer scoping, exactly what they
/// asked to have taken out. A registry that cannot answer is treated as an opt-out: failing the
/// other way would export on exactly the errors nobody notices.
pub struct OptOutAwareTracer {
    inner: Arc<dyn RunTracer>,
    registry: Arc<dyn OptOutRegistry>,
}

impl OptOutAwareTracer {
    pub fn new(inner: Arc<dyn RunTracer>, registry: Arc<dyn OptOutRegistry>) -> Self {
        Self { inner, registry }
    }
}

#[async_trait]
impl RunTracer for OptOutAwareTracer {
    async fn trace(&self, run: &RunTrace) -> anyhow::Result<()> {
        match self.registry.is_opted_out(&run.question.asker.person).await {
            Ok(true) => Ok(()),
            Ok(false) => self.inner.trace(run).await,
            Err(error) => {
                tracing::warn!(%error, "tracing.optout_check_failed");
                Ok(())
            }
        }
    }
}

const RETRY_BATCH: usize = 100;
const SEARCH_BATCH: usize = 10;

/// Deletes the traces quoting a deleted message.
///
/// The index is marked first and the destination called second, so a destination that is down leaves
/// durable work to retry. Only a confirmed deletion clears the mark.
pub struct TraceWithdrawal {
    index: Arc<dyn TraceIndex>,
    deleter: Arc<dyn TraceDeleter>,
    finder: Option<Arc<dyn TraceFinder>>,
}

impl TraceWithdrawal {
    pub fn new(
        index: Arc<dyn TraceIndex>,
        deleter: Arc<dyn TraceDeleter>,
        finder: Option<Arc<dyn TraceFinder>>,
    ) -> Self {
        Self {
            index,
            deleter,
            finder,
        }
    }

    /// Marks the traces quoting a deleted message, and says whether there are any.
    ///
    /// Deleting them is left to the sweep: whoever applies deletions must not wait for a destination
    /// that is down.
    pub async fn mark_message(&self, message_id: i64) -> anyhow::Result<bool> {
        let marked = self.index.request_deletion_for_message(message_id).await?;
        Ok(!marked.is_empty())
    }

    /// Marks what `mark_message` missed: it failed, or the trace was indexed after the deletion.
    pub async fn mark_deleted_messages(&self) -> anyhow::Result<usize> {
        let marked = self.index.request_deletion_for_deleted_messages().await?;
        Ok(marked.len())
    }

    /// Re-attempts deletions the destination has not confirmed. Without this, a trace store that
    /// was down for the minute somebody deleted a message keeps that message forever.
    pub async fn retry_pending(&self) -> anyhow::Result<usize> {
        self.retry_batch(RETRY_BATCH).await
    }

    async fn retry_batch(&self, limit: usize) -> anyhow::Result<usize> {
        let pending = self.index.pending_deletions(limit).await?;
        if pending.is_empty() || !self.flush(&pending).await? {
            return Ok(0);
        }
        Ok(pending.len())
    }

    /// [`retry_pending`](Self::retry_pending) until the queue is empty or a deletion is refused.
    ///
    /// The queue is shared: a retention sweep can mark thousands at once, and one batch per pass
    /// would leave an opt-out marked after it waiting days behind that backlog.
    pub async fn drain_pending(&self) -> anyhow::Result<usize> {
        self.drain_in_batches(RETRY_BATCH).await
    }

    pub async fn drain_in_batches(&self, batch: usize) -> anyhow::Result<usize> {
        let mut total = 0;
        loop {
            let withdrawn = self.retry_batch(batch).await?;
            total += withdrawn;
            if withdrawn < batch {
                return Ok(total);
            }
        }
    }

    /// Finds opted-out askers' traces the index never recorded, and marks them.
    ///
    /// The backstop for traces exported before the index recorded who asked them. The deletion is
    /// left to `retry_pending`, so a search and a deletion fail and retry independently.
    pub async fn search_askers(&self) -> anyhow::Result<usize> {
        let Some(finder) = &self.finder else {
            return Ok(0);
        };
        let mut found = 0;
        for user in self.index.open_asker_searches(SEARCH_BATCH).await? {
            let started = Utc::now();
            let Some(trace_ids) = finder.find_traces_by_user(user).await else {
                tracing::warn!("tracing.asker_search_deferred");
                continue;
            };
            self.index
                .record_found_traces(user, &trace_ids, started)
                .await?;
            found += trace_ids.len();
        }
        Ok(found)
    }

    async fn flush(&self, trace_ids: &[String]) -> anyhow::Result<bool> {
        let count = trace_ids.len();
        if !self.deleter.delete_traces(trace_ids).await {
            tracing::warn!(count, "tracing.withdrawal_deferred");
            return Ok(false);
        }
        self.index.confirm_deleted(trace_ids).await?;
        tracing::info!(count, "tracing.withdrawn");
        Ok(true)
    }
}

/// What one retention pass marked; `found` is `None` when Langfuse was unreadable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionSweep {
    pub expired: usize,
    pub found: Option<usize>,
}

/// Marks this application's traces older than the retention period for deletion.
///
/// Two sources, because either alone misses traces: Langfuse also holds those whose index row was
/// never written, or that predate the index. Deleting is left to [`TraceWithdrawal`].
pub struct TraceRetention {
    index: Arc<dyn TraceIndex>,
    finder: Arc<dyn ExpiredTraceFinder>,
    retention: TimeDelta,
}

impl TraceRetention {
    pub fn new(
        index: Arc<dyn TraceIndex>,
        finder: Arc<dyn ExpiredTraceFinder>,
        retention: TimeDelta,
    ) -> Self {
        Self {
            index,
            finder,
            retention,
        }
    }

    pub async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<RetentionSweep> {
        let cutoff = now - self.retention;
        let expired = self.index.request_deletion_before(cutoff).await?.len();
        let found = self.finder.find_traces_before(cutoff).await;
        match &found {
            Some(found) => self.index.record_expired_traces(found).await?,
            None => tracing::warn!("tracing.retention_search_deferred"),
        }
        let found = found.map(|found| found.len());
        tracing::info!(expired, ?found, "tracing.retention_swept");
        Ok(RetentionSweep { expired, found })
    }
}
