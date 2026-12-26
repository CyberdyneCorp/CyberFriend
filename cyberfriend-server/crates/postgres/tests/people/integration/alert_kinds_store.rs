//! Price and near-edge alerts in the table: no wallet, and one watch.
//!
//! A price alert is the one row with no chain and no address, which the per-kind check allows for
//! that kind alone; the unique index coalesces those NULLs so the same level twice is still one
//! watch; and a near-edge request on a watched position adds its distance to that alert rather than
//! making a second.
use cyberfriend_core::ports::alerts::{
    AlertKind, AlertRefusal, AlertState, AlertStore, AlertUpdate, NewAlert, PriceDirection,
    PriceTarget,
};
use cyberfriend_postgres::alerts_postgres::PostgresAlertStore;

use super::alerts_store::{
    WALLET, count, created, decimal, health, leo, lp, now, refused, with_leo,
};
use crate::{
    seeds::{assert_violates_a_constraint, seed_person},
    support::TestDatabase,
};

fn target(asset: &str, direction: PriceDirection, level: &str) -> PriceTarget {
    PriceTarget {
        asset: asset.to_owned(),
        direction,
        level: decimal(level),
    }
}

fn price(asset: &str, direction: PriceDirection, level: &str) -> NewAlert {
    NewAlert {
        kind: AlertKind::Price,
        chain: None,
        address: None,
        address_source: None,
        threshold: None,
        price: Some(target(asset, direction, level)),
        state: AlertState::Below,
        last_value: Some(decimal("97412.35")),
        ..health("1.3")
    }
}

fn bitcoin() -> NewAlert {
    price("BTC", PriceDirection::Above, "100000")
}

fn ether() -> NewAlert {
    price("ETH", PriceDirection::Above, "2500")
}

fn near_edge(token_id: i64) -> NewAlert {
    NewAlert {
        edge_percent: Some(decimal("3")),
        ..lp(token_id)
    }
}

#[tokio::test]
async fn a_price_alert_round_trips_with_no_wallet() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let stored = created(&store, &bitcoin()).await;
    assert_eq!((&stored.chain, &stored.address), (&None, &None));
    assert_eq!(stored.address_source, None);
    let wanted = target("BTC", PriceDirection::Above, "100000");
    assert_eq!(stored.price, Some(wanted));
    assert_eq!(stored.state, AlertState::Below);
    let listed = store.for_person(&leo()).await.unwrap();
    assert_eq!(listed, std::slice::from_ref(&stored));
    let due = store.claim_due(now(), 10, 300.0).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].price, stored.price);
    let crossed = AlertUpdate {
        state: AlertState::Above,
        state_since: now(),
        pending_state: None,
        pending_count: 0,
        last_value: Some(decimal("100412.35")),
        fired: true,
        failed: false,
        disable_reason: None,
    };
    store.record(stored.id, &crossed, now()).await.unwrap();
    let after = store.for_person(&leo()).await.unwrap().remove(0);
    assert_eq!(after.state, AlertState::Above);
    assert_eq!(after.last_fired_at, Some(now()));
}

#[tokio::test]
async fn the_same_level_twice_is_one_watch() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &bitcoin()).await;
    assert_eq!(refused(&store, &bitcoin()).await, AlertRefusal::Duplicate);
    for other in [
        price("BTC", PriceDirection::Above, "110000"),
        ether(),
        price("BTC", PriceDirection::Below, "100000"),
    ] {
        created(&store, &other).await;
    }
    assert_eq!(count(&db).await, 4);
}

#[tokio::test]
async fn the_cap_counts_every_kind() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    let store = PostgresAlertStore::with_cap(db.pool(), 3);
    for alert in [bitcoin(), health("1.3"), lp(1)] {
        created(&store, &alert).await;
    }
    assert_eq!(refused(&store, &ether()).await, AlertRefusal::AtCap);
}

#[tokio::test]
async fn a_near_edge_request_adds_its_distance_to_the_watched_position() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    let plain = created(&store, &lp(210171)).await;
    let warned = NewAlert {
        state: AlertState::NearEdge,
        ..near_edge(210171)
    };
    let upgraded = created(&store, &warned).await;
    assert_eq!(upgraded.id, plain.id);
    assert_eq!(upgraded.edge_percent, Some(decimal("3")));
    assert_eq!(upgraded.state, AlertState::NearEdge);
    assert_eq!(count(&db).await, 1);
    for again in [near_edge(210171), lp(210171)] {
        assert_eq!(refused(&store, &again).await, AlertRefusal::Duplicate);
    }
}

#[tokio::test]
async fn adding_an_edge_distance_takes_no_slot_at_the_cap() {
    let db = TestDatabase::new().await;
    seed_person(&db, &leo(), "Leo").await;
    let store = PostgresAlertStore::with_cap(db.pool(), 2);
    let plain = created(&store, &lp(210171)).await;
    created(&store, &bitcoin()).await;
    let upgraded = created(&store, &near_edge(210171)).await;
    assert_eq!(upgraded.id, plain.id);
    assert_eq!(upgraded.edge_percent, Some(decimal("3")));
    for new in [near_edge(1), lp(2)] {
        assert_eq!(refused(&store, &new).await, AlertRefusal::AtCap);
    }
    assert_eq!(count(&db).await, 2);
}

#[tokio::test]
async fn the_table_refuses_a_half_described_price_alert() {
    let db = TestDatabase::new().await;
    let id = seed_person(&db, &leo(), "Leo").await;
    let with_a_wallet = format!("'base', '{WALLET}', 'typed', 'BTC', 'above', 100000");
    let level = "asset, direction, price_level";
    for (columns, values) in [
        (
            "chain, address, address_source, asset, direction, price_level",
            with_a_wallet.as_str(),
        ),
        // Outside the closed vocabulary.
        (level, "'SOL', 'above', 200"),
        (level, "'BTC', 'sideways', 100000"),
        (level, "'BTC', 'above', 0"),
        ("asset, direction", "'BTC', 'above'"),
    ] {
        let sql = format!(
            "INSERT INTO position_alert (person_id, kind, {columns}, language, next_check_at) \
             VALUES ({id}, 'price', {values}, 'en', now())"
        );
        assert_violates_a_constraint(&db, &sql).await;
    }
}

#[tokio::test]
async fn the_table_bounds_the_edge_distance() {
    let db = TestDatabase::new().await;
    let store = with_leo(&db).await;
    created(&store, &lp(1)).await;
    for edge in ["0.5", "50.5"] {
        let sql = format!("UPDATE position_alert SET edge_percent = {edge}");
        assert_violates_a_constraint(&db, &sql).await;
    }
}
