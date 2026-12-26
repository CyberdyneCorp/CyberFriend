//! The tools that run in this process: web, market data and wallets.
use std::sync::Arc;

use cyberfriend_adapters::{
    chain::registration::{ChainToolsConfig, build_chain_tools},
    http::HttpClient,
    market::registration::{MarketToolsConfig, build_market_tools, build_usd_rates},
    mcp_client::{
        config::{ConfigurationError, FederationConfig},
        session::SessionFactory,
    },
    web::{
        local::LocalTools,
        registration::{WebToolsConfig, build_web_tools},
    },
};
use cyberfriend_core::app::{clock::Clock, currency::UsdRates};

use super::bounds::{count, seconds};
use crate::config::{SecretStr, Settings};

/// A key without the space around it, or `None` for one that is unset or blank.
fn key(secret: Option<&SecretStr>) -> Option<String> {
    let key = secret.map(|secret| secret.expose().trim().to_owned());
    key.filter(|key| !key.is_empty())
}

pub(super) fn infura_key(settings: &Settings) -> Option<String> {
    key(settings.infura_key.as_ref())
}

pub fn web_tools_config(settings: &Settings) -> anyhow::Result<WebToolsConfig> {
    Ok(WebToolsConfig {
        serpapi_key: key(settings.serpapi_key.as_ref()),
        max_calls_per_run: count("WEB_MAX_CALLS_PER_RUN", settings.web_max_calls_per_run)?,
        timeout: seconds("WEB_TIMEOUT_SECONDS", settings.web_timeout_seconds)?,
        ..WebToolsConfig::default()
    })
}

/// One Infura key covers every chain: the endpoints differ only in their host.
pub fn chain_tools_config(settings: &Settings, clock: &Clock) -> anyhow::Result<ChainToolsConfig> {
    Ok(ChainToolsConfig {
        infura_key: infura_key(settings),
        max_calls_per_run: count(
            "WALLET_MAX_CALLS_PER_RUN",
            settings.wallet_max_calls_per_run,
        )?,
        timeout: seconds("WALLET_TIMEOUT_SECONDS", settings.wallet_timeout_seconds)?,
        positions_timeout: seconds(
            "POSITIONS_TIMEOUT_SECONDS",
            settings.positions_timeout_seconds,
        )?,
        coingecko_api_key: key(settings.coingecko_api_key.as_ref()),
        clock: clock.clone(),
        ..ChainToolsConfig::default()
    })
}

/// The SerpApi key is the web tools' and the Infura key the wallet tools': a second variable would
/// only be a second place to set the same secret wrong.
pub fn market_tools_config(
    settings: &Settings,
    clock: &Clock,
) -> anyhow::Result<MarketToolsConfig> {
    Ok(MarketToolsConfig {
        serpapi_key: key(settings.serpapi_key.as_ref()),
        coingecko_api_key: key(settings.coingecko_api_key.as_ref()),
        infura_key: infura_key(settings),
        max_calls_per_run: count(
            "MARKET_MAX_CALLS_PER_RUN",
            settings.market_max_calls_per_run,
        )?,
        timeout: seconds("MARKET_TIMEOUT_SECONDS", settings.market_timeout_seconds)?,
        clock: clock.clone(),
        ..MarketToolsConfig::default()
    })
}

/// A federation being assembled: what may be reached, and what opens it.
pub(super) struct Outbound {
    pub config: FederationConfig,
    pub sessions: Arc<dyn SessionFactory>,
}

impl Outbound {
    /// Local tools pass the same allowlist, routing, authorization and audit as a remote server's.
    /// A name that collides with a configured server is an error, never an override.
    fn add(&mut self, tools: &LocalTools) -> Result<(), ConfigurationError> {
        self.config = tools.merge_into(&self.config)?;
        self.sessions = tools.factory(self.sessions.clone());
        Ok(())
    }

    /// Adds the local tools that are switched on. One that is off is never built.
    pub fn add_local_tools(
        &mut self,
        settings: &Settings,
        http: &Arc<dyn HttpClient>,
        clock: &Clock,
    ) -> anyhow::Result<()> {
        if settings.web_tools_enabled {
            self.add_web(settings, http)?;
        }
        let mut rates = None;
        if settings.market_tools_enabled {
            rates = Some(self.add_market(settings, http, clock)?);
        }
        if settings.wallet_tools_enabled {
            self.add_wallets(settings, http, clock, rates)?;
        }
        Ok(())
    }

    fn add_web(&mut self, settings: &Settings, http: &Arc<dyn HttpClient>) -> anyhow::Result<()> {
        let web = build_web_tools(&web_tools_config(settings)?, http)?;
        if web.providers.is_empty() {
            tracing::warn!("composition.web_tools.none_available");
            return Ok(());
        }
        self.add(&web)?;
        let providers: Vec<_> = web.providers.keys().collect();
        tracing::info!(?providers, "composition.web_tools.registered");
        Ok(())
    }

    /// Returns the USD rates behind a second figure in the asker's preferred currency.
    fn add_market(
        &mut self,
        settings: &Settings,
        http: &Arc<dyn HttpClient>,
        clock: &Clock,
    ) -> anyhow::Result<Arc<dyn UsdRates>> {
        let market = build_market_tools(&market_tools_config(settings, clock)?, http)?;
        self.add(&market.tools)?;
        let providers: Vec<_> = market.tools.providers.keys().collect();
        tracing::info!(?providers, "composition.market_tools.registered");
        Ok(market.rates)
    }

    /// `rates` are the market tools' own, or `None` when those are off. Then one of the same class
    /// over the same host is built, registered as no tool.
    fn add_wallets(
        &mut self,
        settings: &Settings,
        http: &Arc<dyn HttpClient>,
        clock: &Clock,
        rates: Option<Arc<dyn UsdRates>>,
    ) -> anyhow::Result<()> {
        let rates = match rates {
            Some(rates) => rates,
            None => Arc::new(build_usd_rates(
                &market_tools_config(settings, clock)?,
                http,
            )),
        };
        let config = chain_tools_config(settings, clock)?;
        let chain = build_chain_tools(&config, http, None, Some(rates))?;
        if chain.servers.is_empty() {
            let reason = "no INFURA_KEY";
            tracing::warn!(reason, "composition.wallet_tools.none_available");
            return Ok(());
        }
        self.add(&chain)?;
        let chains = chain.server_names();
        tracing::info!(?chains, "composition.wallet_tools.registered");
        Ok(())
    }
}
