//! Discord as a [`ChatSource`], plus the pass that repairs what the gateway missed.
//!
//! Two capture paths, deliberately different in shape: `backfill` pages through history newest
//! first, so that recent conversation becomes queryable while older history is still importing, and
//! `stream` hands over live messages, buffered so that a slow database cannot stall the socket.
//!
//! Edits and deletions are corrections to messages already captured, so the gateway handler routes
//! them straight to the ingest service (see [`gateway`](super::gateway)).
//!
//! [`Reconciler`] exists because an event that fires while the process is down is not replayed. The
//! only way to notice is to read recent history again and compare it with what we hold.
use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    ops::Range,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        clock::{Clock, system_clock},
        ingest::{Deletion, IngestService},
        personal_keys::mentions_key,
        routing::states_own_contact,
        voice::{declared_type, from_discord_cdn},
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        media::{AUDIO_TYPES, IMAGE_TYPES, MediaKind, MediaRef},
        messages::Message,
    },
    ports::{
        sources::{ChatSource, HistoryPage, OldestSeen, SourceUnavailable},
        store::{Revisions, Store},
    },
    pytext,
};
use futures_util::stream::{self, BoxStream, StreamExt as _};
use tokio::sync::{Mutex, mpsc};

use super::{
    client::Client,
    model::{Author, ChatMessage, PLATFORM, PRIVATE_THREAD, Place},
    rest::RestError,
};

/// Used when the platform signals a rate limit without naming an interval.
pub const DEFAULT_RETRY: Duration = Duration::from_secs(5);
pub const MAX_RATE_LIMIT_ATTEMPTS: u32 = 5;

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 20;

pub type Sleeper = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Whether a thread's readers are fewer than its parent's.
pub fn is_private_thread(place: &Place) -> bool {
    place.kind == Some(PRIVATE_THREAD)
}

/// The channel a message is indexed under, and the thread it sits in.
///
/// A message in a public thread is indexed under the thread's parent, because scope and read
/// permission are both defined there.
///
/// A message in a private thread is not indexed at all. Its readers are the people added to that
/// thread, so filing it under the parent would make it retrievable by everyone who can read the
/// parent. Indexing it under its own id is not a fix either: channel overwrites do not describe
/// thread membership, so it would still resolve to the parent's audience.
pub fn channel_of(place: &Place) -> (Option<ChannelRef>, Option<i64>) {
    if is_private_thread(place) {
        return (None, Some(place.id));
    }
    match place.thread_of {
        Some(parent) => (Some(ChannelRef::new(PLATFORM, parent)), Some(place.id)),
        None => (Some(ChannelRef::new(PLATFORM, place.id)), None),
    }
}

/// The best name the platform gives us: the chosen display name, then the nickname on the server,
/// then the account name. Empty rather than the numeric id, so a caller can tell "unknown" from
/// "called 713763086305329162".
pub fn display_name(author: &Author) -> String {
    let names = [
        author.user.global_name.as_deref().unwrap_or_default(),
        author.display_name(),
        &author.user.name,
    ];
    let mut names = names.into_iter().map(pytext::strip);
    names
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// A message giving the author's own email, phone, address or birth date, or carrying a CyberWealth
/// key, which is never indexed.
///
/// Checked in the one conversion every path shares, so no path can store what another withholds. A
/// key is matched loosely: one cut short is still a secret, and the bot warns its author.
pub fn withholds_personal_fact(raw: &ChatMessage) -> bool {
    states_own_contact(&raw.content) || mentions_key(&raw.content)
}

fn media_kind(content_type: &str, voice: bool) -> Option<MediaKind> {
    if AUDIO_TYPES.contains(&content_type) {
        return Some(if voice {
            MediaKind::Voice
        } else {
            MediaKind::Audio
        });
    }
    IMAGE_TYPES
        .contains(&content_type)
        .then_some(MediaKind::Image)
}

/// The attachments worth keeping a pending media row for: an allowlisted declared type served from
/// Discord's CDN. A URL anywhere else is a host the process would later be pointed at by somebody
/// else's payload.
pub fn media_of(raw: &ChatMessage) -> Vec<MediaRef> {
    let reference = |attachment: &super::model::Attachment| {
        let content_type = declared_type(attachment.content_type.as_deref());
        let kind = media_kind(&content_type, raw.voice)?;
        from_discord_cdn(&attachment.url).then(|| MediaRef {
            attachment_id: attachment.id,
            kind,
            content_type,
            byte_size: attachment.size,
            url: attachment.url.clone(),
            filename: attachment.filename.clone(),
            duration_seconds: attachment.duration,
        })
    };
    raw.attachments.iter().filter_map(reference).collect()
}

/// Converts a platform message, or `None` when it must not be indexed.
pub fn to_message(raw: &ChatMessage) -> Option<Message> {
    let (channel, thread_id) = channel_of(&raw.place);
    let channel = channel.filter(|_| !withholds_personal_fact(raw))?;
    let author = PersonRef::new(PLATFORM, raw.author.user.id);
    let mentioned = raw
        .mentions
        .iter()
        .map(|user| PersonRef::new(PLATFORM, user.id));
    Some(Message {
        edited_at: raw.edited_at,
        reply_to_id: raw.reply_to,
        thread_id,
        author_display: display_name(&raw.author),
        // Captured as structure rather than left in the text: "what did people ask me?" must not
        // depend on scanning message bodies for a mention.
        mentions: mentioned.collect(),
        media: media_of(raw),
        ..Message::new(raw.id, channel, author, raw.content.clone(), raw.created_at)
    })
}

/// Bots are never ingested, ourselves least of all. Our own answers quote the corpus; ingesting them
/// feeds retrieval its own output.
pub fn is_ingestable(raw: &ChatMessage) -> bool {
    !raw.author.user.bot && channel_of(&raw.place).0.is_some() && !withholds_personal_fact(raw)
}

/// The platform asked us to wait, for as long as it says if it says so.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
#[error("rate limited")]
pub struct RateLimited {
    pub retry_after: Option<Duration>,
}

/// The interval the platform asked us to wait, or `None` if this is not a rate limit.
///
/// The REST client absorbs most 429s itself, so reaching here means it gave up. Waiting is still
/// cheaper than failing the page.
pub fn retry_after(error: &anyhow::Error) -> Option<Duration> {
    if let Some(limited) = error.downcast_ref::<RateLimited>() {
        return Some(limited.retry_after.unwrap_or(DEFAULT_RETRY));
    }
    let status = error
        .downcast_ref::<RestError>()
        .and_then(RestError::status);
    (status == Some(429)).then_some(DEFAULT_RETRY)
}

// --- reading history -----------------------------------------------------------------

/// Pages of raw platform history, newest first.
#[async_trait]
pub trait HistoryReader: Send + Sync {
    async fn fetch(
        &self,
        channel: &ChannelRef,
        before_message_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<ChatMessage>>;

    /// One raw message; `None` only when the platform says that it does not exist.
    async fn message(
        &self,
        channel: &ChannelRef,
        message_id: i64,
    ) -> anyhow::Result<Option<ChatMessage>>;
}

pub struct DiscordHistoryReader {
    client: Arc<Client>,
}

impl DiscordHistoryReader {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl HistoryReader for DiscordHistoryReader {
    async fn fetch(
        &self,
        channel: &ChannelRef,
        before_message_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        let id = channel.platform_channel_id;
        if !self.client.cache().holds_channel(id) {
            // Not cached yet, or the bot lost access. An empty page could not be told from the end
            // of the history and would mark the channel fully imported.
            tracing::warn!(channel = %channel, "backfill.channel_unavailable");
            return Err(SourceUnavailable(channel.to_string()).into());
        }
        Ok(self.client.history(id, before_message_id, limit).await?)
    }

    async fn message(
        &self,
        channel: &ChannelRef,
        message_id: i64,
    ) -> anyhow::Result<Option<ChatMessage>> {
        let id = channel.platform_channel_id;
        Ok(self.client.message(id, message_id).await?)
    }
}

/// Implements [`ChatSource`] over the Discord gateway and REST history.
pub struct DiscordChatSource {
    reader: Arc<dyn HistoryReader>,
    sleep: Sleeper,
    max_attempts: u32,
    live: mpsc::UnboundedSender<Message>,
    captured: Mutex<mpsc::UnboundedReceiver<Message>>,
    pending: AtomicUsize,
}

impl DiscordChatSource {
    pub fn new(reader: Arc<dyn HistoryReader>) -> Self {
        let (live, captured) = mpsc::unbounded_channel();
        Self {
            reader,
            sleep: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
            max_attempts: MAX_RATE_LIMIT_ATTEMPTS,
            live,
            captured: Mutex::new(captured),
            pending: AtomicUsize::new(0),
        }
    }

    #[must_use]
    pub fn with_sleep(mut self, sleep: Sleeper, max_attempts: u32) -> Self {
        self.sleep = sleep;
        self.max_attempts = max_attempts;
        self
    }

    /// Hands a live message to the stream. Called from the gateway handler.
    pub fn publish(&self, message: Message) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        // Fails only without a receiver, which this object owns.
        let _ = self.live.send(message);
    }

    /// Live messages captured but not yet persisted; reported as health.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    /// Asks until the platform answers something other than "wait". The caller keeps its position, so
    /// waiting costs time and nothing else.
    async fn asked<T, F: Future<Output = anyhow::Result<T>>>(
        &self,
        channel: &ChannelRef,
        ask: impl Fn() -> F,
    ) -> anyhow::Result<T> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let error = match ask().await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            let Some(wait) = retry_after(&error).filter(|_| attempt < self.max_attempts) else {
                return Err(error);
            };
            tracing::warn!(
                channel = %channel,
                retry_after = wait.as_secs_f64(),
                attempt,
                "backfill.rate_limited"
            );
            (self.sleep)(wait).await;
        }
    }

    async fn next(&self) -> Option<Message> {
        let message = self.captured.lock().await.recv().await?;
        self.pending.fetch_sub(1, Ordering::SeqCst);
        Some(message)
    }
}

#[async_trait]
impl ChatSource for DiscordChatSource {
    async fn backfill(
        &self,
        channel: &ChannelRef,
        before_message_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<HistoryPage> {
        let ask = || self.reader.fetch(channel, before_message_id, limit);
        Ok(history_page(&self.asked(channel, ask).await?, limit))
    }

    async fn message(
        &self,
        channel: &ChannelRef,
        message_id: i64,
    ) -> anyhow::Result<Option<Message>> {
        let ask = || self.reader.message(channel, message_id);
        let found = self.asked(channel, ask).await?;
        Ok(found.filter(is_ingestable).as_ref().and_then(to_message))
    }

    fn stream(&self) -> BoxStream<'_, Message> {
        stream::unfold(self, |source| async move {
            Some((source.next().await?, source))
        })
        .boxed()
    }
}

/// What we keep of a page Discord sent, and where that page ended.
fn history_page(raw: &[ChatMessage], limit: usize) -> HistoryPage {
    let kept = raw.iter().filter(|message| is_ingestable(message));
    let oldest = raw.iter().min_by_key(|message| message.id);
    HistoryPage {
        messages: kept.filter_map(to_message).collect(),
        oldest: oldest.map(|message| OldestSeen {
            message_id: message.id,
            created_at: message.created_at,
        }),
        is_last: raw.len() < limit,
    }
}

// --- reconciliation -------------------------------------------------------------------

/// The slice of the corpus reconciliation compares against.
///
/// Separate from [`Store`] on purpose: this is the only read path that is not scoped to a viewer,
/// and it returns revisions rather than content.
#[async_trait]
pub trait RevisionLedger: Send + Sync {
    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions>;

    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>>;
}

/// The ledger is the store, seen through its unscoped reads.
pub struct StoredRevisions(pub Arc<dyn Store>);

#[async_trait]
impl RevisionLedger for StoredRevisions {
    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions> {
        self.0.stored_revisions(channel, since).await
    }

    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
        self.0.stored_thread_revisions(channel, since).await
    }
}

/// Where edits and deletions are applied.
#[async_trait]
pub trait CorrectionSink: Send + Sync {
    async fn handle_edit(&self, message: &Message) -> anyhow::Result<()>;

    async fn handle_delete(&self, message_id: i64, at: DateTime<Utc>) -> anyhow::Result<()>;
}

#[async_trait]
impl CorrectionSink for IngestService {
    async fn handle_edit(&self, message: &Message) -> anyhow::Result<()> {
        Self::handle_edit(self, message).await
    }

    async fn handle_delete(&self, message_id: i64, at: DateTime<Utc>) -> anyhow::Result<()> {
        let deletion = Deletion {
            at: Some(at),
            ..Deletion::default()
        };
        Self::handle_delete(self, message_id, &deletion).await
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub scanned: usize,
    pub updated: usize,
    pub deleted: usize,
}

/// How far back a pass reads.
#[derive(Clone, Copy)]
struct Reach {
    since: DateTime<Utc>,
    /// Nothing older than this message is looked at.
    oldest_id: i64,
    max_pages: usize,
}

impl Reach {
    fn covers(&self, message_id: i64, created_at: DateTime<Utc>) -> bool {
        created_at >= self.since && message_id >= self.oldest_id
    }
}

/// Re-reads history and repairs what the gateway could not tell us.
///
/// A message missing from a re-read may be deleted. It may also be one that history does not list, so
/// the platform is asked about that message itself before it is deleted here, which is for good. A
/// changed revision is the only evidence that a message was edited.
pub struct Reconciler {
    source: Arc<dyn ChatSource>,
    ledger: Arc<dyn RevisionLedger>,
    sink: Arc<dyn CorrectionSink>,
    page_size: usize,
    max_pages: usize,
    now: Clock,
}

impl Reconciler {
    pub fn new(
        source: Arc<dyn ChatSource>,
        ledger: Arc<dyn RevisionLedger>,
        sink: Arc<dyn CorrectionSink>,
    ) -> Self {
        Self {
            source,
            ledger,
            sink,
            page_size: PAGE_SIZE,
            max_pages: MAX_PAGES,
            now: system_clock(),
        }
    }

    #[must_use]
    pub fn with_pages(mut self, page_size: usize, max_pages: usize) -> Self {
        self.page_size = page_size;
        self.max_pages = max_pages;
        self
    }

    #[must_use]
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    /// Compares what was said in `channel` and its threads from `since` on.
    pub async fn reconcile(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<ReconcileReport> {
        // Before the channel is read: a message posted between the two reads would otherwise be stored
        // and not live, which is what a deleted one looks like.
        let stored = self.ledger.stored_revisions(channel, since).await?;
        let threads = self.ledger.stored_thread_revisions(channel, since).await?;
        let reach = |_: &Revisions| Reach {
            since,
            oldest_id: i64::MIN,
            max_pages: self.max_pages,
        };
        self.compare_all(channel, &stored, &threads, reach).await
    }

    /// Compares everything stored of `channel` and its threads, however old. What is older than the
    /// oldest stored message is left to the history import.
    pub async fn reconcile_history(&self, channel: &ChannelRef) -> anyhow::Result<ReconcileReport> {
        let since = DateTime::UNIX_EPOCH;
        let stored = self.ledger.stored_revisions(channel, since).await?;
        let threads = self.ledger.stored_thread_revisions(channel, since).await?;
        let reach = |stored: &Revisions| Reach {
            since,
            oldest_id: stored.keys().next().copied().unwrap_or(i64::MAX),
            max_pages: usize::MAX,
        };
        self.compare_all(channel, &stored, &threads, reach).await
    }

    async fn compare_all(
        &self,
        channel: &ChannelRef,
        stored: &Revisions,
        threads: &BTreeMap<i64, Revisions>,
        reach: impl Fn(&Revisions) -> Reach + Send + Sync,
    ) -> anyhow::Result<ReconcileReport> {
        let mut report = self.compare(channel, stored, reach(stored)).await?;
        for (thread, stored) in threads {
            let place = ChannelRef::new(channel.platform.clone(), *thread);
            match self.compare(&place, stored, reach(stored)).await {
                Ok(found) => {
                    report.scanned += found.scanned;
                    report.updated += found.updated;
                    report.deleted += found.deleted;
                }
                // An archived thread is not in the cache until somebody writes in it again.
                Err(error) if error.is::<SourceUnavailable>() => {}
                Err(error) => return Err(error),
            }
        }
        Ok(report)
    }

    /// Page by page, so that a long history is never held whole.
    async fn compare(
        &self,
        place: &ChannelRef,
        stored: &Revisions,
        reach: Reach,
    ) -> anyhow::Result<ReconcileReport> {
        let mut report = ReconcileReport::default();
        let mut before = None;
        for _ in 0..reach.max_pages {
            let page = self.source.backfill(place, before, self.page_size).await?;
            let is_older = |oldest: &OldestSeen| reach.covers(oldest.message_id, oldest.created_at);
            let next = page.oldest.filter(is_older).filter(|_| !page.is_last);
            let next = next.map(|oldest| oldest.message_id);
            let span = next.unwrap_or(i64::MIN)..before.unwrap_or(i64::MAX);
            self.compare_page(place, &page.messages, stored, (reach, span), &mut report)
                .await?;
            before = next;
            if before.is_none() {
                break;
            }
        }
        if before.is_some() {
            tracing::warn!(channel = %place, down_to = before, "reconcile.window_not_read_whole");
        }
        let ReconcileReport {
            updated, deleted, ..
        } = report;
        if updated > 0 || deleted > 0 {
            tracing::info!(channel = %place, updated, deleted, "reconcile.repaired");
        }
        Ok(report)
    }

    /// `live` is every message we keep of those with an id in `span`.
    async fn compare_page(
        &self,
        place: &ChannelRef,
        live: &[Message],
        stored: &Revisions,
        (reach, span): (Reach, Range<i64>),
        report: &mut ReconcileReport,
    ) -> anyhow::Result<()> {
        for message in live {
            if !reach.covers(message.platform_message_id, message.created_at) {
                continue;
            }
            report.scanned += 1;
            // Covers both an edit we missed and a message posted during the outage: in each case
            // what we hold differs from what is there.
            if stored.get(&message.platform_message_id) != Some(&message.revision()) {
                self.sink.handle_edit(message).await?;
                report.updated += 1;
            }
        }
        let present: HashSet<i64> = live.iter().map(|m| m.platform_message_id).collect();
        for (message_id, _) in stored.range(span) {
            if present.contains(message_id) {
                continue;
            }
            if self.source.message(place, *message_id).await?.is_some() {
                tracing::warn!(channel = %place, message_id, "reconcile.missing_but_not_deleted");
                continue;
            }
            self.sink.handle_delete(*message_id, (self.now)()).await?;
            report.deleted += 1;
        }
        Ok(())
    }
}

pub fn reconcile_window(lookback: TimeDelta, now: DateTime<Utc>) -> DateTime<Utc> {
    now - lookback
}
