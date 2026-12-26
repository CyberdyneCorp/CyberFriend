//! Live scope: an operator's edit reaches capture and retrieval.
//!
//! The value the admin console writes is the value a separately built [`LiveScope`], standing in
//! for the ingest and bot processes, reads back, with no object rebuilt in between. The viewer is
//! made from that scope as the Discord resolver makes one: readable channels that are in scope.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        configuration::{ConfigurationEditor, StartingSettings},
        ingest::IngestService,
        scope::{LiveScope, ScopeProvider},
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
        search::SearchQuery,
    },
    ports::{
        configuration::{ConfigurationStore, StoredSetting},
        store::SearchBackend,
    },
    testing::chat_source::FakeSource,
};
use cyberfriend_postgres::{
    config_postgres::PostgresConfigurationStore,
    postgres::{HybridSearch, PostgresStore},
};
use sqlx::postgres::PgPoolOptions;

use super::{
    ingest::service,
    support::{DIMENSIONS, Embeddings, TestDatabase, moment, viewer},
};

const ENVIRONMENTS: i64 = 7100;
const ADDED: i64 = 7300;
const SETTING: &str = "indexed_channel_ids";

fn added() -> ChannelRef {
    ChannelRef::new("discord", ADDED)
}

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn message(id: i64, content: &str) -> Message {
    let at = t0() + TimeDelta::minutes(id);
    Message::new(id, added(), PersonRef::new("discord", 1), content, at)
}

/// What each process builds: its own configuration, whose environment names one channel.
pub fn scope_over(store: Arc<dyn ConfigurationStore>, channel_id: i64) -> LiveScope {
    let settings = StartingSettings {
        indexed_channel_ids: [channel_id].into(),
        ..StartingSettings::default()
    };
    let environment = [("INDEXED_CHANNEL_IDS".to_owned(), channel_id.to_string())];
    LiveScope::from_settings(store, &settings, &environment.into())
}

/// Where a member who can see `readable` finds `term` under this scope.
pub async fn retrievable(
    db: &TestDatabase,
    scope: &LiveScope,
    readable: &[i64],
    term: &str,
) -> BTreeSet<ChannelRef> {
    let current = scope.current();
    let visible: Vec<_> = readable
        .iter()
        .filter(|id| current.contains(id))
        .copied()
        .collect();
    let who = viewer(&PersonRef::new("discord", 1), &visible);
    // Windows here are never embedded, so only the words can match.
    let embeddings = Embeddings(|_: &str| Ok(vec![0.0; DIMENSIONS]));
    let hits = HybridSearch::new(db.pool(), Arc::new(embeddings))
        .search(&who, &SearchQuery::new(term))
        .await
        .unwrap();
    hits.into_iter().map(|hit| hit.channel).collect()
}

/// The console, and another process that shares nothing with it but the database.
struct Processes {
    db: TestDatabase,
    console: ConfigurationEditor,
    scope: Arc<LiveScope>,
    ingest: IngestService,
}

impl Processes {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let stored = || Arc::new(PostgresConfigurationStore::new(db.pool()));
        let scope = Arc::new(scope_over(stored(), ENVIRONMENTS));
        let ingest = service(
            Arc::new(PostgresStore::new(db.pool(), None)),
            FakeSource::default(),
            scope.clone(),
            WindowBuilder::default(),
        );
        let console = ConfigurationEditor::new(stored());
        assert!(scope.refresh().await.applied);
        Self {
            db,
            console,
            scope,
            ingest,
        }
    }

    /// An operator's edit, and the refresh by which the other process hears of it.
    async fn edit(&self, channel_ids: &str) {
        let edited = self.console.set(SETTING, channel_ids, "ana", None).await;
        edited.unwrap();
        self.scope.refresh().await;
    }

    async fn capture(&self, id: i64, content: &str) -> bool {
        self.ingest.capture(&message(id, content)).await.unwrap()
    }

    async fn rewindow(&self) {
        let since = t0() - TimeDelta::hours(1);
        assert_eq!(self.ingest.rewindow(&added(), since).await.unwrap(), 1);
    }

    async fn found(&self, term: &str) -> BTreeSet<ChannelRef> {
        retrievable(&self.db, &self.scope, &[ENVIRONMENTS, ADDED], term).await
    }
}

#[tokio::test]
async fn a_channel_added_in_the_console_is_captured_and_retrieved_without_a_restart() {
    let processes = Processes::new().await;
    assert!(!processes.capture(1, "zebracorn launch plan").await);
    processes.edit(&format!("{ENVIRONMENTS} {ADDED}")).await;
    assert!(processes.capture(2, "zebracorn launch plan").await);
    processes.rewindow().await;
    assert_eq!(processes.found("zebracorn").await, [added()].into());
}

#[tokio::test]
async fn a_channel_removed_in_the_console_leaves_retrieval_and_capture() {
    let processes = Processes::new().await;
    processes.edit(&format!("{ENVIRONMENTS} {ADDED}")).await;
    assert!(processes.capture(1, "quokkafish roadmap").await);
    processes.rewindow().await;
    assert_eq!(processes.found("quokkafish").await, [added()].into());

    processes.edit(&ENVIRONMENTS.to_string()).await;
    assert!(!processes.capture(2, "quokkafish again").await);
    assert!(processes.found("quokkafish").await.is_empty());
}

/// A real store that can be swapped for one that cannot connect: what an outage looks like to a
/// running process.
struct Failover(Mutex<Arc<PostgresConfigurationStore>>);

impl Failover {
    fn inner(&self) -> Arc<PostgresConfigurationStore> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl ConfigurationStore for Failover {
    async fn load(&self) -> anyhow::Result<Vec<StoredSetting>> {
        self.inner().load().await
    }

    async fn put(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        self.inner().put(key, raw, operator, display).await
    }

    async fn clear(&self, key: &str, operator: &str, display: Option<&str>) -> anyhow::Result<()> {
        self.inner().clear(key, operator, display).await
    }

    async fn record_refusal(
        &self,
        key: &str,
        operator: &str,
        reason: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        let inner = self.inner();
        inner.record_refusal(key, operator, reason, display).await
    }
}

/// Against a real driver failure, not an error a fake returns.
#[tokio::test]
async fn an_unreachable_database_keeps_the_stored_scope() {
    let db = TestDatabase::new().await;
    let stored = Arc::new(PostgresConfigurationStore::new(db.pool()));
    let console = ConfigurationEditor::new(stored.clone());
    let edited = console.set(SETTING, &ADDED.to_string(), "ana", None).await;
    edited.unwrap();
    let store = Arc::new(Failover(Mutex::new(stored)));
    let live = scope_over(store.clone(), ENVIRONMENTS);
    live.refresh().await;
    assert_eq!(live.current(), [ADDED].into());

    // The pool retries a refused connection until its timeout.
    let dead = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgresql://nobody:nothing@127.0.0.1:1/none")
        .unwrap();
    *store.0.lock().unwrap() = Arc::new(PostgresConfigurationStore::new(dead));
    assert!(!live.refresh().await.applied);
    let kept = live.current();
    assert_eq!(kept, [ADDED].into(), "an outage re-added a removed channel");
}
