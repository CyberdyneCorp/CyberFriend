//! The tracing notice claim against the real `person` row.
//!
//! Granted once per version, again once for a newer version, never to an opted-out person, once when
//! two replies race, and for a person nothing has seen yet.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{domain::identity::PersonRef, ports::tracing::TracingNoticeStore};
use cyberfriend_postgres::tracing_notice_postgres::PostgresTracingNoticeStore;
use futures_util::future::join_all;

use crate::{
    seeds::{discord, opt_out, person_id, seed_person, september, wider_pool},
    support::TestDatabase,
};

fn bea() -> PersonRef {
    discord(4242)
}

async fn recorded(db: &TestDatabase, person: &PersonRef) -> (Option<i32>, Option<DateTime<Utc>>) {
    sqlx::query_as("SELECT tracing_notice_version, tracing_notice_at FROM person WHERE id = $1")
        .bind(person_id(db, person).await)
        .fetch_one(&**db)
        .await
        .unwrap()
}

#[tokio::test]
async fn granted_once_per_version_and_recorded() {
    let db = TestDatabase::new().await;
    let store = PostgresTracingNoticeStore::new(db.pool());
    let now = september(25, 12);
    let claim = |version, at| {
        let store = &store;
        async move { store.claim_notice(&bea(), version, at).await.unwrap() }
    };
    assert!(claim(1, now).await);
    assert!(!claim(1, now + TimeDelta::hours(1)).await);
    assert_eq!(recorded(&db, &bea()).await, (Some(1), Some(now)));

    let later = now + TimeDelta::days(2);
    assert!(claim(2, later).await);
    assert!(!claim(2, later).await);
    // An older version never takes a person back.
    assert!(!claim(1, later).await);
    assert_eq!(recorded(&db, &bea()).await, (Some(2), Some(later)));
}

#[tokio::test]
async fn an_opted_out_person_is_never_granted_it() {
    let db = TestDatabase::new().await;
    let store = PostgresTracingNoticeStore::new(db.pool());
    seed_person(&db, &bea(), "Bea").await;
    opt_out(&db, &bea()).await;
    let granted = store.claim_notice(&bea(), 1, september(25, 12)).await;
    assert!(!granted.unwrap());
    assert_eq!(recorded(&db, &bea()).await, (None, None));
}

#[tokio::test]
async fn two_racing_replies_show_it_once() {
    let db = TestDatabase::new().await;
    let store = PostgresTracingNoticeStore::new(wider_pool(&db, 5).await);
    let now = september(25, 12);
    // The person exists first, so the race is on the claim, not on creation.
    assert!(store.claim_notice(&bea(), 1, now).await.unwrap());
    let person = bea();
    let claims = join_all((0..5).map(|_| store.claim_notice(&person, 2, now))).await;
    let granted = claims.into_iter().filter(|claim| *claim.as_ref().unwrap());
    assert_eq!(granted.count(), 1);
}

#[tokio::test]
async fn a_person_nothing_has_seen_is_created() {
    let db = TestDatabase::new().await;
    let store = PostgresTracingNoticeStore::new(db.pool());
    let (newcomer, now) = (discord(777), september(25, 12));
    assert!(store.claim_notice(&newcomer, 1, now).await.unwrap());
    assert_eq!(recorded(&db, &newcomer).await, (Some(1), Some(now)));
}
