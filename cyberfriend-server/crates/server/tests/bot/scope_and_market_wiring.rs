//! The connection and the loop that keeps the scope current live and die together.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::{
    app::scope::LiveScope, testing::configuration_store::FakeConfigurationStore,
};
use cyberfriend_server::{
    composition::starting_settings, entrypoints::bot::run_beside_scope, health::HealthState,
};
use tokio::time::{sleep, timeout};

use crate::support::{settings, variables};

const SOON: Duration = Duration::from_secs(2);

/// A scope that is read again in an hour, and whose reads fail.
fn scope() -> Arc<LiveScope> {
    let store = FakeConfigurationStore::default();
    store.fail("database unavailable");
    let started = starting_settings(&settings(&[]));
    let scope = LiveScope::from_settings(Arc::new(store), &started, &variables(&[]));
    Arc::new(scope.with_interval(Duration::from_secs(3600)))
}

#[tokio::test]
async fn run_beside_scope_ends_the_loop_when_the_gateway_returns() {
    let state = HealthState::default();
    let gateway = async {
        sleep(Duration::from_millis(20)).await;
        Ok(())
    };
    let run = run_beside_scope(gateway, scope(), state.clone(), Vec::new());
    timeout(SOON, run).await.expect("it goes on").unwrap();
    assert!(state.report().details.contains_key("indexing_scope"));
}

#[tokio::test]
async fn a_gateway_that_fails_fails_the_process() {
    let gateway = async { anyhow::bail!("the token is not valid") };
    let run = run_beside_scope(gateway, scope(), HealthState::default(), Vec::new());
    let failure = timeout(SOON, run).await.unwrap().unwrap_err();
    assert_eq!(failure.to_string(), "the token is not valid");
}

/// Answering would go on, from a scope that is frozen or with a feature that is silently dead.
#[tokio::test]
async fn run_beside_scope_fails_the_process_when_the_loop_dies() {
    let gateway = async {
        sleep(Duration::from_secs(3600)).await;
        Ok(())
    };
    let dying = Box::pin(async { anyhow::bail!("loop died") });
    let run = run_beside_scope(gateway, scope(), HealthState::default(), vec![dying]);
    let failure = timeout(SOON, run).await.unwrap().unwrap_err();
    assert_eq!(failure.to_string(), "loop died");
}

/// A bug in a loop is a failure of the process too, and not a loop that is missing.
#[tokio::test]
async fn a_loop_that_panics_fails_the_process() {
    let broken = Box::pin(async { panic!("a bug") });
    let gateway = std::future::pending();
    let run = run_beside_scope(gateway, scope(), HealthState::default(), vec![broken]);
    assert!(timeout(SOON, run).await.unwrap().is_err());
}
