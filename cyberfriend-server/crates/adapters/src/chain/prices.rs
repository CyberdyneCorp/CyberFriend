//! The dollar value of a balance, from the same sources as the price tool and in the same order; see
//! `market::coingecko`.
//!
//! Why this does not go through the egress guard, stated plainly because it is the kind of exception
//! that becomes a hole if it is left implicit. The guard exists to stop *content* leaving in an
//! outbound query, and this request carries none: it asks for every asset this deployment knows about,
//! always, in a URL with no variable part, so it cannot reveal which asset anybody asked about. The
//! wallet lookup itself is guarded, and has already happened by the time a figure is priced.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::Context as _;
use async_trait::async_trait;
use chrono::DateTime;
use cyberfriend_core::pytext;
use serde_json::{Map, Value};

use super::{
    chainlink::{CHAINLINK_LABEL, ChainlinkFeeds},
    provider::{PriceLookup, PricedAsset},
};
use crate::{
    http::{self, HttpClient, Request},
    market::{
        arguments::decimal,
        coingecko::{COINGECKO_ENDPOINT, COINGECKO_KEY_HEADER, COINGECKO_LABEL},
    },
    web::limits::{Monotonic, monotonic},
};

pub const DEFAULT_TTL: Duration = Duration::from_secs(60);
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

/// What is priced, by ticker, with CoinGecko's id for it.
const COIN_IDS: [(&str, &str); 2] = [("BTC", "bitcoin"), ("ETH", "ethereum")];
/// `COIN_IDS`' ids, joined: the same request whichever asset is being priced.
const ALL_IDS: &str = "bitcoin,ethereum";

const MINUTE: &str = "%Y-%m-%d %H:%MZ";

type Priced = BTreeMap<&'static str, PricedAsset>;

/// USD prices for the native assets, cached so a burst costs one call.
pub struct CoinGeckoPrices {
    client: Arc<dyn HttpClient>,
    api_key: String,
    chainlink: Option<ChainlinkFeeds>,
    endpoint: String,
    ttl: Duration,
    timeout: Duration,
    clock: Monotonic,
    /// The last prices, and when they were read.
    held: Mutex<(Priced, Duration)>,
}

impl CoinGeckoPrices {
    pub fn new(client: Arc<dyn HttpClient>, api_key: &str) -> Self {
        Self {
            client,
            api_key: pytext::strip(api_key).into(),
            chainlink: None,
            endpoint: COINGECKO_ENDPOINT.into(),
            ttl: DEFAULT_TTL,
            timeout: DEFAULT_TIMEOUT,
            clock: monotonic(),
            held: Mutex::default(),
        }
    }

    pub fn with_chainlink(self, feeds: ChainlinkFeeds) -> Self {
        Self {
            chainlink: Some(feeds),
            ..self
        }
    }

    pub fn with_ttl(self, ttl: Duration, clock: Monotonic) -> Self {
        Self { ttl, clock, ..self }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    fn held(&self) -> MutexGuard<'_, (Priced, Duration)> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn redact(&self, text: &str) -> String {
        let text = http::redact(text, &self.api_key);
        let feeds = self.chainlink.as_ref();
        feeds.map_or_else(|| text.clone(), |feeds| feeds.redact(&text))
    }

    /// CoinGecko when it is asked and answers, otherwise the Chainlink feeds.
    async fn fresh(&self) -> anyhow::Result<Priced> {
        let Some(feeds) = &self.chainlink else {
            return self.ask_coingecko().await;
        };
        if !self.api_key.is_empty() {
            match self.ask_coingecko().await {
                Ok(fresh) if !fresh.is_empty() => return Ok(fresh),
                Ok(_) => {}
                Err(error) => {
                    let error = self.redact(&format!("{error:#}"));
                    let error = pytext::head(&error, 200);
                    let fallback = CHAINLINK_LABEL;
                    tracing::warn!(fallback, error, "chain.coingecko_failed");
                }
            }
        }
        ask_chainlink(feeds).await
    }

    async fn ask_coingecko(&self) -> anyhow::Result<Priced> {
        let mut request = Request::get(&self.endpoint)?
            .query([
                ("ids", ALL_IDS),
                ("vs_currencies", "usd"),
                ("include_last_updated_at", "true"),
            ])
            .timeout(self.timeout);
        if !self.api_key.is_empty() {
            request = request.header(COINGECKO_KEY_HEADER, &self.api_key)?;
        }
        let response = self.client.send(request).await?.successful()?;
        let payload: Map<String, Value> = response
            .parse()
            .context("coingecko answered something other than an object")?;
        let mut fresh = Priced::new();
        for (symbol, coin) in COIN_IDS {
            let entry = payload.get(coin).unwrap_or(&Value::Null);
            let Some(usd) = entry["usd"].as_number().and_then(decimal) else {
                continue;
            };
            let priced = PricedAsset {
                symbol: symbol.into(),
                usd,
                as_of: quoted_at(&entry["last_updated_at"])?,
                source: COINGECKO_LABEL,
            };
            fresh.insert(symbol, priced);
        }
        Ok(fresh)
    }
}

#[expect(clippy::cast_possible_truncation, reason = "a time to the second")]
fn quoted_at(updated: &Value) -> anyhow::Result<String> {
    let Some(seconds) = updated.as_f64() else {
        return Ok("just now".into());
    };
    let at = DateTime::from_timestamp(seconds as i64, 0).context("an impossible quote time")?;
    Ok(at.format(MINUTE).to_string())
}

async fn ask_chainlink(feeds: &ChainlinkFeeds) -> anyhow::Result<Priced> {
    let readings = feeds.read().await?;
    let priced = COIN_IDS.into_iter().filter_map(|(symbol, _)| {
        let reading = readings.get(symbol)?;
        let stale = if reading.stale { " (stale)" } else { "" };
        let priced = PricedAsset {
            symbol: symbol.into(),
            usd: reading.price.clone(),
            as_of: format!("{}{stale}", reading.updated_at.format(MINUTE)),
            source: CHAINLINK_LABEL,
        };
        Some((symbol, priced))
    });
    Ok(priced.collect())
}

#[async_trait]
impl PriceLookup for CoinGeckoPrices {
    async fn usd_price(&self, symbol: &str) -> Option<PricedAsset> {
        let symbol = symbol.to_uppercase();
        // Wrapped ether is ether. Its balance is invisible to `eth_getBalance`, so leaving it unpriced
        // would show the holding people most expect a figure for as a bare number.
        let key = if symbol == "WETH" { "ETH" } else { &symbol };
        if !COIN_IDS.iter().any(|(known, _)| *known == key) {
            return None;
        }
        {
            let held = self.held();
            let age = (self.clock)().saturating_sub(held.1);
            if !held.0.is_empty() && age < self.ttl {
                return held.0.get(key).cloned();
            }
        }
        match self.fresh().await {
            Ok(fresh) if fresh.is_empty() => {}
            Ok(fresh) => *self.held() = (fresh, (self.clock)()),
            Err(error) => {
                let error = self.redact(&format!("{error:#}"));
                tracing::warn!(error, "chain.price_unavailable");
            }
        }
        // A stale figure beats no figure, and it still states its own age.
        self.held().0.get(key).cloned()
    }
}
