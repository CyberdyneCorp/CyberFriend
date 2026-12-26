//! How the drain decides what to send, and what it refuses to send.
//!
//! The queue's own bounds are SQL. What is proved here is the sequence the delivery service
//! performs, because the sequence is where this feature can go wrong without any statement being
//! wrong: resolving the viewer *before* reading what to send, settling what the viewer may no longer
//! read, and never marking anything sent that was not.
use std::{collections::BTreeMap, sync::Arc};

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    app::notifications::{
        DeliveryReport, NotificationDelivery, NotificationPolicy, NotificationPreferences,
        ObligationNotifier,
    },
    domain::identity::ChannelRef,
    ports::notifications::{DeliveryResult, NotificationDraft, PendingNotification, Recipient},
    testing::{
        acl_resolver::FakeAcl,
        builders::{bob, open_channel, private_channel, viewer},
        notification_queue::{FakeQueue, FakeSender},
    },
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 10, 9, 0, 0).unwrap()
}

fn policy() -> NotificationPolicy {
    NotificationPolicy {
        max_items: 2,
        ..NotificationPolicy::default()
    }
}

fn item(key: &str) -> PendingNotification {
    PendingNotification {
        ask_key: key.into(),
        channel: open_channel(),
        channel_name: "general".into(),
        source_message_id: 7,
        kind: "request".into(),
        requester_display: "alice".into(),
        text: "review the migration".into(),
        excerpt: "can you review the migration?".into(),
        asked_at: now(),
    }
}

fn private_item(key: &str) -> PendingNotification {
    PendingNotification {
        channel: private_channel(),
        ..item(key)
    }
}

/// Bob is due a message about these, for the first time.
fn waiting(items: Vec<PendingNotification>) -> FakeQueue {
    FakeQueue {
        due: vec![Recipient {
            person: bob(),
            first_time: true,
        }],
        pending: BTreeMap::from([(bob(), items)]),
        ..FakeQueue::default()
    }
}

/// One drain pass, and what it touched.
struct Pass {
    report: DeliveryReport,
    queue: Arc<FakeQueue>,
    drafts: Vec<NotificationDraft>,
}

async fn deliver_to_reader_of(
    readable: &[ChannelRef],
    queue: FakeQueue,
    sender: FakeSender,
) -> Pass {
    let (queue, sender) = (Arc::new(queue), Arc::new(sender));
    let acl = Arc::new(FakeAcl::letting(&bob(), readable.iter().cloned()));
    let delivery = NotificationDelivery::new(queue.clone(), acl, sender.clone(), policy());
    let report = delivery.deliver(now()).await.unwrap();
    Pass {
        report,
        queue,
        drafts: sender.drafts.get(),
    }
}

/// Bob can read the open channel only, and is reached.
async fn deliver(queue: FakeQueue) -> Pass {
    let sender = FakeSender::answering(DeliveryResult::Sent);
    deliver_to_reader_of(&[open_channel()], queue, sender).await
}

/// One item is waiting, and this is how sending it ends.
async fn deliver_through(sender: FakeSender) -> Pass {
    deliver_to_reader_of(&[open_channel()], waiting(vec![item("k1")]), sender).await
}

// --- batching ---------------------------------------------------------------

#[tokio::test]
async fn several_obligations_become_one_message() {
    let pass = deliver(waiting(vec![item("k1"), item("k2")])).await;
    assert_eq!(pass.drafts.len(), 1);
    assert_eq!(pass.drafts[0].ask_keys(), ["k1", "k2"]);
    assert_eq!((pass.report.sent, pass.report.items), (1, 2));
}

/// The rest stay queued: nothing is dropped, the message is just shorter.
#[tokio::test]
async fn a_long_batch_is_capped_and_the_rest_are_counted() {
    let items = (0..5).map(|n| item(&format!("k{n}"))).collect();
    let pass = deliver(waiting(items)).await;

    let draft = &pass.drafts[0];
    assert_eq!(draft.items.len(), policy().max_items);
    assert_eq!(draft.omitted, 3);
    // Only what was named is settled; the rest are still owed.
    assert_eq!(pass.queue.sent.get(), [(bob(), draft.ask_keys())]);
}

// --- the send-time permission re-check --------------------------------------

/// The ordering is the feature: read under the viewer, not before it.
#[tokio::test]
async fn the_viewer_is_resolved_before_anything_is_read() {
    let pass = deliver(waiting(vec![item("k1")])).await;
    let expected = [viewer(bob(), [open_channel()])];
    assert_eq!(pass.queue.viewers_read.get(), expected);
}

/// They can read something, so this is a revocation rather than a cold cache.
#[tokio::test]
async fn an_obligation_from_a_channel_they_lost_is_not_sent() {
    let pass = deliver(waiting(vec![private_item("k1")])).await;
    assert!(pass.drafts.is_empty());
    assert!(pass.queue.sent.get().is_empty());
    assert_eq!(pass.report.unreadable, 1);
    let expected = [viewer(bob(), [open_channel()])];
    assert_eq!(pass.queue.settled_unreadable.get(), expected);
}

#[tokio::test]
async fn only_the_readable_half_of_a_batch_is_sent() {
    let pass = deliver(waiting(vec![item("k1"), private_item("k2")])).await;
    assert_eq!(pass.drafts[0].ask_keys(), ["k1"]);
}

/// Nothing readable is a reconnect as often as a departure.
#[tokio::test]
async fn a_cold_guild_cache_sends_and_settles_nothing() {
    let sender = FakeSender::answering(DeliveryResult::Sent);
    let pass = deliver_to_reader_of(&[], waiting(vec![item("k1")]), sender).await;
    assert!(pass.drafts.is_empty());
    assert!(pass.queue.settled_unreadable.get().is_empty());
    assert!(pass.queue.viewers_read.get().is_empty());
    assert_eq!(pass.report.nothing_to_say, 1);
}

// --- how to stop ------------------------------------------------------------

#[tokio::test]
async fn the_first_message_to_somebody_says_how_to_stop() {
    let pass = deliver(waiting(vec![item("k1")])).await;
    assert!(pass.drafts[0].say_how_to_stop);
}

#[tokio::test]
async fn later_messages_do_not_repeat_it() {
    let mut queue = waiting(vec![item("k1")]);
    queue.due[0].first_time = false;
    assert!(!deliver(queue).await.drafts[0].say_how_to_stop);
}

// --- delivery failure -------------------------------------------------------

#[tokio::test]
async fn a_closed_direct_message_is_recorded_and_not_marked_sent() {
    let pass = deliver_through(FakeSender::answering(DeliveryResult::Closed)).await;
    assert_eq!(pass.queue.undeliverable.get(), [bob()]);
    assert!(pass.queue.sent.get().is_empty());
    assert_eq!(pass.report.closed, 1);
}

#[tokio::test]
async fn a_transient_failure_leaves_the_batch_queued() {
    let pass = deliver_through(FakeSender::answering(DeliveryResult::Failed)).await;
    assert!(pass.queue.sent.get().is_empty());
    assert!(pass.queue.undeliverable.get().is_empty());
    assert_eq!(pass.report.failed, 1);
}

/// The regression: a failure that records nothing is a retry loop.
///
/// Nothing is settled, as the obligation is still owed, but the attempt is stamped, because the
/// claim statement's rate limit is the only thing standing between a failing delivery and the drain
/// interval.
#[tokio::test]
async fn a_failed_delivery_is_stamped_so_the_rate_limit_covers_it() {
    let pass = deliver_through(FakeSender::answering(DeliveryResult::Failed)).await;
    assert_eq!(pass.queue.attempts.get(), [(bob(), now())]);
    assert!(pass.queue.sent.get().is_empty());
    assert!(pass.queue.undeliverable.get().is_empty());
}

/// A gateway that throws is the same event as one that reports failure.
#[tokio::test]
async fn a_send_that_raises_is_stamped_like_any_other_failure() {
    let pass = deliver_through(FakeSender::throwing()).await;
    assert_eq!(pass.queue.attempts.get(), [(bob(), now())]);
    assert_eq!(pass.report.failed, 1);
}

#[tokio::test]
async fn one_unreachable_person_does_not_end_the_pass() {
    let mut queue = waiting(vec![item("k1")]);
    queue.due.push(queue.due[0].clone());
    let pass = deliver_to_reader_of(&[open_channel()], queue, FakeSender::throwing()).await;
    assert_eq!((pass.report.considered, pass.report.failed), (2, 2));
    assert!(pass.queue.sent.get().is_empty());
}

// --- the sweep --------------------------------------------------------------

#[tokio::test]
async fn the_sweep_applies_the_age_bound_and_the_threshold() {
    let queue = Arc::new(FakeQueue::default());
    let policy = NotificationPolicy {
        max_age: TimeDelta::hours(6),
        min_confidence: 0.7,
        ..NotificationPolicy::default()
    };

    let notifier = ObligationNotifier::new(queue.clone(), policy);
    notifier.sweep(now()).await.unwrap();

    let expected = [(now(), 0.7, now() - TimeDelta::hours(6))];
    assert_eq!(queue.queued_with.get(), expected);
}

#[tokio::test]
async fn the_sweep_reports_what_it_did() {
    let queue = Arc::new(FakeQueue {
        withdrawn: 2,
        ..FakeQueue::default()
    });

    let swept = ObligationNotifier::new(queue, policy()).sweep(now()).await;

    let report = swept.unwrap();
    assert_eq!((report.queued, report.withdrawn, report.expired), (3, 2, 1));
    assert_eq!(report.as_json()["pending"], 1);
}

// --- the person's own switch ------------------------------------------------

#[tokio::test]
async fn turning_notifications_off_and_on_again() {
    let preferences = NotificationPreferences::new(Arc::new(FakeQueue::default()));
    assert!(!preferences.turn_off(&bob()).await.unwrap().enabled);
    assert!(!preferences.current(&bob()).await.unwrap().enabled);
    assert!(preferences.turn_on(&bob()).await.unwrap().enabled);
    assert!(preferences.current(&bob()).await.unwrap().enabled);
}
