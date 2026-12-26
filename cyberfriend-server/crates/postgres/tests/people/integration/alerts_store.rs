//! The position-alert table: the cap, duplicates, claiming, and what removes a row.
//!
//! The cap and the duplicate check are predicates on the insert, and claiming advances each alert in
//! the statement that returns it, so both are tested against PostgreSQL rather than a fake that
//! would re-implement them. Erasure is triggers, so it is tested by doing what a person does:
//! forgetting the saved wallet, opting out, being deleted.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::{
        alerts::{
            AddressSource, AlertKind, AlertLanguage, AlertRefusal, AlertState, AlertStore,
            AlertUpdate, LpProtocol, LpTarget, NewAlert, PositionAlert,
        },
        facts::{FactKind, FactStore, PersonFactEraser, PersonalFact},
    },
};
use cyberfriend_postgres::{
    alerts_postgres::PostgresAlertStore, facts_postgres::PostgresFactStore,
};
use rust_decimal::Decimal;

use crate::{
    seeds::{
        assert_violates_a_constraint, delete_person, discord, opt_out, seed_person, september,
    },
    support::TestDatabase,
};

pub const WALLET: &str = "0xdd8a0000000000000000000000000000000063d6";
const TYPED: &str = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";

pub fn now() -> DateTime<Utc> {
    september(18, 12)
}

pub fn leo() -> PersonRef {
    discord(7)
}

fn bruno() -> PersonRef {
    discord(9)
}

pub fn decimal(digits: &str) -> Decimal {
    digits.parse().unwrap()
}

pub fn health(threshold: &str) -> NewAlert {
    NewAlert {
        person: leo(),
        kind: AlertKind::AaveHealth,
        chain: Some("base".to_owned()),
        address: Some(WALLET.to_owned()),
        address_source: Some(AddressSource::Saved),
        language: AlertLanguage::Portuguese,
        lp: None,
        threshold: Some(decimal(threshold)),
        price: None,
        edge_percent: None,
        notify_return: true,
        state: AlertState::Ok,
        last_value: Some(decimal("1.4268")),
    }
}

pub fn lp(token_id: impl ToString) -> NewAlert {
    let target = LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: token_id.to_string(),
        pool_ref: "0xd0b53d9277642d899df5c87a3966a349a798f224".to_owned(),
        token0_symbol: "WETH".to_owned(),
        token1_symbol: "USDC".to_owned(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    };
    NewAlert {
        kind: AlertKind::LpRange,
        language: AlertLanguage::English,
        lp: Some(target),
        threshold: None,
        state: AlertState::InRange,
        last_value: Some(decimal("-197404")),
        ..health("1.3")
    }
}

fn typed(alert: NewAlert) -> NewAlert {
    NewAlert {
        address: Some(TYPED.to_owned()),
        address_source: Some(AddressSource::Typed),
        ..alert
    }
}

pub async fn created(store: &PostgresAlertStore, alert: &NewAlert) -> PositionAlert {
    store.create(alert, now()).await.unwrap().unwrap()
}

pub async fn refused(store: &PostgresAlertStore, alert: &NewAlert) -> AlertRefusal {
    store.create(alert, now()).await.unwrap().unwrap_err()
}

pub async fn count(db: &TestDatabase) -> i64 {
    db.count("position_alert").await
}

/// A store in which only Leo is known.
pub async fn with_leo(db: &TestDatabase) -> PostgresAlertStore {
    seed_person(db, &leo(), "Leo").await;
    PostgresAlertStore::new(db.pool())
}

async fn with_saved_wallet(db: &TestDatabase) -> (PostgresAlertStore, PostgresFactStore) {
    let store = with_leo(db).await;
    let facts = PostgresFactStore::new(db.pool());
    save_wallet(&facts, &leo(), WALLET).await;
    (store, facts)
}

async fn save_wallet(facts: &PostgresFactStore, person: &PersonRef, wallet: &str) {
    let wallet = PersonalFact::new(FactKind::EthWallet, wallet).unwrap();
    assert!(facts.set_fact(person, &wallet).await.unwrap());
}

async fn ids(store: &PostgresAlertStore, person: &PersonRef) -> Vec<i64> {
    let alerts = store.for_person(person).await.unwrap();
    alerts.iter().map(|alert| alert.id).collect()
}

async fn claimed(store: &PostgresAlertStore, at: DateTime<Utc>) -> Vec<i64> {
    let alerts = store.claim_due(at, 10, 300.0).await.unwrap();
    alerts.iter().map(|alert| alert.id).collect()
}

// --- creating -------------------------------------------------------------------

#[tokio::test]
async fn an_alert_round_trips_with_its_target_and_baseline() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let wanted = lp(4558452);
    let stored = created(&store, &wanted).await;
    assert_eq!(stored.person, leo());
    assert_eq!(stored.lp, wanted.lp);
    assert_eq!(stored.state, AlertState::InRange);
    assert_eq!(stored.last_value, Some(decimal("-197404")));
    assert_eq!(stored.next_check_at, now());
    assert!(stored.active());
    assert_eq!(store.for_person(&leo()).await.unwrap(), [stored]);
}

/// A v4 position id is a `uint256`, up to 78 digits: more than a decimal type here holds.
#[tokio::test]
async fn the_largest_position_id_round_trips_and_is_still_one_watch() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let largest = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    let stored = created(&store, &lp(largest)).await;
    assert_eq!(stored.lp.as_ref().unwrap().token_id, largest);
    assert_eq!(refused(&store, &lp(largest)).await, AlertRefusal::Duplicate);
    let due = store.claim_due(now(), 10, 300.0).await.unwrap();
    assert_eq!(due[0].lp, stored.lp);
}

#[tokio::test]
async fn the_cap_is_enforced_in_the_insert() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    let store = PostgresAlertStore::with_cap(db.pool(), 10);
    for token_id in 0..10 {
        created(&store, &lp(token_id)).await;
    }
    assert_eq!(refused(&store, &lp(99)).await, AlertRefusal::AtCap);
    assert_eq!(count(&db).await, 10);
}

#[tokio::test]
async fn a_stopped_alert_does_not_use_up_a_slot() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    let store = PostgresAlertStore::with_cap(db.pool(), 1);
    let first = created(&store, &lp(1)).await;
    let closed = AlertUpdate {
        state: AlertState::Closed,
        state_since: now(),
        pending_state: None,
        pending_count: 0,
        last_value: None,
        fired: true,
        failed: false,
        disable_reason: Some("closed".to_owned()),
    };
    store.record(first.id, &closed, now()).await.unwrap();
    created(&store, &lp(2)).await;
}

#[tokio::test]
async fn the_same_watch_twice_is_refused_as_a_duplicate() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &health("1.3")).await;
    let again = refused(&store, &health("1.3")).await;
    assert_eq!(again, AlertRefusal::Duplicate);
    created(&store, &health("1.5")).await;
    assert_eq!(count(&db).await, 2);
}

#[tokio::test]
async fn somebody_never_seen_gets_no_alert() {
    let db = TestDatabase::new().await;
    let store = PostgresAlertStore::new(db.pool());
    let refusal = refused(&store, &health("1.3")).await;
    assert_eq!(refusal, AlertRefusal::UnknownPerson);
    assert_eq!(db.count("person").await, 0);
}

#[tokio::test]
async fn the_table_refuses_what_the_service_refuses() {
    let db = TestDatabase::new().await;
    let id = seed_person(&db, &leo(), "Leo").await;
    let insert = |threshold: &str, address: &str, chain: &str| {
        format!(
            "INSERT INTO position_alert (person_id, kind, chain, address, address_source, \
             threshold, language, next_check_at) \
             VALUES ({id}, 'aave_health', '{chain}', '{address}', 'typed', {threshold}, 'en', now())"
        )
    };
    for sql in [
        insert("1.00", WALLET, "base"),
        insert("5.5", WALLET, "base"),
        insert("1.3", "0xABC", "base"),
        insert("1.3", WALLET, "solana"),
    ] {
        assert_violates_a_constraint(&db, &sql).await;
    }
    db.run(insert("1.3", WALLET, "base")).await;
}

#[tokio::test]
async fn a_range_alert_must_carry_its_position() {
    let db = TestDatabase::new().await;
    let id = seed_person(&db, &leo(), "Leo").await;
    let sql = format!(
        "INSERT INTO position_alert (person_id, kind, chain, address, address_source, language, \
         next_check_at) VALUES ({id}, 'lp_range', 'base', '{WALLET}', 'typed', 'en', now())"
    );
    assert_violates_a_constraint(&db, &sql).await;
}

// --- only your own --------------------------------------------------------------

#[tokio::test]
async fn listing_and_deleting_are_by_owner() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    seed_person(&db, &bruno(), "Bruno").await;
    let mine = created(&store, &health("1.3")).await;
    assert!(ids(&store, &bruno()).await.is_empty());
    assert!(!store.delete(&bruno(), mine.id).await.unwrap());
    assert!(!store.delete(&bruno(), 999_999).await.unwrap());
    assert!(store.delete(&leo(), mine.id).await.unwrap());
    assert_eq!(count(&db).await, 0);
}

// --- claiming -------------------------------------------------------------------

#[tokio::test]
async fn a_due_alert_is_claimed_once_and_advanced_by_the_sweep() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let stored = created(&store, &health("1.3")).await;
    let first = store.claim_due(now(), 10, 300.0).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!((first[0].id, &first[0].person), (stored.id, &leo()));
    assert_eq!(first[0].threshold, Some(decimal("1.300")));
    assert!(claimed(&store, now()).await.is_empty());
    let next_sweep = now() + TimeDelta::seconds(300);
    assert_eq!(claimed(&store, next_sweep).await, [stored.id]);
}

#[tokio::test]
async fn a_disabled_alert_is_never_claimed() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &health("1.3")).await;
    let reason = "direct messages are closed";
    assert_eq!(store.disable(&leo(), reason, now()).await.unwrap(), 1);
    let tomorrow = now() + TimeDelta::days(1);
    assert!(claimed(&store, tomorrow).await.is_empty());
    let listed = store.for_person(&leo()).await.unwrap();
    assert_eq!(listed[0].disabled_reason, reason);
}

#[tokio::test]
async fn recording_a_sweep() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let stored = created(&store, &lp(1)).await;
    let later = now() + TimeDelta::minutes(5);
    let leaving = AlertUpdate {
        state: AlertState::InRange,
        state_since: now(),
        pending_state: Some(AlertState::OutOfRange),
        pending_count: 1,
        last_value: Some(decimal("-195000")),
        fired: false,
        failed: false,
        disable_reason: None,
    };
    store.record(stored.id, &leaving, later).await.unwrap();
    let failure = AlertUpdate {
        failed: true,
        ..leaving.clone()
    };
    store.record(stored.id, &failure, later).await.unwrap();
    let pending = store.for_person(&leo()).await.unwrap().remove(0);
    let left = AlertUpdate {
        state: AlertState::OutOfRange,
        state_since: later,
        pending_state: None,
        pending_count: 0,
        fired: true,
        ..leaving
    };
    store.record(stored.id, &left, later).await.unwrap();
    let fired = store.for_person(&leo()).await.unwrap().remove(0);

    assert_eq!(pending.pending_state, Some(AlertState::OutOfRange));
    assert_eq!(pending.pending_count, 1);
    assert_eq!(pending.consecutive_failures, 1);
    assert_eq!(pending.last_checked_at, Some(later));
    assert_eq!(fired.state, AlertState::OutOfRange);
    assert_eq!(fired.state_since, later);
    assert_eq!(fired.last_fired_at, Some(later));
    assert_eq!(fired.last_value, Some(decimal("-195000")));
    // A good read resets the failure count.
    assert_eq!(fired.consecutive_failures, 0);
}

// --- what removes an alert ------------------------------------------------------

#[tokio::test]
async fn deleting_the_person_deletes_their_alerts() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &health("1.3")).await;
    delete_person(&db, &leo()).await;
    assert_eq!(count(&db).await, 0);
}

#[tokio::test]
async fn opting_out_deletes_every_alert_and_refuses_new_ones() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &health("1.3")).await;
    created(&store, &typed(lp(1))).await;
    opt_out(&db, &leo()).await;
    assert_eq!(count(&db).await, 0);
    refused(&store, &health("2.0")).await;
    assert_eq!(count(&db).await, 0);
}

#[tokio::test]
async fn forgetting_the_saved_wallet_deletes_the_alerts_that_watch_it() {
    let db = TestDatabase::new().await;
    let (store, facts) = with_saved_wallet(&db).await;
    created(&store, &health("1.3")).await;
    created(&store, &lp(1)).await;
    let kept = created(&store, &typed(lp(2))).await;
    let forgotten = facts.forget_fact(&leo(), FactKind::EthWallet, None).await;
    assert!(forgotten.unwrap());
    assert_eq!(ids(&store, &leo()).await, [kept.id]);
}

/// Regression: with one wallet per person, saving a second replaced the first, and the trigger
/// deleted every alert that watched it.
#[tokio::test]
async fn saving_another_wallet_keeps_the_first_ones_alerts() {
    let db = TestDatabase::new().await;
    let (store, facts) = with_saved_wallet(&db).await;
    created(&store, &health("1.3")).await;
    save_wallet(&facts, &leo(), WALLET).await;
    // Saving the same wallet again changes nothing.
    assert_eq!(count(&db).await, 1);
    save_wallet(&facts, &leo(), TYPED).await;
    assert_eq!(count(&db).await, 1);
}

#[tokio::test]
async fn forgetting_one_of_several_wallets_deletes_only_its_alerts() {
    let db = TestDatabase::new().await;
    let (store, facts) = with_saved_wallet(&db).await;
    save_wallet(&facts, &leo(), TYPED).await;
    created(&store, &health("1.3")).await;
    let on_the_other = NewAlert {
        address: Some(TYPED.to_owned()),
        ..health("1.3")
    };
    let other = created(&store, &on_the_other).await;
    let forgotten = facts
        .forget_fact(&leo(), FactKind::EthWallet, Some(WALLET))
        .await;
    assert!(forgotten.unwrap());
    assert_eq!(ids(&store, &leo()).await, [other.id]);
}

#[tokio::test]
async fn forgetting_everything_deletes_the_saved_wallets_alerts() {
    let db = TestDatabase::new().await;
    seed_person(&db, &bruno(), "Bruno").await;
    let (store, facts) = with_saved_wallet(&db).await;
    save_wallet(&facts, &bruno(), WALLET).await;
    created(&store, &health("1.3")).await;
    let brunos = NewAlert {
        person: bruno(),
        ..health("1.3")
    };
    let theirs = created(&store, &brunos).await;
    facts.forget_all_facts(&leo()).await.unwrap();
    assert!(ids(&store, &leo()).await.is_empty());
    assert_eq!(ids(&store, &bruno()).await, [theirs.id]);
}
