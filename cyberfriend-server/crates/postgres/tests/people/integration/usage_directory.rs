//! Who the usage view must not show, read from the real tables on every request.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Days, NaiveTime, TimeDelta, Utc};
use cyberfriend_core::ports::usage::{UsageDirectory, UsageWindow};
use cyberfriend_postgres::usage_postgres::PostgresUsageDirectory;

use crate::{
    seeds::{discord, seed_person},
    support::TestDatabase,
};

struct People {
    ana: i64,
    opted_out: i64,
    erasing: i64,
    erased_at: DateTime<Utc>,
    notice_at: DateTime<Utc>,
}

/// Now, at the precision PostgreSQL keeps.
fn now() -> DateTime<Utc> {
    DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap()
}

/// Whole days, from `first` days ago to `last` days ago inclusive.
fn window(first: u64, last: u64) -> UsageWindow {
    let today = Utc::now().date_naive();
    let midnight = |day: chrono::NaiveDate| day.and_time(NaiveTime::MIN).and_utc();
    UsageWindow {
        start: midnight(today - Days::new(first)),
        end: midnight(today - Days::new(last) + Days::new(1)),
    }
}

fn last_30_days() -> UsageWindow {
    window(29, 0)
}

async fn people(db: &TestDatabase) -> People {
    let ana = seed_person(db, &discord(11), "Ana").await;
    let opted_out = seed_person(db, &discord(22), "Olly").await;
    let erasing = seed_person(db, &discord(33), "Eve").await;
    let erased = seed_person(db, &discord(44), "").await;
    let (erased_at, notice_at) = (now() - TimeDelta::days(3), now() - TimeDelta::days(1));
    db.run(format!(
        "
INSERT INTO person_platform_id (platform, platform_user_id, person_id)
VALUES ('discord', 23, {opted_out});
INSERT INTO person_opt_out (person_id) VALUES ({opted_out});
INSERT INTO erasure_request (person_id, mode) VALUES ({erasing}, 'erase');
INSERT INTO erasure_request (person_id, mode, step, completed_at)
VALUES ({erased}, 'erase', 8, now());
UPDATE person SET erased_before = '{erased_at}' WHERE id = {erased};
UPDATE person SET tracing_notice_at = '{notice_at}' WHERE id = {ana}"
    ))
    .await;
    People {
        ana,
        opted_out,
        erasing,
        erased_at,
        notice_at,
    }
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|&id| id.to_owned()).collect()
}

#[tokio::test]
async fn opted_out_erasing_and_erased_people_are_excluded() {
    let db = TestDatabase::new().await;
    let people = people(&db).await;
    let directory = PostgresUsageDirectory::new(db.pool());
    let exclusions = directory.exclusions(&last_30_days()).await.unwrap();
    // Every platform id of an opted-out person, and the one being erased.
    assert_eq!(exclusions.people, set(&["22", "23", "33"]));
    let erased = BTreeMap::from([("44".to_owned(), people.erased_at)]);
    assert_eq!(exclusions.erased_before, erased);
    assert!(!exclusions.excludes_person("11"));
}

/// Regression: the list was bounded by `created_at` around the window, but a trace found by the
/// asker search or the retention sweep is recorded with the time it was found, so a past window
/// counted it again.
#[tokio::test]
async fn every_pending_deletion_is_listed_whenever_it_was_recorded() {
    let db = TestDatabase::new().await;
    people(&db).await;
    let now = now();
    let ago = |days| now - TimeDelta::days(days);
    let requested = Some(now);
    let an_hour_ago = Some(now - TimeDelta::hours(1));
    for (trace_id, created, requested, deleted, asker) in [
        ("pending", ago(2), requested, None, None),
        ("found-today", now, requested, None, Some(11_i64)),
        ("confirmed-just-now", ago(2), requested, an_hour_ago, None),
        ("confirmed-long-ago", ago(9), requested, Some(ago(8)), None),
        ("recorded-long-ago", ago(200), requested, None, None),
        ("kept", ago(2), None, None, None),
        // Asked by a person excluded whole: redundant, and it would only lengthen the trace store's
        // query.
        ("opted-out-asker", now, requested, None, Some(23)),
        ("erasing-asker", now, requested, None, Some(33)),
    ] {
        sqlx::query(
            "INSERT INTO trace_export (trace_id, created_at, deletion_requested_at, deleted_at, \
             asker_platform_user_id) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(trace_id)
        .bind(created)
        .bind(requested)
        .bind(deleted)
        .bind(asker)
        .execute(&*db)
        .await
        .unwrap();
    }
    let directory = PostgresUsageDirectory::new(db.pool());
    let expected = set(&[
        "pending",
        "found-today",
        "confirmed-just-now",
        "recorded-long-ago",
    ]);
    for window in [last_30_days(), window(60, 40)] {
        let exclusions = directory.exclusions(&window).await.unwrap();
        assert_eq!(exclusions.trace_ids, expected, "{window:?}");
    }
}

#[tokio::test]
async fn an_opt_out_applies_to_the_next_read() {
    let db = TestDatabase::new().await;
    let people = people(&db).await;
    let directory = PostgresUsageDirectory::new(db.pool());
    let before = directory.exclusions(&last_30_days()).await.unwrap();
    assert!(!before.excludes_person("11"));
    db.run(format!(
        "INSERT INTO person_opt_out (person_id) VALUES ({})",
        people.ana
    ))
    .await;
    let after = directory.exclusions(&last_30_days()).await.unwrap();
    assert!(after.excludes_person("11"));
}

#[tokio::test]
async fn names_and_the_viewed_person() {
    let db = TestDatabase::new().await;
    let people = people(&db).await;
    let directory = PostgresUsageDirectory::new(db.pool());
    let ids = ["11", "44", "99", "not-a-number"].map(str::to_owned);
    let names = directory.names(&ids).await.unwrap();
    // The erased person's tombstone has no name, so they are shown by id.
    assert_eq!(names, BTreeMap::from([("11".into(), "Ana".into())]));
    let ana = directory.person("11").await.unwrap().unwrap();
    assert_eq!(ana.person_id, people.ana);
    assert_eq!(ana.display_name, "Ana");
    assert_eq!(ana.notice_at, Some(people.notice_at));
    for unknown in ["99", "x"] {
        assert_eq!(directory.person(unknown).await.unwrap(), None);
    }
}

#[tokio::test]
async fn voice_seconds_leave_out_excluded_people_and_add_the_anonymous_total() {
    let db = TestDatabase::new().await;
    let people = people(&db).await;
    let month = Utc::now().date_naive().with_day(1).unwrap();
    db.run(format!(
        "INSERT INTO media_usage (person_id, month, purpose, seconds) \
         VALUES ({}, '{month}', 'question', 120), ({}, '{month}', 'question', 60), \
                ({}, '{month}', 'question', 30); \
         INSERT INTO media_usage_anonymous (month, purpose, seconds) \
         VALUES ('{month}', 'question', 45), ('2000-01-01', 'question', 99)",
        people.ana, people.opted_out, people.erasing
    ))
    .await;
    let directory = PostgresUsageDirectory::new(db.pool());
    let voice = directory.voice(&last_30_days()).await.unwrap();
    assert_eq!(voice.by_user, BTreeMap::from([("11".to_owned(), 120)]));
    assert_eq!(voice.anonymous, 45);
}
