//! What the health endpoint says about the scope, and what a change of it wakes.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::{
    app::scope::LiveScope, testing::configuration_store::FakeConfigurationStore,
};
use cyberfriend_server::{
    composition::starting_settings, entrypoints::ingest::loops::scope_loop, health::HealthState,
};

use crate::support::{settings, variables};

#[tokio::test]
async fn the_scope_loop_publishes_its_state_for_health() {
    let store = Arc::new(FakeConfigurationStore::default());
    let started = starting_settings(&settings(&[("INDEXED_CHANNEL_IDS", "100")]));
    let scope = LiveScope::from_settings(store.clone(), &started, &variables(&[]));
    let scope = Arc::new(scope.with_interval(Duration::from_millis(1)));
    let state = HealthState::default();
    let _ = tokio::time::timeout(Duration::from_millis(50), scope_loop(scope, state.clone())).await;

    assert_eq!(state.report().details["indexing_scope"]["channels"], 1);
    assert!(store.loads.get() > 1, "it is read once and never again");
}
