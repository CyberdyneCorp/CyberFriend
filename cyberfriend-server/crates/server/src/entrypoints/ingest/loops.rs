//! The jobs of ingest, each a loop that survives its own failures because none may take the others
//! down.
//!
//! Every one publishes its progress on the health endpoint. A job that died looks exactly like a
//! quiet server from outside, so a number that stops moving is the only way to tell.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{
    names::{MAX_NAMED_PER_RUN, PeopleNames, UserDirectory, name_people},
    source::{DiscordChatSource, Reconciler, reconcile_window},
};
use cyberfriend_core::{
    app::{
        accounts::AccountRecordsRetention,
        asks::{
            state::AskStateService,
            worker::{BacklogExtractionWorker, ExtractionLedger, ExtractionWorker},
        },
        clock::Clock,
        conversation::MemoryRetention,
        erasure::ErasureService,
        ingest::{IngestService, MAX_BACKFILL_PAGES},
        notifications::ObligationNotifier,
        reasoning::tracing::{TraceRetention, TraceWithdrawal},
        scope::{LiveScope, ScopeObserver, ScopeProvider},
    },
    domain::{identity::ChannelRef, messages::Message},
    ports::{
        sources::ChatSource,
        store::{ExtractionContext, PendingExtraction, Store},
    },
};
use futures_util::StreamExt;
use indexmap::IndexMap;
use serde_json::json;
use tokio::{
    sync::{Notify, watch},
    time::sleep,
};

use crate::health::HealthState;

const PLATFORM: &str = "discord";

pub const BACKFILL_INTERVAL: Duration = Duration::from_secs(900);
pub const RECONCILE_INTERVAL: Duration = Duration::from_secs(900);
/// How far back the frequent pass re-reads. Older messages wait for the pass over all history.
pub const RECONCILE_LOOKBACK: TimeDelta = TimeDelta::hours(24);
/// Between passes over everything stored. The first is at the start, so that no deploy or outage,
/// however long, leaves a deleted message searchable. It costs one request per hundred messages.
pub const HISTORY_INTERVAL: Duration = Duration::from_secs(86_400);
pub const WINDOW_BATCH: usize = 500;
const DIRTY_CHANNELS_PER_PASS: usize = 20;
/// Re-forming from exactly the dirty watermark would cut the window that straddles it. Reaching back
/// lets a message that arrives late merge into the window it belongs to.
pub const REWINDOW_LOOKBACK: TimeDelta = TimeDelta::minutes(30);
/// Between passes that found nothing to do.
pub const IDLE: Duration = Duration::from_secs(5);
/// Every transition comes from a reply or a reaction already stored, so nothing is lost by waiting.
pub const ASK_STATE_INTERVAL: Duration = Duration::from_secs(300);
/// With the size of a slice, the whole bound on what reading history costs: extraction is a model
/// call per candidate message.
pub const BACKLOG_EXTRACTION_INTERVAL: Duration = Duration::from_secs(60);
/// Much slower would make the batching window a lie: an obligation cannot be batched before it is
/// queued.
pub const NOTIFICATION_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
pub const TRACE_WITHDRAWAL_INTERVAL: Duration = Duration::from_secs(300);
pub const TRACE_RETENTION_INTERVAL: Duration = Duration::from_secs(86_400);
pub const MEMORY_RETENTION_INTERVAL: Duration = Duration::from_secs(3600);
pub const ERASURE_SWEEP_INTERVAL: Duration = Duration::from_secs(300);
pub const ACCOUNT_CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);

/// Seconds since the epoch, as the health report gives a time.
fn epoch(clock: &Clock) -> f64 {
    clock().timestamp_micros() as f64 / 1e6
}

/// The channels in scope now, in order.
fn channels_in(scope: &dyn ScopeProvider) -> Vec<ChannelRef> {
    let ids = scope.current().into_iter();
    ids.map(|id| ChannelRef::new(PLATFORM, id)).collect()
}

/// The corpus's extraction record, narrowed to the scope in force now.
///
/// The backlog worker takes its channels once, at construction. It would keep paying model calls for
/// a channel an operator removed and never read the history of one they added, so the channels it
/// passes are replaced on every call, not intersected.
pub struct ScopedExtractionLedger {
    inner: Arc<dyn ExtractionLedger>,
    scope: Arc<dyn ScopeProvider>,
}

impl ScopedExtractionLedger {
    pub fn new(inner: Arc<dyn ExtractionLedger>, scope: Arc<dyn ScopeProvider>) -> Self {
        Self { inner, scope }
    }
}

#[async_trait]
impl ExtractionLedger for ScopedExtractionLedger {
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        _channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        let channels = channels_in(&*self.scope);
        self.inner
            .messages_pending_extraction(limit, &channels)
            .await
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        self.inner.record_extraction(entries).await
    }

    /// Unscoped by design: these are the neighbours, in their own channel, of messages already read
    /// under the scope in force.
    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        self.inner.extraction_context(messages, limit).await
    }

    async fn pending_extraction_count(
        &self,
        cap: usize,
        _channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        let channels = channels_in(&*self.scope);
        self.inner.pending_extraction_count(cap, &channels).await
    }
}

/// A scope observer that starts a backfill sweep when a channel is added. A removed one has nothing
/// to fetch.
pub fn wake_on_widening(wake: Arc<Notify>) -> ScopeObserver {
    Box::new(move |change| {
        if !change.added.is_empty() {
            wake.notify_one();
        }
        Ok(())
    })
}

/// Keeps indexing scope current. A refresh never fails: one that cannot read stored configuration
/// keeps the scope in force.
pub async fn scope_loop(scope: Arc<LiveScope>, state: HealthState) {
    loop {
        refresh_scope(&scope, &state).await;
        sleep(scope.interval()).await;
    }
}

pub async fn refresh_scope(scope: &LiveScope, state: &HealthState) {
    scope.refresh().await;
    state.detail("indexing_scope", scope.status());
}

/// Persists what the gateway hands over, as it arrives. Ends when the stream does.
///
/// One message that cannot be stored does not end live capture: reconciliation re-reads recent
/// history and repairs the loss.
pub async fn live_loop(
    source: Arc<DiscordChatSource>,
    service: Arc<IngestService>,
    state: HealthState,
    extraction: Option<Arc<ExtractionWorker>>,
    clock: Clock,
) {
    let mut messages = source.stream();
    while let Some(message) = messages.next().await {
        match service.capture(&message).await {
            Ok(true) => {
                let now = epoch(&clock);
                state.update(|report| report.last_message_ingested_at = Some(now));
                // After the capture and only on success: an ask row points at the message row. This
                // neither waits nor fails, so a backlogged extractor costs asks, never messages.
                if let Some(worker) = &extraction {
                    worker.submit(message);
                }
            }
            Ok(false) => {}
            Err(error) => {
                let message_id = message.platform_message_id;
                tracing::error!(message_id, ?error, "ingest.capture_failed");
            }
        }
        state.detail("live_queue", json!(source.pending()));
    }
}

/// When a loop over Discord's channels may start, and what starts its next pass early.
pub struct BackfillPace {
    pub interval: Duration,
    pub ready: watch::Receiver<bool>,
    pub wake: Arc<Notify>,
}

/// Waits for the gateway. False when it can no longer come up.
async fn gateway_is_ready(ready: &mut watch::Receiver<bool>) -> bool {
    ready.wait_for(|is_ready| *is_ready).await.is_ok()
}

/// Imports history, once the gateway can answer questions about channels.
///
/// Channel lookups read what the connection has told us, so a sweep that started first would find
/// every channel missing and log a race as if it were a permission failure.
///
/// Scope is read at the start of every sweep, and a widening starts one early: a channel somebody
/// just added would otherwise have no history for a quarter of an hour.
pub async fn backfill_loop(
    service: Arc<IngestService>,
    scope: Arc<dyn ScopeProvider>,
    state: HealthState,
    mut pace: BackfillPace,
    clock: Clock,
) {
    if !gateway_is_ready(&mut pace.ready).await {
        return;
    }
    let mut completed = epoch(&clock);
    loop {
        let lag = epoch(&clock) - completed;
        state.update(|report| report.backfill_lag_seconds = Some(lag));
        for channel in channels_in(&*scope) {
            match service.backfill_channel(&channel, MAX_BACKFILL_PAGES).await {
                Ok(0) => {}
                Ok(imported) => tracing::info!(%channel, imported, "backfill.channel"),
                // The cursor only advances after a page is written, so the next sweep resumes
                // exactly where this one stopped.
                Err(error) => tracing::error!(%channel, ?error, "backfill.failed"),
            }
        }
        completed = epoch(&clock);
        state.update(|report| report.backfill_lag_seconds = Some(0.0));
        // A change of scope during a sweep is remembered, and starts the next one at once.
        tokio::select! {
            () = sleep(pace.interval) => {}
            () = pace.wake.notified() => {}
        }
    }
}

/// Repairs what happened while nobody was listening. The first pass is before the first wait: the
/// moment a process starts is exactly when the events it missed are waiting to be found.
pub async fn reconcile_loop(
    reconciler: Reconciler,
    scope: Arc<dyn ScopeProvider>,
    interval: Duration,
    mut ready: watch::Receiver<bool>,
    clock: Clock,
) {
    if !gateway_is_ready(&mut ready).await {
        return;
    }
    loop {
        let since = reconcile_window(RECONCILE_LOOKBACK, clock());
        for channel in channels_in(&*scope) {
            if let Err(error) = reconciler.reconcile(&channel, since).await {
                tracing::error!(%channel, ?error, "reconcile.failed");
            }
        }
        sleep(interval).await;
    }
}

/// [`reconcile_loop`] for messages of any age.
pub async fn history_loop(
    reconciler: Reconciler,
    scope: Arc<dyn ScopeProvider>,
    interval: Duration,
    mut ready: watch::Receiver<bool>,
) {
    if !gateway_is_ready(&mut ready).await {
        return;
    }
    loop {
        for channel in channels_in(&*scope) {
            match reconciler.reconcile_history(&channel).await {
                Ok(report) => tracing::info!(%channel, ?report, "reconcile.history"),
                Err(error) => tracing::error!(%channel, ?error, "reconcile.failed"),
            }
        }
        sleep(interval).await;
    }
}

/// Names the people stored under their account id, once the members are known. A question by name
/// could never find them otherwise.
pub async fn name_people_when_ready(
    client: Arc<dyn UserDirectory>,
    store: Arc<dyn PeopleNames>,
    guild_id: i64,
    mut ready: watch::Receiver<bool>,
) {
    if gateway_is_ready(&mut ready).await {
        name_people(&*client, &*store, guild_id, MAX_NAMED_PER_RUN).await;
    }
}

/// Re-forms the windows of every channel marked dirty, and returns how many windows that made.
///
/// Driven by a watermark per channel. "This message has no window" could fire only once per message,
/// and an edited one would keep the text from before the edit for ever.
pub async fn rebuild_pending_windows(
    service: &IngestService,
    store: &dyn Store,
    batch: usize,
) -> anyhow::Result<u64> {
    let mut rebuilt = 0;
    for dirty in store.dirty_channels(DIRTY_CHANNELS_PER_PASS).await? {
        if service.is_indexed(&dirty.channel) {
            let since = dirty.since - REWINDOW_LOOKBACK;
            rebuilt += service.rewindow(&dirty.channel, since).await?;
        }
        // Only for the generation read above: a change that arrived during the rebuild leaves the
        // mark in place for the next pass.
        store
            .clear_windows_dirty(&dirty.channel, dirty.generation)
            .await?;
    }
    if rebuilt > 0 {
        return Ok(rebuilt);
    }
    // For rows that predate the watermark.
    let mut by_channel: IndexMap<ChannelRef, Vec<Message>> = IndexMap::new();
    for message in store.messages_without_window(batch).await? {
        let channel = message.channel.clone();
        by_channel.entry(channel).or_default().push(message);
    }
    for (channel, messages) in by_channel {
        rebuilt += service.rebuild_windows(&channel, &messages).await?;
    }
    Ok(rebuilt)
}

pub async fn window_loop(service: Arc<IngestService>, store: Arc<dyn Store>) {
    loop {
        let pass = rebuild_pending_windows(&service, &*store, WINDOW_BATCH).await;
        let rebuilt = pass.unwrap_or_else(|error| {
            tracing::error!(?error, "windows.rebuild_failed");
            0
        });
        if rebuilt == 0 {
            sleep(IDLE).await;
        }
    }
}

/// Extracts asks from captured conversation. The worker absorbs a batch that fails.
pub async fn extraction_loop(worker: Arc<ExtractionWorker>, state: HealthState, idle: Duration) {
    loop {
        let done = worker.run_once().await;
        // On every pass, so that a stalled extractor shows as a queue that does not drain.
        state.detail("asks_extraction", worker.progress().as_json());
        if done == 0 {
            sleep(idle).await;
        }
    }
}

/// Extracts asks from history the gateway never streamed to us.
///
/// Waits after every pass, busy or idle. Flat out it would drain a year of archive in an afternoon,
/// and bill for every message of it.
pub async fn backlog_extraction_loop(
    worker: BacklogExtractionWorker,
    state: HealthState,
    interval: Duration,
) {
    loop {
        // The marks are in the corpus, so nothing a failed pass did is lost by trying again.
        if let Err(error) = worker.run_once().await {
            tracing::error!(?error, "asks.backlog_pass_failed");
        }
        state.detail("asks_backlog", worker.progress().as_json());
        sleep(interval).await;
    }
}

/// Ages and closes asks from events that were observed, never from judgement. Without it "what do I
/// need to do" keeps reporting work that was finished weeks ago.
pub async fn ask_state_loop(
    asks: Arc<AskStateService>,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        match asks.refresh(clock()).await {
            Ok(refreshed) => state.detail(
                "asks_state",
                json!({
                    "answered_by_reply": refreshed.answered_by_reply,
                    "answered_by_reaction": refreshed.answered_by_reaction,
                    "marked_stale": refreshed.marked_stale,
                    "last_run_at": epoch(&clock),
                }),
            ),
            // State is derived, so a failed pass costs freshness rather than data.
            Err(error) => tracing::error!(?error, "asks.state_refresh_failed"),
        }
        sleep(interval).await;
    }
}

/// Queues notifications for obligations addressed to one person. The bot sends them: this process
/// messages nobody.
pub async fn notification_sweep_loop(
    notifier: ObligationNotifier,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        match notifier.sweep(clock()).await {
            Ok(mut swept) => {
                swept.last_run_at = Some(epoch(&clock));
                state.detail("notifications", swept.as_json());
            }
            // The queue is derived from the asks, so the next pass finds exactly the same rows.
            Err(error) => tracing::error!(?error, "notifications.sweep_failed"),
        }
        sleep(interval).await;
    }
}

/// Retries trace deletions that the destination has not confirmed.
///
/// Woken the moment the traces of a deleted message are marked. This is the only deleter, for an
/// opt-out too, which the console marks and never sends.
pub async fn trace_withdrawal_loop(
    withdrawal: Arc<TraceWithdrawal>,
    state: HealthState,
    interval: Duration,
    wake: Arc<Notify>,
    clock: Clock,
) {
    loop {
        if let Err(error) = trace_withdrawal_pass(&withdrawal, &state, &clock).await {
            tracing::error!(?error, "tracing.withdrawal_sweep_failed");
        }
        tokio::select! {
            () = sleep(interval) => {}
            () = wake.notified() => {}
        }
    }
}

/// Searches Langfuse for people who opted out, then deletes what is pending, in that order so that
/// what the search finds goes in the same pass. All of it, not one batch: a retention backlog must
/// not queue an opt-out behind it.
pub async fn trace_withdrawal_pass(
    withdrawal: &TraceWithdrawal,
    state: &HealthState,
    clock: &Clock,
) -> anyhow::Result<()> {
    withdrawal.mark_deleted_messages().await?;
    let found = withdrawal.search_askers().await?;
    let withdrawn = withdrawal.drain_pending().await?;
    if found > 0 || withdrawn > 0 {
        let last_run_at = epoch(clock);
        state.detail(
            "trace_withdrawal",
            json!({"found": found, "withdrawn": withdrawn, "last_run_at": last_run_at}),
        );
    }
    Ok(())
}

/// Marks this application's traces past retention; the withdrawal loop deletes them. A self-hosted
/// Langfuse keeps traces for ever, so nothing else makes "kept for 90 days" true.
pub async fn trace_retention_loop(
    retention: TraceRetention,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        if let Err(error) = trace_retention_pass(&retention, &state, &clock).await {
            tracing::error!(?error, "tracing.retention_failed");
        }
        sleep(interval).await;
    }
}

pub async fn trace_retention_pass(
    retention: &TraceRetention,
    state: &HealthState,
    clock: &Clock,
) -> anyhow::Result<()> {
    let swept = retention.sweep(clock()).await?;
    let last_run_at = epoch(clock);
    state.detail(
        "trace_retention",
        json!({"expired": swept.expired, "found": swept.found, "last_run_at": last_run_at}),
    );
    Ok(())
}

/// Deletes what people asked the assistant once it is past retention. Runs here because this is the
/// process that runs sweeps.
pub async fn memory_retention_loop(
    retention: MemoryRetention,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        match retention.sweep(clock()).await {
            Ok(purged) => state.detail(
                "memory_retention",
                json!({
                    "turns": purged.turns,
                    "summaries": purged.summaries,
                    "last_run_at": epoch(&clock),
                }),
            ),
            Err(error) => tracing::error!(?error, "memory.retention_failed"),
        }
        sleep(interval).await;
    }
}

/// Deletes account requests past their thirty days and link codes past their one.
pub async fn account_cleanup_loop(
    retention: AccountRecordsRetention,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        match retention.sweep(clock()).await {
            Ok(cleaned) => state.detail(
                "account_cleanup",
                json!({
                    "requests": cleaned.requests,
                    "codes": cleaned.codes,
                    "last_run_at": epoch(&clock),
                }),
            ),
            Err(error) => tracing::error!(?error, "accounts.cleanup_failed"),
        }
        sleep(interval).await;
    }
}

/// Finishes `/privacy` erasures the bot started and did not finish. A deploy in the middle of one
/// leaves the request open at the last step that finished.
pub async fn erasure_sweep_loop(
    erasure: ErasureService,
    state: HealthState,
    interval: Duration,
    clock: Clock,
) {
    loop {
        if let Err(error) = erasure_sweep_pass(&erasure, &state, clock()).await {
            tracing::error!(?error, "erasure.sweep_failed");
        }
        sleep(interval).await;
    }
}

pub async fn erasure_sweep_pass(
    erasure: &ErasureService,
    state: &HealthState,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let finished = erasure.resume_stalled().await?;
    if finished > 0 {
        let last_run_at = now.timestamp_micros() as f64 / 1e6;
        state.detail(
            "erasure",
            json!({"finished": finished, "last_run_at": last_run_at}),
        );
    }
    Ok(())
}
