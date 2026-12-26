//! The standing extraction pass, and what it reports about itself.
//!
//! Extraction runs on ingest rather than on query, so something has to feed it continuously:
//! captured messages are submitted as they are persisted, buffered per channel into a window-sized
//! batch, and handed to [`ExtractionService`], which pays for a model call only on the messages
//! carrying a plausible addressee.
//!
//! Three properties matter more here than the mechanism.
//!
//! *It cannot block capture.* `submit` neither waits nor fails. A queue that filled up must cost
//! extractions, never ingestion: the corpus is the thing that cannot be rebuilt.
//!
//! *It cannot die.* A worker that stops on one bad batch stops extracting entirely, and nobody
//! notices, because the answer to "what did people ask me" is a plausible "nothing outstanding".
//!
//! *It has to say how it is doing.* A stalled extractor looks identical to a quiet server from the
//! outside, so its counters are published on the health endpoint.
//!
//! [`BacklogExtractionWorker`] is the other half, because the queue above can only hold what
//! arrived live. It reads what backfill imported back out of the corpus, extracts it through the
//! same worker, and records what it has read so that neither pass pays for the other's work.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{
    candidates::CONTEXT_MESSAGES,
    extraction::{ExtractionReport, ExtractionService},
    resolution::ObservedDirectory,
};
use crate::{
    domain::{identity::ChannelRef, messages::Message},
    ports::store::{ExtractionContext, PendingExtraction, Store},
};

/// The corpus's record of what extraction has already read.
///
/// Narrower than [`Store`] on purpose: this pass may read messages back and say it has read them,
/// and nothing else. The methods are the store's, where they are described.
#[async_trait]
pub trait ExtractionLedger: Send + Sync {
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>>;

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64>;

    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext>;

    async fn pending_extraction_count(
        &self,
        cap: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64>;
}

#[async_trait]
impl<S: Store> ExtractionLedger for S {
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        Store::messages_pending_extraction(self, limit, channels).await
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        Store::record_extraction(self, entries).await
    }

    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        Store::extraction_context(self, messages, limit).await
    }

    async fn pending_extraction_count(
        &self,
        cap: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        Store::pending_extraction_count(self, cap, channels).await
    }
}

/// Messages buffered per channel before the batch is handed to extraction. Roughly a window: enough
/// preceding conversation for the model to tell a follow-up from an opener, small enough that a
/// quiet channel is not held hostage by a busy one.
pub const WINDOW_MESSAGES: usize = 20;

/// How long a partial batch waits for the messages that would fill it. Without this, the last few
/// messages of every conversation would sit in memory until the next one started.
pub const FLUSH_AFTER: Duration = Duration::from_secs(30);

/// Reached only if extraction is slower than traffic for a sustained period, in which case dropping
/// the newest submissions is the honest failure: it is visible in `dropped`, and the alternative is
/// an unbounded buffer that ends the process.
pub const MAX_QUEUED: usize = 5_000;

/// Messages kept per channel after a flush, as reply parents for the next batch. Small: this is
/// memory held for every active channel.
const CARRIED_MESSAGES: usize = 10;

/// What the pass has done, for the health endpoint.
///
/// `last_flush_at` is the field that makes a stall visible: a queue that is not empty while this
/// stops advancing is a worker that has stopped, which no count of extracted asks would show.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExtractionProgress {
    pub queued: usize,
    pub buffered: usize,
    pub dropped: u64,
    pub windows: u64,
    pub candidates: u64,
    pub extracted: u64,
    pub recorded: u64,
    pub failed: u64,
    pub decisions: u64,
    pub decisions_failed: u64,
    pub batches_failed: u64,
    /// Seconds since the epoch.
    pub last_flush_at: Option<f64>,
}

impl ExtractionProgress {
    pub fn as_json(&self) -> Value {
        json!({
            "queued": self.queued,
            "buffered": self.buffered,
            "dropped": self.dropped,
            "windows": self.windows,
            "candidates": self.candidates,
            "extracted": self.extracted,
            "recorded": self.recorded,
            "failed": self.failed,
            "decisions": self.decisions,
            "decisions_failed": self.decisions_failed,
            "batches_failed": self.batches_failed,
            "last_flush_at": self.last_flush_at,
        })
    }

    fn add(&mut self, report: &ExtractionReport) {
        self.windows += 1;
        self.candidates += report.candidates;
        self.extracted += report.extracted;
        self.recorded += report.recorded;
        self.failed += report.failed;
        self.decisions += report.decisions;
        self.decisions_failed += report.decisions_failed;
        self.last_flush_at = Some(seconds_since_epoch());
    }
}

fn seconds_since_epoch() -> f64 {
    Utc::now().timestamp_micros() as f64 / 1e6
}

/// One channel's pending messages, and the tail of the last batch.
///
/// The carried tail is passed as reply *parents* rather than prepended to the batch: a message that
/// has already been through extraction must not be charged for a second time, but an ask replying to
/// it still has to be able to resolve who it was addressed to.
struct Buffer {
    pending: Vec<Message>,
    carried: Vec<Message>,
    opened_at: Instant,
}

impl Buffer {
    fn opened(at: Instant) -> Self {
        Self {
            pending: Vec::new(),
            carried: Vec::new(),
            opened_at: at,
        }
    }

    /// Keeps the last messages of `batch`, or of what came before it.
    fn carry(&mut self, batch: &[Message]) {
        self.carried.extend_from_slice(batch);
        let surplus = self.carried.len().saturating_sub(CARRIED_MESSAGES);
        self.carried.drain(..surplus);
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Message>,
    buffers: IndexMap<ChannelRef, Buffer>,
    progress: ExtractionProgress,
}

/// Turns captured messages into extracted asks, continuously.
pub struct ExtractionWorker {
    extraction: ExtractionService,
    window_messages: usize,
    flush_after: Duration,
    max_queued: usize,
    directory: Option<Arc<ObservedDirectory>>,
    ledger: Option<Arc<dyn ExtractionLedger>>,
    state: Mutex<State>,
}

impl ExtractionWorker {
    pub fn new(extraction: ExtractionService) -> Self {
        Self {
            extraction,
            window_messages: WINDOW_MESSAGES,
            flush_after: FLUSH_AFTER,
            max_queued: MAX_QUEUED,
            directory: None,
            ledger: None,
            state: Mutex::default(),
        }
    }

    pub fn with_window_messages(mut self, window_messages: usize) -> Self {
        self.window_messages = window_messages;
        self
    }

    pub fn with_flush_after(mut self, flush_after: Duration) -> Self {
        self.flush_after = flush_after;
        self
    }

    pub fn with_max_queued(mut self, max_queued: usize) -> Self {
        self.max_queued = max_queued;
        self
    }

    /// The directory that learns who people are from what this worker sees: the names an ask can
    /// refer to are the names of the people talking.
    pub fn with_directory(mut self, directory: Arc<ObservedDirectory>) -> Self {
        self.directory = Some(directory);
        self
    }

    /// Marks what this pass extracts, so the backlog pass does not repeat it.
    ///
    /// Without a ledger it records nothing, and the backlog pass eventually reads those messages
    /// again. Forgetting this costs model calls, never asks.
    pub fn records_through(mut self, ledger: Arc<dyn ExtractionLedger>) -> Self {
        self.ledger = Some(ledger);
        self
    }

    // --- the ingest side -------------------------------------------------

    /// Offers a freshly captured message; false when the queue is full.
    ///
    /// Called from the live loop immediately after the message is persisted, because an ask row
    /// references the message row.
    pub fn submit(&self, message: Message) -> bool {
        // Learned from every captured message, not only from the ones extraction pays for: somebody
        // who never triggers a candidate can still be the person a later ask names.
        self.observe(&message);
        let mut state = self.state();
        if state.queue.len() < self.max_queued {
            state.queue.push_back(message);
            return true;
        }
        state.progress.dropped += 1;
        // Warned every time rather than once: a full queue means asks are being lost right now.
        tracing::warn!(
            message_id = message.platform_message_id,
            dropped = state.progress.dropped,
            "asks.extraction_queue_full"
        );
        false
    }

    /// A snapshot, with the live queue depth folded in.
    pub fn progress(&self) -> ExtractionProgress {
        let state = self.state();
        ExtractionProgress {
            queued: state.queue.len(),
            buffered: state.buffers.values().map(|b| b.pending.len()).sum(),
            ..state.progress
        }
    }

    // --- the worker side -------------------------------------------------

    /// Drains what has arrived and extracts from every batch that is ready.
    ///
    /// Returns the number of messages extracted from, so a caller can tell a busy pass from an idle
    /// one and sleep accordingly.
    pub async fn run_once(&self) -> usize {
        let now = Instant::now();
        self.flush_where(now, |buffer| {
            buffer.pending.len() >= self.window_messages
                || now - buffer.opened_at >= self.flush_after
        })
        .await
    }

    /// Extracts from every buffered batch, ready or not.
    pub async fn flush_all(&self) -> usize {
        self.flush_where(Instant::now(), |_| true).await
    }

    async fn flush_where(&self, now: Instant, ready: impl Fn(&Buffer) -> bool) -> usize {
        self.drain(now);
        let channels: Vec<_> = self.state().buffers.keys().cloned().collect();
        let mut done = 0;
        for channel in channels {
            if let Some((batch, parents)) = self.take_batch(&channel, now, &ready) {
                done += self.flush(&channel, &batch, parents).await;
            }
        }
        done
    }

    /// Moves the queue into the channels' buffers.
    fn drain(&self, now: Instant) {
        let mut state = self.state();
        while let Some(message) = state.queue.pop_front() {
            let buffer = state
                .buffers
                .entry(message.channel.clone())
                .or_insert_with(|| Buffer::opened(now));
            if buffer.pending.is_empty() {
                buffer.opened_at = now;
            }
            buffer.pending.push(message);
        }
    }

    /// The channel's pending messages and the parents they may reply to, if they are ready.
    fn take_batch(
        &self,
        channel: &ChannelRef,
        now: Instant,
        ready: impl Fn(&Buffer) -> bool,
    ) -> Option<(Vec<Message>, ExtractionContext)> {
        let mut state = self.state();
        let buffer = state.buffers.get_mut(channel)?;
        if buffer.pending.is_empty() || !ready(buffer) {
            return None;
        }
        buffer.opened_at = now;
        let batch = std::mem::take(&mut buffer.pending);
        let parents = buffer.carried.iter();
        let around = ExtractionContext {
            parents: parents
                .map(|m| (m.platform_message_id, m.clone()))
                .collect(),
            ..ExtractionContext::default()
        };
        Some((batch, around))
    }

    async fn flush(
        &self,
        channel: &ChannelRef,
        batch: &[Message],
        around: ExtractionContext,
    ) -> usize {
        if !self.extract_batch(batch, &around).await {
            return 0;
        }
        if let Some(buffer) = self.state().buffers.get_mut(channel) {
            buffer.carry(batch);
        }
        self.mark_extracted(batch).await;
        batch.len()
    }

    /// Extracts from one batch, absorbing its failure. True if it ran.
    ///
    /// Public because history does not arrive through the queue. The backlog pass has to extract the
    /// messages it reads the same way: same service, same counters, same refusal to let one bad
    /// batch end the pass.
    pub async fn extract_batch(&self, messages: &[Message], around: &ExtractionContext) -> bool {
        let Some(first) = messages.first() else {
            return false;
        };
        // Backfilled authors are names an ask can refer to exactly as much as live ones are.
        // Idempotent, so a live batch observed at submit and again here costs nothing.
        messages.iter().for_each(|message| self.observe(message));

        match self.extraction.extract_window(messages, around).await {
            Ok(report) => {
                self.state().progress.add(&report);
                true
            }
            Err(error) => {
                // The messages are already persisted, so nothing is lost that a later re-extraction
                // could not recover; what would be lost is every *other* channel's extraction.
                tracing::error!(channel = %first.channel, ?error, "asks.extraction_batch_failed");
                self.state().progress.batches_failed += 1;
                false
            }
        }
    }

    /// Records a live batch as read, with no generation to record it at.
    ///
    /// The live pass is handed messages rather than reading rows, so the store stamps whatever
    /// revision is current. A failure is absorbed: the backlog pass then extracts these messages
    /// again, which is money, while failing would cost every other channel in this pass.
    async fn mark_extracted(&self, batch: &[Message]) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let read = |message: &Message| PendingExtraction {
            message: message.clone(),
            generation: None,
        };
        let entries: Vec<_> = batch.iter().map(read).collect();
        if let Err(error) = ledger.record_extraction(&entries).await {
            tracing::error!(count = batch.len(), ?error, "asks.extraction_mark_failed");
        }
    }

    fn observe(&self, message: &Message) {
        if let Some(directory) = &self.directory {
            directory.observe(message);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Messages one backlog pass may read. Together with the interval its loop sleeps, this *is* the
/// rate: a pass that swallowed a year of history in one go would spend a month's budget in a minute
/// and starve the live pass of the same endpoint while it did.
pub const BACKLOG_MESSAGES_PER_PASS: usize = 100;

/// How far the backlog is counted for the health endpoint. "1000+" says "still draining" as usefully
/// as the true number, which is a scan of every pending row in the corpus.
pub const BACKLOG_COUNT_CAP: usize = 1_000;

/// What the backlog pass has done, and how much of it is left.
///
/// `pending` is the half that makes a stall legible: counters that only ever rise cannot say whether
/// the pass is keeping up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BacklogProgress {
    pub pending: i64,
    pub pending_capped: bool,
    pub batches: u64,
    pub batches_failed: u64,
    pub messages: u64,
    pub recorded: u64,
    /// Seconds since the epoch.
    pub last_pass_at: Option<f64>,
}

impl BacklogProgress {
    pub fn as_json(&self) -> Value {
        json!({
            "pending": self.pending,
            "pending_capped": self.pending_capped,
            "batches": self.batches,
            "batches_failed": self.batches_failed,
            "messages": self.messages,
            "recorded": self.recorded,
            "last_pass_at": self.last_pass_at,
        })
    }
}

/// How much one backlog pass reads, and in what portions.
#[derive(Clone, Copy, Debug)]
pub struct BacklogLimits {
    pub messages_per_pass: usize,
    pub batch_messages: usize,
    pub count_cap: usize,
    pub context_messages: usize,
}

impl Default for BacklogLimits {
    fn default() -> Self {
        Self {
            messages_per_pass: BACKLOG_MESSAGES_PER_PASS,
            batch_messages: WINDOW_MESSAGES,
            count_cap: BACKLOG_COUNT_CAP,
            context_messages: CONTEXT_MESSAGES,
        }
    }
}

/// Extracts asks from the history the gateway never streamed to us.
///
/// The corpus itself is the queue. A message is pending until the revision that was read is recorded
/// against it, which means the backlog survives a restart, drains in the order it becomes
/// answerable, and cannot be re-extracted because somebody redeployed.
///
/// It extracts through the live worker rather than beside it, deliberately: a second extraction path
/// assembled separately is a second set of rules about what an ask is.
pub struct BacklogExtractionWorker {
    worker: Arc<ExtractionWorker>,
    ledger: Arc<dyn ExtractionLedger>,
    channels: Vec<ChannelRef>,
    limits: BacklogLimits,
    progress: Mutex<BacklogProgress>,
}

impl BacklogExtractionWorker {
    pub fn new(worker: Arc<ExtractionWorker>, ledger: Arc<dyn ExtractionLedger>) -> Self {
        Self {
            worker,
            ledger,
            channels: Vec::new(),
            limits: BacklogLimits::default(),
            progress: Mutex::default(),
        }
    }

    /// Indexing scope, passed in rather than read from the corpus, which records that a channel was
    /// once indexed and never unsets it: a channel removed from scope would go on being read and
    /// paid for on every pass.
    pub fn with_channels(mut self, channels: Vec<ChannelRef>) -> Self {
        self.channels = channels;
        self
    }

    pub fn with_limits(mut self, limits: BacklogLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn progress(&self) -> BacklogProgress {
        *self.counters()
    }

    /// Reads one bounded slice of the backlog and extracts from it.
    ///
    /// Returns the number of messages extracted, though the loop around this sleeps either way,
    /// because the interval is half of the rate bound. Fails only when the backlog cannot be read.
    pub async fn run_once(&self) -> anyhow::Result<usize> {
        let limit = self.limits.messages_per_pass;
        let pending = self
            .ledger
            .messages_pending_extraction(limit, &self.channels)
            .await?;
        if pending.is_empty() {
            // Not worth counting: this is what happens forever on a server that stopped talking.
            let mut progress = self.counters();
            progress.pending = 0;
            progress.pending_capped = false;
            progress.last_pass_at = Some(seconds_since_epoch());
            return Ok(0);
        }

        let mut done = 0;
        for entries in by_channel(pending) {
            done += self.extract_channel(entries).await;
        }
        self.measure_backlog().await;
        self.counters().last_pass_at = Some(seconds_since_epoch());
        Ok(done)
    }

    /// Extracts one channel's slice, oldest first, in window-sized batches.
    async fn extract_channel(&self, mut entries: Vec<PendingExtraction>) -> usize {
        entries.sort_by_key(|entry| (entry.message.created_at, entry.message.platform_message_id));
        // Everything read this pass can be a reply parent for everything else in it, which is how a
        // backfilled "can you handle it" that replies to a message three batches earlier still
        // resolves to the person it was said to.
        let messages: Vec<_> = entries.iter().map(|entry| entry.message.clone()).collect();

        let mut done = 0;
        for chunk in entries.chunks(self.limits.batch_messages) {
            done += self.extract_chunk(chunk, &messages).await;
        }
        done
    }

    async fn extract_chunk(&self, chunk: &[PendingExtraction], channel: &[Message]) -> usize {
        let messages: Vec<_> = chunk.iter().map(|entry| entry.message.clone()).collect();
        if !self.extract(&messages, channel).await {
            // Left unrecorded on purpose: an unrecorded message is one the next pass reads again, so
            // a batch that failed on a transient error costs a retry rather than a hole in the
            // obligations nobody would ever see.
            self.counters().batches_failed += 1;
            return 0;
        }
        let recorded = self.record(chunk).await;
        let mut progress = self.counters();
        progress.batches += 1;
        progress.messages += chunk.len() as u64;
        progress.recorded += recorded;
        chunk.len()
    }

    /// Extracts a chunk with the corpus's conversation around it. True if it ran.
    ///
    /// A chunk is contiguous history after a backfill but a lone message after an edit. Extracting
    /// it without its conversation is worse than not extracting it: the re-run replaces the
    /// message's decisions, and a conclusion read without the proposal it settled reads as no
    /// decision at all.
    async fn extract(&self, messages: &[Message], channel: &[Message]) -> bool {
        let limit = self.limits.context_messages;
        match self.ledger.extraction_context(messages, limit).await {
            Ok(mut around) => {
                for parent in channel {
                    let id = parent.platform_message_id;
                    around.parents.entry(id).or_insert_with(|| parent.clone());
                }
                self.worker.extract_batch(messages, &around).await
            }
            Err(error) => {
                tracing::error!(
                    count = messages.len(),
                    ?error,
                    "asks.backlog_context_failed"
                );
                false
            }
        }
    }

    /// Marks the chunk read, at the revisions that were read.
    ///
    /// A store that cannot take the mark costs a repeated extraction later, while failing here would
    /// end this pass and every channel left in it.
    async fn record(&self, chunk: &[PendingExtraction]) -> u64 {
        let recorded = self.ledger.record_extraction(chunk).await;
        recorded.unwrap_or_else(|error| {
            tracing::error!(count = chunk.len(), ?error, "asks.backlog_record_failed");
            0
        })
    }

    /// A health figure, so its failure must not cost the work that was done in this pass.
    async fn measure_backlog(&self) {
        let cap = self.limits.count_cap;
        match self
            .ledger
            .pending_extraction_count(cap, &self.channels)
            .await
        {
            Ok(depth) => {
                let mut progress = self.counters();
                progress.pending = depth;
                progress.pending_capped = usize::try_from(depth).is_ok_and(|depth| depth >= cap);
            }
            Err(error) => tracing::error!(?error, "asks.backlog_count_failed"),
        }
    }

    fn counters(&self) -> MutexGuard<'_, BacklogProgress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One group per channel, because a window is a conversation in one room.
fn by_channel(pending: Vec<PendingExtraction>) -> Vec<Vec<PendingExtraction>> {
    let mut grouped: IndexMap<ChannelRef, Vec<PendingExtraction>> = IndexMap::new();
    for entry in pending {
        let channel = entry.message.channel.clone();
        grouped.entry(channel).or_default().push(entry);
    }
    grouped.into_values().collect()
}
