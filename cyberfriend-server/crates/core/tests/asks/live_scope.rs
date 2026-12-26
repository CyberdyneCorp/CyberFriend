//! Indexing scope is read live: a stored change applies without a restart.
//!
//! These drive the running pieces through a `LiveScope` over a fake configuration store, change what
//! is stored, refresh, and check the same objects act on the new scope. Nothing is rebuilt between
//! the change and the assertion, because rebuilding is the restart this removes.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use cyberfriend_core::{
    app::{
        configuration::{Environment, RuntimeConfiguration, StartingSettings},
        ingest::IngestService,
        scope::{LiveScope, ScopeChange, ScopeProvider},
        windowing::WindowBuilder,
    },
    domain::{identity::ChannelRef, messages::Message},
    testing::{
        Shared,
        builders::{alice, message},
        chat_source::FakeSource,
        configuration_store::FakeConfigurationStore,
        store::FakeStore,
    },
};

const ENV_CHANNEL: i64 = 100;
const ADDED: i64 = 300;
const PERIOD: Duration = Duration::from_secs(30);

fn started_with() -> (StartingSettings, Environment) {
    let settings = StartingSettings {
        indexed_channel_ids: BTreeSet::from([ENV_CHANNEL]),
        ..StartingSettings::default()
    };
    let environ = [("INDEXED_CHANNEL_IDS".into(), ENV_CHANNEL.to_string())];
    (settings, Environment::from(environ))
}

fn live_scope() -> (Arc<LiveScope>, Arc<FakeConfigurationStore>) {
    let store = Arc::new(FakeConfigurationStore::default());
    let (settings, environ) = started_with();
    let scope = LiveScope::from_settings(store.clone(), &settings, &environ);
    (Arc::new(scope.with_interval(PERIOD)), store)
}

fn ids(channel_ids: &[i64]) -> BTreeSet<i64> {
    channel_ids.iter().copied().collect()
}

/// Every scope change heard from now on.
fn listen(scope: &LiveScope) -> Arc<Shared<Vec<ScopeChange>>> {
    let heard = Arc::new(Shared::<Vec<ScopeChange>>::default());
    let told = heard.clone();
    scope.on_change(Box::new(move |change| {
        told.lock().push(change.clone());
        Ok(())
    }));
    heard
}

// --- the provider -----------------------------------------------------------

#[tokio::test]
async fn the_environment_is_in_force_until_something_is_stored() {
    let (scope, _) = live_scope();
    assert_eq!(scope.current(), ids(&[ENV_CHANNEL]));
    scope.refresh().await;
    assert_eq!(scope.current(), ids(&[ENV_CHANNEL]));
    assert_eq!(scope.status()["source"], "environment");
}

#[tokio::test]
async fn stored_scope_beats_the_environment_on_refresh() {
    let (scope, store) = live_scope();
    store.hold_scope(&[ENV_CHANNEL, ADDED]);
    scope.refresh().await;
    assert_eq!(scope.current(), ids(&[ENV_CHANNEL, ADDED]));
    assert_eq!(scope.status()["source"], "database");
}

/// The narrowing an operator made must survive a database blip.
#[tokio::test]
async fn a_failed_refresh_keeps_the_current_scope_not_the_environment() {
    let (scope, store) = live_scope();
    store.hold_scope(&[ADDED]); // the environment's channel removed, another added
    scope.refresh().await;
    assert_eq!(scope.current(), ids(&[ADDED]));

    store.fail("database went away");
    let report = scope.refresh().await;

    assert!(!report.applied);
    assert_eq!(scope.current(), ids(&[ADDED]));
    assert_eq!(scope.status()["last_refresh_applied"], false);
}

/// At startup the scope in force *is* the environment; failing must not empty it.
#[tokio::test]
async fn a_failed_refresh_at_startup_keeps_the_environment_scope() {
    let (scope, store) = live_scope();
    store.fail("database went away");
    scope.refresh().await;
    assert_eq!(scope.current(), ids(&[ENV_CHANNEL]));
}

#[tokio::test]
async fn a_malformed_stored_scope_keeps_the_previous_one() {
    let (scope, store) = live_scope();
    store.hold_scope(&[ADDED]);
    scope.refresh().await;

    store.hold("indexed_channel_ids", "300 not-a-channel");
    scope.refresh().await;

    assert_eq!(scope.current(), ids(&[ADDED]));
}

#[tokio::test]
async fn observers_hear_scope_moves_in_both_directions() {
    let (scope, store) = live_scope();
    let heard = listen(&scope);

    store.hold_scope(&[ENV_CHANNEL, ADDED]);
    scope.refresh().await;
    store.hold_scope(&[ADDED]);
    scope.refresh().await;

    let widened = ScopeChange {
        added: ids(&[ADDED]),
        removed: ids(&[]),
        current: ids(&[ENV_CHANNEL, ADDED]),
    };
    let narrowed = ScopeChange {
        added: ids(&[]),
        removed: ids(&[ENV_CHANNEL]),
        current: ids(&[ADDED]),
    };
    assert_eq!(heard.get(), [widened, narrowed]);
}

#[tokio::test]
async fn an_unrelated_setting_change_is_not_a_scope_change() {
    let (scope, store) = live_scope();
    let heard = listen(&scope);
    store.hold("web_tools_enabled", "true");
    assert_eq!(scope.refresh().await.changed, ["web_tools_enabled"]);
    assert!(heard.get().is_empty());
}

#[tokio::test]
async fn one_failing_observer_does_not_silence_the_others() {
    let (scope, store) = live_scope();
    scope.on_change(Box::new(|_| anyhow::bail!("cannot cope")));
    let heard = listen(&scope);
    store.hold_scope(&[ADDED]);
    scope.refresh().await;
    assert_eq!(heard.get()[0].current, ids(&[ADDED]));
}

#[tokio::test(start_paused = true)]
async fn the_refresh_loop_runs_on_its_period_and_survives_outages() {
    let (scope, store) = live_scope();
    store.fail("database went away");
    let running = scope.clone();
    let task = tokio::spawn(async move { running.run_forever().await });

    tokio::time::sleep(PERIOD * 5 / 2).await;
    assert_eq!(store.loads.get(), 3);
    store.recover();
    store.hold_scope(&[ADDED]);
    tokio::time::sleep(PERIOD).await;
    task.abort();

    assert_eq!(scope.current(), ids(&[ADDED]));
}

/// The bot builds one configuration for several settings; scope reads it.
#[tokio::test]
async fn a_shared_configuration_serves_the_same_scope() {
    let store = Arc::new(FakeConfigurationStore::default());
    let (settings, environ) = started_with();
    let configuration = RuntimeConfiguration::from_settings(store.clone(), &settings, &environ);
    let configuration = Arc::new(configuration);
    let scope = LiveScope::new(configuration.clone());
    store.hold_scope(&[ADDED]);

    configuration.refresh().await;

    assert_eq!(scope.current(), ids(&[ADDED]));
}

// --- ingest -----------------------------------------------------------------

fn said_in(channel_id: i64, id: i64) -> Message {
    Message {
        channel: ChannelRef::new("discord", channel_id),
        ..message(id, alice(), "hello")
    }
}

fn ingest_over(scope: Arc<LiveScope>) -> (IngestService, Arc<FakeStore>) {
    let store = Arc::new(FakeStore::default());
    let (source, windows) = (Arc::new(FakeSource::default()), WindowBuilder::default());
    let service = IngestService::new(source, store.clone(), windows, scope);
    (service, store)
}

/// The same service object, before and after a refresh.
#[tokio::test]
async fn a_channel_added_to_stored_scope_is_captured_without_a_restart() {
    let (scope, config) = live_scope();
    let (service, store) = ingest_over(scope.clone());
    assert!(!service.capture(&said_in(ADDED, 1)).await.unwrap());

    config.hold_scope(&[ENV_CHANNEL, ADDED]);
    scope.refresh().await;

    assert!(service.capture(&said_in(ADDED, 2)).await.unwrap());
    let stored: Vec<_> = store.messages.get().into_keys().collect();
    assert_eq!(stored, [2]);
}

#[tokio::test]
async fn a_channel_removed_from_stored_scope_stops_being_captured() {
    let (scope, config) = live_scope();
    let (service, store) = ingest_over(scope.clone());
    assert!(service.capture(&said_in(ENV_CHANNEL, 1)).await.unwrap());

    config.hold_scope(&[ADDED]);
    scope.refresh().await;

    assert!(!service.capture(&said_in(ENV_CHANNEL, 2)).await.unwrap());
    let stored: Vec<_> = store.messages.get().into_keys().collect();
    assert_eq!(stored, [1]);
}
