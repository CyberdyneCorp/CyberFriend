//! Telling somebody an obligation was addressed to them, and stopping.
//!
//! Every other surface in this system waits to be asked. A message nobody requested is the assistant
//! spending their attention rather than its own, so the feature is bounded on every side.
//!
//! *Only the person an obligation names.* Never a group, never a channel. Group-addressed asks carry
//! no addressee person id at all, so the enqueue statement cannot produce a row for one.
//!
//! *Batched, and rate-limited.* An obligation waits out a batching window, so a busy morning is one
//! message; a person is messaged at most once per configured interval, and a delivery that failed
//! spends that interval too. Reaching the limit makes pending notifications wait, never drops them.
//!
//! *Stoppable, and never to somebody who opted out.* The exclusion list is a predicate in every
//! statement, plus a trigger.
//!
//! *Only what they can still read.* Extraction and delivery are separated by a queue and access
//! changes in between, so the recipient's readable channels are resolved from live guild state
//! immediately before the message is composed and bound into the read as a predicate.
//!
//! The two halves never share a process. [`ObligationNotifier`] runs where extraction runs and only
//! writes queue rows. [`NotificationDelivery`] runs where Discord is reachable and only drains them.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use crate::{
    domain::identity::PersonRef,
    ports::{
        acl::AclResolver,
        notifications::{
            DeliveryResult, NotificationDraft, NotificationPreference, NotificationQueue,
            NotificationSender, Recipient,
        },
    },
};

/// The numbers this feature is tuned by. Guesses until people use it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotificationPolicy {
    /// How long an obligation waits for the others that will join its message.
    pub batch_window: TimeDelta,
    /// The rate: at most one message per person per interval.
    pub min_interval: TimeDelta,
    /// No notification is ever queued for an obligation older than this.
    ///
    /// Not a comfort setting. The backlog extraction pass reads a year of imported history, and every
    /// ask it finds is new to the queue; without this the first sweep after a deploy would send
    /// everybody in the server a message about everything they were ever asked.
    pub max_age: TimeDelta,
    /// A notification nobody could be sent by now is no longer news.
    pub expire_after: TimeDelta,
    /// Obligations named in one message. The rest are counted, not listed.
    pub max_items: usize,
    /// People messaged in one drain pass.
    pub recipients_per_pass: usize,
    /// Obligations queued in one sweep. Bounds a burst, not the total.
    pub queued_per_sweep: usize,
    /// The confidence the answer path refuses to report below. An extraction too weak to list on
    /// request is far too weak to send unasked.
    pub min_confidence: f64,
}

impl Default for NotificationPolicy {
    fn default() -> Self {
        Self {
            batch_window: TimeDelta::minutes(5),
            min_interval: TimeDelta::hours(1),
            max_age: TimeDelta::hours(24),
            expire_after: TimeDelta::days(3),
            max_items: 10,
            recipients_per_pass: 20,
            queued_per_sweep: 200,
            min_confidence: 0.6,
        }
    }
}

impl NotificationPolicy {
    pub fn not_before(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        now - self.max_age
    }

    pub fn expiry(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        now - self.expire_after
    }
}

/// One pass of the enqueue sweep, for the health endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SweepReport {
    pub queued: u64,
    pub withdrawn: u64,
    pub expired: u64,
    pub pending: i64,
    pub pending_capped: bool,
    /// Seconds since the epoch. Set by the loop that ran the pass.
    pub last_run_at: Option<f64>,
}

impl SweepReport {
    pub fn as_json(&self) -> Value {
        json!({
            "queued": self.queued,
            "withdrawn": self.withdrawn,
            "expired": self.expired,
            "pending": self.pending,
            "pending_capped": self.pending_capped,
            "last_run_at": self.last_run_at,
        })
    }
}

/// One pass of the drain, for the health endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeliveryReport {
    pub considered: usize,
    pub sent: usize,
    pub items: usize,
    /// How often somebody would have been told about a channel they can no longer read, which is
    /// what the send-time re-check exists to prevent.
    pub unreadable: u64,
    pub nothing_to_say: usize,
    pub closed: usize,
    pub failed: usize,
}

impl DeliveryReport {
    pub fn as_json(&self) -> Value {
        json!({
            "considered": self.considered,
            "sent": self.sent,
            "items": self.items,
            "unreadable": self.unreadable,
            "nothing_to_say": self.nothing_to_say,
            "closed": self.closed,
            "failed": self.failed,
        })
    }
}

/// How much of the queue is counted for health. A figure, not a total.
pub const DEPTH_CAP: usize = 1_000;

/// How far past the message's own cap one batch is read, so that what was left out can be counted.
///
/// Somebody with more than this waiting is told a number that under-states the rest, which is the
/// right direction to be wrong in for a message nobody asked for.
pub const OMITTED_PROBE: usize = 50;

/// The ingest half: turns extracted obligations into queue rows.
///
/// Deliberately not called from extraction itself. The live pass and the backlog pass both produce
/// asks; a sweep over the ask table catches both, cannot be forgotten by a future third writer, and
/// is idempotent because the queue row is keyed by the ask.
pub struct ObligationNotifier {
    queue: Arc<dyn NotificationQueue>,
    policy: NotificationPolicy,
}

impl ObligationNotifier {
    pub fn new(queue: Arc<dyn NotificationQueue>, policy: NotificationPolicy) -> Self {
        Self { queue, policy }
    }

    /// Queues what is new, and settles what will never be sent.
    pub async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<SweepReport> {
        let (queue, policy) = (&self.queue, &self.policy);
        let (not_before, limit) = (policy.not_before(now), policy.queued_per_sweep);
        let queued = queue
            .queue_obligations(now, policy.min_confidence, not_before, limit)
            .await?;
        // Before anything is sent rather than after: somebody who replies or ticks inside the
        // batching window is never messaged at all.
        let withdrawn = queue.withdraw_settled_asks(now).await?;
        let expired = queue.expire_pending(policy.expiry(now), now).await?;
        let depth = queue.depth(DEPTH_CAP).await?;
        let pending = depth.pending;
        if queued > 0 || withdrawn > 0 || expired > 0 {
            tracing::info!(queued, withdrawn, expired, pending, "notifications.swept");
        }
        Ok(SweepReport {
            queued,
            withdrawn,
            expired,
            pending,
            pending_capped: depth.capped,
            last_run_at: None,
        })
    }
}

/// The bot half: drains the queue through whatever can reach a person.
///
/// The order here is the feature. Who is due comes back with no content in it; then, and only then,
/// the recipient's readable channels are resolved from live guild state and bound into the read that
/// decides what they are told.
pub struct NotificationDelivery {
    queue: Arc<dyn NotificationQueue>,
    acl: Arc<dyn AclResolver>,
    sender: Arc<dyn NotificationSender>,
    policy: NotificationPolicy,
}

impl NotificationDelivery {
    pub fn new(
        queue: Arc<dyn NotificationQueue>,
        acl: Arc<dyn AclResolver>,
        sender: Arc<dyn NotificationSender>,
        policy: NotificationPolicy,
    ) -> Self {
        Self {
            queue,
            acl,
            sender,
            policy,
        }
    }

    /// Sends one batch to each person who is due one.
    pub async fn deliver(&self, now: DateTime<Utc>) -> anyhow::Result<DeliveryReport> {
        let NotificationPolicy {
            batch_window,
            min_interval,
            recipients_per_pass,
            ..
        } = self.policy;
        let recipients = self
            .queue
            .recipients_due(now, batch_window, min_interval, recipients_per_pass)
            .await?;
        let mut report = DeliveryReport {
            considered: recipients.len(),
            ..DeliveryReport::default()
        };
        for recipient in recipients {
            self.deliver_to(recipient, now, &mut report).await?;
        }
        Ok(report)
    }

    async fn deliver_to(
        &self,
        recipient: Recipient,
        now: DateTime<Utc>,
        report: &mut DeliveryReport,
    ) -> anyhow::Result<()> {
        let person = recipient.person;
        // The send-time re-check, resolved now and not at extraction. Everything below is bounded by
        // it.
        let viewer = self.acl.resolve_viewer(&person).await?;
        if viewer.visible_channels.is_empty() {
            // Either they left the server or the guild cache is cold, and the two look identical from
            // here. Nothing is settled: a reconnect must not discard everybody's queue.
            tracing::info!(%person, "notifications.viewer_unresolved");
            report.nothing_to_say += 1;
            return Ok(());
        }

        let limit = self.policy.max_items + OMITTED_PROBE;
        let mut items = self.queue.pending_for(&viewer, limit).await?;
        // The complement, under the same readable set: obligations from channels they have lost
        // access to are settled unsent rather than left to make this person due for ever.
        let dropped = self.queue.settle_unreadable(&viewer, now).await?;
        if dropped > 0 {
            tracing::info!(%person, dropped, "notifications.access_revoked_before_sending");
            report.unreadable += dropped;
        }
        if items.is_empty() {
            report.nothing_to_say += 1;
            return Ok(());
        }

        let omitted = items.len().saturating_sub(self.policy.max_items);
        items.truncate(self.policy.max_items);
        let draft = NotificationDraft {
            person,
            items,
            omitted,
            say_how_to_stop: recipient.first_time,
        };
        self.send(&draft, now, report).await
    }

    async fn send(
        &self,
        draft: &NotificationDraft,
        now: DateTime<Utc>,
        report: &mut DeliveryReport,
    ) -> anyhow::Result<()> {
        let person = &draft.person;
        // One unreachable person must not end the pass. An error is treated exactly like a reported
        // failure: the platform was asked to deliver and did not say it had.
        let result = self.sender.send(draft).await.unwrap_or_else(|error| {
            tracing::error!(%person, ?error, "notifications.send_failed");
            DeliveryResult::Failed
        });
        match result {
            DeliveryResult::Closed => {
                // Recorded, their queue settled, and they are excluded from every later pass by
                // predicate: they have effectively already said no.
                let settled = self.queue.record_undeliverable(person, now).await?;
                tracing::info!(%person, settled, "notifications.direct_messages_closed");
                report.closed += 1;
            }
            DeliveryResult::Failed => {
                // The rows stay pending, but the attempt is stamped, and the rate limit reads that
                // stamp. Without it the next drain pass picks this person up again seconds later. It
                // matters most where the failure is partial: a batch rendered as more than one
                // message can fail after the first has landed, and so can a send whose response is
                // lost after it was accepted.
                self.queue.record_attempt(person, now).await?;
                tracing::info!(%person, "notifications.delivery_attempt_failed");
                report.failed += 1;
            }
            DeliveryResult::Sent => {
                self.queue.mark_sent(person, &draft.ask_keys(), now).await?;
                tracing::info!(
                    %person,
                    items = draft.items.len(),
                    first_time = draft.say_how_to_stop,
                    "notifications.sent"
                );
                report.sent += 1;
                report.items += draft.items.len();
            }
        }
        Ok(())
    }
}

/// A person's own switch, over their authenticated account and no other.
///
/// Separate from delivery because it is reachable from the command surface and delivery is not, and
/// has to work whether or not anything is currently queued for them.
pub struct NotificationPreferences {
    queue: Arc<dyn NotificationQueue>,
}

impl NotificationPreferences {
    pub fn new(queue: Arc<dyn NotificationQueue>) -> Self {
        Self { queue }
    }

    pub async fn turn_off(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference> {
        tracing::info!(%person, "notifications.turned_off");
        self.queue.set_enabled(person, false).await
    }

    pub async fn turn_on(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference> {
        tracing::info!(%person, "notifications.turned_on");
        self.queue.set_enabled(person, true).await
    }

    pub async fn current(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference> {
        self.queue.preference(person).await
    }
}
