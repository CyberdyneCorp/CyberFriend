//! `ErasureService`: the step order, and resuming from any step.
//!
//! Re-import stops before anything is purged; traces are marked before the messages that say who
//! wrote a quote are deleted; each finished step is recorded, so a resumed request repeats only the
//! step it stopped in.
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        erasure::{ErasureService, IDLE_BEFORE_RESUME, OPT_OUT_REASON},
        optout::OptOutService,
    },
    domain::identity::PersonRef,
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, ErasureStep},
    testing::{Calls, erasure_store::FakeErasureStore, optout_registry::FakeRegistry},
};

fn person() -> PersonRef {
    PersonRef::new("discord", 42)
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap()
}

/// The service over a request that finished `step`. Both fakes write to `calls`.
struct Erasure {
    calls: Calls,
    store: Arc<FakeErasureStore>,
    registry: Arc<FakeRegistry>,
    service: ErasureService,
}

impl Erasure {
    fn at(step: ErasureStep) -> Self {
        let request = ErasureRequest {
            id: 1,
            person_id: 7,
            person: person(),
            mode: ErasureMode::Erase,
            step,
            requested_at: now(),
            counts: ErasureCounts::default(),
        };
        let calls = Calls::default();
        let store = Arc::new(FakeErasureStore::holding(request, calls.clone()));
        let registry = Arc::new(FakeRegistry {
            calls: calls.clone(),
            ..FakeRegistry::default()
        });
        let documents = Some(registry.clone() as Arc<_>);
        let traces = Some(registry.clone() as Arc<_>);
        let optouts = OptOutService::new(registry.clone(), documents, traces);
        let service = ErasureService::new(store.clone(), Arc::new(optouts));
        Self {
            calls,
            store,
            registry,
            service: service.with_clock(fixed_clock(now())),
        }
    }

    fn new() -> Self {
        Self::at(ErasureStep::Recorded)
    }

    async fn erase(&self, mode: ErasureMode, messages: i64) -> anyhow::Result<ErasureRequest> {
        let counts = ErasureCounts {
            messages,
            ..ErasureCounts::default()
        };
        self.service.erase(&person(), mode, &counts).await
    }
}

#[tokio::test]
async fn reimport_stops_first_and_traces_are_marked_before_the_purge() {
    let erasure = Erasure::new();

    let done = erasure.erase(ErasureMode::Erase, 2).await.unwrap();

    let expected = [
        "stop_reimport",
        "step 2",
        "traces",
        "step 4",
        "purge",
        "documents",
        "purge_derived",
        "step 5",
        "fold_voice",
        "step 6",
        "tombstone",
        "step 7",
        "step 8",
    ];
    assert_eq!(erasure.calls.get(), expected);
    assert!(done.complete());
    assert_eq!((done.counts.messages, done.counts.traces), (2, 3));
}

#[tokio::test]
async fn leaving_opts_the_person_out_in_the_reimport_step() {
    let erasure = Erasure::new();
    erasure.erase(ErasureMode::EraseAndOptOut, 0).await.unwrap();

    let excluded = format!("exclude:{OPT_OUT_REASON}");
    let expected = ["stop_reimport", &excluded, "step 2"];
    assert_eq!(erasure.calls.get()[..3], expected);
}

#[tokio::test]
async fn staying_never_opts_the_person_out() {
    let erasure = Erasure::new();
    erasure.erase(ErasureMode::Erase, 0).await.unwrap();
    assert!(erasure.registry.excluded.get().is_empty());
}

#[tokio::test]
async fn a_resumed_request_repeats_only_what_had_not_finished() {
    let erasure = Erasure::at(ErasureStep::TracesMarked);
    let request = erasure.store.request.get();

    erasure.service.resume(request).await.unwrap();

    let calls = erasure.calls.get();
    assert_eq!(calls[0], "purge");
    let is_repeated = |call: &String| call == "stop_reimport" || call == "traces";
    assert!(!calls.iter().any(is_repeated), "{calls:?}");
}

#[tokio::test]
async fn a_crash_leaves_the_request_at_the_last_finished_step() {
    let erasure = Erasure::new();
    erasure.registry.fail_purge.set(true);

    assert!(erasure.erase(ErasureMode::Erase, 0).await.is_err());

    assert_eq!(erasure.store.request.get().step, ErasureStep::TracesMarked);
    assert_eq!(erasure.service.resume_stalled().await.unwrap(), 1);
    assert!(erasure.store.request.get().complete());
    let idle_since = erasure.store.idle_since.get();
    assert_eq!(idle_since, Some(now() - IDLE_BEFORE_RESUME));
}

#[tokio::test]
async fn one_failing_request_does_not_stop_the_sweep() {
    let erasure = Erasure::at(ErasureStep::TracesMarked);
    erasure.registry.fail_purge.set(true);

    assert_eq!(erasure.service.resume_stalled().await.unwrap(), 0);
    assert!(!erasure.store.request.get().complete());
}
