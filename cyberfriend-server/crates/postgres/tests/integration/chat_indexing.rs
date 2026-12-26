//! `/index` and `/unindex` against a real database.
//!
//! The scope [`IndexingService`] writes is the scope a separately built [`LiveScope`], standing in
//! for ingest, reads back and captures under; the purge removes the rows retrieval would have
//! returned; and every attempt, allowed or refused, lands in the append-only record the admin
//! console reads.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    admin::audit::{ChangeKind, ChangeRecord, ChangeRecordStore},
    app::{
        configuration::ConfigurationEditor,
        indexing::{
            ChannelAccess, ChannelAccessResolver, IndexAction, IndexNotifier, IndexOutcome,
            IndexRequest, IndexResult, IndexingService,
        },
        ingest::IngestService,
        scope::LiveScope,
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::{configuration::ConfigurationStore, store::Store},
    testing::chat_source::FakeSource,
};
use cyberfriend_postgres::{
    admin_postgres::PostgresChangeRecord, config_postgres::PostgresConfigurationStore,
    documents_store::PostgresDocumentStore, postgres::PostgresStore,
};

use super::{
    ingest::service,
    live_scope::{retrievable, scope_over},
    support::{TestDatabase, moment},
};

const ENVIRONMENTS: i64 = 100;
const DESIGN: i64 = 200;
const ADMIN: i64 = 1;
const MEMBER: i64 = 2;

fn design() -> ChannelRef {
    ChannelRef::new("discord", DESIGN)
}

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

fn note(id: i64, content: &str) -> Message {
    let at = t0() + TimeDelta::minutes(id);
    let author = PersonRef::new("discord", MEMBER);
    Message::new(id, design(), author, content, at)
}

/// The guild: only the admin manages the design channel, and the bot may lack its history.
struct Guild {
    bot_reads_history: bool,
}

#[async_trait]
impl ChannelAccessResolver for Guild {
    async fn resolve(
        &self,
        requester: &PersonRef,
        channel_id: i64,
    ) -> anyhow::Result<Option<ChannelAccess>> {
        Ok((channel_id == DESIGN).then(|| ChannelAccess {
            channel: design(),
            name: "design".into(),
            requester_can_manage: requester.platform_user_id == ADMIN,
            assistant_can_view: true,
            assistant_can_read_history: self.bot_reads_history,
            assistant_can_send: true,
        }))
    }
}

struct Notifier;

#[async_trait]
impl IndexNotifier for Notifier {
    async fn announce(&self, _channel: &ChannelRef, _text: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

/// The bot, and the ingest process beside it.
struct Processes {
    db: TestDatabase,
    bot_scope: Arc<LiveScope>,
    commands: IndexingService,
    ingest_scope: Arc<LiveScope>,
    ingest: IngestService,
}

impl Processes {
    async fn new() -> Self {
        Self::with(true, Vec::new()).await
    }

    async fn with(bot_reads_history: bool, history: Vec<Message>) -> Self {
        let db = TestDatabase::new().await;
        let stored = || Arc::new(PostgresConfigurationStore::new(db.pool()));
        let corpus = Arc::new(PostgresStore::new(db.pool(), None));
        let bot_scope = Arc::new(scope_over(stored(), ENVIRONMENTS));
        let ingest_scope = Arc::new(scope_over(stored(), ENVIRONMENTS));
        for scope in [&bot_scope, &ingest_scope] {
            assert!(scope.refresh().await.applied);
        }
        let commands = IndexingService::new(
            bot_scope.clone(),
            ConfigurationEditor::new(stored()),
            Arc::new(Guild { bot_reads_history }),
            Arc::new(PostgresChangeRecord::new(db.pool())),
            vec![
                corpus.clone(),
                Arc::new(PostgresDocumentStore::new(db.pool())),
            ],
            Arc::new(Notifier),
        );
        let ingest = service(
            corpus,
            FakeSource::holding(history),
            ingest_scope.clone(),
            WindowBuilder::default(),
        )
        .with_page_size(2);
        Self {
            db,
            bot_scope,
            commands,
            ingest_scope,
            ingest,
        }
    }

    async fn ask(&self, requester: i64, action: IndexAction) -> IndexResult {
        let request = IndexRequest {
            requester: PersonRef::new("discord", requester),
            channel_id: DESIGN,
            action,
        };
        self.commands.handle(&request).await.unwrap()
    }

    /// Every message of the design channel's history.
    async fn backfill(&self) -> u64 {
        self.ingest_scope.refresh().await;
        self.ingest.backfill_channel(&design(), 1000).await.unwrap()
    }

    async fn found(&self) -> Vec<ChannelRef> {
        let readable = [ENVIRONMENTS, DESIGN];
        let found = retrievable(&self.db, &self.bot_scope, &readable, "narwhalbeam").await;
        found.into_iter().collect()
    }

    async fn stored_messages(&self) -> i64 {
        let stored = format!("message WHERE channel_id = {DESIGN}");
        self.db.count(&stored).await
    }

    async fn stored_settings(&self) -> usize {
        let store = PostgresConfigurationStore::new(self.db.pool());
        store.load().await.unwrap().len()
    }

    async fn record(&self) -> BTreeMap<String, ChangeRecord> {
        let record = PostgresChangeRecord::new(self.db.pool());
        let entries = record.recent(100).await.unwrap();
        let count = entries.len();
        let entries: BTreeMap<_, _> = entries
            .into_iter()
            .map(|e| (e.setting.clone(), e))
            .collect();
        assert_eq!(entries.len(), count, "one entry per setting");
        entries
    }
}

fn attempt() -> String {
    format!("discord_indexing:{DESIGN}")
}

#[tokio::test]
async fn index_then_unindex_captures_retrieves_and_withdraws() {
    let processes = Processes::new().await;
    let post = note(1, "narwhalbeam launch checklist");
    let indexed = processes.ask(ADMIN, IndexAction::Index).await;
    assert_eq!(indexed.outcome, IndexOutcome::Indexed);

    // Ingest applies it on its next refresh, with nothing rebuilt.
    processes.ingest_scope.refresh().await;
    let ingest = &processes.ingest;
    assert!(ingest.capture(&post).await.unwrap());
    let since = t0() - TimeDelta::hours(1);
    ingest.rewindow(&design(), since).await.unwrap();
    assert_eq!(processes.found().await, [design()]);

    let removed = processes.ask(ADMIN, IndexAction::Unindex).await;
    assert_eq!(removed.outcome, IndexOutcome::Unindexed);
    assert!(removed.purged >= 1);
    assert_eq!(processes.stored_messages().await, 0);
    assert!(processes.found().await.is_empty());
    processes.ingest_scope.refresh().await;
    assert!(!ingest.capture(&post).await.unwrap());
}

#[tokio::test]
async fn a_refused_request_is_recorded_and_stores_nothing() {
    let processes = Processes::new().await;
    let refused = processes.ask(MEMBER, IndexAction::Index).await;
    assert_eq!(refused.outcome, IndexOutcome::Refused);
    assert_eq!(processes.stored_settings().await, 0);
    let record = processes.record().await;
    assert_eq!(record.len(), 1);
    let entry = &record[&attempt()];
    assert_eq!(entry.kind, ChangeKind::Refused);
    assert_eq!(entry.operator, format!("discord:{MEMBER}"));
    let reason = entry.reason.as_deref().unwrap();
    assert!(reason.contains("Manage Channels"), "{reason}");
}

#[tokio::test]
async fn an_allowed_change_is_recorded_beside_the_settings_own_audit_row() {
    let processes = Processes::new().await;
    processes.ask(ADMIN, IndexAction::Index).await;
    let record = processes.record().await;
    assert_eq!(record.len(), 2);
    let edit = &record["indexed_channel_ids"];
    assert_eq!(edit.operator, format!("discord:{ADMIN}"));
    let after = format!("{ENVIRONMENTS} {DESIGN}");
    assert_eq!(edit.after, Some(after));
    assert_eq!(record[&attempt()].kind, ChangeKind::Applied);
}

#[tokio::test]
async fn the_bot_missing_history_is_refused_against_the_real_record() {
    let processes = Processes::with(false, Vec::new()).await;
    let refused = processes.ask(ADMIN, IndexAction::Index).await;
    assert_eq!(refused.missing_permission, Some("Read Message History"));
    assert_eq!(processes.stored_settings().await, 0);
    let record = processes.record().await;
    assert_eq!(record.len(), 1);
    assert_eq!(record[&attempt()].kind, ChangeKind::Refused);
}

/// The purge once left the backfill cursor behind, and the cursor only ever moves older. A re-index
/// then resumed from the oldest message id, the source returned nothing older, and the channel was
/// reported complete with its history gone.
#[tokio::test]
async fn reindexing_a_removed_channel_backfills_its_history_again() {
    let history = (1..6).map(|i| note(i, &format!("narwhalbeam note {i}")));
    let processes = Processes::with(true, history.collect()).await;
    processes.ask(ADMIN, IndexAction::Index).await;
    assert_eq!(processes.backfill().await, 5);

    processes.ask(ADMIN, IndexAction::Unindex).await;
    assert_eq!(processes.stored_messages().await, 0);
    let store = PostgresStore::new(processes.db.pool(), None);
    assert_eq!(store.get_cursor(&design()).await.unwrap(), None);

    let again = processes.ask(ADMIN, IndexAction::Index).await;
    assert_eq!(again.outcome, IndexOutcome::Indexed);
    assert_eq!(processes.backfill().await, 5);
    assert_eq!(processes.stored_messages().await, 5);
}
