//! Wallet balances and positions, assembled as federation configuration.
//!
//! The same shape as `web::registration`. Read-only is our declaration, and there is no signer in this
//! package, so the declaration and the capability agree. No key, no server: the model is never offered
//! a tool it cannot use. The budget is on lookups per question rather than per chain.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::app::{
    clock::{Clock, system_clock},
    currency::UsdRates,
    egress::{CHAIN_BALANCES_PROVIDER, DEFI_POSITIONS_PROVIDER},
};

use super::{
    chainlink::ChainlinkFeeds,
    deployments::DEPLOYMENTS,
    positions_provider::{self, PositionsProvider, portfolio_budget},
    prices::CoinGeckoPrices,
    provider::{PriceLookup, WALLET_TOOL, WalletProvider},
    rpc::{self, ChainReader},
    tokens::{CHAINS, Chain},
};
use crate::{
    http::HttpClient,
    web::{
        limits::{CallBudget, DEFAULT_MIN_INTERVAL, RateLimiter},
        local::LocalTools,
        registration::{configured, local_server},
    },
};

/// A wallet lookup reads every chain at once, so one question rarely needs more than one; two leaves
/// room for a follow-up about a second address.
pub const DEFAULT_CALLS_PER_RUN: usize = 2;

/// Everything an operator can set about wallet tools.
#[derive(Clone)]
pub struct ChainToolsConfig {
    pub infura_key: Option<String>,
    pub timeout: Duration,
    pub max_calls_per_run: usize,
    pub min_interval: Duration,
    pub positions_timeout: Duration,
    /// Ether's dollar price asks CoinGecko first only with this key; without it, and whenever
    /// CoinGecko fails, the Chainlink feed answers.
    pub coingecko_api_key: Option<String>,
    /// What a Chainlink reading's age is measured against.
    pub clock: Clock,
}

impl Default for ChainToolsConfig {
    fn default() -> Self {
        Self {
            infura_key: None,
            timeout: rpc::DEFAULT_TIMEOUT,
            max_calls_per_run: DEFAULT_CALLS_PER_RUN,
            min_interval: DEFAULT_MIN_INTERVAL,
            positions_timeout: positions_provider::DEFAULT_TIMEOUT,
            coingecko_api_key: None,
            clock: system_clock(),
        }
    }
}

/// Assembles the wallet providers, or nothing when no endpoint is configured.
///
/// `prices` replaces the default price source; `rates` prices the asker's preferred currency, if they
/// have one.
pub fn build_chain_tools(
    config: &ChainToolsConfig,
    client: &Arc<dyn HttpClient>,
    prices: Option<Arc<dyn PriceLookup>>,
    rates: Option<Arc<dyn UsdRates>>,
) -> anyhow::Result<LocalTools> {
    let mut tools = LocalTools::default();
    let Some(key) = configured(config.infura_key.as_deref()) else {
        let reason = "no INFURA_KEY configured";
        tracing::info!(reason, "chain.absent");
        return Ok(tools);
    };
    let prices = prices.unwrap_or_else(|| Arc::new(default_prices(config, key, client)));
    let limiter = || RateLimiter::new(config.min_interval);
    let budget = || CallBudget::new(config.max_calls_per_run);

    let reader = |chain| ChainReader::new(chain, key, client.clone()).with_timeout(config.timeout);
    let balances = WalletProvider::new(CHAINS.map(reader).into(), budget()?)?
        .with_limiter(limiter())
        .with_prices(Some(prices.clone()))
        .with_rates(rates.clone());
    // The hosts actually reached, so the egress surface is readable from configuration.
    let target = CHAINS.map(|chain| host(&chain)).join(",");
    let server = local_server(CHAIN_BALANCES_PROVIDER, &target, config.timeout)?;
    tools.add(server, [WALLET_TOOL], Arc::new(balances));

    let positions = PositionsProvider::new(&DEPLOYMENTS, key, client.clone(), budget()?)?
        .with_limiter(limiter())
        .with_timeout(config.positions_timeout)
        .with_prices(Some(prices))
        .with_rates(rates);
    // Blockscout is reached to find v4 position IDs and to read a wallet's recent activity; every
    // balance and position figure is read from the chain.
    let nodes = DEPLOYMENTS.map(|d| host(&d.chain));
    let explorers = DEPLOYMENTS.map(|d| d.blockscout.to_owned());
    let target = [nodes, explorers].concat().join(",");
    // The server waits for the portfolio's whole deadline rather than cutting a slow chain short,
    // which would lose the "at least" answer with it.
    let longest = portfolio_budget(DEPLOYMENTS.len(), config.positions_timeout);
    let server = local_server(DEFI_POSITIONS_PROVIDER, &target, longest)?;
    tools.add(server, positions_provider::TOOLS, Arc::new(positions));
    Ok(tools)
}

fn host(chain: &Chain) -> String {
    format!("https://{}.infura.io", chain.infura_host)
}

fn default_prices(
    config: &ChainToolsConfig,
    key: &str,
    client: &Arc<dyn HttpClient>,
) -> CoinGeckoPrices {
    let coingecko = config.coingecko_api_key.as_deref().unwrap_or_default();
    // The same node the balances are read from.
    let feeds = ChainlinkFeeds::new(key, client.clone())
        .with_timeout(config.timeout)
        .with_clock(config.clock.clone());
    CoinGeckoPrices::new(client.clone(), coingecko)
        .with_timeout(config.timeout)
        .with_chainlink(feeds)
}
