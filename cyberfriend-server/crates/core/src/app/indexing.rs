//! Adding and removing a channel from indexing scope, from inside Discord.
//!
//! Indexing is opt-in because a permanent, searchable archive of a channel is a governance decision.
//! This module decides who may make it and what happens when they do; how a permission is resolved
//! and how a notice is posted sit behind the ports below.
//!
//! The rules, in the order they are checked:
//!
//! - **Authority comes from live guild state.** The requester must hold Manage Channels on the
//!   *target* channel, as the platform computes it now. A request carries an authenticated account
//!   and a channel id, and no field in which "I am an admin" could be said.
//! - **The assistant must be able to read and speak in the channel.** Indexing a channel it cannot
//!   read would store nothing while claiming an archive, and one it cannot post in would be archived
//!   without the notice every member is owed. Refusals name the missing permission.
//! - **Scope is written through runtime configuration.** Never a second list: [`LiveScope`] in the
//!   bot and in ingest reads the same stored setting.
//! - **Removal withdraws.** Unindexing purges the channel, not merely stops capture.
//! - **Every attempt is recorded,** allowed or refused, in the admin change record.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
};

use async_trait::async_trait;
use tokio::task::JoinHandle;

use super::{
    configuration::{ConfigurationEditor, INDEXED_CHANNEL_IDS},
    scope::{LiveScope, ScopeProvider},
};
use crate::{
    admin::audit::{Change, ChangeKind, ChangeRecordStore, ConfigurationChange},
    domain::identity::{ChannelRef, PersonRef},
};

// Discord's own names for the permissions, so a refusal points at the exact toggle in the channel
// settings rather than at a paraphrase of it.
pub const MANAGE_CHANNELS: &str = "Manage Channels";
pub const VIEW_CHANNEL: &str = "View Channel";
pub const READ_MESSAGE_HISTORY: &str = "Read Message History";
pub const SEND_MESSAGES: &str = "Send Messages";

/// How many refresh periods after a removal the channel is purged a second time.
///
/// Ingest applies a scope change within one period, so a message posted in that window can be
/// captured after the first purge; two periods is past the point where any process can still be
/// capturing it.
pub const FOLLOW_UP_PERIODS: u32 = 2;

pub const INDEXED_NOTICE: &str = "**This channel is now archived.** Messages posted here are stored \
     so that people who can read this channel can search them through me. Someone with Manage \
     Channels on this channel can stop it with `/unindex`, which also deletes what was archived.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexAction {
    Index,
    Unindex,
}

impl IndexAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Unindex => "unindex",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexOutcome {
    Indexed,
    AlreadyIndexed,
    Unindexed,
    NotIndexed,
    Refused,
}

impl IndexOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::AlreadyIndexed => "already_indexed",
            Self::Unindexed => "unindexed",
            Self::NotIndexed => "not_indexed",
            Self::Refused => "refused",
        }
    }
}

/// Who asked, for which channel, to do what.
///
/// Deliberately no free text: there is nowhere for a claim of authority to be carried, so there is
/// nothing for one to influence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexRequest {
    pub requester: PersonRef,
    pub channel_id: i64,
    pub action: IndexAction,
}

/// Permissions on one channel, as live guild state reports them right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelAccess {
    pub channel: ChannelRef,
    pub name: String,
    pub requester_can_manage: bool,
    pub assistant_can_view: bool,
    pub assistant_can_read_history: bool,
    pub assistant_can_send: bool,
}

/// Resolves permissions from the platform, never from anything the requester said.
#[async_trait]
pub trait ChannelAccessResolver: Send + Sync {
    /// `None` when the channel is not an indexable channel of this guild: unknown, in another
    /// server, or a kind of channel scope does not cover.
    async fn resolve(
        &self,
        requester: &PersonRef,
        channel_id: i64,
    ) -> anyhow::Result<Option<ChannelAccess>>;
}

/// One store's existing purge of a channel's content.
#[async_trait]
pub trait ChannelPurge: Send + Sync {
    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64>;
}

/// Posts the archive notice in the channel.
#[async_trait]
pub trait IndexNotifier: Send + Sync {
    /// Returns whether it was posted.
    async fn announce(&self, channel: &ChannelRef, text: &str) -> anyhow::Result<bool>;
}

/// What happened, and the sentence the requester is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexResult {
    pub outcome: IndexOutcome,
    pub message: String,
    pub missing_permission: Option<&'static str>,
    pub purged: u64,
}

impl IndexResult {
    fn new(outcome: IndexOutcome, message: impl Into<String>) -> Self {
        Self {
            outcome,
            message: message.into(),
            missing_permission: None,
            purged: 0,
        }
    }

    fn missing(permission: &'static str, message: String) -> Self {
        Self {
            missing_permission: Some(permission),
            ..Self::new(IndexOutcome::Refused, message)
        }
    }

    pub fn allowed(&self) -> bool {
        self.outcome != IndexOutcome::Refused
    }
}

/// The change-record actor for a Discord account.
///
/// Console operator names cannot contain ':', so no console operator can be mistaken for, or forge,
/// an entry made from Discord.
pub fn requester_actor(person: &PersonRef) -> String {
    person.to_string()
}

/// The record's subject for one channel, mirroring `console_access:<name>`.
///
/// Separate from `indexed_channel_ids`, whose own row is written by the configuration store in the
/// same statement as the edit: this row says who asked from Discord, for which channel, and whether
/// it was allowed.
pub fn attempt_setting(channel_id: i64) -> String {
    format!("discord_indexing:{channel_id}")
}

/// Stored text for a scope, in the format the setting parses.
pub fn render_scope(channel_ids: &BTreeSet<i64>) -> String {
    let ids: Vec<_> = channel_ids.iter().map(i64::to_string).collect();
    ids.join(" ")
}

fn mention(channel: &ChannelRef) -> String {
    format!("<#{}>", channel.platform_channel_id)
}

/// Deletes a channel's content from every store.
struct Withdrawal {
    scope: Arc<LiveScope>,
    purges: Vec<Arc<dyn ChannelPurge>>,
}

impl Withdrawal {
    async fn purge(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        let mut removed = 0;
        for purge in &self.purges {
            removed += purge.purge_channel(channel).await?;
        }
        tracing::info!(%channel, removed, "indexing.purged_channel");
        Ok(removed)
    }

    /// Purges again once every process has applied the removal.
    ///
    /// Skipped if the channel has been indexed again meanwhile: purging then would delete a live
    /// archive.
    async fn follow_up(&self, channel: &ChannelRef) {
        tokio::time::sleep(self.scope.interval() * FOLLOW_UP_PERIODS).await;
        self.scope.refresh().await;
        if self.scope.current().contains(&channel.platform_channel_id) {
            return;
        }
        if let Err(error) = self.purge(channel).await {
            tracing::error!(%channel, ?error, "indexing.follow_up_purge_failed");
        }
    }
}

/// The `/index` and `/unindex` use case.
pub struct IndexingService {
    withdrawal: Arc<Withdrawal>,
    editor: ConfigurationEditor,
    access: Arc<dyn ChannelAccessResolver>,
    record: Arc<dyn ChangeRecordStore>,
    notifier: Arc<dyn IndexNotifier>,
    /// One per process around read-modify-write of scope: two requests arriving together would
    /// otherwise each add their channel to the same starting set, and the second write would
    /// silently drop the first channel.
    writing: tokio::sync::Mutex<()>,
    follow_ups: Mutex<Vec<JoinHandle<()>>>,
}

impl IndexingService {
    pub fn new(
        scope: Arc<LiveScope>,
        editor: ConfigurationEditor,
        access: Arc<dyn ChannelAccessResolver>,
        record: Arc<dyn ChangeRecordStore>,
        purges: Vec<Arc<dyn ChannelPurge>>,
        notifier: Arc<dyn IndexNotifier>,
    ) -> Self {
        Self {
            withdrawal: Arc::new(Withdrawal { scope, purges }),
            editor,
            access,
            record,
            notifier,
            writing: tokio::sync::Mutex::default(),
            follow_ups: Mutex::default(),
        }
    }

    pub async fn handle(&self, request: &IndexRequest) -> anyhow::Result<IndexResult> {
        let resolver = &self.access;
        let access = resolver
            .resolve(&request.requester, request.channel_id)
            .await?;
        let result = match permitted(request, access) {
            Ok(channel) => {
                let _writing = self.writing.lock().await;
                self.apply(request, &channel).await?
            }
            Err(refusal) => refusal,
        };
        self.write_record(request, &result).await?;
        Ok(result)
    }

    /// For tests and shutdown: lets scheduled follow-up purges finish.
    pub async fn wait_for_follow_ups(&self) {
        let scheduled = std::mem::take(&mut *self.follow_ups());
        for follow_up in scheduled {
            // It ends in a panic or a cancellation at worst, and neither is the waiter's.
            let _ = follow_up.await;
        }
    }

    async fn apply(
        &self,
        request: &IndexRequest,
        channel: &ChannelRef,
    ) -> anyhow::Result<IndexResult> {
        // Read stored scope now, not the snapshot from up to one period ago: a channel another
        // operator added since would otherwise be dropped by this write.
        if !self.withdrawal.scope.refresh().await.applied {
            return Ok(IndexResult::new(
                IndexOutcome::Refused,
                "I couldn't read the current indexing scope, so nothing was changed. Try again \
                 shortly.",
            ));
        }
        match request.action {
            IndexAction::Index => self.index(request, channel).await,
            IndexAction::Unindex => self.unindex(request, channel).await,
        }
    }

    async fn index(
        &self,
        request: &IndexRequest,
        channel: &ChannelRef,
    ) -> anyhow::Result<IndexResult> {
        let before = self.withdrawal.scope.current();
        let mention = mention(channel);
        let mut after = before.clone();
        if !after.insert(request.channel_id) {
            let message = format!("{mention} is already indexed.");
            return Ok(IndexResult::new(IndexOutcome::AlreadyIndexed, message));
        }
        self.write_scope(&after, &request.requester).await?;
        let announced = self.notifier.announce(channel, INDEXED_NOTICE).await;
        let announced = announced.unwrap_or_else(|error| {
            tracing::warn!(%channel, ?error, "indexing.notice_failed");
            false
        });
        if !announced {
            // The notice is the disclosure the channel is owed. An archive its members were not told
            // about is the outcome this feature exists to prevent, so the change is undone rather
            // than kept quietly.
            self.write_scope(&before, &request.requester).await?;
            self.withdrawal.purge(channel).await?;
            return Ok(IndexResult::new(
                IndexOutcome::Refused,
                format!("I couldn't post the archive notice in {mention}, so it was not indexed."),
            ));
        }
        Ok(IndexResult::new(
            IndexOutcome::Indexed,
            format!(
                "{mention} is now indexed. I've posted a notice there, and its history will be \
                 backfilled shortly."
            ),
        ))
    }

    async fn unindex(
        &self,
        request: &IndexRequest,
        channel: &ChannelRef,
    ) -> anyhow::Result<IndexResult> {
        let mut after = self.withdrawal.scope.current();
        let mention = mention(channel);
        let was_indexed = after.remove(&request.channel_id);
        if was_indexed {
            self.write_scope(&after, &request.requester).await?;
        }
        // Purged either way: content left behind by a removal made elsewhere is still content
        // somebody asked to have withdrawn.
        let purged = self.withdrawal.purge(channel).await?;
        self.schedule_follow_up(channel.clone());
        let result = if was_indexed {
            IndexResult::new(
                IndexOutcome::Unindexed,
                format!(
                    "{mention} is no longer indexed, and what was archived from it was deleted."
                ),
            )
        } else {
            IndexResult::new(
                IndexOutcome::NotIndexed,
                format!("{mention} wasn't indexed. Anything still archived from it was deleted."),
            )
        };
        Ok(IndexResult { purged, ..result })
    }

    /// Writes through the editor, which validates and records the edit in one statement, then
    /// refreshes so this process's retrieval applies it without waiting a period.
    async fn write_scope(
        &self,
        channel_ids: &BTreeSet<i64>,
        requester: &PersonRef,
    ) -> anyhow::Result<()> {
        let key = INDEXED_CHANNEL_IDS.spec.key;
        let (raw, actor) = (render_scope(channel_ids), requester_actor(requester));
        self.editor.set(key, &raw, &actor, None).await?;
        self.withdrawal.scope.refresh().await;
        Ok(())
    }

    fn schedule_follow_up(&self, channel: ChannelRef) {
        let withdrawal = self.withdrawal.clone();
        let task = tokio::spawn(async move { withdrawal.follow_up(&channel).await });
        let mut follow_ups = self.follow_ups();
        follow_ups.retain(|earlier| !earlier.is_finished());
        follow_ups.push(task);
    }

    fn follow_ups(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.follow_ups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn write_record(
        &self,
        request: &IndexRequest,
        result: &IndexResult,
    ) -> anyhow::Result<()> {
        let (action, outcome) = (request.action.as_str(), result.outcome.as_str());
        let setting = attempt_setting(request.channel_id);
        let change = Change {
            setting: &setting,
            kind: if result.allowed() {
                ChangeKind::Applied
            } else {
                ChangeKind::Refused
            },
            before: None,
            after: Some(&format!("{action}: {outcome}")),
            reason: Some(&result.message),
        };
        let change = ConfigurationChange::new(&requester_actor(&request.requester), None, change)?;
        if let Err(error) = self.record.record(&change, None).await {
            // The scope edit, if there was one, already carries its own audit row; losing this one is
            // logged loudly rather than turned into a failed command.
            tracing::error!(setting, ?error, "indexing.record_failed");
        }
        tracing::info!(
            requester = %request.requester,
            channel = request.channel_id,
            action,
            outcome,
            missing = result.missing_permission,
            "indexing.attempt"
        );
        Ok(())
    }
}

/// The channel to change, or the first reason this request may not proceed.
///
/// Reads resolved permissions only, so no refusal can depend on anything the requester said.
fn permitted(
    request: &IndexRequest,
    access: Option<ChannelAccess>,
) -> Result<ChannelRef, IndexResult> {
    let Some(access) = access else {
        let message = "That isn't a text channel in this server I can index.";
        return Err(IndexResult::new(IndexOutcome::Refused, message));
    };
    if !access.requester_can_manage {
        let message = format!("You need {MANAGE_CHANNELS} on that channel to change its indexing.");
        return Err(IndexResult::missing(MANAGE_CHANNELS, message));
    }
    // Withdrawing content needs nothing from the assistant's own access: a channel it can no longer
    // read must still be removable.
    if request.action == IndexAction::Unindex {
        return Ok(access.channel);
    }
    let needed = [
        (access.assistant_can_view, VIEW_CHANNEL),
        (access.assistant_can_read_history, READ_MESSAGE_HISTORY),
        (access.assistant_can_send, SEND_MESSAGES),
    ];
    match needed.into_iter().find(|(granted, _)| !granted) {
        Some((_, permission)) => {
            let message = format!("I can't index that channel: I'm missing {permission} there.");
            Err(IndexResult::missing(permission, message))
        }
        None => Ok(access.channel),
    }
}
