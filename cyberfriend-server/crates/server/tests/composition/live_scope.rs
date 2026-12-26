//! A stored change of the indexing scope reaches the running loops of ingest without a restart. Which
//! scope the assembled process gives them is in `integration/live_scope`.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_adapters::discord::{
    model::ChatMessage,
    source::{DiscordChatSource, HistoryReader, Reconciler, StoredRevisions},
};
use cyberfriend_core::{
    app::{
        asks::worker::ExtractionLedger,
        clock::fixed_clock,
        ingest::IngestService,
        scope::{LiveScope, ScopeProvider},
        windowing::WindowBuilder,
    },
    domain::{identity::ChannelRef, messages::Message},
    ports::store::{ExtractionContext, PendingExtraction},
    testing::{
        Shared, configuration_store::FakeConfigurationStore, scope::FakeScope, store::FakeStore,
    },
};
use cyberfriend_server::{
    composition::starting_settings,
    entrypoints::ingest::loops::{
        BackfillPace, ScopedExtractionLedger, backfill_loop, reconcile_loop, wake_on_widening,
    },
    health::HealthState,
};
use tokio::{
    sync::{Notify, watch},
    time::timeout,
};

use crate::support::{channel, now, settings, variables};

const ENV_CHANNEL: i64 = 100;
const ADDED: i64 = 300;
const OTHER: i64 = 400;

fn live_scope() -> (Arc<LiveScope>, Arc<FakeConfigurationStore>) {
    let store = Arc::new(FakeConfigurationStore::default());
    let environment = [("INDEXED_CHANNEL_IDS", "100")];
    let started = starting_settings(&settings(&environment));
    let scope = LiveScope::from_settings(store.clone(), &started, &variables(&environment));
    (Arc::new(scope), store)
}

/// Channels without a message, and which of them were read.
#[derive(Default)]
struct Reads(Shared<Vec<ChannelRef>>);

#[async_trait]
impl HistoryReader for Reads {
    async fn fetch(
        &self,
        channel: &ChannelRef,
        _: Option<i64>,
        _: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        self.0.lock().push(channel.clone());
        Ok(Vec::new())
    }

    async fn message(&self, _: &ChannelRef, _: i64) -> anyhow::Result<Option<ChatMessage>> {
        Ok(None)
    }
}

impl Reads {
    fn has(&self, id: i64) -> bool {
        self.0.lock().contains(&channel(id))
    }

    /// Waits until the channel is read, while `job` runs.
    async fn until_read(&self, id: i64, job: &mut (impl Future<Output = ()> + Unpin)) {
        let read = async {
            while !self.has(id) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            read = timeout(Duration::from_secs(10), read) => {
                assert!(read.is_ok(), "channel {id} was never read");
            }
            () = job => panic!("the loop ended"),
        }
    }
}

struct Corpus {
    reads: Arc<Reads>,
    source: Arc<DiscordChatSource>,
    store: Arc<FakeStore>,
    service: Arc<IngestService>,
}

fn corpus(scope: Arc<dyn ScopeProvider>) -> Corpus {
    let reads = Arc::new(Reads::default());
    let source = Arc::new(DiscordChatSource::new(reads.clone()));
    let store = Arc::new(FakeStore::default());
    let windows = WindowBuilder::default();
    let service = IngestService::new(source.clone(), store.clone(), windows, scope);
    Corpus {
        reads,
        source,
        store,
        service: Arc::new(service),
    }
}

/// A sweep is an hour away; the new channel is fetched anyway.
#[tokio::test]
async fn backfill_starts_on_a_newly_added_channel_without_waiting_a_sweep() {
    let (scope, stored) = live_scope();
    let corpus = corpus(scope.clone());
    let wake = Arc::new(Notify::new());
    scope.on_change(wake_on_widening(wake.clone()));
    let (_gateway, ready) = watch::channel(true);
    let pace = BackfillPace {
        interval: Duration::from_secs(3600),
        ready,
        wake,
    };
    let mut backfill = Box::pin(backfill_loop(
        corpus.service.clone(),
        scope.clone(),
        HealthState::default(),
        pace,
        fixed_clock(now()),
    ));
    corpus.reads.until_read(ENV_CHANNEL, &mut backfill).await;
    assert!(!corpus.reads.has(ADDED));

    stored.hold_scope(&[ENV_CHANNEL, ADDED]);
    scope.refresh().await;

    corpus.reads.until_read(ADDED, &mut backfill).await;
}

#[tokio::test(start_paused = true)]
async fn a_removal_does_not_wake_backfill() {
    let (scope, stored) = live_scope();
    let wake = Arc::new(Notify::new());
    scope.on_change(wake_on_widening(wake.clone()));
    let is_woken = async || {
        let woken = timeout(Duration::from_secs(1), wake.notified()).await;
        woken.is_ok()
    };

    // One channel added and one removed: a widening as well.
    stored.hold_scope(&[ADDED]);
    scope.refresh().await;
    assert!(is_woken().await);

    stored.hold_scope(&[]);
    scope.refresh().await;
    assert!(scope.current().is_empty());
    assert!(!is_woken().await);
}

#[tokio::test]
async fn reconciliation_reads_scope_on_every_pass() {
    let scope = Arc::new(FakeScope::new([ENV_CHANNEL]));
    let corpus = corpus(scope.clone());
    let ledger = Arc::new(StoredRevisions(corpus.store.clone()));
    let reconciler = Reconciler::new(corpus.source.clone(), ledger, corpus.service.clone());
    let reconciler = reconciler.with_clock(fixed_clock(now()));
    let (_gateway, ready) = watch::channel(true);
    let mut passes = Box::pin(reconcile_loop(
        reconciler,
        scope.clone(),
        Duration::from_millis(1),
        ready,
        fixed_clock(now()),
    ));
    corpus.reads.until_read(ENV_CHANNEL, &mut passes).await;
    assert!(!corpus.reads.has(ADDED));

    scope.become_only([ADDED]);

    corpus.reads.until_read(ADDED, &mut passes).await;
}

/// Keeps which channels it was asked about.
#[derive(Default)]
struct LedgerRecorder(Shared<Vec<Vec<ChannelRef>>>);

#[async_trait]
impl ExtractionLedger for LedgerRecorder {
    async fn messages_pending_extraction(
        &self,
        _: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        self.0.lock().push(channels.to_vec());
        Ok(Vec::new())
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        Ok(entries.len() as u64)
    }

    async fn extraction_context(
        &self,
        _: &[Message],
        _: usize,
    ) -> anyhow::Result<ExtractionContext> {
        Ok(ExtractionContext::default())
    }

    async fn pending_extraction_count(
        &self,
        _: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        self.0.lock().push(channels.to_vec());
        Ok(0)
    }
}

/// The worker names the channels it was built with. Asking for those would keep paying for a channel
/// an operator removed.
#[tokio::test]
async fn backlog_extraction_reads_the_scope_in_force_not_its_startup_copy() {
    let scope = Arc::new(FakeScope::new([ENV_CHANNEL]));
    let asked = Arc::new(LedgerRecorder::default());
    let ledger = ScopedExtractionLedger::new(asked.clone(), scope.clone());
    let startup = [channel(OTHER)];

    ledger
        .messages_pending_extraction(10, &startup)
        .await
        .unwrap();
    scope.become_only([ADDED]);
    ledger.pending_extraction_count(10, &startup).await.unwrap();

    assert_eq!(asked.0.get(), [[channel(ENV_CHANNEL)], [channel(ADDED)]]);
}
