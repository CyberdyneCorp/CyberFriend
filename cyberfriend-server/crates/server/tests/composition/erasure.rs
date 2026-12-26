//! The ingest process finishes the erasures that the bot started and did not finish.
use std::sync::Arc;

use cyberfriend_core::{
    app::{clock::fixed_clock, erasure::ErasureService, optout::OptOutService},
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, ErasureStep},
    testing::{Calls, erasure_store::FakeErasureStore, optout_registry::FakeRegistry},
};
use cyberfriend_server::{entrypoints::ingest::loops::erasure_sweep_pass, health::HealthState};

use crate::{
    ingesting::{EVERYTHING_OFF, job_names},
    support::{ALICE, now},
};

/// Whatever a deployment switches off. That the job finishes a request is in `integration/erasure`.
#[tokio::test]
async fn the_ingest_process_runs_the_erasure_sweep() {
    for changes in [&EVERYTHING_OFF[..], &[]] {
        assert!(job_names(changes).contains(&"erasure"), "{changes:?}");
    }
}

#[tokio::test]
async fn the_sweep_pass_says_on_health_what_it_finished() {
    let request = ErasureRequest {
        id: 1,
        person_id: 7,
        person: ALICE.clone(),
        mode: ErasureMode::Erase,
        step: ErasureStep::Recorded,
        requested_at: now(),
        counts: ErasureCounts::default(),
    };
    let store = Arc::new(FakeErasureStore::holding(request, Calls::default()));
    let optouts = OptOutService::new(Arc::new(FakeRegistry::default()), None, None);
    let service = ErasureService::new(store.clone(), Arc::new(optouts));
    let service = service.with_clock(fixed_clock(now()));

    let state = HealthState::default();
    erasure_sweep_pass(&service, &state, now()).await.unwrap();
    assert!(store.request.get().complete());
    let said = &state.report().details["erasure"];
    assert_eq!(said["finished"], 1);
    assert_eq!(said["last_run_at"], now().timestamp() as f64);

    let idle = HealthState::default();
    erasure_sweep_pass(&service, &idle, now()).await.unwrap();
    let details = idle.report().details;
    assert!(
        !details.contains_key("erasure"),
        "nothing was resumed: {details:?}"
    );
}
