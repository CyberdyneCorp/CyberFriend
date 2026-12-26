//! What the notification queue does, against real SQL.
//!
//! Every bound on messaging somebody who asked for nothing is a WHERE clause, so a fake queue
//! written by the same hand as the service proves nothing about any of them. These run the
//! statements.
//!
//! The two that matter most: an obligation addressed to a group notifies nobody, and access revoked
//! between extraction and sending stops the notification. Both are asserted here as properties of
//! the database rather than of a code path somebody could stop calling.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::{
        model::{Correction, CorrectionOutcome, CorrectionResolution},
        ports::AskStore,
    },
    domain::identity::{ChannelRef, PersonRef},
    ports::notifications::{NotificationQueue, Recipient},
};
use cyberfriend_postgres::{
    asks_postgres::PostgresAskStore, notify_postgres::PostgresNotificationQueue,
};

use crate::{
    seeds::{discord, opt_out, person_id, seed_message, seed_person, september},
    support::{TestDatabase, viewer},
};

const OPEN: i64 = 100;
const PRIVATE: i64 = 300;

fn alice() -> PersonRef {
    discord(1)
}

fn bob() -> PersonRef {
    discord(2)
}

fn cara() -> PersonRef {
    discord(3)
}

fn asked() -> DateTime<Utc> {
    september(10, 9)
}

fn now() -> DateTime<Utc> {
    asked() + TimeDelta::minutes(10)
}

fn min_interval() -> TimeDelta {
    TimeDelta::hours(1)
}

/// What extraction made of a message.
struct Ask {
    message_id: i64,
    channel: i64,
    requester: PersonRef,
    /// `None` for the team.
    addressee: Option<PersonRef>,
    confidence: f64,
    asked_at: DateTime<Utc>,
}

/// Alice asks Bob in the open channel.
fn ask(message_id: i64) -> Ask {
    Ask {
        message_id,
        channel: OPEN,
        requester: alice(),
        addressee: Some(bob()),
        confidence: 0.9,
        asked_at: asked(),
    }
}

fn private_ask() -> Ask {
    Ask {
        channel: PRIVATE,
        ..ask(1)
    }
}

/// Alice and Bob, and nothing asked of anybody.
async fn seeded(db: &TestDatabase) -> PostgresNotificationQueue {
    for (person, name) in [(alice(), "alice"), (bob(), "bob")] {
        seed_person(db, &person, name).await;
    }
    PostgresNotificationQueue::new(db.pool())
}

/// One message and the ask extracted from it, as ingest would leave them. Returns the ask's key.
async fn extracted(db: &TestDatabase, ask: &Ask) -> String {
    let requester = person_id(db, &ask.requester).await;
    let content = "can you review the migration before friday?";
    seed_message(db, ask.message_id, ask.channel, requester, content).await;
    let addressee = match &ask.addressee {
        Some(person) => Some(person_id(db, person).await),
        None => None,
    };
    let key = format!("ask-{}", ask.message_id);
    sqlx::query(
        "INSERT INTO ask (ask_key, source_message_id, channel_id, requester_person_id, \
         addressee_kind, addressee_person_id, addressee_group, kind, text, confidence, asked_at) \
         VALUES ($1, $2, $3, $4, CASE WHEN $5::bigint IS NULL THEN 'group' ELSE 'person' END, \
         $5, CASE WHEN $5::bigint IS NULL THEN 'the team' END, 'request', \
         'review the migration', $6, $7)",
    )
    .bind(&key)
    .bind(ask.message_id)
    .bind(ask.channel)
    .bind(requester)
    .bind(addressee)
    .bind(ask.confidence)
    .bind(ask.asked_at)
    .execute(&**db)
    .await
    .unwrap();
    key
}

#[derive(Debug, PartialEq, Eq)]
struct Swept {
    queued: u64,
    withdrawn: u64,
    expired: u64,
}

/// A sweep as the notifier makes it: at least 0.6 sure, at most a day old, and settled after three.
async fn sweep(queue: &PostgresNotificationQueue, at: DateTime<Utc>) -> Swept {
    let not_before = at - TimeDelta::hours(24);
    let queued = queue.queue_obligations(at, 0.6, not_before, 200).await;
    let withdrawn = queue.withdraw_settled_asks(at).await;
    let expired = queue.expire_pending(at - TimeDelta::days(3), at).await;
    Swept {
        queued: queued.unwrap(),
        withdrawn: withdrawn.unwrap(),
        expired: expired.unwrap(),
    }
}

/// Alice's ask of Bob, already queued. Returns its key.
async fn with_one_queued(db: &TestDatabase) -> (PostgresNotificationQueue, String) {
    let queue = seeded(db).await;
    let key = extracted(db, &ask(1)).await;
    assert_eq!(sweep(&queue, now()).await.queued, 1);
    (queue, key)
}

async fn due(queue: &PostgresNotificationQueue, at: DateTime<Utc>) -> Vec<Recipient> {
    let batch_window = TimeDelta::minutes(5);
    let due = queue.recipients_due(at, batch_window, min_interval(), 10);
    due.await.unwrap()
}

async fn people_due(queue: &PostgresNotificationQueue, at: DateTime<Utc>) -> Vec<PersonRef> {
    let due = due(queue, at).await;
    due.into_iter().map(|recipient| recipient.person).collect()
}

/// The queue: each ask, and what became of its notification.
async fn rows(db: &TestDatabase) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT ask_key, outcome FROM notification ORDER BY source_message_id")
        .fetch_all(&**db)
        .await
        .unwrap()
}

fn settled(key: &str, outcome: &str) -> (String, Option<String>) {
    (key.to_owned(), Some(outcome.to_owned()))
}

async fn readable(
    queue: &PostgresNotificationQueue,
    person: &PersonRef,
    channels: &[i64],
) -> usize {
    let pending = queue.pending_for(&viewer(person, channels), 10).await;
    pending.unwrap().len()
}

// --- what may be queued at all -----------------------------------------

#[tokio::test]
async fn an_obligation_addressed_to_a_person_is_queued() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let key = extracted(&db, &ask(1)).await;
    assert_eq!(sweep(&queue, now()).await.queued, 1);
    assert_eq!(rows(&db).await, [(key, None)]);
}

/// A group-addressed ask carries no addressee person id, and the queue's `person_id` is NOT NULL:
/// there is no row shape a group obligation could take, so this cannot be reintroduced by a change
/// to the enqueue predicate alone.
#[tokio::test]
async fn an_obligation_addressed_to_a_group_notifies_nobody() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let to_the_team = Ask {
        addressee: None,
        ..ask(1)
    };
    extracted(&db, &to_the_team).await;
    assert_eq!(sweep(&queue, now()).await.queued, 0);
    assert_eq!(rows(&db).await, []);
}

#[tokio::test]
async fn nobody_is_notified_of_their_own_commitment() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let to_herself = Ask {
        addressee: Some(alice()),
        ..ask(1)
    };
    extracted(&db, &to_herself).await;
    assert_eq!(sweep(&queue, now()).await.queued, 0);
}

/// The bound that makes this safe to deploy onto a server with history: without it the first sweep
/// after a deploy messages everybody about everything they were ever asked.
#[tokio::test]
async fn an_obligation_older_than_the_age_bound_is_never_queued() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let old = Ask {
        asked_at: now() - TimeDelta::days(30),
        ..ask(1)
    };
    extracted(&db, &old).await;
    assert_eq!(sweep(&queue, now()).await.queued, 0);
}

#[tokio::test]
async fn a_weak_extraction_is_not_sent_unasked() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let weak = Ask {
        confidence: 0.2,
        ..ask(1)
    };
    extracted(&db, &weak).await;
    assert_eq!(sweep(&queue, now()).await.queued, 0);
}

#[tokio::test]
async fn an_opted_out_person_is_never_queued() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    extracted(&db, &ask(1)).await;
    opt_out(&db, &bob()).await;
    assert_eq!(sweep(&queue, now()).await.queued, 0);
    assert_eq!(rows(&db).await, []);
}

/// The flag and the purge share a transaction, as they do for memory.
#[tokio::test]
async fn opting_out_empties_a_queue_already_filled() {
    let db = TestDatabase::new().await;
    with_one_queued(&db).await;
    assert_eq!(rows(&db).await.len(), 1);
    opt_out(&db, &bob()).await;
    assert_eq!(rows(&db).await, []);
}

/// Keyed by the ask, so re-extraction and a repeated sweep both cost one.
#[tokio::test]
async fn sweeping_twice_queues_one_notification() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let second = sweep(&queue, now() + TimeDelta::minutes(1)).await;
    assert_eq!(second.queued, 0);
    assert_eq!(rows(&db).await, [(key, None)]);
}

#[tokio::test]
async fn a_delivered_notification_is_never_queued_again() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let keys = [key.clone()];
    assert_eq!(queue.mark_sent(&bob(), &keys, now()).await.unwrap(), 1);
    let again = sweep(&queue, now() + TimeDelta::minutes(1)).await;
    assert_eq!(again.queued, 0);
    assert_eq!(rows(&db).await, [settled(&key, "sent")]);
}

// --- what is withdrawn before anybody is told ---------------------------

#[tokio::test]
async fn an_ask_answered_inside_the_batching_window_is_withdrawn() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    db.run("UPDATE ask SET status = 'answered'").await;
    let swept = sweep(&queue, now() + TimeDelta::minutes(1)).await;
    assert_eq!(swept.withdrawn, 1);
    assert_eq!(rows(&db).await, [settled(&key, "withdrawn")]);
}

#[tokio::test]
async fn a_dismissed_ask_is_withdrawn() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let correction = Correction {
        ask_key: key,
        by: bob(),
        resolution: CorrectionResolution::NotApplicable,
    };
    let applied = PostgresAskStore::new(db.pool())
        .apply_correction(&viewer(&bob(), &[OPEN]), &correction)
        .await;
    assert_eq!(applied.unwrap(), CorrectionOutcome::Applied);
    let swept = sweep(&queue, now() + TimeDelta::minutes(1)).await;
    assert_eq!(swept.withdrawn, 1);
}

#[tokio::test]
async fn a_notification_nobody_could_be_sent_expires() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let swept = sweep(&queue, now() + TimeDelta::days(4)).await;
    assert_eq!(swept.expired, 1);
    assert_eq!(rows(&db).await, [settled(&key, "expired")]);
}

// --- who is due ---------------------------------------------------------

#[tokio::test]
async fn the_addressee_is_due_once_the_batching_window_has_passed() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    assert_eq!(due(&queue, now()).await, []);
    let bob = Recipient {
        person: bob(),
        first_time: true,
    };
    assert_eq!(due(&queue, now() + TimeDelta::minutes(6)).await, [bob]);
}

#[tokio::test]
async fn somebody_who_turned_them_off_is_never_due() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    queue.set_enabled(&bob(), false).await.unwrap();
    assert_eq!(due(&queue, now() + TimeDelta::hours(1)).await, []);
}

/// Nothing was dropped while they were off; it waited.
#[tokio::test]
async fn turning_them_back_on_makes_the_waiting_batch_due_again() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    for enabled in [false, true] {
        queue.set_enabled(&bob(), enabled).await.unwrap();
    }
    let later = now() + TimeDelta::hours(1);
    assert_eq!(people_due(&queue, later).await, [bob()]);
}

/// Bob was sent one batch, and another ask of him was queued after it. Returns when it was sent.
async fn with_a_second_batch(db: &TestDatabase) -> (PostgresNotificationQueue, DateTime<Utc>) {
    let (queue, key) = with_one_queued(db).await;
    let sent_at = now() + TimeDelta::minutes(6);
    queue.mark_sent(&bob(), &[key], sent_at).await.unwrap();
    let second = Ask {
        asked_at: sent_at,
        ..ask(2)
    };
    extracted(db, &second).await;
    let swept = sweep(&queue, sent_at + TimeDelta::minutes(1)).await;
    assert_eq!(swept.queued, 1);
    (queue, sent_at)
}

#[tokio::test]
async fn the_rate_makes_a_second_batch_wait_rather_than_be_dropped() {
    let db = TestDatabase::new().await;
    let (queue, sent_at) = with_a_second_batch(&db).await;
    let inside_the_rate = sent_at + TimeDelta::minutes(10);
    assert_eq!(due(&queue, inside_the_rate).await, []);
    let after_the_rate = sent_at + TimeDelta::hours(2);
    assert_eq!(people_due(&queue, after_the_rate).await, [bob()]);
    // Waiting, not dropped: the row is still pending.
    assert_eq!(rows(&db).await[1], ("ask-2".to_owned(), None));
}

#[tokio::test]
async fn a_person_messaged_before_is_not_told_how_to_stop_again() {
    let db = TestDatabase::new().await;
    let (queue, sent_at) = with_a_second_batch(&db).await;
    let due = due(&queue, sent_at + TimeDelta::hours(2)).await;
    let first_time: Vec<_> = due.iter().map(|r| r.first_time).collect();
    assert_eq!(first_time, [false]);
}

#[tokio::test]
async fn somebody_whose_direct_messages_are_closed_is_not_retried() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let closed = queue.record_undeliverable(&bob(), now()).await;
    assert_eq!(closed.unwrap(), 1);
    assert_eq!(due(&queue, now() + TimeDelta::hours(2)).await, []);
    assert_eq!(rows(&db).await, [settled(&key, "undeliverable")]);
}

/// Somebody typing a command at us is somebody we have a channel to.
#[tokio::test]
async fn turning_notifications_back_on_clears_a_closed_direct_message() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    queue.record_undeliverable(&bob(), now()).await.unwrap();
    assert!(!queue.preference(&bob()).await.unwrap().deliverable());
    let back_on = queue.set_enabled(&bob(), true).await.unwrap();
    assert!(back_on.deliverable());
}

// --- the send-time permission re-check ----------------------------------

/// The obligation is extracted from a channel the addressee could read, and the viewer resolved at
/// send time no longer includes it. Nothing about the queue row changed, only the recipient's
/// permissions did.
#[tokio::test]
async fn access_revoked_between_extraction_and_sending_stops_it() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    extracted(&db, &private_ask()).await;
    sweep(&queue, now()).await;
    assert_eq!(readable(&queue, &bob(), &[PRIVATE]).await, 1);
    assert_eq!(readable(&queue, &bob(), &[OPEN]).await, 0);
}

#[tokio::test]
async fn what_they_may_no_longer_read_is_settled_unsent() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    let key = extracted(&db, &private_ask()).await;
    sweep(&queue, now()).await;
    let revoked = viewer(&bob(), &[OPEN]);
    assert_eq!(queue.settle_unreadable(&revoked, now()).await.unwrap(), 1);
    assert_eq!(rows(&db).await, [settled(&key, "unreadable")]);
}

/// A viewer with nothing readable is a reconnect as often as a departure. Settling on it would
/// discard everybody's queue during a gateway blip.
#[tokio::test]
async fn a_cold_guild_cache_settles_nothing() {
    let db = TestDatabase::new().await;
    let (queue, key) = with_one_queued(&db).await;
    let cold = viewer(&bob(), &[]);
    assert_eq!(queue.settle_unreadable(&cold, now()).await.unwrap(), 0);
    assert_eq!(rows(&db).await, [(key, None)]);
}

#[tokio::test]
async fn a_notification_carries_the_channel_the_asker_and_an_excerpt() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    let pending = queue.pending_for(&viewer(&bob(), &[OPEN]), 10).await;
    let pending = pending.unwrap();
    assert_eq!(pending.len(), 1);
    let item = &pending[0];
    assert_eq!(item.channel, ChannelRef::new("discord", OPEN));
    assert_eq!(item.channel_name, "general");
    assert_eq!(item.requester_display, "alice");
    assert_eq!(item.source_message_id, 1);
    assert!(item.excerpt.contains("review the migration"));
}

#[tokio::test]
async fn a_deleted_source_message_is_not_notified_about() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    db.run("UPDATE message SET deleted_at = now()").await;
    assert_eq!(readable(&queue, &bob(), &[OPEN]).await, 0);
}

/// The viewer decides whose notifications these are, not a caller.
#[tokio::test]
async fn nobody_elses_queue_is_readable_through_the_viewer() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    assert_eq!(readable(&queue, &alice(), &[OPEN]).await, 0);
}

// --- a delivery that failed ---------------------------------------------

/// A failed send settles nothing and once stamped nothing, so the same person was due on the very
/// next pass, fifteen seconds later, for as long as the rows lived. With a partial send that is a
/// duplicate direct message every fifteen seconds for three days.
#[tokio::test]
async fn a_failed_delivery_is_not_retried_until_the_rate_allows_it() {
    let db = TestDatabase::new().await;
    let queue = seeded(&db).await;
    for message_id in 1..=10 {
        extracted(&db, &ask(message_id)).await;
    }
    assert_eq!(sweep(&queue, now()).await.queued, 10);

    // Three simulated minutes of the drain loop, in which every send fails.
    let mut at = now() + TimeDelta::minutes(6);
    let mut attempts = 0;
    for _ in 0..12 {
        for person in people_due(&queue, at).await {
            queue.record_attempt(&person, at).await.unwrap();
            attempts += 1;
        }
        at += TimeDelta::seconds(15);
    }
    assert_eq!(attempts, 1);
    // Nothing was settled: the obligations are still owed, and are tried again once the interval has
    // passed.
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|(_, outcome)| outcome.is_none()));
    let after_the_rate = at + min_interval();
    assert_eq!(people_due(&queue, after_the_rate).await, [bob()]);
}

/// If a failed attempt stamped `first_notified_at` as well, the first message that actually landed
/// would be the first one not to say how to stop.
#[tokio::test]
async fn a_failed_delivery_does_not_consume_the_first_message() {
    let db = TestDatabase::new().await;
    let (queue, _) = with_one_queued(&db).await;
    let failed_at = now() + TimeDelta::minutes(6);
    queue.record_attempt(&bob(), failed_at).await.unwrap();
    let due = due(&queue, now() + TimeDelta::hours(2)).await;
    let first_time: Vec<_> = due.iter().map(|r| r.first_time).collect();
    assert_eq!(first_time, [true]);
}

/// Deciding not to message somebody must not invent them.
#[tokio::test]
async fn a_failed_delivery_to_an_unknown_account_creates_nobody() {
    let db = TestDatabase::new().await;
    let queue = PostgresNotificationQueue::new(db.pool());
    queue.record_attempt(&discord(9999), now()).await.unwrap();
    assert_eq!(db.count("person_platform_id").await, 0);
}

// --- stopping them mid-pass ---------------------------------------------

/// A pass claims its recipients in one query and then walks them one at a time, so the gap between
/// "you are due" and "here is your message" is seconds wide for the people at the back. The read
/// that decides what is said has to look at the switch again. Their obligations still wait: the
/// switch stops the message, it does not discard what is owed.
#[tokio::test]
async fn turning_them_off_during_a_pass_stops_the_message() {
    let db = TestDatabase::new().await;
    let (queue, bobs) = with_one_queued(&db).await;
    seed_person(&db, &cara(), "cara").await;
    let of_cara = Ask {
        addressee: Some(cara()),
        ..ask(2)
    };
    let caras = extracted(&db, &of_cara).await;
    // A second sweep, so the time of queueing orders the claim: Cara is at the back.
    sweep(&queue, now() + TimeDelta::seconds(1)).await;
    let at = now() + TimeDelta::minutes(6);
    assert_eq!(people_due(&queue, at).await, [bob(), cara()]);

    assert_eq!(readable(&queue, &bob(), &[OPEN]).await, 1);
    queue.set_enabled(&cara(), false).await.unwrap();
    let sent = std::slice::from_ref(&bobs);
    queue.mark_sent(&bob(), sent, at).await.unwrap();

    assert_eq!(readable(&queue, &cara(), &[OPEN]).await, 0);
    // Nothing of Cara's was dropped, and they are not due again while it is off.
    assert_eq!(rows(&db).await, [settled(&bobs, "sent"), (caras, None)]);
    assert!(!queue.preference(&cara()).await.unwrap().enabled);
    assert_eq!(due(&queue, at + TimeDelta::hours(2)).await, []);
}
