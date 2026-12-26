//! Market data tools, assembled as federation configuration.
//!
//! The same shape as `web::registration`, so a price lookup is registered, routed, authorized and
//! audited by the code that governs every other outbound call.
//!
//! The S&P 500 exists only with a SerpApi key: no key, no server, no allowlist entry, nothing to route
//! to. One budget covers all market lookups, because the cap is on egress per question and not on any
//! one vendor's quota.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::app::{
    clock::{Clock, system_clock},
    egress::{MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER, MARKET_INDEX_PROVIDER},
};

use super::{
    coingecko::{self, COINGECKO_ENDPOINT, CoinGeckoProvider},
    frankfurter::{self, FRANKFURTER_ENDPOINT, FrankfurterProvider},
    google_finance::{self, GoogleFinanceProvider, SERPAPI_ENDPOINT},
    provider::{DEFAULT_TIMEOUT, MarketProvider, MarketTool},
    usd_rates::UsdReferenceRates,
};
use crate::{
    chain::chainlink::ChainlinkFeeds,
    http::HttpClient,
    web::{
        limits::{CallBudget, DEFAULT_CALLS_PER_RUN, DEFAULT_MIN_INTERVAL, RateLimiter},
        local::LocalTools,
        provider::identified,
        registration::{configured, local_server},
    },
};

pub const MARKET_SERVERS: [&str; 3] = [
    MARKET_CRYPTO_PROVIDER,
    MARKET_FX_PROVIDER,
    MARKET_INDEX_PROVIDER,
];

/// Everything an operator can set about market data.
#[derive(Clone)]
pub struct MarketToolsConfig {
    pub serpapi_key: Option<String>,
    /// CoinGecko's Demo plan key. Without it CoinGecko is not asked when Chainlink can answer: the
    /// keyless endpoint refuses every caller.
    pub coingecko_api_key: Option<String>,
    /// The Ethereum node the Chainlink price feeds are read through. Without it BTC and ETH come from
    /// CoinGecko alone.
    pub infura_key: Option<String>,
    pub timeout: Duration,
    pub max_calls_per_run: usize,
    pub min_interval: Duration,
    pub crypto_ttl: Duration,
    pub fx_ttl: Duration,
    pub index_ttl: Duration,
    pub coingecko_endpoint: String,
    pub frankfurter_endpoint: String,
    pub serpapi_endpoint: String,
    /// What a Chainlink reading's age is measured against.
    pub clock: Clock,
}

impl Default for MarketToolsConfig {
    fn default() -> Self {
        Self {
            serpapi_key: None,
            coingecko_api_key: None,
            infura_key: None,
            timeout: DEFAULT_TIMEOUT,
            max_calls_per_run: DEFAULT_CALLS_PER_RUN,
            min_interval: DEFAULT_MIN_INTERVAL,
            crypto_ttl: coingecko::DEFAULT_TTL,
            fx_ttl: frankfurter::DEFAULT_TTL,
            index_ttl: google_finance::DEFAULT_TTL,
            coingecko_endpoint: COINGECKO_ENDPOINT.into(),
            frankfurter_endpoint: FRANKFURTER_ENDPOINT.into(),
            serpapi_endpoint: SERPAPI_ENDPOINT.into(),
            clock: system_clock(),
        }
    }
}

/// The market providers, ready to be handed to `connect`.
#[derive(Clone)]
pub struct MarketTools {
    pub tools: LocalTools,
    /// The FX provider's USD rates, for the second figure in a preferred currency; the chain tools
    /// use the same one.
    pub rates: Arc<UsdReferenceRates>,
}

/// Assembles whichever market providers this deployment can run, all sending through `client`.
pub fn build_market_tools(
    config: &MarketToolsConfig,
    client: &Arc<dyn HttpClient>,
) -> anyhow::Result<MarketTools> {
    let budget = Arc::new(CallBudget::new(config.max_calls_per_run)?);
    let mut tools = LocalTools::default();
    let mut add = |provider: Arc<dyn MarketProvider>, target: &str| -> anyhow::Result<()> {
        let server = local_server(provider.server(), target, config.timeout)?;
        let tool = provider.tool().name;
        let session = MarketTool::new(provider, budget.clone())?;
        tools.add(server, [&*tool], Arc::new(session));
        Ok(())
    };

    let fx = Arc::new(frankfurter(config, client));
    let rates = Arc::new(UsdReferenceRates::new(fx.clone()));
    let crypto = crypto(config, client).with_rates(rates.clone());
    let hosts = crypto.hosts();
    add(Arc::new(crypto), &hosts)?;
    add(fx, &config.frankfurter_endpoint)?;
    if let Some(key) = configured(config.serpapi_key.as_deref()) {
        let index = GoogleFinanceProvider::new(client.clone(), key)?
            .with_endpoint(&config.serpapi_endpoint)
            .with_ttl(config.index_ttl)
            .with_limiter(RateLimiter::new(config.min_interval))
            .with_timeout(config.timeout);
        add(Arc::new(index), &config.serpapi_endpoint)?;
    } else {
        let reason = "no SERPAPI_KEY configured";
        tracing::info!(reason, "market.index_absent");
    }
    Ok(MarketTools { tools, rates })
}

fn crypto(config: &MarketToolsConfig, client: &Arc<dyn HttpClient>) -> CoinGeckoProvider {
    let key = config.coingecko_api_key.as_deref().unwrap_or_default();
    let provider = CoinGeckoProvider::new(client.clone(), key)
        .with_endpoint(&config.coingecko_endpoint)
        .with_ttl(config.crypto_ttl)
        .with_limiter(RateLimiter::new(config.min_interval))
        .with_timeout(config.timeout);
    match chainlink_feeds(config, client) {
        Some(feeds) => provider.with_chainlink(feeds),
        None => provider,
    }
}

/// The Chainlink feeds over the configured Infura key, or `None` without one.
pub fn chainlink_feeds(
    config: &MarketToolsConfig,
    client: &Arc<dyn HttpClient>,
) -> Option<ChainlinkFeeds> {
    let key = configured(config.infura_key.as_deref())?;
    let feeds = ChainlinkFeeds::new(key, identified(client.clone()))
        .with_timeout(config.timeout)
        .with_clock(config.clock.clone());
    Some(feeds)
}

/// USD rates for a deployment whose market tools are off.
///
/// The same Frankfurter provider, endpoint and request the conversion tool uses, so the second figure
/// reaches no other host. It is never registered as a tool, so nothing can call it but the rate
/// lookup.
pub fn build_usd_rates(
    config: &MarketToolsConfig,
    client: &Arc<dyn HttpClient>,
) -> UsdReferenceRates {
    UsdReferenceRates::new(Arc::new(frankfurter(config, client)))
}

fn frankfurter(config: &MarketToolsConfig, client: &Arc<dyn HttpClient>) -> FrankfurterProvider {
    FrankfurterProvider::new(client.clone())
        .with_endpoint(&config.frankfurter_endpoint)
        .with_ttl(config.fx_ttl)
        .with_limiter(RateLimiter::new(config.min_interval))
        .with_timeout(config.timeout)
}
