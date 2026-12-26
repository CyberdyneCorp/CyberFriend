//! Ports for the messages the assistant sends without being asked.
//!
//! Two halves of one feature that never share a process: obligations are extracted where ingestion
//! runs, Discord is reachable only where the bot holds its gateway connection. So the queue is the
//! seam, and access can change in between.
//!
//! Every method that returns something to *send* takes a [`Viewer`], resolved from live guild state
//! at the moment of sending, not of extraction. A notification is an unsolicited message about a
//! conversation, so the permission that let it be queued is not the permission that lets it be
//! delivered.
//!
//! There is deliberately no method that returns another person's pending notifications, and none
//! that takes a person and returns content. "Show me what Hezron has been told he owes" is not
//! expressible through this port.
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::domain::identity::{ChannelRef, PersonRef, Viewer};

/// How a queued notification settled. The table's CHECK constraint names the same values.
///
/// Kept rather than deleted, because "why was I never told about this?" is the question this
/// feature will be asked, and a removed row answers it with silence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotificationOutcome {
    Sent,
    /// The recipient could no longer read the source channel at send time.
    Unreadable,
    /// The ask was answered or corrected before anybody was told about it.
    Withdrawn,
    /// Their direct messages are closed.
    Undeliverable,
    /// It sat in the queue past its shelf life.
    Expired,
}

impl NotificationOutcome {
    pub const ALL: [Self; 5] = [
        Self::Sent,
        Self::Unreadable,
        Self::Withdrawn,
        Self::Undeliverable,
        Self::Expired,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Unreadable => "unreadable",
            Self::Withdrawn => "withdrawn",
            Self::Undeliverable => "undeliverable",
            Self::Expired => "expired",
        }
    }
}

/// What happened when the platform was asked to deliver one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeliveryResult {
    Sent,
    /// Refused because the person does not accept direct messages from us. Distinct from `Failed`
    /// on purpose: this one must stop the retrying.
    Closed,
    /// Anything transient: a timeout, a 500, a rate limit. Tried again.
    Failed,
}

impl DeliveryResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Closed => "closed",
            Self::Failed => "failed",
        }
    }
}

/// Somebody with pending notifications who is due a message.
///
/// Carries no content. Who is due is decided without a viewer, because it is a question about queue
/// rows and preferences; what they are told is decided afterwards, under their viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub person: PersonRef,
    /// Whether this is the first message we ever send them, which has to say how to stop.
    pub first_time: bool,
}

/// One obligation the recipient may still read the source of.
///
/// Only ever produced by a read that bound the recipient's *current* readable channels, so holding
/// one of these is already the permission check having passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingNotification {
    pub ask_key: String,
    pub channel: ChannelRef,
    pub channel_name: String,
    pub source_message_id: i64,
    /// The ask's kind, as `AskKind` spells it. Text because a port may know the domain and nothing
    /// above it.
    pub kind: String,
    pub requester_display: String,
    /// The extracted obligation, in the model's words.
    pub text: String,
    /// A short quotation of the source message. Content, and therefore data.
    pub excerpt: String,
    pub asked_at: DateTime<Utc>,
}

/// What one person has said about being messaged, and what we learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationPreference {
    pub enabled: bool,
    pub undeliverable: bool,
}

impl Default for NotificationPreference {
    fn default() -> Self {
        Self {
            enabled: true,
            undeliverable: false,
        }
    }
}

impl NotificationPreference {
    pub fn deliverable(self) -> bool {
        self.enabled && !self.undeliverable
    }
}

/// Queue health, with no content in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueDepth {
    pub pending: i64,
    pub capped: bool,
}

/// The seam between extraction and delivery.
#[async_trait]
pub trait NotificationQueue: Send + Sync {
    /// Queues obligations addressed to an individual. Returns rows added.
    ///
    /// Idempotent: the row is keyed by the ask, and a settled row is never re-queued. `not_before`
    /// keeps a first deployment, or a backlog pass reading a year of history, from messaging
    /// everybody about things they were asked months ago.
    async fn queue_obligations(
        &self,
        now: DateTime<Utc>,
        min_confidence: f64,
        not_before: DateTime<Utc>,
        limit: usize,
    ) -> anyhow::Result<u64>;

    /// Settles pending rows whose ask is no longer outstanding, so somebody who ticks the message
    /// within the batching window is never messaged about it.
    async fn withdraw_settled_asks(&self, now: DateTime<Utc>) -> anyhow::Result<u64>;

    /// Settles pending rows older than `cutoff`, so none is sent very late.
    async fn expire_pending(
        &self,
        cutoff: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;

    /// Who is due a batch: opted in, not rate-limited, reachable.
    ///
    /// Returns identities only. Opt-out, the person's own switch, the closed-DM record and the rate
    /// limit are all predicates in the statement, never checks a caller could forget.
    async fn recipients_due(
        &self,
        now: DateTime<Utc>,
        batch_window: TimeDelta,
        min_interval: TimeDelta,
        limit: usize,
    ) -> anyhow::Result<Vec<Recipient>>;

    /// The viewer's pending notifications, from channels they may read NOW.
    ///
    /// The viewer is resolved immediately before this call. The readable set is bound into the
    /// statement's WHERE clause, so an obligation from a channel they have lost access to is not
    /// returned rather than returned and then filtered.
    async fn pending_for(
        &self,
        viewer: &Viewer,
        limit: usize,
    ) -> anyhow::Result<Vec<PendingNotification>>;

    /// Settles the viewer's pending rows they may no longer read.
    ///
    /// The complement of `pending_for` under the same bound set. Without it a person who leaves a
    /// channel keeps coming up as due forever.
    async fn settle_unreadable(&self, viewer: &Viewer, now: DateTime<Utc>) -> anyhow::Result<u64>;

    /// Records delivery, and starts the person's rate-limit interval.
    async fn mark_sent(
        &self,
        person: &PersonRef,
        ask_keys: &[String],
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;

    /// Records a delivery that was attempted and did not succeed.
    ///
    /// The rate limit has to bound attempts and not only deliveries: a send that failed may still
    /// have put a message in front of the person. Without this the next drain pass seconds later
    /// picks the same person up again.
    ///
    /// Deliberately not `mark_sent`: nothing is settled, so the obligations are tried again once
    /// the interval has passed, and nothing records that this person has ever been messaged, so the
    /// first message that does land still says how to stop.
    async fn record_attempt(&self, person: &PersonRef, now: DateTime<Utc>) -> anyhow::Result<()>;

    /// Records that their direct messages are closed, and stops retrying.
    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;

    /// Turns notifications off, or back on. Returns the preference stored.
    async fn set_enabled(
        &self,
        person: &PersonRef,
        enabled: bool,
    ) -> anyhow::Result<NotificationPreference>;

    /// What the person has chosen. Their own, keyed by their account.
    async fn preference(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference>;

    /// How much is waiting, counted no further than `cap`.
    async fn depth(&self, cap: usize) -> anyhow::Result<QueueDepth>;
}

/// One batched message, before a platform has rendered it.
///
/// Structured because escaping, link masking and the wording of "how to stop" are platform
/// concerns. What the app decides is *what is said*: to whom, about which obligations, and whether
/// this person has to be told how to stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationDraft {
    pub person: PersonRef,
    pub items: Vec<PendingNotification>,
    /// Obligations left out because the message would otherwise be a wall.
    pub omitted: usize,
    /// True only on the first message this person has ever been sent.
    pub say_how_to_stop: bool,
}

impl NotificationDraft {
    pub fn ask_keys(&self) -> Vec<String> {
        self.items.iter().map(|item| item.ask_key.clone()).collect()
    }
}

/// Delivers one drafted message, and says what the platform did with it.
#[async_trait]
pub trait NotificationSender: Send + Sync {
    async fn send(&self, draft: &NotificationDraft) -> anyhow::Result<DeliveryResult>;
}
