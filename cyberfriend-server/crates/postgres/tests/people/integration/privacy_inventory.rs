//! `PostgresPrivacyStore::inventory` against the real schema.
//!
//! Every store is seeded for one person and for somebody else, and the inventory must hold the
//! person's rows and nobody else's. Channel content (archived messages and their media) is read
//! only in the channels passed as readable: a message in any other channel is neither counted nor
//! named. An unknown person reads as empty and is not created.
use std::collections::BTreeSet;

use chrono::NaiveDate;
use cyberfriend_core::{
    domain::identity::{ChannelRef, PersonRef},
    ports::{
        facts::FactKind,
        privacy::{
            ArchivedChannel, HeldFact, Inventory, MemoryCounts, NotificationSetting, PrivacyStore,
            RECENT_QUESTIONS,
        },
    },
};
use cyberfriend_postgres::privacy_postgres::PostgresPrivacyStore;

use crate::{
    seeds::{discord, seed_message, seed_person},
    support::TestDatabase,
};

const READABLE: i64 = 910;
const HIDDEN: i64 = 911;
const WALLET: &str = "0xabababababababababababababababababababab";

fn alice() -> PersonRef {
    discord(9101)
}

fn bob() -> PersonRef {
    discord(9102)
}

async fn inventory(db: &TestDatabase, readable: &[i64]) -> Inventory {
    let month = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    let store = PostgresPrivacyStore::new(db.pool());
    store.inventory(&alice(), readable, month).await.unwrap()
}

async fn seed_media(db: &TestDatabase, message_id: i64, kind: &str, transcript: Option<&str>) {
    let (text, status) = match transcript {
        Some(text) => (format!("'{text}'"), "done"),
        None => ("NULL".to_owned(), "pending"),
    };
    db.run(format!(
        "INSERT INTO message_media (message_id, attachment_id, kind, declared_type, byte_size, \
         source_url, text, status) VALUES ({message_id}, {message_id} * 10, '{kind}', 'x/y', 10, \
         'https://cdn.example/x', {text}, '{status}')"
    ))
    .await;
}

/// An ask in message `message_id` addressed to `person_id`, queued to tell them.
async fn queue_notification(db: &TestDatabase, person_id: i64, message_id: i64) {
    let key = format!("ask-{person_id}-{message_id}");
    db.run(format!(
        "INSERT INTO ask (ask_key, source_message_id, channel_id, requester_person_id, \
         addressee_kind, addressee_person_id, kind, text, confidence, asked_at) \
         SELECT '{key}', id, channel_id, author_person_id, 'person', {person_id}, 'request', \
         'review?', 0.9, created_at FROM message WHERE id = {message_id}; \
         INSERT INTO notification (ask_key, person_id, channel_id, source_message_id) \
         SELECT '{key}', {person_id}, channel_id, id FROM message WHERE id = {message_id}"
    ))
    .await;
}

/// One or more rows in every personal store for `person_id`.
async fn seed_personal(db: &TestDatabase, i: i64, person: &PersonRef) {
    let u = person.platform_user_id;
    db.run(format!(
        "
INSERT INTO person_fact (person_id, kind, value)
VALUES ({i}, 'email', 'a@example.com'), ({i}, 'eth_wallet', '{WALLET}');
INSERT INTO conversation_turn (person_id, location_platform, location_id, location_direct,
                               question, answer, channel_ids)
VALUES ({i}, 'discord', 1, TRUE, 'first question', 'a', '{{}}'),
       ({i}, 'discord', 910, FALSE, 'second question', 'a', '{{}}');
INSERT INTO conversation_summary (person_id, location_platform, location_id, location_direct,
                                  text, covered_channel_ids, through_turn_id, starts_at)
VALUES ({i}, 'discord', 1, TRUE, 'summary', '{{}}', 1, now());
INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at)
VALUES ({i}, 'any news?', 12, now());
INSERT INTO position_alert (person_id, kind, language, next_check_at, asset, direction,
                            price_level)
VALUES ({i}, 'price', 'en', now(), 'BTC', 'above', 100000);
INSERT INTO notification_preference (person_id, enabled) VALUES ({i}, FALSE);
INSERT INTO media_usage (person_id, month, purpose, seconds)
VALUES ({i}, DATE '2026-09-01', 'question', 75), ({i}, DATE '2026-09-01', 'channel', 15),
       ({i}, DATE '2026-08-01', 'question', 500);
INSERT INTO feature_request (person_id, text, normalized_hash, source_kind, platform)
VALUES ({i}, 'a digest', decode(md5('{u}'), 'hex'), 'command', 'discord');
INSERT INTO mcp_token (token_hash, platform, platform_user_id, label, revoked_at)
VALUES ('h{u}', 'discord', {u}, 'laptop', NULL), ('r{u}', 'discord', {u}, 'old', now());
INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id, deleted_at)
VALUES ('t1-{u}', now(), {u}, NULL), ('t2-{u}', now(), {u}, now())"
    ))
    .await;
}

#[tokio::test]
async fn the_inventory_holds_every_store_for_the_person_alone() {
    let db = TestDatabase::new().await;
    let alice_id = seed_person(&db, &alice(), "Alice").await;
    let bob_id = seed_person(&db, &bob(), "Bob").await;
    seed_personal(&db, alice_id, &alice()).await;
    seed_personal(&db, bob_id, &bob()).await;
    for (id, channel, author, kind, transcript) in [
        (1, READABLE, alice_id, "image", Some("a cat")),
        (2, READABLE, alice_id, "voice", None),
        (3, HIDDEN, alice_id, "voice", Some("hidden transcript")),
        (4, READABLE, bob_id, "image", None),
    ] {
        seed_message(&db, id, channel, author, "hello").await;
        seed_media(&db, id, kind, transcript).await;
    }
    queue_notification(&db, alice_id, 4).await;

    let held = inventory(&db, &[READABLE]).await;

    assert!(held.known && held.archiving);
    assert_eq!(held.platforms, ["discord"]);
    let fact = |kind, value: &str| HeldFact {
        kind,
        value: value.to_owned(),
    };
    let facts = [
        fact(FactKind::Email, "a@example.com"),
        fact(FactKind::EthWallet, WALLET),
    ];
    assert_eq!(held.facts, facts);
    let memory = MemoryCounts {
        direct_turns: 1,
        direct_summaries: 1,
        channel_turns: 1,
        channel_summaries: 0,
    };
    assert_eq!(held.memory, memory);
    let questions: BTreeSet<_> = held.recent_questions.iter().map(String::as_str).collect();
    let expected = BTreeSet::from(["first question", "second question"]);
    assert_eq!(questions, expected);
    let tasks: Vec<_> = held
        .tasks
        .iter()
        .map(|t| (t.question.as_str(), t.interval_hours, t.disabled))
        .collect();
    assert_eq!(tasks, [("any news?", 12, false)]);
    let alerts: Vec<_> = held
        .alerts
        .iter()
        .map(|a| (a.kind.as_str(), a.asset.as_deref(), a.address.as_deref()))
        .collect();
    assert_eq!(alerts, [("price", Some("BTC"), None)]);
    let notifications = NotificationSetting {
        enabled: Some(false),
        queued: 1,
    };
    assert_eq!(held.notifications, notifications);
    // Both purposes, this month only.
    assert_eq!(held.voice_seconds_this_month, 90);
    let suggestions: Vec<_> = held.suggestions.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(suggestions, ["a digest"]);
    // A revoked token grants nothing.
    let tokens: Vec<_> = held.tokens.iter().map(|t| t.label.as_deref()).collect();
    assert_eq!(tokens, [Some("laptop")]);
    // A deleted trace is no longer held.
    assert_eq!(held.traces, 1);
    let archived = ArchivedChannel {
        channel: ChannelRef::new("discord", READABLE),
        messages: 2,
    };
    assert_eq!(held.archived, [archived]);
    let by_kind = [("image".to_owned(), 1), ("voice".to_owned(), 1)];
    assert_eq!(held.media.by_kind, by_kind);
    assert_eq!(held.media.with_text, 1);
}

#[tokio::test]
async fn a_channel_not_readable_is_neither_named_nor_counted() {
    let db = TestDatabase::new().await;
    let alice = seed_person(&db, &alice(), "Alice").await;
    seed_message(&db, 3, HIDDEN, alice, "hello").await;
    seed_media(&db, 3, "voice", Some("hidden transcript")).await;
    for readable in [&[READABLE][..], &[]] {
        let held = inventory(&db, readable).await;
        assert_eq!(held.archived, [], "{readable:?}");
        assert_eq!(held.media.total(), 0, "{readable:?}");
    }
}

#[tokio::test]
async fn an_opted_out_person_reads_as_not_archived() {
    let db = TestDatabase::new().await;
    let alice = seed_person(&db, &alice(), "Alice").await;
    db.run(format!(
        "INSERT INTO person_opt_out (person_id) VALUES ({alice})"
    ))
    .await;
    let held = inventory(&db, &[READABLE]).await;
    assert!(held.known && !held.archiving);
}

#[tokio::test]
async fn an_unknown_person_is_empty_and_not_created() {
    let db = TestDatabase::new().await;
    let held = inventory(&db, &[READABLE]).await;
    assert_eq!(held, Inventory::default());
    assert_eq!(db.count("person").await, 0);
}

#[tokio::test]
async fn only_unsettled_notifications_are_counted_as_queued() {
    let db = TestDatabase::new().await;
    let alice = seed_person(&db, &alice(), "Alice").await;
    let bob = seed_person(&db, &bob(), "Bob").await;
    for message_id in [5, 6] {
        seed_message(&db, message_id, READABLE, bob, "hello").await;
        queue_notification(&db, alice, message_id).await;
    }
    db.run(
        "UPDATE notification SET settled_at = now(), outcome = 'sent' WHERE source_message_id = 5",
    )
    .await;
    let held = inventory(&db, &[READABLE]).await;
    assert_eq!(held.notifications.queued, 1);
}

#[tokio::test]
async fn only_the_latest_questions_are_listed() {
    let db = TestDatabase::new().await;
    let alice = seed_person(&db, &alice(), "Alice").await;
    db.run(format!(
        "INSERT INTO conversation_turn (person_id, location_platform, location_id, \
         location_direct, question, answer, channel_ids, created_at) \
         SELECT {alice}, 'discord', 1, TRUE, 'question ' || n, 'a', '{{}}', \
         timestamptz '2026-09-25 12:00Z' + n * interval '1 minute' \
         FROM generate_series(0, {RECENT_QUESTIONS}) n"
    ))
    .await;
    let held = inventory(&db, &[READABLE]).await;
    assert_eq!(held.memory.direct_turns, RECENT_QUESTIONS as i64 + 1);
    let newest_first = (1..=RECENT_QUESTIONS).rev();
    let expected: Vec<_> = newest_first.map(|n| format!("question {n}")).collect();
    assert_eq!(held.recent_questions, expected);
}
