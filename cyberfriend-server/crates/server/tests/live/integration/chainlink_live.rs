//! The Chainlink feeds, read from the chain through Infura: that the addresses are the right feeds,
//! and that what they say is recent.
use chrono::Utc;
use cyberfriend_adapters::{
    chain::{
        abi,
        chainlink::{ChainlinkFeeds, FEEDS, HEARTBEAT, STALE_MARGIN},
        node::Node,
    },
    http::HttpError,
    market::registration::MarketToolsConfig,
};
use serde_json::json;

use super::market_live::{CRYPTO, governed};
use crate::support::{TIMEOUT, assert_matches, http, key, text_of};

/// `description()` and `decimals()` of every feed, unless the network is not there.
async fn described(key: &str) -> anyhow::Result<Vec<(String, u64)>> {
    let node = Node::new(format!("https://mainnet.infura.io/v3/{key}"), http(), key);
    let mut found = Vec::new();
    for feed in FEEDS {
        let description = node.eth_call(feed.address, abi::FEED_DESCRIPTION).await?;
        let decimals = node.eth_call(feed.address, abi::DECIMALS).await?;
        let decimals = abi::words(&decimals)[0].to::<u64>();
        found.push((abi::decode_string(&description), decimals));
    }
    Ok(found)
}

#[tokio::test]
async fn live_feed_addresses_are_the_btc_and_eth_usd_feeds() {
    let Some(key) = key("INFURA_KEY") else { return };
    let found = match described(&key).await {
        Ok(found) => found,
        Err(error) if error.downcast_ref::<HttpError>().is_some() => {
            println!("skipped: no network access");
            return;
        }
        Err(error) => panic!("{error:#}"),
    };
    let expected = FEEDS.map(|feed| (feed.description.to_owned(), 8));
    assert_eq!(found, expected);
}

#[tokio::test]
async fn live_feeds_read_a_fresh_positive_price_for_btc_and_eth() {
    let Some(key) = key("INFURA_KEY") else { return };
    let feeds = ChainlinkFeeds::new(&key, http()).with_timeout(TIMEOUT);
    let readings = feeds.read().await.unwrap();
    assert!(readings.keys().eq(["BTC", "ETH"]));
    for reading in readings.values() {
        assert!(reading.price > 0.into(), "{reading:?}");
        assert!(
            Utc::now() - reading.updated_at <= HEARTBEAT + STALE_MARGIN,
            "{reading:?}"
        );
        assert!(!reading.stale);
    }
    assert!(readings["BTC"].price > readings["ETH"].price);
}

#[tokio::test]
async fn live_price_tool_answers_from_chainlink_without_a_coingecko_key() {
    let Some(key) = key("INFURA_KEY") else { return };
    let config = MarketToolsConfig {
        infura_key: Some(key.clone()),
        ..MarketToolsConfig::default()
    };
    let tools = governed(config).await;
    let btc = tools
        .ask("where is bitcoin trading?", CRYPTO, json!({"asset": "BTC"}))
        .await;
    let eth = tools
        .ask("what's ether at right now", CRYPTO, json!({"asset": "ETH"}))
        .await;
    for (outcome, name) in [(btc, r"Bitcoin \(BTC\)"), (eth, r"Ether \(ETH\)")] {
        let text = text_of(&outcome);
        assert!(!text.contains(&key));
        assert_matches(text, &format!(r"{name}: [\d,]+\.\d\d USD"));
        let time = r"time: \d{4}-\d\d-\d\d \d\d:\d\d UTC -- quote time reported by Chainlink\n";
        assert_matches(text, time);
    }
}
