//! Permission filtering must not silently reduce how many results a restricted viewer receives.
//!
//! That failure looks correct: every row returned is permitted, and the only symptom is that people
//! in fewer channels get worse answers.
use chrono::{DateTime, TimeDelta, Utc};

use super::support::{DIMENSIONS, Found, TestDatabase, moment};

const OPEN: i64 = 100;
const PRIVATE: i64 = 300;

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T00:00:00Z")
}

/// Both channels filled with windows matching the same term: enough that an approximate scan has to
/// choose, which is the condition under which filtering afterwards under-returns.
async fn seeded(per_channel: i32) -> TestDatabase {
    let db = TestDatabase::new().await;
    for channel in [OPEN, PRIVATE] {
        db.channel(channel).await;
        sqlx::query(
            "INSERT INTO conversation_window (channel_id, text, starts_at, ends_at, search_tsv) \
             SELECT $1, t, at, at, to_tsvector('english', t) \
             FROM generate_series(0, $3 - 1) AS i, \
             LATERAL (SELECT 'deployment rollout discussion number ' || i AS t, \
                             $2 + i * interval '1 minute' AS at) AS line",
        )
        .bind(channel)
        .bind(t0())
        .bind(per_channel)
        .execute(&*db)
        .await
        .unwrap();
    }
    db
}

fn all_open(found: &[Found]) -> bool {
    found.iter().all(|window| window.channel_id == OPEN)
}

#[tokio::test]
async fn restricted_viewer_sees_nothing_from_forbidden_channels() {
    let db = seeded(60).await;
    let found = db.lexical("deployment rollout", &[OPEN], None, 100).await;
    assert!(!found.is_empty() && all_open(&found));
}

/// Stated as a count: a membership-only assertion passes while the system under-returns.
#[tokio::test]
async fn restricted_viewer_still_receives_a_full_page() {
    let db = seeded(60).await;
    let found = db.lexical("deployment rollout", &[OPEN], None, 40).await;
    assert_eq!(found.len(), 40, "the filter is reducing the page");
}

/// The same property for the approximate index, where it actually bites.
#[tokio::test]
async fn vector_search_with_a_filter_returns_a_full_page() {
    let db = seeded(60).await;
    db.run(format!(
        "UPDATE conversation_window SET embedding = \
         (SELECT array_agg(random())::vector FROM generate_series(1, {DIMENSIONS}))"
    ))
    .await;
    let found = db.nearest(&[0.01; DIMENSIONS], &[OPEN], 40).await;
    assert_eq!(found.len(), 40);
    assert!(all_open(&found));
}

/// An unconstrained query here would return the whole corpus.
#[tokio::test]
async fn empty_channel_set_returns_nothing() {
    let db = seeded(5).await;
    assert!(db.lexical("deployment", &[], None, 10).await.is_empty());
}

#[tokio::test]
async fn tombstoned_windows_are_never_returned() {
    let db = seeded(5).await;
    db.run(format!(
        "UPDATE conversation_window SET deleted_at = now() WHERE channel_id = {OPEN}"
    ))
    .await;
    assert!(db.lexical("deployment", &[OPEN], None, 10).await.is_empty());
}

#[tokio::test]
async fn time_bounds_are_applied() {
    let db = seeded(30).await;
    let cutoff = t0() + TimeDelta::minutes(20);
    let found = db.lexical("deployment", &[OPEN], Some(cutoff), 100).await;
    assert!(!found.is_empty());
    assert!(found.iter().all(|window| window.ends_at >= cutoff));
}
