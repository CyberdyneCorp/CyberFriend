//! The chain watcher: one multicall per chain, decoded into readings.
//!
//! Driven over a client answering as a node holding positions that were read live, so the calldata
//! and the decoding are the real ones end to end.
use std::{collections::BTreeMap, sync::LazyLock};

use chrono::{DateTime, Utc};
use cyberfriend_adapters::chain::{
    abi,
    deployments::{DEPLOYMENTS, Deployment},
    node::MULTICALL3,
    watch::ChainWatcher,
};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::alerts::{
        AlertKind, AlertLanguage, AlertState, HealthObservation, LpObservation, LpProtocol,
        LpTarget, NewAlert, Observation, PositionAlert, PositionObserver, ReadFailure,
    },
};
use rust_decimal::Decimal;

use crate::support::{
    AaveAccount, Client, FakeChain, Sent, SharedChain, V3Position, V4Position, at, body, by_host,
    capture_logs, client, decode_aggregate3_call, lock, logged, n, serve_chain, unlimited,
    unreachable,
};

const BASE: Deployment = DEPLOYMENTS[1];
const ARBITRUM: Deployment = DEPLOYMENTS[2];
const WALLET: &str = "0xdd8a0000000000000000000000000000000063d6";
const OTHER: &str = "0x0000000000000000000000000000000000000bad";
const POOL: &str = "0xd0b53d9277642d899df5c87a3966a349a798f224";

static NOW: LazyLock<DateTime<Utc>> = LazyLock::new(|| "2026-09-01T12:00:00Z".parse().unwrap());

fn alert(id: i64, chain: &str, lp: Option<LpTarget>) -> PositionAlert {
    let (kind, state) = match lp {
        Some(_) => (AlertKind::LpRange, AlertState::InRange),
        None => (AlertKind::AaveHealth, AlertState::Ok),
    };
    let new = NewAlert {
        chain: Some(chain.into()),
        address: Some(WALLET.into()),
        state,
        threshold: lp.is_none().then(|| "1.3".parse().unwrap()),
        lp,
        ..NewAlert::new(PersonRef::new("discord", 7), kind, AlertLanguage::English)
    };
    PositionAlert::created(id, new, *NOW, *NOW)
}

fn v3_target() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: "4558452".into(),
        pool_ref: POOL.into(),
        token0_symbol: "WETH".into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

fn v4_position() -> V4Position {
    let usdc = at("0xaf88d065e77c8cc2239327c5edb3a432268e5831");
    V4Position {
        owner: WALLET,
        key: [n(0), usdc, n(500), n(10), n(0)],
        tick_lower: -197_920,
        tick_upper: -197_070,
        liquidity: 10_u128.pow(14),
    }
}

fn v4_target() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV4,
        token_id: "210171".into(),
        pool_ref: v4_position().pool_id(),
        token0_symbol: "ETH".into(),
        ..v3_target()
    }
}

fn v3_alert() -> PositionAlert {
    alert(1, "base", Some(v3_target()))
}

fn v4_alert() -> PositionAlert {
    alert(2, "arbitrum", Some(v4_target()))
}

fn health_alert() -> PositionAlert {
    alert(3, "base", None)
}

fn base_chain() -> SharedChain {
    let mut chain = FakeChain::new(BASE);
    let position = V3Position {
        owner: WALLET,
        pool: POOL,
        tick_lower: -199_560,
        tick_upper: -195_770,
        liquidity: 10_u128.pow(15),
    };
    chain.v3.insert(4_558_452, position);
    chain.ticks.insert(POOL.into(), -197_404);
    let account = AaveAccount::new("27699.05", "15221.12", Some("1.426788938"));
    chain.aave.insert(WALLET, account);
    chain.shared()
}

fn arbitrum_chain() -> SharedChain {
    let mut chain = FakeChain::new(ARBITRUM);
    chain.v4.insert(210_171, v4_position());
    chain.ticks.insert(v4_position().pool_id(), -197_404);
    chain.shared()
}

fn nodes(chains: &[&SharedChain], sent: &Sent) -> Client {
    let host = |chain: &SharedChain| match lock(chain).deployment.chain.key {
        "base" => "base-mainnet.infura.io",
        _ => "arbitrum-mainnet.infura.io",
    };
    let clients = chains.iter().map(|chain| (host(chain), serve_chain(chain)));
    sent.recording(by_host(clients.collect::<Vec<_>>()))
}

fn watcher(chains: &[&SharedChain]) -> (ChainWatcher, Sent) {
    let sent = Sent::default();
    let reader = ChainWatcher::new("key", nodes(chains, &sent)).with_limiter(unlimited());
    (reader, sent)
}

async fn only(reader: &ChainWatcher, alert: PositionAlert) -> Observation {
    let readings = reader.observe(&[alert]).await.unwrap();
    let [reading] = <[_; 1]>::try_from(Vec::from_iter(readings.into_values())).unwrap();
    reading
}

fn lp(reading: Observation) -> LpObservation {
    match reading {
        Observation::Lp(reading) => reading,
        other => panic!("not a position: {other:?}"),
    }
}

fn health(reading: Observation) -> HealthObservation {
    match reading {
        Observation::Health(reading) => reading,
        other => panic!("not an account: {other:?}"),
    }
}

fn is_failure(reading: &Observation) -> bool {
    matches!(reading, Observation::Failure(ReadFailure { .. }))
}

fn between(value: Decimal, low: i64, high: i64) -> bool {
    Decimal::from(low) < value && value < Decimal::from(high)
}

fn number(text: &str) -> Decimal {
    text.parse().unwrap()
}

#[tokio::test]
async fn a_pinned_v3_position_in_range() {
    let (reader, _) = watcher(&[&base_chain()]);

    let reading = lp(only(&reader, v3_alert()).await);

    assert_eq!(reading.state(), AlertState::InRange);
    let ticks = (reading.tick, reading.tick_lower, reading.tick_upper);
    assert_eq!(ticks, (-197_404, -199_560, -195_770));
    assert_eq!(reading.base_symbol, "WETH");
    assert_eq!(reading.quote_symbol, "USDC");
    assert!(between(reading.price, 2674, 2676));
    assert!(between(reading.price_lower, 2156, 2157));
    assert!(between(reading.price_upper, 3149, 3150));
}

#[tokio::test]
async fn out_of_range_when_the_pool_moves() {
    let chain = base_chain();
    lock(&chain).ticks.insert(POOL.into(), -195_000);
    let (reader, _) = watcher(&[&chain]);

    let reading = lp(only(&reader, v3_alert()).await);

    assert_eq!(reading.state(), AlertState::OutOfRange);
}

#[tokio::test]
async fn a_closed_v3_position() {
    type Change = fn(&mut FakeChain);
    let changes: [(&str, Change); 3] = [
        ("burned", |chain| {
            chain.v3.remove(&4_558_452);
        }),
        ("transferred", |chain| {
            chain.v3.get_mut(&4_558_452).unwrap().owner = OTHER;
        }),
        ("withdrawn", |chain| {
            chain.v3.get_mut(&4_558_452).unwrap().liquidity = 0;
        }),
    ];
    for (how, change) in changes {
        let chain = base_chain();
        change(&mut lock(&chain));
        let (reader, _) = watcher(&[&chain]);

        let reading = lp(only(&reader, v3_alert()).await);

        assert_eq!(reading.state(), AlertState::Closed, "{how}");
    }
}

#[tokio::test]
async fn a_pinned_v4_position_reads_the_stored_pool_id() {
    let (reader, sent) = watcher(&[&arbitrum_chain()]);

    let reading = lp(only(&reader, v4_alert()).await);

    assert_eq!(reading.state(), AlertState::InRange);
    assert_eq!(
        (reading.tick_lower, reading.tick_upper),
        (-197_920, -197_070)
    );
    assert!(between(reading.price_lower, 2540, 2541));
    let [request] = <[_; 1]>::try_from(sent.all()).unwrap();
    let call = body(&request);
    let calls = decode_aggregate3_call(call["params"][0]["data"].as_str().unwrap());
    let pool = v4_target().pool_ref;
    let slot0 = format!("{}{}", abi::V4_SLOT0, pool.trim_start_matches("0x"));
    assert_eq!(
        *calls.last().unwrap(),
        (ARBITRUM.v4_state_view.into(), slot0)
    );
}

#[tokio::test]
async fn a_v4_position_with_no_liquidity_is_closed() {
    let chain = arbitrum_chain();
    lock(&chain).v4.get_mut(&210_171).unwrap().liquidity = 0;
    let (reader, _) = watcher(&[&chain]);

    let reading = lp(only(&reader, v4_alert()).await);

    assert_eq!(reading.state(), AlertState::Closed);
}

#[tokio::test]
async fn the_aave_health_factor() {
    let (reader, _) = watcher(&[&base_chain()]);

    let reading = health(only(&reader, health_alert()).await);

    assert_eq!(reading.health_factor, Some(number("1.426788938")));
    assert_eq!(reading.collateral_usd, number("27699.05"));
    assert_eq!(reading.debt_usd, number("15221.12"));
}

#[tokio::test]
async fn no_debt_is_no_health_factor() {
    let chain = base_chain();
    let account = AaveAccount::new("5.21", "0", None);
    lock(&chain).aave.insert(WALLET, account);
    let (reader, _) = watcher(&[&chain]);

    let reading = health(only(&reader, health_alert()).await);

    assert_eq!(reading.health_factor, None);
}

/// The cost the design rests on: a sweep is about one request per chain.
#[tokio::test]
async fn every_alert_on_a_chain_is_one_multicall() {
    let (reader, sent) = watcher(&[&base_chain(), &arbitrum_chain()]);
    let alerts = [v3_alert(), health_alert(), v4_alert()];

    let readings = reader.observe(&alerts).await.unwrap();
    // The Aave pool is resolved once and kept: the second sweep is one call.
    reader.observe(&alerts).await.unwrap();

    assert!(readings.keys().eq(&[1, 2, 3]));
    let requests = sent.all();
    let multicalls = requests
        .iter()
        .filter(|r| body(r)["params"][0]["to"] == MULTICALL3);
    assert_eq!(multicalls.count(), 4, "one per chain per sweep");
    assert_eq!(requests.len(), 5, "plus the Aave pool, once");
}

#[tokio::test]
async fn a_chain_that_fails_is_a_failure_for_each_of_its_alerts_only() {
    let base = base_chain();
    lock(&base).failing = true;
    let (reader, _) = watcher(&[&base, &arbitrum_chain()]);

    let alerts = [v3_alert(), health_alert(), v4_alert()];
    let readings: BTreeMap<_, _> = reader.observe(&alerts).await.unwrap();

    assert!(is_failure(&readings[&1]));
    assert!(is_failure(&readings[&3]));
    assert!(matches!(readings[&2], Observation::Lp(_)));
}

#[tokio::test]
async fn a_pool_that_does_not_answer_is_a_failure_not_a_closed_position() {
    let chain = base_chain();
    lock(&chain).ticks.remove(POOL);
    let (reader, _) = watcher(&[&chain]);

    assert!(is_failure(&only(&reader, v3_alert()).await));
}

#[tokio::test]
async fn alerts_past_the_per_chain_cap_wait_for_the_next_sweep() {
    let (reader, _) = watcher(&[&base_chain()]);
    let reader = reader.with_max_calls(4);

    let alerts = [v3_alert(), health_alert(), alert(4, "base", None)];
    let readings = reader.observe(&alerts).await.unwrap();

    assert!(matches!(readings[&1], Observation::Lp(_)));
    assert!(matches!(readings[&3], Observation::Health(_)));
    assert!(is_failure(&readings[&4]));
}

/// The endpoint URL carries the key, and a connection error quotes the URL.
#[tokio::test]
async fn the_key_never_reaches_a_log_line() {
    capture_logs();
    let reader = ChainWatcher::new("secret-key", client(unreachable)).with_limiter(unlimited());

    let reading = only(&reader, health_alert()).await;

    assert!(is_failure(&reading));
    let logged = logged();
    assert!(logged.contains("alerts.chain_failed"), "{logged}");
    assert!(logged.contains("cannot reach"));
    assert!(!logged.contains("secret-key"));
}
