//! The two statements the scheduled-task design rests on.
//!
//! `CLAIM_DUE` selects, advances and returns in one statement, and advances to `now + interval`
//! rather than `next_run_at + interval`: an hourly task whose time passed six times during an outage
//! must send one message when the bot comes back, not six.
//!
//! `CREATE_WITHIN_CAP` makes the per-person cap a predicate on the insert rather than a count read
//! and then checked.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::schedules::{ScheduleStore, ScheduledTask, TaskOutcome},
};
use cyberfriend_postgres::schedules_postgres::PostgresScheduleStore;

use crate::{
    seeds::{delete_person, discord, refusal, seed_person, september},
    support::TestDatabase,
};

fn now() -> DateTime<Utc> {
    september(18, 12)
}

fn leo() -> PersonRef {
    discord(7)
}

fn bruno() -> PersonRef {
    discord(9)
}

async fn create(
    store: &PostgresScheduleStore,
    person: &PersonRef,
    question: &str,
    hours: i32,
    first: DateTime<Utc>,
) -> Option<ScheduledTask> {
    store.create(person, question, hours, first).await.unwrap()
}

async fn claimed(store: &PostgresScheduleStore) -> Vec<String> {
    let due = store.claim_due(now(), 10).await.unwrap();
    due.into_iter().map(|task| task.question).collect()
}

async fn listed(store: &PostgresScheduleStore, person: &PersonRef) -> Vec<String> {
    let tasks = store.for_person(person).await.unwrap();
    tasks.into_iter().map(|task| task.question).collect()
}

/// A store in which only Leo is known.
async fn with_leo(db: &TestDatabase) -> PostgresScheduleStore {
    seed_person(db, &leo(), "Leo").await;
    PostgresScheduleStore::new(db.pool())
}

// --- claiming -----------------------------------------------------------

#[tokio::test]
async fn a_due_task_is_claimed_once() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let overdue = now() - TimeDelta::hours(1);
    create(&store, &leo(), "what did I miss", 1, overdue).await;
    assert_eq!(claimed(&store).await, ["what did I miss"]);
    // The claim advanced the schedule, so it is no longer due.
    assert!(claimed(&store).await.is_empty());
}

#[tokio::test]
async fn a_missed_window_runs_once_not_once_per_interval() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    create(&store, &leo(), "hourly", 1, now() - TimeDelta::hours(6)).await;
    assert_eq!(claimed(&store).await.len(), 1);
    assert!(claimed(&store).await.is_empty());
    // And the next one is an interval from now, not from the missed time.
    let tasks = store.for_person(&leo()).await.unwrap();
    assert_eq!(tasks[0].next_run_at, now() + TimeDelta::hours(1));
}

#[tokio::test]
async fn a_task_not_yet_due_is_not_claimed() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    create(&store, &leo(), "later", 6, now() + TimeDelta::hours(1)).await;
    assert!(claimed(&store).await.is_empty());
}

#[tokio::test]
async fn a_disabled_task_is_never_claimed() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    create(&store, &leo(), "q", 1, now() - TimeDelta::hours(1)).await;
    let stopped = store
        .disable(&leo(), "direct messages are closed", now())
        .await;
    assert_eq!(stopped.unwrap(), 1);
    assert!(claimed(&store).await.is_empty());
}

/// The run is performed as the owner, so the answer is scoped to them.
#[tokio::test]
async fn a_claim_carries_whose_task_it_is() {
    let db = TestDatabase::new().await;
    seed_person(&db, &bruno(), "Bruno").await;
    let store = PostgresScheduleStore::new(db.pool());
    create(&store, &bruno(), "q", 1, now() - TimeDelta::hours(1)).await;
    let due = store.claim_due(now(), 10).await.unwrap();
    assert_eq!(due[0].person, bruno());
}

// --- the cap ------------------------------------------------------------

#[tokio::test]
async fn the_cap_is_enforced_by_the_insert() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    let store = PostgresScheduleStore::with_cap(db.pool(), 2);
    assert!(create(&store, &leo(), "one", 6, now()).await.is_some());
    assert!(create(&store, &leo(), "two", 6, now()).await.is_some());
    assert!(create(&store, &leo(), "three", 6, now()).await.is_none());
}

#[tokio::test]
async fn one_persons_cap_does_not_bind_another() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    seed_person(&db, &bruno(), "Bruno").await;
    let store = PostgresScheduleStore::with_cap(db.pool(), 1);
    assert!(create(&store, &leo(), "mine", 6, now()).await.is_some());
    assert!(create(&store, &bruno(), "theirs", 6, now()).await.is_some());
}

/// This path must not be able to invent an identity.
#[tokio::test]
async fn an_unknown_person_creates_nothing() {
    let db = TestDatabase::new().await;
    let store = PostgresScheduleStore::new(db.pool());
    assert!(create(&store, &leo(), "q", 6, now()).await.is_none());
    assert_eq!(db.count("person").await, 0);
}

// --- ownership ----------------------------------------------------------

#[tokio::test]
async fn a_person_lists_only_their_own() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    seed_person(&db, &bruno(), "Bruno").await;
    create(&store, &leo(), "mine", 6, now()).await;
    create(&store, &bruno(), "theirs", 6, now()).await;
    assert_eq!(listed(&store, &leo()).await, ["mine"]);
}

/// Without the person in the WHERE clause this deletes anybody's task by number, and the number is
/// visible in its owner's own listing.
#[tokio::test]
async fn deleting_is_bound_by_owner() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    seed_person(&db, &bruno(), "Bruno").await;
    let theirs = create(&store, &bruno(), "theirs", 6, now()).await.unwrap();
    assert!(!store.delete(&leo(), theirs.id).await.unwrap());
    assert_eq!(listed(&store, &bruno()).await.len(), 1);
    assert!(store.delete(&bruno(), theirs.id).await.unwrap());
}

// --- outcomes and removal -----------------------------------------------

/// Silence is by design, so the record is what makes a quiet task legible.
#[tokio::test]
async fn a_run_outcome_is_recorded() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let task = create(&store, &leo(), "q", 6, now()).await.unwrap();
    store
        .record_run(task.id, TaskOutcome::Nothing, now())
        .await
        .unwrap();
    let stored = &store.for_person(&leo()).await.unwrap()[0];
    assert_eq!(stored.last_outcome, Some(TaskOutcome::Nothing));
    assert_eq!(stored.last_run_at, Some(now()));
}

/// A task that outlived the person would keep messaging somebody who asked to be gone.
#[tokio::test]
async fn removing_a_person_removes_their_tasks() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    create(&store, &leo(), "q", 6, now()).await;
    delete_person(&db, &leo()).await;
    assert_eq!(db.count("scheduled_task").await, 0);
}

/// The floor is a cost control and should not depend on the only caller today remembering to check.
#[tokio::test]
async fn the_interval_bound_is_in_the_schema() {
    let db = TestDatabase::new().await;
    let id = seed_person(&db, &leo(), "Leo").await;
    let sql = format!(
        "INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at) \
         VALUES ({id}, 'q', 0, now())"
    );
    let message = refusal(&db, &sql).await;
    assert!(message.contains("ck_scheduled_task_interval"), "{message}");
}
