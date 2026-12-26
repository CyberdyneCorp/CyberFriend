//! What used to survive an opt-out, against the real schema.
//!
//! Each of these was a store holding a person's data that the `person_opt_out` triggers did not
//! reach. One function, `purge_person_derived`, now holds every per-table purge, so opt-out and
//! erasure delete through the same list.
use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{domain::identity::PersonRef, ports::schedules::ScheduleStore};
use cyberfriend_postgres::schedules_postgres::PostgresScheduleStore;

use crate::{
    seeds::{discord, opt_out, purge, seed_message, seed_person, september},
    support::TestDatabase,
};

fn now() -> DateTime<Utc> {
    september(25, 12)
}

fn alice() -> PersonRef {
    discord(8101)
}

fn bob() -> PersonRef {
    discord(8102)
}

/// The task outlived the opt-out, kept running on a timer and kept messaging somebody who had asked
/// to be gone.
#[tokio::test]
async fn opting_out_deletes_the_persons_scheduled_tasks() {
    let db = TestDatabase::new().await;
    let schedules = PostgresScheduleStore::new(db.pool());
    let overdue = now() - TimeDelta::hours(1);
    for (person, name) in [(alice(), "Alice"), (bob(), "Bob")] {
        seed_person(&db, &person, name).await;
        let created = schedules.create(&person, "anything new", 1, overdue).await;
        assert!(created.unwrap().is_some());
    }
    opt_out(&db, &alice()).await;
    assert!(schedules.for_person(&alice()).await.unwrap().is_empty());
    let due = schedules.claim_due(now(), 10).await.unwrap();
    let people: Vec<_> = due.iter().map(|task| &task.person).collect();
    assert_eq!(people, [&bob()], "only the person still in runs");
}

/// Defence in depth: a task written after the opt-out (the table has no insert guard) is still never
/// claimed by the sweep.
#[tokio::test]
async fn a_due_task_of_an_opted_out_person_never_runs() {
    let db = TestDatabase::new().await;
    let alice_id = seed_person(&db, &alice(), "Alice").await;
    opt_out(&db, &alice()).await;
    db.run(format!(
        "INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at) \
         VALUES ({alice_id}, 'late', 1, '2026-09-25 11:00Z')"
    ))
    .await;
    let schedules = PostgresScheduleStore::new(db.pool());
    assert!(schedules.claim_due(now(), 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn opting_out_deletes_the_fetch_log_of_their_messages() {
    let db = TestDatabase::new().await;
    for (message_id, person, name) in [(91, alice(), "Alice"), (92, bob(), "Bob")] {
        let author = seed_person(&db, &person, name).await;
        seed_message(&db, message_id, 810, author, "see https://example.com").await;
        db.run(format!(
            "INSERT INTO document_fetch \
             (target, outcome, channel_id, message_id, attempts, fetched_at) \
             VALUES ('https://example.com', 'fetched', 810, {message_id}, 1, now())"
        ))
        .await;
    }
    let purged = db.opt_out(&alice()).await;
    assert_eq!(purged.fetch_records, 1);
    let left: Vec<i64> = db.values("SELECT message_id FROM document_fetch").await;
    assert_eq!(left, [92]);
}

/// The function erasure calls directly, and the only thing the opt-out trigger does. Idempotent, so
/// a resumed erasure can call it again.
#[tokio::test]
async fn every_derived_store_is_purged_by_one_function() {
    let db = TestDatabase::new().await;
    let alice_id = seed_person(&db, &alice(), "Alice").await;
    let schedules = PostgresScheduleStore::new(db.pool());
    let task = schedules.create(&alice(), "q", 1, now()).await.unwrap();
    assert!(task.is_some());
    db.run(format!(
        "INSERT INTO mcp_token (token_hash, platform, platform_user_id) \
         VALUES ('h', 'discord', {}); \
         INSERT INTO person_fact (person_id, kind, value) \
         VALUES ({alice_id}, 'preferred_name', 'Ali')",
        alice().platform_user_id
    ))
    .await;
    for _ in 0..2 {
        purge(&db, &alice()).await;
    }
    for table in ["scheduled_task", "person_fact", "mcp_token"] {
        assert_eq!(db.count(table).await, 0, "{table}");
    }
}

/// A new table extends the function, not the trigger list, so opt-out and erasure cannot drift.
#[tokio::test]
async fn person_opt_out_has_a_single_purge_trigger() {
    let db = TestDatabase::new().await;
    let names: Vec<String> = db
        .values(
            "SELECT tgname::text FROM pg_trigger \
             WHERE tgrelid = 'person_opt_out'::regclass AND NOT tgisinternal",
        )
        .await;
    assert_eq!(names, ["trg_person_opt_out_purges_derived"]);
}

/// Replacing the function without restating all of its lines silently drops a table.
#[tokio::test]
async fn the_purge_covers_every_revisions_tables() {
    let db = TestDatabase::new().await;
    let purged: Vec<String> = db
        .values(
            "SELECT (regexp_matches(pg_get_functiondef('purge_person_derived'::regproc), \
             'DELETE FROM (\\w+)', 'g'))[1]",
        )
        .await;
    let expected = [
        "conversation_turn",
        "conversation_summary",
        "person_fact",
        "notification",
        "position_alert",
        "scheduled_task",
        "mcp_token",
        "feature_request",
        "erasure_request",
        "user_session",
        "person_account_link",
        "account_link_code",
        "account_provisioning_request",
        "account_consent",
        "person_secret",
    ];
    let purged: BTreeSet<_> = purged.iter().map(String::as_str).collect();
    assert_eq!(purged, BTreeSet::from(expected));
}
