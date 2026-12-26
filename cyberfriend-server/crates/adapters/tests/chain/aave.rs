//! What a portfolio and an activity answer read from Aave.
//!
//! No Python file of its own: there these reads are only tested through the positions tool.
use std::sync::Arc;

use cyberfriend_adapters::{
    chain::{
        aave::{AaveReader, Wrapping},
        abi,
        deployments::DEPLOYMENTS,
        node::Node,
        positions::TokenDirectory,
    },
    http::Response,
};
use cyberfriend_core::pydecimal::dec;

use crate::support::{
    AAVE_POOL, Returned, Sent, USDC, WETH, at, body, client, encode, eth_call, hexed, n, reply,
};

const OWNER: &str = "0xdd8ac30cb0a219af4963eab5e30ed065b5e63d68";
const DATA: &str = "0x0f43731eb8d45a581f4a36dd74f5f358bc90c73a";
const ORACLE: &str = "0x2cc0fc26ed4563a5ce5e8bdcfe1a2878676ae156";
/// A reserve the owner has nothing in and the oracle does not price.
const EMPTY: &str = "0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf";
const ATOKEN: &str = "0xd4a0e0b9149bcee3c920d2e00b5de09138fd8bb7";
const DEBT_TOKEN: &str = "0x24e6e0795b3c7c71d965fcc4f371803d1c1dca1e";

/// 1 WETH supplied as collateral, 500 USDC borrowed: half at a stable rate.
fn market(target: &str, data: &str) -> Returned {
    let about = |asset: &str| data.len() >= 74 && at(&data[10..74]) == at(asset);
    let words = match (target, &data[..10]) {
        (_, abi::AAVE_GET_POOL) => vec![at(AAVE_POOL)],
        (_, abi::AAVE_GET_DATA_PROVIDER) => vec![at(DATA)],
        (_, abi::AAVE_GET_ORACLE) => vec![at(ORACLE)],
        (AAVE_POOL, abi::AAVE_ACCOUNT_DATA) => {
            let dollars = |amount: u128| n(amount * 100_000_000);
            let health = n(32 * 10_u128.pow(17));
            vec![
                dollars(2000),
                dollars(500),
                dollars(1100),
                n(8250),
                n(8000),
                health,
            ]
        }
        (AAVE_POOL, abi::AAVE_RESERVES_LIST) => vec![n(32), n(3), at(WETH), at(USDC), at(EMPTY)],
        (AAVE_POOL, abi::AAVE_RESERVE_DATA) if about(WETH) => {
            let mut words = vec![n(0); 15];
            (words[8], words[10]) = (at(ATOKEN), at(DEBT_TOKEN));
            words
        }
        (DATA, abi::AAVE_USER_RESERVE) => {
            let mut words = vec![n(0); 9];
            if about(WETH) {
                (words[0], words[8]) = (n(10_u128.pow(18)), n(1));
            } else if about(USDC) {
                (words[1], words[2]) = (n(250_000_000), n(250_000_000));
            }
            words
        }
        (DATA, abi::AAVE_RESERVE_DATA) if about(WETH) => {
            let mut words = vec![n(0); 12];
            words[5] = n(5 * 10_u128.pow(25));
            words
        }
        (ORACLE, abi::AAVE_ASSET_PRICE) if about(WETH) => vec![n(2000 * 100_000_000)],
        (ORACLE, abi::AAVE_ASSET_PRICE) => vec![n(0)],
        (_, abi::DECIMALS) => vec![n(if target == WETH { 18 } else { 6 })],
        _ => return None,
    };
    Some(encode(&words))
}

fn reader(sent: &Sent) -> AaveReader {
    let node = sent.recording(client(|request| {
        let call = body(request);
        let returned = eth_call(&call, market).map(|data| hexed(&data).into());
        Ok(Response::json(200, &reply(&call, returned)))
    }));
    let node = Arc::new(Node::new("https://x", node, ""));
    let tokens = Arc::new(TokenDirectory::new(node.clone()));
    AaveReader::new(node, DEPLOYMENTS[1], tokens)
}

#[tokio::test]
async fn an_account_is_read_with_its_assets_rates_and_prices() {
    let lending = reader(&Sent::default()).lending(OWNER).await.unwrap();

    assert_eq!(lending.collateral_usd, dec("2000"));
    assert_eq!(lending.debt_usd, dec("500"));
    assert_eq!(lending.available_usd, dec("1100"));
    assert_eq!(lending.health_factor, Some(dec("3.2")));
    let [weth, usdc] = <[_; 2]>::try_from(lending.assets).unwrap();
    assert_eq!((weth.supplied, weth.borrowed), (dec("1"), dec("0")));
    assert!(weth.collateral);
    assert_eq!(weth.usd_price, Some(dec("2000")));
    // 5% a year, compounded every second.
    assert_eq!(weth.supply_apy.fixed(5), "0.05127");
    assert!(weth.borrow_apy.is_zero());
    // Stable and variable debt together; no rates and no price is not a failed read.
    assert_eq!((usdc.supplied, usdc.borrowed), (dec("0"), dec("500")));
    assert!(!usdc.collateral && usdc.supply_apy.is_zero());
    assert_eq!(usdc.usd_price, None, "never zero");
}

#[tokio::test]
async fn reserves_and_their_wrappers_are_read_once() {
    let sent = Sent::default();
    let reader = reader(&sent);

    let wrappers = reader.wrappers().await.unwrap();
    let reserves = reader.reserve_tokens().await.unwrap();
    let asked = sent.len();
    assert_eq!(reader.wrappers().await.unwrap(), wrappers);
    assert_eq!(sent.len(), asked, "the second read is from the cache");

    let addresses: Vec<_> = reserves.iter().map(|token| &*token.address).collect();
    assert_eq!(addresses, [WETH, USDC, EMPTY], "underlyings only");
    // The reserves whose data did not answer have no wrappers.
    assert_eq!(wrappers.len(), 2);
    assert_eq!(wrappers[ATOKEN].kind, Wrapping::Supply);
    assert_eq!(wrappers[DEBT_TOKEN].kind, Wrapping::Debt);
    assert_eq!(wrappers[DEBT_TOKEN].underlying, reserves[0]);
}
