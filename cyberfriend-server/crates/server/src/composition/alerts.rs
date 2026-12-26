//! Position and price alerts: creating them from a request, and checking them.
//!
//! Both halves exist on the same condition: an alert nothing would check must not be creatable.
use std::sync::Arc;

use cyberfriend_adapters::{
    chain::{alert_targets::ChainTargets, watch::ChainWatcher},
    http::HttpClient,
    market::{
        alert_prices::AlertPrices,
        coingecko::CoinGeckoProvider,
        registration::{build_usd_rates, chainlink_feeds},
    },
};
use cyberfriend_core::app::{
    alert_requests::AlertRequests,
    alerts::{AlertRunner, AlertService},
    clock::Clock,
    currency::PreferredCurrencies,
    schedules::TaskMessenger,
};
use cyberfriend_postgres::{
    alerts_postgres::PostgresAlertStore, facts_postgres::PostgresFactStore,
};
use sqlx::PgPool;

use super::bounds::seconds;
use super::tools::{infura_key, market_tools_config};
use crate::config::Settings;

/// Alerts are on, and there is a chain endpoint for them to read.
pub fn alerts_available(settings: &Settings) -> bool {
    settings.alerts_enabled && infura_key(settings).is_some()
}

/// BTC and ETH for price alerts, from the market tools' own provider, sources and request, so an
/// alert reaches no host that pricing a portfolio does not already reach.
pub fn build_alert_prices(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
    clock: &Clock,
) -> anyhow::Result<AlertPrices> {
    let config = market_tools_config(settings, clock)?;
    let key = config.coingecko_api_key.as_deref().unwrap_or_default();
    let mut provider = CoinGeckoProvider::new(http.clone(), key).with_timeout(config.timeout);
    if let Some(feeds) = chainlink_feeds(&config, http) {
        provider = provider.with_chainlink(feeds);
    }
    Ok(AlertPrices::new(Arc::new(provider)))
}

/// How often alerts are checked. A time that is no length of time would leave them unchecked.
fn sweep_seconds(settings: &Settings) -> anyhow::Result<f64> {
    let sweep = seconds("ALERT_SWEEP_SECONDS", settings.alert_sweep_seconds)?;
    Ok(sweep.as_secs_f64())
}

/// Creating alerts from a request, or `None` when nothing would check them.
pub fn build_alert_requests(
    settings: &Settings,
    pool: &PgPool,
    http: &Arc<dyn HttpClient>,
    clock: &Clock,
) -> anyhow::Result<Option<AlertRequests>> {
    let Some(key) = infura_key(settings).filter(|_| alerts_available(settings)) else {
        return Ok(None);
    };
    let sweep = sweep_seconds(settings)?;
    let store = Arc::new(PostgresAlertStore::new(pool.clone()));
    let targets = Arc::new(ChainTargets::new(&key, http.clone()));
    let prices = Arc::new(build_alert_prices(settings, http, clock)?);
    let requests = AlertRequests::new(AlertService::new(store, sweep), targets, sweep)
        .with_prices(prices)
        .with_clock(clock.clone());
    Ok(Some(requests))
}

/// The alert sweep, or `None` when the feature is off or has no Infura key to read the chain with.
pub fn build_alert_runner(
    settings: &Settings,
    pool: &PgPool,
    messenger: Arc<dyn TaskMessenger>,
    http: &Arc<dyn HttpClient>,
    clock: &Clock,
) -> anyhow::Result<Option<AlertRunner>> {
    if !settings.alerts_enabled {
        return Ok(None);
    }
    let Some(key) = infura_key(settings) else {
        tracing::warn!(
            hint = "ALERTS_ENABLED needs INFURA_KEY",
            "composition.alerts_without_key"
        );
        return Ok(None);
    };
    let store = Arc::new(PostgresAlertStore::new(pool.clone()));
    let watcher = Arc::new(ChainWatcher::new(&key, http.clone()));
    let prices = Arc::new(build_alert_prices(settings, http, clock)?);
    // The owner's preferred currency beside the dollar figures, at the market tools' own rates.
    let rates = Arc::new(build_usd_rates(
        &market_tools_config(settings, clock)?,
        http,
    ));
    let facts = Arc::new(PostgresFactStore::new(pool.clone()));
    let runner = AlertRunner::new(store, watcher, messenger, sweep_seconds(settings)?)
        .with_prices(prices)
        .with_currencies(PreferredCurrencies::new(facts, rates));
    Ok(Some(runner))
}
