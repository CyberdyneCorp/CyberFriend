//! BTC and ETH in US dollars from Chainlink's price feeds on Ethereum mainnet.
//!
//! The fallback for when CoinGecko will not answer, and the source when no CoinGecko key is
//! configured. Read through the same Infura node the wallet tools use, so it reaches no host this
//! deployment does not already reach.
//!
//! What leaves is constant: one `eth_call` folding `decimals()` and `latestRoundData()` for both
//! feeds, whichever asset was asked about. It cannot reveal which asset, level or person is being
//! watched.
//!
//! A feed is only updated on a deviation or its heartbeat (one hour for both), so `updatedAt` is the
//! quote time, and a reading older than the heartbeat plus a small margin is marked stale rather
//! than presented as current.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::clock::{Clock, system_clock},
    pydecimal::PyDecimal,
    pytext,
};

use super::{
    abi,
    liquidity_math::integer,
    node::{Call, Node},
    tokens::ETHEREUM,
};
use crate::http::{self, HttpClient, HttpError, Url};

pub const CHAINLINK_LABEL: &str = "Chainlink";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

/// How often the BTC/USD and ETH/USD mainnet feeds update with no deviation.
pub const HEARTBEAT: TimeDelta = TimeDelta::hours(1);

/// Slack past the heartbeat before a reading is called stale: an update lands a block or two after
/// the hour, and that is not a feed that stopped.
pub const STALE_MARGIN: TimeDelta = TimeDelta::minutes(5);

/// Any more and `decimals()` is not a price feed's answer.
pub const MAX_DECIMALS: u8 = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feed {
    pub asset: &'static str,
    pub address: &'static str,
    pub description: &'static str,
    pub page: &'static str,
}

/// The feed proxies, checked against the chain when they were added.
pub const FEEDS: [Feed; 2] = [
    Feed {
        asset: "BTC",
        address: "0xf4030086522a5beea4988f8ca5b36dbc97bee88c",
        description: "BTC / USD",
        page: "https://data.chain.link/feeds/ethereum/mainnet/btc-usd",
    },
    Feed {
        asset: "ETH",
        address: "0x5f4ec3df9cbd43714fe2740f5e3616155c5b8419",
        description: "ETH / USD",
        page: "https://data.chain.link/feeds/ethereum/mainnet/eth-usd",
    },
];

/// One feed's latest answer, dated by the feed itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedReading {
    pub asset: &'static str,
    pub price: PyDecimal,
    pub updated_at: DateTime<Utc>,
    pub stale: bool,
    pub url: &'static str,
}

/// No feed produced a usable price. The message is safe to log.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ChainlinkUnavailable(pub String);

/// Reads every feed in [`FEEDS`] in one request. Read-only, like `Node`.
pub struct ChainlinkFeeds {
    key: String,
    endpoint: String,
    client: Arc<dyn HttpClient>,
    timeout: Duration,
    clock: Clock,
}

impl ChainlinkFeeds {
    pub fn new(infura_key: &str, client: Arc<dyn HttpClient>) -> Self {
        Self {
            key: infura_key.into(),
            endpoint: ETHEREUM.endpoint(infura_key),
            client,
            timeout: DEFAULT_TIMEOUT,
            clock: system_clock(),
        }
    }

    pub fn with_endpoint(self, endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..self
        }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    pub fn with_clock(self, clock: Clock) -> Self {
        Self { clock, ..self }
    }

    /// Where the feeds are read, without the key: for egress declarations.
    pub fn host(&self) -> String {
        let url = Url::parse(&self.endpoint).ok();
        let host = url.as_ref().and_then(Url::host_str).unwrap_or_default();
        format!("https://{host}")
    }

    pub fn redact(&self, text: &str) -> String {
        http::redact(text, &self.key)
    }

    /// Every feed that answered with a positive price, by ticker. Never a reading it could not date.
    pub async fn read(&self) -> Result<BTreeMap<String, FeedReading>, ChainlinkUnavailable> {
        let answer = tokio::time::timeout(self.timeout, self.readings()).await;
        let answer = answer.unwrap_or_else(|_| Err(HttpError::Timeout.into()));
        let readings = answer.map_err(|error| {
            let message = self.redact(&format!("chainlink read failed: {error}"));
            ChainlinkUnavailable(pytext::head(&message, 300).into())
        })?;
        if readings.is_empty() {
            let message = "chainlink returned no usable price";
            return Err(ChainlinkUnavailable(message.into()));
        }
        Ok(readings)
    }

    async fn readings(&self) -> anyhow::Result<BTreeMap<String, FeedReading>> {
        let node = Node::new(&self.endpoint, self.client.clone(), &self.key);
        let selectors = [abi::DECIMALS, abi::FEED_LATEST_ROUND];
        let asked = |feed: &Feed| selectors.map(|selector| Call::new(feed.address, selector));
        let calls: Vec<Call> = FEEDS.iter().flat_map(asked).collect();
        let results = node.multicall(&calls).await?;
        let now = (self.clock)();
        let mut readings = BTreeMap::new();
        for (feed, answers) in FEEDS.iter().zip(results.chunks(2)) {
            let answer = |index: usize| answers.get(index).and_then(|a| a.as_deref());
            let Some((price, updated_at)) = parse_round(answer(0), answer(1)) else {
                tracing::warn!(feed = feed.description, "chainlink.unusable_answer");
                continue;
            };
            let reading = FeedReading {
                asset: feed.asset,
                price,
                updated_at,
                stale: is_stale(updated_at, now),
                url: feed.page,
            };
            readings.insert(feed.asset.to_owned(), reading);
        }
        Ok(readings)
    }
}

/// The price and when it was updated, from `decimals()` and `latestRoundData()`.
///
/// `latestRoundData` is (roundId, answer int256, startedAt, updatedAt, answeredInRound). A
/// non-positive answer or a zero `updatedAt` is a round that never completed, not a price.
pub fn parse_round(
    decimals: Option<&[u8]>,
    round_data: Option<&[u8]>,
) -> Option<(PyDecimal, DateTime<Utc>)> {
    let scale = u8::try_from(abi::first_word(decimals?).ok()?).ok()?;
    let [_, answer, _, updated, _] = abi::first_words(round_data?).ok()?;
    let negative = answer.bit(255);
    if scale > MAX_DECIMALS || answer.is_zero() || negative || updated.is_zero() {
        return None;
    }
    let updated_at = DateTime::from_timestamp(i64::try_from(updated).ok()?, 0)?;
    Some((integer(answer).scaleb(-i64::from(scale)), updated_at))
}

/// Older than the feed's heartbeat plus the margin.
pub fn is_stale(updated_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now - updated_at > HEARTBEAT + STALE_MARGIN
}
