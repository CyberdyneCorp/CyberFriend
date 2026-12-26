//! Web tools, assembled as federation configuration.
//!
//! SerpApi exists only if its key does. No key, no server, no allowlist entry, nothing in the
//! registry: registering it and failing every call would teach the reasoning loop to plan around a
//! capability the deployment does not have.
use std::{sync::Arc, time::Duration};

use cyberfriend_core::pytext;

use super::{
    limits::{CallBudget, DEFAULT_CALLS_PER_RUN, DEFAULT_MIN_INTERVAL, RateLimiter},
    local::LocalTools,
    provider::{
        DEFAULT_MAX_RESULT_CHARS, DEFAULT_MAX_RESULTS, DEFAULT_TIMEOUT, WebProvider, WebSource,
    },
    results::{SERPAPI_SERVER, WIKIPEDIA_SERVER},
    serpapi::{self, SERPAPI_ENDPOINT, SerpApi},
    wikipedia::{self, WIKIPEDIA_ENDPOINT, Wikipedia},
};
use crate::{http::HttpClient, mcp_client::config::ServerConfig};

/// How much longer the federation client waits than the provider does, so that a slow answer comes
/// back as the provider's own degradation, with the connection intact, rather than being cut off.
pub const TIMEOUT_HEADROOM: Duration = Duration::from_secs(2);

/// Everything an operator can set about the egress boundary.
#[derive(Clone)]
pub struct WebToolsConfig {
    pub serpapi_key: Option<String>,
    pub timeout: Duration,
    pub max_results: usize,
    pub max_result_chars: usize,
    pub max_calls_per_run: usize,
    pub min_interval: Duration,
    pub wikipedia_endpoint: String,
    pub serpapi_endpoint: String,
}

impl Default for WebToolsConfig {
    fn default() -> Self {
        Self {
            serpapi_key: None,
            timeout: DEFAULT_TIMEOUT,
            max_results: DEFAULT_MAX_RESULTS,
            max_result_chars: DEFAULT_MAX_RESULT_CHARS,
            max_calls_per_run: DEFAULT_CALLS_PER_RUN,
            min_interval: DEFAULT_MIN_INTERVAL,
            wikipedia_endpoint: WIKIPEDIA_ENDPOINT.into(),
            serpapi_endpoint: SERPAPI_ENDPOINT.into(),
        }
    }
}

/// A configured key without the space around it, or `None` for one that is blank.
pub fn configured(key: Option<&str>) -> Option<&str> {
    key.map(pytext::strip).filter(|key| !key.is_empty())
}

/// Assembles whichever web providers this deployment can run, all sending through `client`.
pub fn build_web_tools(
    config: &WebToolsConfig,
    client: &Arc<dyn HttpClient>,
) -> anyhow::Result<LocalTools> {
    // One budget across providers: what is capped is egress per question, not a vendor's quota.
    let budget = Arc::new(CallBudget::new(config.max_calls_per_run)?);
    let mut tools = LocalTools::default();

    let wikipedia = Wikipedia::new(client.clone()).with_endpoint(&config.wikipedia_endpoint);
    let server = local_server(WIKIPEDIA_SERVER, &config.wikipedia_endpoint, config.timeout)?;
    tools.add(
        server,
        wikipedia::TOOLS,
        Arc::new(provider(wikipedia, config, &budget)),
    );

    let Some(key) = configured(config.serpapi_key.as_deref()) else {
        let reason = "no SERPAPI_KEY configured";
        tracing::info!(reason, "web.serpapi_absent");
        return Ok(tools);
    };
    let serpapi = SerpApi::new(client.clone(), key)?.with_endpoint(&config.serpapi_endpoint);
    let server = local_server(SERPAPI_SERVER, &config.serpapi_endpoint, config.timeout)?;
    tools.add(
        server,
        serpapi::TOOLS,
        Arc::new(provider(serpapi, config, &budget)),
    );
    Ok(tools)
}

fn provider(
    source: impl WebSource + 'static,
    config: &WebToolsConfig,
    budget: &Arc<CallBudget>,
) -> WebProvider {
    WebProvider::new(source, budget.clone())
        .with_limiter(RateLimiter::new(config.min_interval))
        .with_max_results(config.max_results)
        .with_max_result_chars(config.max_result_chars)
        .with_timeout(config.timeout)
}

/// The target names the hosts a provider reaches, never with a key: the egress surface is readable
/// from the configuration and not only from the code.
pub fn local_server(name: &str, target: &str, timeout: Duration) -> anyhow::Result<ServerConfig> {
    Ok(ServerConfig::new(name, target, timeout + TIMEOUT_HEADROOM)?)
}
