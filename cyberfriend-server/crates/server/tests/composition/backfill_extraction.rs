//! Asks are extracted from imported history, at a bounded rate.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::asks::{
        extraction::ExtractionService,
        resolution::StaticDirectory,
        worker::{BacklogExtractionWorker, BacklogLimits, ExtractionLedger, ExtractionWorker},
    },
    domain::{identity::ChannelRef, messages::Message},
    ports::store::{ExtractionContext, PendingExtraction},
    testing::{
        Shared, ask_extractor::StubExtractor, ask_store::FakeAskStore,
        extraction_ledger::FakeLedger,
    },
};
use cyberfriend_server::{
    composition::{AskPipelineEdges, build_ask_pipeline},
    entrypoints::ingest::loops::backlog_extraction_loop,
    health::HealthState,
};

use crate::{
    ingesting::{job_names, run_for, said},
    support::{Embeddings, no_database, settings},
};

#[tokio::test]
async fn the_ingest_entrypoint_starts_the_backlog_pass() {
    assert!(job_names(&[]).contains(&"ask_backlog"));
}

/// Without the record the backlog pass would pay for every live message a second time.
#[tokio::test]
async fn the_live_pass_is_told_where_to_record_what_it_extracts() {
    let ledger = Arc::new(FakeLedger::default());
    let message = said(1, "ok", 0);
    ledger.import([message.clone()]);
    let edges = AskPipelineEdges {
        extractor: Arc::new(StubExtractor::default()),
        embeddings: Embeddings::of(1536),
        ledger: ledger.clone(),
    };
    let settings = settings(&[]);
    let pipeline = build_ask_pipeline(&settings, &no_database(), edges).unwrap();
    assert!(ledger.is_pending(1));
    pipeline.worker.submit(message);
    pipeline.worker.flush_all().await;
    assert!(!ledger.is_pending(1));
}

/// A ledger whose first reads fail, counting them.
struct Unsteady {
    inner: FakeLedger,
    failures_left: Shared<usize>,
}

#[async_trait]
impl ExtractionLedger for Unsteady {
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        let failed = {
            let mut left = self.failures_left.lock();
            let fails = *left > 0;
            *left -= usize::from(fails);
            fails
        };
        anyhow::ensure!(!failed, "database went away");
        self.inner
            .messages_pending_extraction(limit, channels)
            .await
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        self.inner.record_extraction(entries).await
    }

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
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        self.inner.pending_extraction_count(cap, channels).await
    }
}

/// What the health endpoint says after `time` of passes a minute apart, each over one message of
/// ten.
async fn after(time: Duration, failures: usize) -> serde_json::Value {
    let inner = FakeLedger::default();
    inner.import((1..=10).map(|id| said(id, "ok", id)));
    let ledger = Arc::new(Unsteady {
        inner,
        failures_left: Shared::new(failures),
    });
    let service = ExtractionService::new(
        Arc::new(StubExtractor::default()),
        Arc::new(FakeAskStore::default()),
        Arc::new(StaticDirectory::default()),
    );
    let limits = BacklogLimits {
        messages_per_pass: 1,
        ..BacklogLimits::default()
    };
    let worker = Arc::new(ExtractionWorker::new(service));
    let backlog = BacklogExtractionWorker::new(worker, ledger).with_limits(limits);
    let state = HealthState::default();
    let minute = Duration::from_secs(60);
    run_for(
        time,
        backlog_extraction_loop(backlog, state.clone(), minute),
    )
    .await;
    state.report().details["asks_backlog"].clone()
}

#[tokio::test(start_paused = true)]
async fn the_backlog_loop_reports_its_progress_to_the_health_state() {
    let progress = after(Duration::from_secs(1), 0).await;
    assert_eq!(
        (&progress["messages"], &progress["pending"]),
        (&1.into(), &9.into())
    );
}

#[tokio::test(start_paused = true)]
async fn the_backlog_loop_survives_its_own_failures() {
    let progress = after(Duration::from_secs(61), 1).await;
    assert_eq!(progress["messages"], 1);
}

/// It waits after every pass, busy or idle: the interval is one half of the bound, the size of a
/// slice the other.
#[tokio::test(start_paused = true)]
async fn the_backlog_loop_is_rate_bound() {
    let progress = after(Duration::from_secs(150), 0).await;
    assert_eq!(progress["messages"], 3);
}
