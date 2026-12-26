//! `/index` and `/unindex`: who may, what the channel is told, what removal does.
//!
//! Every refusal test asserts two things, not one: the refusal, and that stored scope did not move.
//! A refusal message over a changed scope is the failure that matters, and it is invisible to a test
//! that only reads the reply.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    admin::audit::{
        ChangeKind, ChangeRecord, ChangeRecordStore, ConfigurationChange, InMemoryChangeRecord,
    },
    app::{
        configuration::{ConfigurationEditor, Environment, StartingSettings},
        indexing::{
            ChannelAccess, ChannelAccessResolver, ChannelPurge, INDEXED_NOTICE, IndexAction,
            IndexNotifier, IndexOutcome, IndexRequest, IndexResult, IndexingService,
            MANAGE_CHANNELS, READ_MESSAGE_HISTORY, SEND_MESSAGES, VIEW_CHANNEL, attempt_setting,
        },
        scope::{LiveScope, ScopeProvider},
    },
    domain::identity::{ChannelRef, PersonRef},
    testing::{Shared, configuration_store::FakeConfigurationStore},
};

const ENV_CHANNEL: i64 = 100;
const DESIGN: i64 = 200;
const INFRA: i64 = 300;
const OTHER_GUILD_CHANNEL: i64 = 999;
const ADMIN: i64 = 1;
const MEMBER: i64 = 2;
const PERIOD: Duration = Duration::from_secs(30);

fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

fn ids(channel_ids: &[i64]) -> BTreeSet<i64> {
    channel_ids.iter().copied().collect()
}

/// What the assistant may do in one channel, and who manages it.
#[derive(Clone)]
struct Permissions {
    managers: BTreeSet<i64>,
    view: bool,
    read_history: bool,
    send: bool,
}

fn open() -> Permissions {
    Permissions {
        managers: ids(&[ADMIN]),
        view: true,
        read_history: true,
        send: true,
    }
}

/// Live guild state.
#[derive(Default)]
struct Guild(Shared<BTreeMap<i64, Permissions>>);

impl Guild {
    fn change(&self, channel_id: i64, permissions: Permissions) {
        self.0.lock().insert(channel_id, permissions);
    }
}

#[async_trait]
impl ChannelAccessResolver for Guild {
    async fn resolve(
        &self,
        requester: &PersonRef,
        channel_id: i64,
    ) -> anyhow::Result<Option<ChannelAccess>> {
        let found = self.0.lock().get(&channel_id).cloned();
        Ok(found.map(|permissions| ChannelAccess {
            channel: channel(channel_id),
            name: "design".into(),
            requester_can_manage: permissions.managers.contains(&requester.platform_user_id),
            assistant_can_view: permissions.view,
            assistant_can_read_history: permissions.read_history,
            assistant_can_send: permissions.send,
        }))
    }
}

struct Purge {
    removes: u64,
    calls: Shared<Vec<ChannelRef>>,
}

#[async_trait]
impl ChannelPurge for Purge {
    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        self.calls.lock().push(channel.clone());
        Ok(self.removes)
    }
}

struct Notifier {
    works: Result<bool, &'static str>,
    posted: Shared<Vec<(ChannelRef, String)>>,
}

#[async_trait]
impl IndexNotifier for Notifier {
    async fn announce(&self, channel: &ChannelRef, text: &str) -> anyhow::Result<bool> {
        self.posted.lock().push((channel.clone(), text.into()));
        self.works.map_err(anyhow::Error::msg)
    }
}

struct FailingRecord;

#[async_trait]
impl ChangeRecordStore for FailingRecord {
    async fn record(
        &self,
        _change: &ConfigurationChange,
        _now: Option<DateTime<Utc>>,
    ) -> anyhow::Result<ChangeRecord> {
        anyhow::bail!("record unavailable")
    }

    async fn recent(&self, _limit: usize) -> anyhow::Result<Vec<ChangeRecord>> {
        Ok(Vec::new())
    }
}

struct Harness {
    service: IndexingService,
    store: Arc<FakeConfigurationStore>,
    scope: Arc<LiveScope>,
    record: Arc<dyn ChangeRecordStore>,
    purges: [Arc<Purge>; 2],
    notifier: Arc<Notifier>,
    guild: Arc<Guild>,
}

fn live_scope(store: &Arc<FakeConfigurationStore>) -> LiveScope {
    let settings = StartingSettings {
        indexed_channel_ids: ids(&[ENV_CHANNEL]),
        ..StartingSettings::default()
    };
    LiveScope::from_settings(store.clone(), &settings, &Environment::new()).with_interval(PERIOD)
}

impl Harness {
    fn new() -> Self {
        Self::with(Ok(true), Arc::new(InMemoryChangeRecord::default()))
    }

    fn with(notice_works: Result<bool, &'static str>, record: Arc<dyn ChangeRecordStore>) -> Self {
        let store = Arc::new(FakeConfigurationStore::default());
        let scope = Arc::new(live_scope(&store));
        let guild = Arc::new(Guild::default());
        guild.change(ENV_CHANNEL, open());
        guild.change(DESIGN, open());
        let purges = [3, 1].map(|removes| {
            Arc::new(Purge {
                removes,
                calls: Shared::default(),
            })
        });
        let notifier = Arc::new(Notifier {
            works: notice_works,
            posted: Shared::default(),
        });
        let service = IndexingService::new(
            scope.clone(),
            ConfigurationEditor::new(store.clone()),
            guild.clone(),
            record.clone(),
            purges.iter().map(|purge| purge.clone() as Arc<_>).collect(),
            notifier.clone(),
        );
        Self {
            service,
            store,
            scope,
            record,
            purges,
            notifier,
            guild,
        }
    }

    async fn ask(&self, user_id: i64, action: IndexAction, channel_id: i64) -> IndexResult {
        let request = IndexRequest {
            requester: PersonRef::new("discord", user_id),
            channel_id,
            action,
        };
        self.service.handle(&request).await.unwrap()
    }

    async fn index(&self, user_id: i64) -> IndexResult {
        self.ask(user_id, IndexAction::Index, DESIGN).await
    }

    async fn unindex(&self, user_id: i64) -> IndexResult {
        self.ask(user_id, IndexAction::Unindex, DESIGN).await
    }

    fn assert_purged(&self, times: usize) {
        for purge in &self.purges {
            assert_eq!(purge.calls.get(), vec![channel(DESIGN); times]);
        }
    }

    fn assert_nothing_changed(&self) {
        assert!(self.store.puts.get().is_empty());
        assert_eq!(self.scope.current(), ids(&[ENV_CHANNEL]));
        assert!(self.notifier.posted.get().is_empty());
    }

    async fn last_record(&self) -> ChangeRecord {
        self.record.recent(1).await.unwrap().remove(0)
    }
}

// --- a permitted person -----------------------------------------------------

#[tokio::test]
async fn a_person_with_manage_channels_indexes_the_channel() {
    let h = Harness::new();

    let result = h.index(ADMIN).await;

    assert_eq!(result.outcome, IndexOutcome::Indexed);
    assert_eq!(h.scope.current(), ids(&[ENV_CHANNEL, DESIGN]));
    // Written through runtime configuration, attributed to the Discord account.
    let put = ("indexed_channel_ids", "100 200", "discord:1");
    assert_eq!(
        h.store.puts.get(),
        [(put.0.into(), put.1.into(), put.2.into())]
    );
}

/// Ingest shares nothing with the bot but the store; it must see the change.
#[tokio::test]
async fn a_scope_written_here_is_what_a_separately_built_live_scope_reads() {
    let h = Harness::new();
    let ingest_scope = live_scope(&h.store);
    h.index(ADMIN).await;

    ingest_scope.refresh().await;

    assert!(ingest_scope.current().contains(&DESIGN));
}

#[tokio::test]
async fn indexing_an_indexed_channel_changes_nothing_and_is_recorded() {
    let h = Harness::new();
    h.index(ADMIN).await;
    h.notifier.posted.set(Vec::new());

    let again = h.index(ADMIN).await;

    assert_eq!(again.outcome, IndexOutcome::AlreadyIndexed);
    assert_eq!(h.store.puts.get().len(), 1);
    assert!(h.notifier.posted.get().is_empty());
    assert_eq!(h.record.recent(10).await.unwrap().len(), 2);
}

// --- refused without the permission -----------------------------------------

#[tokio::test]
async fn a_person_without_manage_channels_is_refused_and_scope_is_unchanged() {
    let h = Harness::new();

    let result = h.index(MEMBER).await;

    assert_eq!(result.outcome, IndexOutcome::Refused);
    assert_eq!(result.missing_permission, Some(MANAGE_CHANNELS));
    assert!(result.message.contains(MANAGE_CHANNELS));
    h.assert_nothing_changed();
}

#[tokio::test]
async fn a_person_without_manage_channels_cannot_unindex_or_purge() {
    let h = Harness::new();
    h.index(ADMIN).await;

    let result = h.unindex(MEMBER).await;

    assert_eq!(result.outcome, IndexOutcome::Refused);
    assert!(h.scope.current().contains(&DESIGN));
    h.assert_purged(0);
}

#[tokio::test]
async fn a_channel_outside_this_guild_is_refused() {
    let h = Harness::new();
    let asked = h.ask(ADMIN, IndexAction::Index, OTHER_GUILD_CHANNEL);
    assert_eq!(asked.await.outcome, IndexOutcome::Refused);
    h.assert_nothing_changed();
}

#[tokio::test]
async fn permission_is_read_live_so_a_revoked_grant_stops_working() {
    let h = Harness::new();
    let nobody = Permissions {
        managers: BTreeSet::new(),
        ..open()
    };
    h.guild.change(DESIGN, nobody);

    assert_eq!(h.index(ADMIN).await.outcome, IndexOutcome::Refused);
    h.assert_nothing_changed();
}

#[test]
fn an_index_request_has_no_field_in_which_authority_could_be_claimed() {
    // Naming every field with its type: one more does not compile, nor does free text in these.
    let request = IndexRequest {
        requester: PersonRef::new("discord", MEMBER),
        channel_id: DESIGN,
        action: IndexAction::Index,
    };
    let IndexRequest {
        requester,
        channel_id,
        action,
    } = request;
    let _: (PersonRef, i64, IndexAction) = (requester, channel_id, action);
}

// --- the assistant's own access ---------------------------------------------

#[tokio::test]
async fn a_channel_the_bot_cannot_read_is_refused_naming_the_permission() {
    let blind = Permissions {
        view: false,
        read_history: false,
        ..open()
    };
    let no_history = Permissions {
        read_history: false,
        ..open()
    };
    let mute = Permissions {
        send: false,
        ..open()
    };
    for (permissions, missing) in [
        (blind, VIEW_CHANNEL),
        (no_history, READ_MESSAGE_HISTORY),
        (mute, SEND_MESSAGES),
    ] {
        let h = Harness::new();
        h.guild.change(DESIGN, permissions);

        let result = h.index(ADMIN).await;

        assert_eq!(result.outcome, IndexOutcome::Refused, "{missing}");
        assert_eq!(result.missing_permission, Some(missing));
        assert!(result.message.contains(missing));
        h.assert_nothing_changed();
    }
}

#[tokio::test]
async fn a_channel_the_bot_cannot_read_can_still_be_unindexed() {
    let h = Harness::new();
    h.index(ADMIN).await;
    let blind = Permissions {
        view: false,
        read_history: false,
        ..open()
    };
    h.guild.change(DESIGN, blind);

    assert_eq!(h.unindex(ADMIN).await.outcome, IndexOutcome::Unindexed);
    assert!(!h.scope.current().contains(&DESIGN));
}

// --- the notice -------------------------------------------------------------

#[tokio::test]
async fn a_newly_indexed_channel_is_told_in_the_channel() {
    let h = Harness::new();
    h.index(ADMIN).await;
    let expected = [(channel(DESIGN), INDEXED_NOTICE.to_owned())];
    assert_eq!(h.notifier.posted.get(), expected);
    assert!(INDEXED_NOTICE.contains("/unindex"));
}

#[tokio::test]
async fn when_the_notice_cannot_be_posted_the_channel_is_not_indexed() {
    // A connection that breaks leaves nobody told either.
    for notice in [Ok(false), Err("connection reset")] {
        let h = Harness::with(notice, Arc::new(InMemoryChangeRecord::default()));
        assert_eq!(h.index(ADMIN).await.outcome, IndexOutcome::Refused);
        assert_eq!(h.scope.current(), ids(&[ENV_CHANNEL]));
        h.assert_purged(1);
    }
}

// --- removal purges ---------------------------------------------------------

#[tokio::test]
async fn unindexing_removes_from_scope_and_purges_every_store() {
    let h = Harness::new();
    h.index(ADMIN).await;

    let result = h.unindex(ADMIN).await;

    assert_eq!(result.outcome, IndexOutcome::Unindexed);
    assert_eq!(h.scope.current(), ids(&[ENV_CHANNEL]));
    assert_eq!(result.purged, 4);
    h.assert_purged(1);
}

#[tokio::test]
async fn unindexing_a_channel_that_is_not_indexed_still_purges_leftovers() {
    let h = Harness::new();
    let result = h.unindex(ADMIN).await;
    assert_eq!(result.outcome, IndexOutcome::NotIndexed);
    assert!(h.store.puts.get().is_empty());
    h.assert_purged(1);
}

#[tokio::test(start_paused = true)]
async fn a_follow_up_purge_catches_what_ingest_captured_before_it_refreshed() {
    let h = Harness::new();
    h.index(ADMIN).await;
    h.unindex(ADMIN).await;

    tokio::time::sleep(PERIOD * 2 - Duration::from_secs(1)).await;
    h.assert_purged(1);
    h.service.wait_for_follow_ups().await;

    h.assert_purged(2);
}

#[tokio::test(start_paused = true)]
async fn the_follow_up_purge_spares_a_channel_indexed_again_meanwhile() {
    let h = Harness::new();
    h.unindex(ADMIN).await;
    h.index(ADMIN).await;

    h.service.wait_for_follow_ups().await;

    h.assert_purged(1);
}

// --- the change record ------------------------------------------------------

#[tokio::test]
async fn an_allowed_change_is_recorded_with_requester_and_channel() {
    let h = Harness::new();
    h.index(ADMIN).await;

    let entry = h.last_record().await;
    assert_eq!(entry.kind, ChangeKind::Applied);
    assert_eq!(entry.operator, "discord:1");
    assert_eq!(entry.setting, attempt_setting(DESIGN));
    assert_eq!(entry.setting, "discord_indexing:200");
    assert_eq!(entry.after.as_deref(), Some("index: indexed"));
}

#[tokio::test]
async fn a_refused_request_is_recorded_with_the_reason() {
    let h = Harness::new();
    h.index(MEMBER).await;

    let entry = h.last_record().await;
    assert_eq!(entry.kind, ChangeKind::Refused);
    assert_eq!(entry.operator, "discord:2");
    assert_eq!(entry.setting, attempt_setting(DESIGN));
    assert!(entry.reason.unwrap().contains(MANAGE_CHANNELS));
}

#[tokio::test]
async fn a_refusal_for_missing_bot_access_is_recorded_too() {
    let h = Harness::new();
    let no_history = Permissions {
        read_history: false,
        ..open()
    };
    h.guild.change(DESIGN, no_history);
    h.index(ADMIN).await;

    let entry = h.last_record().await;
    assert_eq!(entry.kind, ChangeKind::Refused);
    assert!(entry.reason.unwrap().contains(READ_MESSAGE_HISTORY));
}

#[tokio::test]
async fn an_unavailable_record_does_not_turn_a_change_into_an_error() {
    let h = Harness::with(Ok(true), Arc::new(FailingRecord));
    assert_eq!(h.index(ADMIN).await.outcome, IndexOutcome::Indexed);
}

// --- stored scope unreadable ------------------------------------------------

#[tokio::test]
async fn an_unreadable_store_refuses_and_keeps_the_current_scope() {
    let h = Harness::new();
    h.index(ADMIN).await;
    h.store.fail("database down");

    let result = h.unindex(ADMIN).await;

    assert_eq!(result.outcome, IndexOutcome::Refused);
    // A failed read must not fall back to the environment.
    assert_eq!(h.scope.current(), ids(&[ENV_CHANNEL, DESIGN]));
    assert_eq!(h.store.puts.get().len(), 1);
    h.assert_purged(0);
    assert_eq!(h.last_record().await.kind, ChangeKind::Refused);
}

#[tokio::test]
async fn concurrent_requests_do_not_lose_each_others_channel() {
    let h = Harness::new();
    h.guild.change(INFRA, open());

    tokio::join!(h.index(ADMIN), h.ask(ADMIN, IndexAction::Index, INFRA));

    assert_eq!(h.scope.current(), ids(&[ENV_CHANNEL, DESIGN, INFRA]));
}
