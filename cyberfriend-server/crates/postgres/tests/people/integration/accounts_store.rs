//! Account-provisioning records against the real schema.
//!
//! The limits hold under concurrency because they are decided under a lock on the person row; the
//! email is stored only as an HMAC; link codes are stored hashed, work once, for 15 minutes, and a
//! newer code ends the older ones; and opt-out and "delete everything" remove every account row
//! through `purge_person_derived`.
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::accounts::{
        AccountStore, LinkCodeIssue, LinkCodeVerdict, ProvisioningLimits, Reservation,
    },
};
use cyberfriend_postgres::accounts_postgres::PostgresAccountStore;
use futures_util::future::join_all;

use crate::{
    seeds::{digest, discord, opt_out, person_id, purge, september, wider_pool},
    support::TestDatabase,
};

pub const CODES_PER_DAY: usize = 5;
const EMAIL: &str = "leo@example.com";
const ACCOUNT_TABLES: [&str; 4] = [
    "account_consent",
    "account_provisioning_request",
    "account_link_code",
    "person_account_link",
];

pub fn code_ttl() -> TimeDelta {
    TimeDelta::minutes(15)
}

fn now() -> DateTime<Utc> {
    september(26, 12)
}

fn leo() -> PersonRef {
    discord(9101)
}

fn ana() -> PersonRef {
    discord(9102)
}

fn email_hmac() -> Vec<u8> {
    digest(&["key", EMAIL])
}

async fn reserve(
    store: &PostgresAccountStore,
    person: &PersonRef,
    at: DateTime<Utc>,
) -> Reservation {
    let limits = ProvisioningLimits::default();
    let reservation = store.reserve(person, &email_hmac(), 1, at, &limits).await;
    reservation.unwrap()
}

async fn issue(store: &PostgresAccountStore, code: &str, at: DateTime<Utc>) -> LinkCodeIssue {
    store
        .issue_link_code(&leo(), &digest(&[code]), at, code_ttl(), CODES_PER_DAY)
        .await
        .unwrap()
}

async fn count(db: &TestDatabase, table: &str, person_id: i64) -> i64 {
    db.count(&format!("{table} WHERE person_id = {person_id}"))
        .await
}

// --- limits -----------------------------------------------------------------------

#[tokio::test]
async fn one_request_a_day_and_three_in_thirty_days() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    let after = |days| now() + TimeDelta::days(days);

    assert!(reserve(&store, &leo(), now()).await.granted());
    let second = reserve(&store, &leo(), now() + TimeDelta::hours(23)).await;
    assert!(!second.granted());
    assert_eq!(second.retry_at, Some(after(1)));
    assert!(reserve(&store, &leo(), after(2)).await.granted());
    assert!(reserve(&store, &leo(), after(4)).await.granted());
    let fourth = reserve(&store, &leo(), after(6)).await;
    assert!(!fourth.granted());
    assert_eq!(fourth.retry_at, Some(after(30)));
    // Limits are per person.
    assert!(reserve(&store, &ana(), after(6)).await.granted());

    let leo = person_id(&db, &leo()).await;
    assert_eq!(count(&db, "account_provisioning_request", leo).await, 3);
    assert_eq!(count(&db, "account_consent", leo).await, 3);
}

/// Every press is held between counting and inserting: a table lock lets them read and keeps them
/// from writing. Without the lock on the person row all five would have counted zero by then, and
/// all five would be granted.
#[tokio::test]
async fn parallel_presses_are_counted_once() {
    const PRESSES: i64 = 5;
    let db = TestDatabase::new().await;
    let pool = wider_pool(&db, PRESSES as u32).await;
    let store = PostgresAccountStore::new(pool);
    // Creates the person row first.
    reserve(&store, &leo(), now() - TimeDelta::days(5)).await;

    let mut holding = db.begin().await.unwrap();
    sqlx::query("LOCK TABLE account_consent IN EXCLUSIVE MODE")
        .execute(&mut *holding)
        .await
        .unwrap();
    let let_go_when_all_wait = async {
        let waiting = "pg_stat_activity WHERE datname = current_database() \
                       AND wait_event_type = 'Lock'";
        while db.count(waiting).await < PRESSES {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        holding.commit().await.unwrap();
    };
    let person = leo();
    let presses = join_all((0..PRESSES).map(|_| reserve(&store, &person, now())));
    let both = async { tokio::join!(presses, let_go_when_all_wait) };
    let (presses, ()) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("all five presses wait for a lock");

    let granted = presses.iter().filter(|press| press.granted());
    assert_eq!(granted.count(), 1);
    let since = now() - TimeDelta::hours(1);
    let counted = store.last_requests(&leo(), since).await.unwrap();
    assert_eq!(counted, [now()]);
}

#[tokio::test]
async fn a_released_request_is_not_counted() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    let reservation = reserve(&store, &leo(), now()).await;
    store
        .release(reservation.request_id.unwrap())
        .await
        .unwrap();
    let month = now() - TimeDelta::days(30);
    let counted = store.last_requests(&leo(), month).await.unwrap();
    assert!(counted.is_empty());
    let soon = now() + TimeDelta::minutes(1);
    assert!(reserve(&store, &leo(), soon).await.granted());
}

#[tokio::test]
async fn the_email_is_stored_only_as_its_hmac() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now()).await;
    issue(&store, "c", now()).await;
    for table in &ACCOUNT_TABLES[..3] {
        let dumped: String = db
            .value(format!("SELECT string_agg(t::text, ' ') FROM {table} t"))
            .await;
        assert!(!dumped.to_lowercase().contains(EMAIL), "{table}");
    }
    let stored: Vec<u8> = db.value("SELECT email_hmac FROM account_consent").await;
    assert_eq!(stored, email_hmac());
}

// --- link codes -----------------------------------------------------------------------

#[tokio::test]
async fn no_code_without_consent() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    let issued = issue(&store, "c", now()).await;
    assert_eq!(issued.verdict, LinkCodeVerdict::NoConsent);
    assert_eq!(db.count("person").await, 0);
}

#[tokio::test]
async fn a_code_is_hashed_and_works_once() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now()).await;
    let issued = issue(&store, "secret-code", now()).await;
    assert_eq!(issued.verdict, LinkCodeVerdict::Issued);
    let code = digest(&["secret-code"]);
    let stored: Vec<u8> = db.value("SELECT code_sha256 FROM account_link_code").await;
    assert_eq!(stored, code);

    let minute = |n| now() + TimeDelta::minutes(n);
    let redeemed = store.redeem_link_code(&code, minute(1)).await.unwrap();
    let redeemed = redeemed.unwrap();
    assert_eq!(redeemed.person_id, person_id(&db, &leo()).await);
    assert_eq!(redeemed.email_hmac, email_hmac());
    let again = store.redeem_link_code(&code, minute(2)).await.unwrap();
    assert_eq!(again, None);
}

#[tokio::test]
async fn a_code_expires_after_fifteen_minutes() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now()).await;
    issue(&store, "c", now()).await;
    let late = now() + TimeDelta::minutes(15);
    let redeemed = store.redeem_link_code(&digest(&["c"]), late).await;
    assert_eq!(redeemed.unwrap(), None);
}

#[tokio::test]
async fn a_new_code_ends_the_earlier_one() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now()).await;
    issue(&store, "first", now()).await;
    issue(&store, "second", now() + TimeDelta::minutes(1)).await;
    let at = now() + TimeDelta::minutes(2);
    for (code, works) in [("first", false), ("second", true)] {
        let redeemed = store.redeem_link_code(&digest(&[code]), at).await.unwrap();
        assert_eq!(redeemed.is_some(), works, "{code}");
    }
}

#[tokio::test]
async fn five_codes_a_day() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now()).await;
    for minute in 0..5 {
        let at = now() + TimeDelta::minutes(minute);
        let issued = issue(&store, &format!("c{minute}"), at).await;
        assert_eq!(issued.verdict, LinkCodeVerdict::Issued);
    }
    let sixth = issue(&store, "c9", now() + TimeDelta::hours(1)).await;
    assert_eq!(sixth.verdict, LinkCodeVerdict::Limited);
    let a_day_later = now() + TimeDelta::hours(24);
    assert_eq!(sixth.retry_at, Some(a_day_later));
    let next = issue(&store, "c10", a_day_later + TimeDelta::seconds(1)).await;
    assert_eq!(next.verdict, LinkCodeVerdict::Issued);
}

// --- cleanup and purge ---------------------------------------------------------------

#[tokio::test]
async fn the_cleanup_deletes_what_no_longer_counts() {
    let db = TestDatabase::new().await;
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, &leo(), now() - TimeDelta::days(31)).await;
    issue(&store, "old", now() - TimeDelta::days(2)).await;
    reserve(&store, &leo(), now() - TimeDelta::days(3)).await;
    issue(&store, "new", now() - TimeDelta::hours(1)).await;

    let limits = ProvisioningLimits::default();
    let cleaned = store.cleanup(now(), &limits).await.unwrap();

    assert_eq!((cleaned.requests, cleaned.codes), (1, 1));
    let since = now() - TimeDelta::days(60);
    let left = store.last_requests(&leo(), since).await.unwrap();
    assert_eq!(left.len(), 1);
    // Consent stays until erasure.
    let leo = person_id(&db, &leo()).await;
    assert_eq!(count(&db, "account_consent", leo).await, 2);
}

async fn seed_everything(db: &TestDatabase, person: &PersonRef, sub: &str) -> i64 {
    let store = PostgresAccountStore::new(db.pool());
    reserve(&store, person, now()).await;
    store
        .issue_link_code(person, &digest(&[sub]), now(), code_ttl(), CODES_PER_DAY)
        .await
        .unwrap();
    let id = person_id(db, person).await;
    db.run(format!(
        "INSERT INTO person_account_link (person_id, issuer, sub) \
         VALUES ({id}, 'https://auth.example.com', '{sub}')"
    ))
    .await;
    id
}

#[tokio::test]
async fn purge_and_opt_out_remove_every_account_row() {
    for opting_out in [false, true] {
        let db = TestDatabase::new().await;
        let leos = seed_everything(&db, &leo(), "sub-leo").await;
        let anas = seed_everything(&db, &ana(), "sub-ana").await;
        if opting_out {
            opt_out(&db, &leo()).await;
        } else {
            purge(&db, &leo()).await;
        }
        for table in ACCOUNT_TABLES {
            let case = format!("{table}, opting out: {opting_out}");
            assert_eq!(count(&db, table, leos).await, 0, "{case}");
            assert_eq!(count(&db, table, anas).await, 1, "someone else's: {case}");
        }
    }
}
