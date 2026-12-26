//! Persistence and retrieval ports.
//!
//! Writes take whatever they need, but every method on [`SearchBackend`] takes a [`Viewer`], so an
//! unfiltered *retrieval* is not expressible through this interface.
//!
//! [`Store`] carries one narrow carve-out. `messages_without_window`, `windows_missing_embeddings`,
//! `messages_pending_extraction` and `extraction_context` return content and take no viewer: they
//! exist for windowing, embedding and ask extraction, which the ingestion process does on behalf of
//! nobody. Binding a viewer would be wrong rather than merely awkward: windowing only the channels
//! some person may read would leave the rest of the corpus unretrievable by anyone.
//!
//! What makes that safe is reachability. They are called only from the ingestion entrypoint, which
//! serves no requests and has no caller to widen; no request-scoped surface (the bot, the MCP
//! server, the reasoning loop) holds a `Store` at all. Adding a content-returning method here
//! without a viewer means asserting that same property again, and the SQL audit test requires the
//! reason in writing.
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::{
    identity::{ChannelRef, PersonRef, Viewer},
    messages::{DirtyChannel, Message, Window},
    search::{PersonCandidate, SearchHit, SearchQuery},
};

/// The usual arguments of the methods below, where a caller has no reason for another.
pub const DIRTY_CHANNELS_LIMIT: usize = 20;
pub const PENDING_COUNT_CAP: usize = 1000;
pub const CONTEXT_RADIUS: usize = 10;
pub const PEOPLE_NAMED_LIMIT: usize = 6;

/// A message awaiting ask extraction, and the revision that was read.
///
/// Extraction costs a model call, so the mark has to say *which* revision was read: an edit landing
/// while the model was being asked bumps the message's revision, and recording the one that was
/// read then leaves the message pending instead of clearing work that was never done.
///
/// `None` means the caller never read a row (the live pass is handed a message by capture), and the
/// store records whatever revision is current.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingExtraction {
    pub message: Message,
    pub generation: Option<i64>,
}

/// What the model is shown beside messages read back out of the corpus.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExtractionContext {
    /// Each message asked about, and the live messages before it in its channel, oldest first.
    /// Empty when there are none, so a caller can tell "nothing came before" from "not asked".
    pub preceding: BTreeMap<i64, Vec<Message>>,
    /// A reply parent's id, and the parent.
    pub parents: BTreeMap<i64, Message>,
}

/// Message id to revision.
pub type Revisions = BTreeMap<i64, DateTime<Utc>>;

/// Canonical message storage.
#[async_trait]
pub trait Store: Send + Sync {
    /// Inserts or updates by (platform message id, revision). Idempotent.
    async fn upsert_messages(&self, messages: &[Message]) -> anyhow::Result<u64>;

    /// Marks a message deleted. Its content must stop being returned by every read path.
    ///
    /// Valid for an id the store has never seen: a live message is queued and written
    /// asynchronously while a deletion goes straight through, so the deletion often arrives first.
    /// An implementation that can only withdraw rows it already holds leaves retracted content live
    /// forever.
    async fn tombstone_message(
        &self,
        platform_message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()>;

    /// Message id to revision, for reconciliation.
    ///
    /// May do without a viewer because revisions are timestamps, so this can never become a way to
    /// read content unfiltered. Part of the port because reconciliation is not optional: a gateway
    /// event fired while the process was down is never replayed, so skipping it leaves a message
    /// deleted during a deploy retrievable indefinitely.
    ///
    /// Without the messages of the channel's threads: they are stored under the channel, and are not
    /// in its history.
    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions>;

    /// The same for the channel's threads, by the id of the thread.
    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>>;

    /// Removes a channel's content when it leaves indexing scope.
    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64>;

    /// The canonical person id, creating it if unseen.
    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64>;

    /// The oldest message id imported so far, for resumable backfill.
    async fn get_cursor(&self, channel: &ChannelRef) -> anyhow::Result<Option<i64>>;

    async fn set_cursor(&self, channel: &ChannelRef, oldest_message_id: i64) -> anyhow::Result<()>;

    async fn messages_without_window(&self, limit: usize) -> anyhow::Result<Vec<Message>>;

    /// Records that a channel's windows need re-forming from `at` onwards.
    async fn mark_windows_dirty(
        &self,
        channel: &ChannelRef,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()>;

    async fn dirty_channels(&self, limit: usize) -> anyhow::Result<Vec<DirtyChannel>>;

    /// Clears the mark only if nothing was marked since `generation` was read.
    async fn clear_windows_dirty(
        &self,
        channel: &ChannelRef,
        generation: i64,
    ) -> anyhow::Result<()>;

    async fn replace_windows(
        &self,
        channel: &ChannelRef,
        windows: &[Window],
    ) -> anyhow::Result<u64>;

    // --- ask extraction ---------------------------------------------------
    //
    // The carve-out described above. Extracting only the channels some person may read would leave
    // the rest of a server's obligations permanently unextracted. Part of the port because history
    // is most of what a channel contains: a process that silently skips these answers "what did
    // people ask me to do?" from whatever happened while it was running, and looks healthy.

    /// Messages whose current revision has not been through extraction; in every channel when
    /// `channels` is empty.
    ///
    /// Newest first, without the last few minutes: a message captured moments ago is probably still
    /// buffered in the live pass, and offering it here as well buys the same model call twice.
    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>>;

    /// Records that each entry's revision has been extracted.
    ///
    /// Recording a revision an edit has already moved past leaves the message pending, so a message
    /// edited mid-extraction is read again.
    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64>;

    /// The conversation around each message, as the live pass would show it.
    ///
    /// After an edit the backlog pass reads the edited message alone. Without this its conclusion
    /// reaches the model stripped of the proposal it settled, and the re-extraction withdraws a
    /// decision that was never taken back.
    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext>;

    /// How much is waiting, counted no further than `cap`: a health figure on a corpus that may
    /// hold millions of messages.
    async fn pending_extraction_count(
        &self,
        cap: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64>;

    async fn windows_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<Window>>;

    async fn store_embedding(&self, window_id: i64, embedding: &[f32]) -> anyhow::Result<()>;
}

/// Retrieval. Every method requires a viewer; none can be called without one.
#[async_trait]
pub trait SearchBackend: Send + Sync {
    /// Hits from channels the viewer may read.
    ///
    /// The viewer's channel set must be applied as a predicate *within* the query, not to its
    /// results: filtering an approximate index after the fact silently under-returns, and does so
    /// worst for the people in the fewest channels.
    async fn search(&self, viewer: &Viewer, query: &SearchQuery) -> anyhow::Result<Vec<SearchHit>>;

    /// Messages surrounding one the viewer may read, or empty if they may not.
    async fn thread_context(
        &self,
        viewer: &Viewer,
        platform_message_id: i64,
        radius: usize,
    ) -> anyhow::Result<Vec<Message>>;

    /// Indexed channels the viewer may read.
    async fn list_channels(&self, viewer: &Viewer) -> anyhow::Result<Vec<ChannelRef>>;

    /// People a typed name may refer to, best match first, at most `limit`.
    ///
    /// Only people with a live message in a channel the viewer may read are candidates, applied in
    /// the statement: a list of names is itself a disclosure. An exact full name beats a first-name
    /// or prefix match.
    async fn people_named(
        &self,
        viewer: &Viewer,
        name: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>>;
}
