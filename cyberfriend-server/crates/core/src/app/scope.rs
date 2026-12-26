//! Indexing scope, as the running processes see it right now.
//!
//! This module is the one place a consumer asks "is this channel in scope?", and the answer it gives
//! is the stored value in force at the moment of asking. Consumers hold a [`ScopeProvider`] and call
//! `current` each time they act: one that copies the set at construction would keep capturing a
//! channel an operator removed until somebody restarted it.
//!
//! Two rules are inherited from [`configuration`](super::configuration), and they are why this does
//! not read the table itself:
//!
//! - precedence is database, then environment, then default;
//! - a refresh that cannot read stored configuration keeps the scope already in force. Falling back
//!   to the environment would silently re-add a channel an operator removed, which is the dangerous
//!   direction for an archive.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::Utc;
use serde_json::{Value, json};

use super::configuration::{
    ConfigurationSnapshot, Environment, INDEXED_CHANNEL_IDS, REFRESH_INTERVAL, RefreshReport,
    RuntimeConfiguration, StartingSettings,
};
use crate::ports::configuration::ConfigurationStore;

/// The channel ids in indexing scope, as of the moment of the call.
///
/// A single method returning a set of the caller's own: a consumer checks membership against one
/// consistent value per decision, and there is nothing to mutate that could leave two consumers
/// disagreeing about what "current" means.
pub trait ScopeProvider: Send + Sync {
    fn current(&self) -> BTreeSet<i64>;
}

/// A scope that never changes: for tests and for callers with no database.
///
/// Not a production default. A process that answers questions or ingests should be handed a
/// [`LiveScope`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticScope(pub BTreeSet<i64>);

impl StaticScope {
    pub fn new(channel_ids: impl IntoIterator<Item = i64>) -> Self {
        Self(channel_ids.into_iter().collect())
    }
}

impl ScopeProvider for StaticScope {
    fn current(&self) -> BTreeSet<i64> {
        self.0.clone()
    }
}

/// What one refresh did to scope.
///
/// Split into both directions because consumers care about them differently: ingest has new history
/// to fetch when a channel is added, and nothing to fetch when one is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeChange {
    pub added: BTreeSet<i64>,
    pub removed: BTreeSet<i64>,
    pub current: BTreeSet<i64>,
}

/// Told about a scope change. A failure is logged and stops nobody else from hearing.
pub type ScopeObserver = Box<dyn Fn(&ScopeChange) -> anyhow::Result<()> + Send + Sync>;

/// Tells observers when the channel set itself moves. A change to some unrelated setting in the same
/// refresh is not a scope change, and must not wake a backfill sweep for nothing.
struct Announcer {
    /// The last scope observers were told about.
    announced: Mutex<BTreeSet<i64>>,
    observers: Mutex<Vec<ScopeObserver>>,
}

impl Announcer {
    fn configuration_changed(&self, snapshot: &ConfigurationSnapshot) {
        let now = snapshot.get(&INDEXED_CHANNEL_IDS);
        let before = std::mem::replace(&mut *lock(&self.announced), now.clone());
        if now == before {
            return;
        }
        let change = ScopeChange {
            added: &now - &before,
            removed: &before - &now,
            current: now,
        };
        tracing::info!(
            added = ?change.added,
            removed = ?change.removed,
            channels = change.current.len(),
            "scope.changed"
        );
        for observer in lock(&self.observers).iter() {
            if let Err(error) = observer(&change) {
                tracing::error!(?error, "scope.observer_failed");
            }
        }
    }
}

/// When the last refresh ended, in seconds since the epoch, and whether it could be applied.
type LastRefresh = Option<(f64, bool)>;

/// Scope read from runtime configuration, refreshed on a bounded period.
///
/// Holds no copy of the scope: `current` reads the configuration snapshot in force, so there is no
/// second value to fall out of date.
///
/// One `run_forever` per underlying [`RuntimeConfiguration`]. Sharing a configuration with another
/// consumer is fine; running two refresh loops over it only reads the table twice as often.
pub struct LiveScope {
    configuration: Arc<RuntimeConfiguration>,
    interval: Duration,
    announcer: Arc<Announcer>,
    last_refresh: Mutex<LastRefresh>,
}

impl LiveScope {
    pub fn new(configuration: Arc<RuntimeConfiguration>) -> Self {
        let announcer = Arc::new(Announcer {
            announced: Mutex::new(configuration.current().get(&INDEXED_CHANNEL_IDS)),
            observers: Mutex::default(),
        });
        let told = announcer.clone();
        configuration.on_change(Box::new(move |snapshot| {
            told.configuration_changed(snapshot);
            Ok(())
        }));
        Self {
            configuration,
            interval: REFRESH_INTERVAL,
            announcer,
            last_refresh: Mutex::default(),
        }
    }

    /// The same construction for every process, so bot and ingest agree.
    ///
    /// Starts from the environment; call `refresh` before acting on it so that a channel
    /// stored-but-removed is not captured during the first period.
    pub fn from_settings(
        store: Arc<dyn ConfigurationStore>,
        settings: &StartingSettings,
        environ: &Environment,
    ) -> Self {
        let configuration = RuntimeConfiguration::from_settings(store, settings, environ);
        Self::new(Arc::new(configuration))
    }

    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// The refresh period: the bound on how long a scope change takes to apply.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn configuration(&self) -> &Arc<RuntimeConfiguration> {
        &self.configuration
    }

    /// Registers something that must act on a scope change, not just read it.
    ///
    /// An observer must not refresh or register observers itself.
    pub fn on_change(&self, observer: ScopeObserver) {
        lock(&self.announcer.observers).push(observer);
    }

    /// Re-reads stored configuration once. A failed read keeps the scope in force.
    pub async fn refresh(&self) -> RefreshReport {
        let report = self.configuration.refresh().await;
        let at = Utc::now().timestamp_micros() as f64 / 1e6;
        *lock(&self.last_refresh) = Some((at, report.applied));
        if !report.applied {
            tracing::warn!(
                kept = self.current().len(),
                detail = "keeping the indexing scope already in force",
                "scope.refresh_failed"
            );
        }
        report
    }

    /// Refreshes on the configured period for as long as the process runs.
    ///
    /// Sleeps after refreshing, not before: a process that has just started wants stored scope now,
    /// not one period from now.
    pub async fn run_forever(&self) {
        loop {
            self.refresh().await;
            tokio::time::sleep(self.interval).await;
        }
    }

    /// For the health endpoint: a frozen scope looks exactly like a quiet one.
    pub fn status(&self) -> Value {
        let last_refresh = *lock(&self.last_refresh);
        json!({
            "channels": self.current().len(),
            "source": self.configuration.current().source(&INDEXED_CHANNEL_IDS).as_str(),
            "last_refresh_at": last_refresh.map(|(at, _)| at),
            "last_refresh_applied": last_refresh.map(|(_, applied)| applied),
        })
    }
}

impl ScopeProvider for LiveScope {
    fn current(&self) -> BTreeSet<i64> {
        self.configuration.current().get(&INDEXED_CHANNEL_IDS)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
