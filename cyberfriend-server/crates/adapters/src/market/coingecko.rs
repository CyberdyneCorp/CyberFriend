//! Bitcoin and Ether prices: CoinGecko with a key, else Chainlink on-chain.
//!
//! Every price carries a quote timestamp, so the figure is dated by the source itself rather than by
//! when we happened to ask.
//!
//! The order of sources. CoinGecko's keyless price endpoint started refusing every caller, so without
//! `COINGECKO_API_KEY` CoinGecko is not asked at all and the Chainlink feeds answer. With a key (sent
//! as a header and never logged) CoinGecko is asked first, and any failure falls back to Chainlink.
//! Without an Infura key there is no Chainlink, and CoinGecko is asked key or not. When every source
//! fails the answer says so; no figure is ever made up or carried over.
//!
//! `latest` is the one way in that is not a tool call: the price-alert sweep has no asker, so no
//! clearance, and asks for every coin at once. It sends the very request a tool call sends and shares
//! the cache, the rate limit and the client.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        clock::{Clock, system_clock},
        currency::{UsdRates, asker_conversion, rate_note},
        egress::{CRYPTO_ASSETS, MARKET_CRYPTO_PROVIDER},
    },
    pytext,
};
use serde_json::json;

use super::{
    arguments::{ArgumentRefusal, Lookup, single_member},
    cache::{DEFAULT_ENTRIES, FreshCache},
    provider::{
        DEFAULT_TIMEOUT, MarketProvider, Payload, ProviderError, Source, decimal_at, mapping_at,
        read_json,
    },
    quotes::{AsOf, Quote, Timing},
};
use crate::{
    chain::chainlink::{CHAINLINK_LABEL, ChainlinkFeeds, FeedReading},
    http::{HttpClient, Request},
    mcp_client::session::DiscoveredTool,
    web::{
        limits::{Monotonic, RateLimiter},
        local::read_only_tool,
        provider::identified,
    },
};

pub const COINGECKO_ENDPOINT: &str = "https://api.coingecko.com/api/v3/simple/price";
pub const COINGECKO_LABEL: &str = "CoinGecko";
/// How the free Demo plan's key is sent: a header, so it is never in a URL.
pub const COINGECKO_KEY_HEADER: &str = "x-cg-demo-api-key";
pub const DEFAULT_TTL: Duration = Duration::from_secs(60);

pub const CRYPTO_PRICE: &str = "crypto_price";
const ARG_ASSET: &str = "asset";
const DESCRIPTION: &str = "Current price in US dollars of the cryptocurrency Bitcoin (BTC) or Ether \
     (ETH, ethereum), from live crypto market data, with the time of the quote. Use for what BTC or \
     ETH is at now, not for prices someone mentioned in a channel.";

const QUOTE_CURRENCY: &str = "usd";
const QUOTE_UNIT: &str = "USD";

/// A coin this source prices. CoinGecko wants its own id for one ("ethereum").
struct Coin {
    ticker: &'static str,
    id: &'static str,
    name: &'static str,
    page: &'static str,
}

/// In the order of their tickers.
const COINS: [Coin; 2] = [
    Coin {
        ticker: "BTC",
        id: "bitcoin",
        name: "Bitcoin (BTC)",
        page: "https://www.coingecko.com/en/coins/bitcoin",
    },
    Coin {
        ticker: "ETH",
        id: "ethereum",
        name: "Ether (ETH)",
        page: "https://www.coingecko.com/en/coins/ethereum",
    },
];

type Quotes = BTreeMap<&'static str, Quote>;

/// BTC and ETH: CoinGecko, falling back to Chainlink.
pub struct CoinGeckoProvider {
    source: Source,
    api_key: String,
    chainlink: Option<ChainlinkFeeds>,
    /// Where the asker's preferred currency is priced from; `None` adds nothing.
    rates: Option<Arc<dyn UsdRates>>,
}

impl CoinGeckoProvider {
    pub fn new(client: Arc<dyn HttpClient>, api_key: &str) -> Self {
        let api_key = pytext::strip(api_key).to_owned();
        Self {
            source: Source {
                label: COINGECKO_LABEL.into(),
                endpoint: COINGECKO_ENDPOINT.into(),
                client: identified(client),
                timeout: DEFAULT_TIMEOUT,
                limiter: RateLimiter::default(),
                cache: FreshCache::new(DEFAULT_TTL),
                clock: system_clock(),
                secrets: vec![api_key.clone()],
            },
            api_key,
            chainlink: None,
            rates: None,
        }
    }

    pub fn with_rates(self, rates: Arc<dyn UsdRates>) -> Self {
        Self {
            rates: Some(rates),
            ..self
        }
    }

    /// Every host this provider may reach, never with a key in it.
    pub fn hosts(&self) -> String {
        let coingecko = self.asks_coingecko().then(|| self.source.endpoint.clone());
        let chainlink = self.chainlink.as_ref().map(ChainlinkFeeds::host);
        let hosts: Vec<_> = coingecko.into_iter().chain(chainlink).collect();
        hosts.join(",")
    }

    /// The feeds to fall back to.
    pub fn with_chainlink(mut self, feeds: ChainlinkFeeds) -> Self {
        self.source.label = format!("{COINGECKO_LABEL}/{CHAINLINK_LABEL}");
        self.chainlink = Some(feeds);
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.source.endpoint = endpoint.into();
        self
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.source.cache = FreshCache::new(ttl);
        self
    }

    /// [`Self::with_ttl`], aged against `clock`.
    pub fn with_cache_clock(mut self, ttl: Duration, clock: Monotonic) -> Self {
        self.source.cache = FreshCache::with(ttl, DEFAULT_ENTRIES, clock);
        self
    }

    pub fn with_limiter(mut self, limiter: RateLimiter) -> Self {
        self.source.limiter = limiter;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.source.timeout = timeout;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.source.clock = clock;
        self
    }

    /// CoinGecko is asked with a key, or when there is nothing else to ask.
    pub fn asks_coingecko(&self) -> bool {
        !self.api_key.is_empty() || self.chainlink.is_none()
    }

    /// Every supported coin's fresh quote, by ticker, for the alert sweep.
    ///
    /// Not through the egress guard: the request is constant, carries nothing anybody wrote, and
    /// cannot reveal what anybody watches. A fresh cache entry answers without a request; an expired
    /// one is never returned, so this fails rather than hand an alert a stale price. One coin missing
    /// from a response is not every coin missing.
    pub async fn latest(&self) -> Result<Quotes, ProviderError> {
        let missing = COINS.iter().find(|c| self.cached(c).is_none());
        if let Some(coin) = missing {
            // Whatever the response did carry is in the cache either way.
            match self.refresh(coin.ticker).await {
                Ok(()) | Err(ProviderError::Unavailable(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let held = |coin: &Coin| Some((coin.ticker, self.cached(coin)?));
        let quotes: Quotes = COINS.iter().filter_map(held).collect();
        if quotes.is_empty() {
            return Err(no_price());
        }
        Ok(quotes)
    }

    fn cached(&self, coin: &Coin) -> Option<Quote> {
        self.source.cached(&[coin.ticker])
    }

    /// One request, which fills the cache for every coin it carries.
    async fn refresh(&self, asset: &str) -> Result<(), ProviderError> {
        if !self.source.limiter.acquire().await {
            return Err(ProviderError::unavailable("coingecko rate limited"));
        }
        let quote = self.fetch_in_time(&Lookup::new(&[asset])).await?;
        self.source.remember(&[asset], quote);
        Ok(())
    }

    /// Every coin one source priced: CoinGecko if it is asked and has `asset`, otherwise Chainlink.
    async fn quotes(&self, asset: &str) -> Result<Quotes, ProviderError> {
        let Some(feeds) = &self.chainlink else {
            return self.ask_coingecko().await;
        };
        if self.asks_coingecko() {
            match self.ask_coingecko().await {
                Ok(quotes) if quotes.contains_key(asset) => return Ok(quotes),
                Ok(_) => {
                    let fallback = CHAINLINK_LABEL;
                    tracing::warn!(fallback, asset, "market.coingecko_incomplete");
                }
                Err(error) => {
                    let error = self.source.redact(&error.to_string());
                    let fallback = CHAINLINK_LABEL;
                    tracing::warn!(fallback, error, "market.coingecko_failed");
                }
            }
        }
        ask_chainlink(feeds).await
    }

    async fn ask_coingecko(&self) -> Result<Quotes, ProviderError> {
        // Every supported coin, whichever was asked for. The request is then a constant: it does not
        // reveal which asset someone asked about, and one call fills the cache for both.
        let ids = COINS.map(|coin| coin.id).join(",");
        let mut request = Request::get(&self.source.endpoint)?.query([
            ("ids", &*ids),
            ("vs_currencies", QUOTE_CURRENCY),
            ("include_last_updated_at", "true"),
        ]);
        if !self.api_key.is_empty() {
            request = request.header(COINGECKO_KEY_HEADER, &self.api_key)?;
        }
        // Half the budget when Chainlink is behind it, so a CoinGecko that hangs still leaves time
        // for the fallback inside the same bound.
        let share = if self.chainlink.is_none() { 1 } else { 2 };
        let request = request.timeout(self.source.timeout / share);
        let response = self.source.client.send(request).await?;
        let payload = read_json(&response, COINGECKO_LABEL)?;
        let quote = |coin: &Coin| {
            Some((
                coin.ticker,
                self.quote(coin, &mapping_at(&payload, coin.id))?,
            ))
        };
        Ok(COINS.iter().filter_map(quote).collect())
    }

    fn quote(&self, coin: &Coin, entry: &Payload) -> Option<Quote> {
        let value = decimal_at(entry, QUOTE_CURRENCY)?;
        // The quote time when CoinGecko gives one. If a response ever lacks it, the retrieval time
        // is stated as retrieval time, never presented as the quote's own time.
        let quoted_at = entry
            .get("last_updated_at")
            .and_then(|raw| raw.get().parse().ok())
            .filter(|seconds| *seconds > 0)
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0));
        let (timing, as_of) = match quoted_at {
            Some(quoted_at) => (Timing::QuoteTime, quoted_at),
            None => (Timing::RetrievalTime, self.source.retrieved_at()),
        };
        Some(Quote {
            instrument: coin.name.into(),
            value,
            unit: QUOTE_UNIT.into(),
            source: COINGECKO_LABEL,
            url: coin.page.into(),
            timing,
            as_of: AsOf::Moment(as_of),
            stale: false,
        })
    }
}

#[async_trait]
impl MarketProvider for CoinGeckoProvider {
    fn source(&self) -> &Source {
        &self.source
    }

    fn server(&self) -> &'static str {
        MARKET_CRYPTO_PROVIDER
    }

    fn tool(&self) -> DiscoveredTool {
        let asset = json!({
            "type": "string",
            "enum": CRYPTO_ASSETS,
            "description": "The ticker: BTC or ETH. Nothing else is accepted.",
        });
        let schema = json!({
            "type": "object",
            "properties": {ARG_ASSET: asset},
            "required": [ARG_ASSET],
            "additionalProperties": false,
        });
        read_only_tool(CRYPTO_PRICE, DESCRIPTION, &schema)
    }

    fn check_arguments(&self, arguments: &Arguments) -> Result<Lookup, ArgumentRefusal> {
        single_member(arguments, ARG_ASSET, &CRYPTO_ASSETS)
    }

    /// The dollar price, then the same price in the asker's preferred currency, so that the answer,
    /// which is shown verbatim, carries both figures and no model converts anything.
    async fn annotate(&self, line: String, quote: &Quote, question: &str) -> String {
        let Some(conversion) = asker_conversion(self.rates.as_deref(), question, None).await else {
            return line;
        };
        let shown = conversion.shown(&quote.value);
        format!("{line} ({shown})\n{}", rate_note(Some(&conversion)))
    }

    async fn fetch(&self, lookup: &Lookup) -> Result<Quote, ProviderError> {
        let asset = lookup.terms.first().map_or("", |term| term);
        let mut quotes = self.quotes(asset).await?;
        let requested = quotes.remove(asset);
        for (other, quote) in quotes {
            self.source.remember(&[other], quote);
        }
        requested.ok_or_else(no_price)
    }
}

fn no_price() -> ProviderError {
    ProviderError::unavailable("no source returned a usable price")
}

async fn ask_chainlink(feeds: &ChainlinkFeeds) -> Result<Quotes, ProviderError> {
    let readings = feeds.read().await;
    let readings = readings.map_err(|error| ProviderError::unavailable(error.to_string()))?;
    let quote = |reading: &FeedReading| Some((reading.asset, chainlink_quote(reading)?));
    Ok(readings.values().filter_map(quote).collect())
}

/// A feed's reading as a quote, dated by the feed and marked if stale. `None` for a coin this source
/// does not price.
///
/// To the cent: the feeds answer with eight decimals, and "2,718.72214171 USD" is precision nobody
/// asked for.
pub fn chainlink_quote(reading: &FeedReading) -> Option<Quote> {
    let coin = COINS.iter().find(|coin| coin.ticker == reading.asset)?;
    Some(Quote {
        instrument: coin.name.into(),
        value: reading.price.rescale(-2),
        unit: QUOTE_UNIT.into(),
        source: CHAINLINK_LABEL,
        url: reading.url.into(),
        timing: Timing::QuoteTime,
        as_of: AsOf::Moment(reading.updated_at),
        stale: reading.stale,
    })
}
