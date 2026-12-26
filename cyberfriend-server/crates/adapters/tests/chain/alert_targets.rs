//! Creation's one read: open positions pinned for the sweep, Aave accounts, and failures.
//!
//! Over the same scripted node the watcher's tests use, answering the positions reader's discovery
//! calls too, so what is pinned here is what the sweep will later read.
use std::collections::{BTreeMap, BTreeSet};

use cyberfriend_adapters::{
    chain::{alert_targets::ChainTargets, deployments::DEPLOYMENTS},
    http::Response,
};
use cyberfriend_core::ports::alerts::{
    AlertKind, AlertState, AlertTargets, LpCandidate, LpProtocol, LpTarget,
};
use serde_json::json;

use crate::support::{
    AaveAccount, Client, FakeChain, Sent, SharedChain, V3Position, V4Position, at, by_host, client,
    lock, n, serve_chain, set, unlimited, unreachable,
};

const INFURA_HOSTS: [&str; 3] = [
    "mainnet.infura.io",
    "base-mainnet.infura.io",
    "arbitrum-mainnet.infura.io",
];
const WALLET: &str = "0xdd8a0000000000000000000000000000000063d6";
const OTHER: &str = "0x0000000000000000000000000000000000000bad";
const POOL: &str = "0xd0b53d9277642d899df5c87a3966a349a798f224";

fn v3(owner: &'static str, tick_upper: i32, liquidity: u128) -> V3Position {
    V3Position {
        owner,
        pool: POOL,
        tick_lower: -199_560,
        tick_upper,
        liquidity,
    }
}

/// Ethereum, Base and Arbitrum, in that order.
fn nodes() -> [SharedChain; 3] {
    let chains = DEPLOYMENTS.map(|deployment| FakeChain::new(deployment).shared());
    {
        let mut base = lock(&chains[1]);
        let some = 10_u128.pow(15);
        base.v3.insert(4_558_452, v3(WALLET, -195_770, some));
        base.v3.insert(4_558_505, v3(WALLET, -197_500, some));
        base.v3.insert(9, v3(OTHER, -195_770, some));
        base.v3.insert(10, v3(WALLET, -195_770, 0));
        base.ticks.insert(POOL.into(), -197_404);
        let account = AaveAccount::new("27699.05", "15221.12", Some("1.43"));
        base.aave.insert(WALLET, account);
    }
    chains
}

fn targets(
    chains: &[SharedChain; 3],
    explorer: impl IntoIterator<Item = (&'static str, Client)>,
) -> (ChainTargets, Sent) {
    let sent = Sent::default();
    let served = INFURA_HOSTS.into_iter().zip(chains.iter().map(serve_chain));
    let web = sent.recording(by_host(served.chain(explorer)));
    (
        ChainTargets::new("key", web).with_limiter(unlimited()),
        sent,
    )
}

fn pinned(protocol: LpProtocol, token_id: &str, pool_ref: &str, token0: &str) -> LpTarget {
    LpTarget {
        protocol,
        token_id: token_id.into(),
        pool_ref: pool_ref.into(),
        token0_symbol: token0.into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

#[tokio::test]
async fn open_positions_are_pinned_with_what_the_sweep_needs() {
    let (reader, _) = targets(&nodes(), []);

    let read = reader.read(WALLET, AlertKind::LpRange, None).await.unwrap();

    assert!(read.unreachable.is_empty() && read.health.is_empty());
    let by_id: BTreeMap<&str, &LpCandidate> =
        read.lp.iter().map(|c| (&*c.target.token_id, c)).collect();
    assert!(
        by_id.keys().eq(&["4558452", "4558505"]),
        "someone else's and a withdrawn one are not offered"
    );
    let first = by_id["4558452"];
    assert_eq!(first.chain, "base");
    assert_eq!(
        first.target,
        pinned(LpProtocol::UniswapV3, "4558452", POOL, "WETH")
    );
    assert_eq!((first.state, first.tick), (AlertState::InRange, -197_404));
    assert_eq!(
        (&*first.base_symbol, &*first.quote_symbol),
        ("WETH", "USDC")
    );
    assert!(first.price_lower < first.price && first.price < first.price_upper);
    assert_eq!(by_id["4558505"].state, AlertState::OutOfRange);
}

#[tokio::test]
async fn an_aave_account_is_read_per_chain() {
    let (reader, _) = targets(&nodes(), []);

    let read = reader
        .read(WALLET, AlertKind::AaveHealth, None)
        .await
        .unwrap();

    let by_chain: BTreeMap<&str, Option<String>> = read
        .health
        .iter()
        .map(|c| {
            (
                &*c.chain,
                c.health_factor.map(|h| h.normalize().to_string()),
            )
        })
        .collect();
    let expected = [
        ("ethereum", None),
        ("base", Some("1.43".into())),
        ("arbitrum", None),
    ];
    assert_eq!(by_chain, BTreeMap::from(expected));
}

#[tokio::test]
async fn a_named_chain_is_the_only_one_read() {
    let (reader, sent) = targets(&nodes(), []);

    let read = reader
        .read(WALLET, AlertKind::AaveHealth, Some("base"))
        .await;

    let chains: Vec<_> = read.unwrap().health.into_iter().map(|c| c.chain).collect();
    assert_eq!(chains, ["base"]);
    let hosts = BTreeSet::from_iter(sent.hosts());
    assert_eq!(hosts, set(&["base-mainnet.infura.io".to_owned()]));
}

#[tokio::test]
async fn a_chain_that_fails_is_named_and_the_others_still_read() {
    let chains = nodes();
    lock(&chains[2]).failing = true;
    let (reader, _) = targets(&chains, []);

    let read = reader
        .read(WALLET, AlertKind::AaveHealth, None)
        .await
        .unwrap();

    assert_eq!(read.unreachable, ["arbitrum"]);
    let read: BTreeSet<_> = read.health.iter().map(|c| &*c.chain).collect();
    assert_eq!(read, set(&["ethereum", "base"]));
}

/// "Could not see it" must never read as "has no positions".
#[tokio::test]
async fn chains_that_cannot_be_reached_are_unreachable_not_empty() {
    let web = by_host(INFURA_HOSTS.map(|host| (host, client(unreachable))));
    let reader = ChainTargets::new("sekret", web).with_limiter(unlimited());

    let read = reader.read(WALLET, AlertKind::LpRange, None).await.unwrap();

    assert_eq!(read.unreachable, ["ethereum", "base", "arbitrum"]);
    assert!(read.lp.is_empty());
    let shown = format!("{read:?}");
    assert!(
        !shown.contains("sekret"),
        "the endpoint URL carries the key"
    );
}

/// The v4 manager lists nothing, so the id comes from the explorer and the pool id, what the sweep
/// reads the tick from, from the position's key.
#[tokio::test]
async fn a_v4_position_is_pinned_by_its_pool_id() {
    let usdc = "0xaf88d065e77c8cc2239327c5edb3a432268e5831";
    let chains = nodes();
    let position = V4Position {
        owner: WALLET,
        key: [n(0), at(usdc), n(500), n(10), n(0)],
        tick_lower: -197_920,
        tick_upper: -197_070,
        liquidity: 10_u128.pow(15),
    };
    {
        let mut arbitrum = lock(&chains[2]);
        arbitrum.v4.insert(210_171, position.clone());
        arbitrum.tokens.insert(usdc, ("USDC", 6));
        arbitrum.ticks.insert(position.pool_id(), -197_404);
    }
    let explorer = client(|_| {
        let page = json!({"items": [{"id": "210171"}], "next_page_params": null});
        Ok(Response::json(200, &page))
    });
    let (reader, _) = targets(&chains, [("arbitrum.blockscout.com", explorer)]);

    let read = reader
        .read(WALLET, AlertKind::LpRange, Some("arbitrum"))
        .await;

    let [found] = <[_; 1]>::try_from(read.unwrap().lp).unwrap();
    let expected = pinned(LpProtocol::UniswapV4, "210171", &position.pool_id(), "ETH");
    assert_eq!(found.target, expected);
    assert_eq!(found.state, AlertState::InRange);
}
