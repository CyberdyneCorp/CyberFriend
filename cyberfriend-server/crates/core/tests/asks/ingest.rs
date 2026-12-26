//! Ingestion: scope, idempotence, resumability, tombstones.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        ingest::{
            DecisionSink, Deletion, EmbeddingWorker, IngestService, MAX_BACKFILL_PAGES, Rewinder,
        },
        scope::StaticScope,
        windowing::WindowBuilder,
    },
    domain::{
        identity::ChannelRef,
        messages::{Message, Window},
    },
    testing::{
        Shared,
        builders::{alice, open_channel, private_channel},
        chat_source::FakeSource,
        embeddings::FakeEmbeddings,
        store::FakeStore,
    },
};

/// The one channel in scope.
fn indexed() -> ChannelRef {
    open_channel()
}

fn unindexed() -> ChannelRef {
    private_channel()
}

fn at(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 13, 0, 0, 0).unwrap() + TimeDelta::minutes(minutes)
}

fn msg(id: i64) -> Message {
    Message::new(id, indexed(), alice(), "hi", at(id))
}

fn elsewhere(id: i64) -> Message {
    Message {
        channel: unindexed(),
        ..msg(id)
    }
}

struct Ingest {
    service: IngestService,
    store: Arc<FakeStore>,
    source: Arc<FakeSource>,
}

impl Ingest {
    fn over(source: FakeSource) -> Self {
        let (store, source) = (Arc::new(FakeStore::default()), Arc::new(source));
        let scope = StaticScope::new([indexed().platform_channel_id]);
        let windows = WindowBuilder::default();
        let service = IngestService::new(source.clone(), store.clone(), windows, Arc::new(scope))
            .with_page_size(3);
        Self {
            service,
            store,
            source,
        }
    }

    fn of(history: impl IntoIterator<Item = Message>) -> Self {
        Self::over(FakeSource::holding(history.into_iter().collect()))
    }

    /// Every id stored, in order.
    fn stored(&self) -> Vec<i64> {
        self.store.messages.lock().keys().copied().collect()
    }

    async fn backfill(&self) -> u64 {
        let channel = indexed();
        let imported = self.service.backfill_channel(&channel, MAX_BACKFILL_PAGES);
        imported.await.unwrap()
    }
}

// --- scope ------------------------------------------------------------------

#[tokio::test]
async fn message_in_scope_is_stored() {
    let ingest = Ingest::of([]);
    assert!(ingest.service.capture(&msg(1)).await.unwrap());
    assert_eq!(ingest.stored(), [1]);
}

/// Indexing is opt-in; out-of-scope content must never be persisted.
#[tokio::test]
async fn message_out_of_scope_is_not_stored() {
    let ingest = Ingest::of([]);
    assert!(!ingest.service.capture(&elsewhere(1)).await.unwrap());
    assert!(ingest.stored().is_empty());
}

#[tokio::test]
async fn channel_leaving_scope_is_purged() {
    let ingest = Ingest::of([]);
    let channels = [indexed(), unindexed()];
    let removed = ingest.service.purge_unindexed(&channels);
    assert_eq!(removed.await.unwrap(), 1);
    assert_eq!(ingest.store.purged.get(), [unindexed()]);
}

// --- idempotence and resumability ------------------------------------------

#[tokio::test]
async fn ingesting_the_same_message_twice_writes_once() {
    let ingest = Ingest::of([]);
    ingest.service.capture(&msg(1)).await.unwrap();
    ingest.service.capture(&msg(1)).await.unwrap();
    assert_eq!(ingest.stored(), [1]);
}

#[tokio::test]
async fn edit_updates_content() {
    let ingest = Ingest::of([]);
    ingest.service.capture(&msg(1)).await.unwrap();
    let edited = Message {
        content: "after".into(),
        edited_at: Some(at(2)),
        ..msg(1)
    };
    ingest.service.handle_edit(&edited).await.unwrap();
    assert_eq!(ingest.store.messages.lock()[&1].content, "after");
}

#[tokio::test]
async fn backfill_imports_all_history_without_duplicates() {
    let ingest = Ingest::of((1..=10).map(msg));
    assert_eq!(ingest.backfill().await, 10);
    assert_eq!(ingest.stored().len(), 10);
}

/// Interrupt mid-channel, restart, and the corpus is still exact.
#[tokio::test]
async fn backfill_resumes_from_its_cursor_without_gaps() {
    let ingest = Ingest::of((1..=10).map(msg));

    ingest.service.backfill_page(&indexed()).await.unwrap(); // one page only, then "crash"
    let partial = ingest.stored().len() as u64;
    assert!((1..10).contains(&partial));

    let resumed = ingest.backfill().await;
    assert_eq!(ingest.stored().len(), 10);
    assert_eq!(resumed + partial, 10, "a message was written twice");
}

#[tokio::test]
async fn backfill_walks_backwards_so_recent_history_lands_first() {
    let ingest = Ingest::of((1..=10).map(msg));
    ingest.service.backfill_page(&indexed()).await.unwrap();
    assert_eq!(ingest.stored(), [8, 9, 10]);
}

#[tokio::test]
async fn backfill_skips_unindexed_channels() {
    let ingest = Ingest::of([elsewhere(1)]);
    let report = ingest.service.backfill_page(&unindexed()).await.unwrap();
    assert!(report.complete);
    assert_eq!(report.imported, 0);
    assert_eq!(ingest.source.calls.get(), 0);
}

// --- windows ----------------------------------------------------------------

#[derive(Default)]
struct FakeRewinder(Shared<Vec<(ChannelRef, DateTime<Utc>)>>);

#[async_trait]
impl Rewinder for FakeRewinder {
    async fn rewindow_channel(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
        _windows: &WindowBuilder,
    ) -> anyhow::Result<u64> {
        self.0.lock().push((channel.clone(), since));
        Ok(4)
    }
}

#[tokio::test]
async fn windows_are_reformed_by_the_store_that_can() {
    let ingest = Ingest::of([]);
    assert_eq!(ingest.service.rewindow(&indexed(), at(1)).await.unwrap(), 0);

    let rewinder = Arc::new(FakeRewinder::default());
    let service = ingest.service.with_rewinder(rewinder.clone());
    assert_eq!(service.rewindow(&indexed(), at(1)).await.unwrap(), 4);
    assert_eq!(rewinder.0.get(), [(indexed(), at(1))]);
}

// --- deletion ---------------------------------------------------------------

#[tokio::test]
async fn delete_tombstones_the_message() {
    let ingest = Ingest::of([]);
    ingest.service.capture(&msg(1)).await.unwrap();
    let deletion = Deletion::default();
    ingest.service.handle_delete(1, &deletion).await.unwrap();
    assert_eq!(ingest.store.tombstoned.get(), [1]);
}

#[derive(Default)]
struct DecisionLog(Shared<Vec<i64>>);

#[async_trait]
impl DecisionSink for DecisionLog {
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64> {
        self.0.lock().push(message_id);
        Ok(1)
    }
}

/// A tombstone fires no cascade, so the decision log is told directly.
#[tokio::test]
async fn delete_withdraws_the_decisions_resting_on_the_message() {
    let decisions = Arc::new(DecisionLog::default());
    let service = Ingest::of([]).service.with_decisions(decisions.clone());
    service
        .handle_delete(1, &Deletion::default())
        .await
        .unwrap();
    assert_eq!(decisions.0.get(), [1]);
}

// --- embeddings -------------------------------------------------------------

fn window(id: i64) -> Window {
    Window {
        channel: indexed(),
        message_ids: vec![1],
        text: "text".into(),
        starts_at: at(0),
        ends_at: at(0),
        thread_id: None,
        window_id: Some(id),
    }
}

#[tokio::test]
async fn embedding_worker_drains_the_backlog() {
    let store = Arc::new(FakeStore::default());
    store.pending_windows.set((1..=3).map(window).collect());
    let worker =
        EmbeddingWorker::new(store.clone(), Arc::new(FakeEmbeddings::default())).with_batch_size(2);

    assert_eq!(worker.run_once().await.unwrap(), 2);
    assert_eq!(worker.run_once().await.unwrap(), 1);
    assert_eq!(worker.run_once().await.unwrap(), 0);
    let embedded: Vec<_> = store.embeddings.lock().keys().copied().collect();
    assert_eq!(embedded, [1, 2, 3]);
}

/// One failed batch is retried after the idle wait, and does not end the worker.
#[tokio::test(start_paused = true)]
async fn the_embedding_loop_outlives_a_failed_batch() {
    let store = Arc::new(FakeStore::default());
    store.pending_windows.set(vec![window(1)]);
    let embeddings = Arc::new(FakeEmbeddings::default());
    embeddings.fail_next.set(true);
    let worker = EmbeddingWorker::new(store.clone(), embeddings);
    let idle = Duration::from_secs(5);
    let task = tokio::spawn(async move { worker.run_forever(idle).await });

    tokio::time::sleep(idle / 2).await;
    assert!(store.embeddings.lock().is_empty());
    tokio::time::sleep(idle).await;
    task.abort();

    assert!(store.embeddings.lock().contains_key(&1));
}

// --- unavailable is not the same as exhausted ------------------------------

/// Marking it complete retires the channel from backfill for good. The question was never answered,
/// so nothing is known about what remains. This is how a cold gateway cache at startup silently
/// emptied the corpus.
#[tokio::test]
async fn an_unavailable_channel_is_not_recorded_as_complete() {
    let ingest = Ingest::over(FakeSource::unavailable());
    let report = ingest.service.backfill_page(&indexed()).await.unwrap();
    assert!(report.unavailable);
    assert!(!report.complete);
    assert_eq!(report.imported, 0);
}

/// The next sweep must start where this one would have.
#[tokio::test]
async fn an_unavailable_sweep_leaves_the_cursor_alone() {
    let ingest = Ingest::over(FakeSource::unavailable());
    assert_eq!(ingest.backfill().await, 0);
    assert!(ingest.store.cursors.get().is_empty());
}

/// Exhaustion is a real answer and must stay distinguishable.
#[tokio::test]
async fn an_empty_page_still_means_complete() {
    let ingest = Ingest::of([]);
    let report = ingest.service.backfill_page(&indexed()).await.unwrap();
    assert!(report.complete);
    assert!(!report.unavailable);
}
