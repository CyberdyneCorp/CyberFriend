//! The S&P 500 level, from Google Finance through SerpApi.
//!
//! Present only with `SERPAPI_KEY`: a tool registered without its key would be offered to every run
//! and fail every call.
//!
//! Google Finance's summary carries a level and no quote time, so the time stated is when we retrieved
//! it, labelled as retrieval time. Each lookup spends SerpApi quota shared with web search, which is
//! why the cache lifetime is longer here than for crypto.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::app::{
    authorization::Arguments,
    clock::{Clock, system_clock},
    egress::{MARKET_INDEX_PROVIDER, MARKET_INDICES},
};
use serde_json::json;

use super::{
    arguments::{ArgumentRefusal, Lookup, single_member},
    cache::FreshCache,
    provider::{
        DEFAULT_TIMEOUT, MarketProvider, ProviderError, Source, decimal_at, mapping_at, read_json,
        text_at,
    },
    quotes::{AsOf, Quote, Timing},
};
use crate::{
    http::{HttpClient, Request},
    mcp_client::session::DiscoveredTool,
    web::{limits::RateLimiter, local::read_only_tool, provider::identified},
};

pub const SERPAPI_ENDPOINT: &str = "https://serpapi.com/search.json";
pub const GOOGLE_FINANCE_LABEL: &str = "Google Finance (via SerpApi)";
pub const DEFAULT_TTL: Duration = Duration::from_secs(300);

pub const INDEX_LEVEL: &str = "index_level";
const ARG_INDEX: &str = "index";
const DESCRIPTION: &str = "Current level of the S&P 500 stock market index (SPX, S&P, SP500), from \
     Google Finance, with the time it was retrieved.";

/// Index, its Google symbol, its name.
const INDICES: [(&str, &str, &str); 1] = [("SPX", ".INX:INDEXSP", "S&P 500")];

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("GoogleFinanceProvider requires an API key; omit the provider instead")]
pub struct MissingKey;

/// SerpApi's Google Finance engine.
pub struct GoogleFinanceProvider {
    source: Source,
    api_key: String,
}

impl GoogleFinanceProvider {
    pub fn new(client: Arc<dyn HttpClient>, api_key: &str) -> Result<Self, MissingKey> {
        if api_key.is_empty() {
            return Err(MissingKey);
        }
        Ok(Self {
            source: Source {
                label: GOOGLE_FINANCE_LABEL.into(),
                endpoint: SERPAPI_ENDPOINT.into(),
                client: identified(client),
                timeout: DEFAULT_TIMEOUT,
                limiter: RateLimiter::default(),
                cache: FreshCache::new(DEFAULT_TTL),
                clock: system_clock(),
                secrets: vec![api_key.into()],
            },
            api_key: api_key.into(),
        })
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.source.endpoint = endpoint.into();
        self
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.source.cache = FreshCache::new(ttl);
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
}

#[async_trait]
impl MarketProvider for GoogleFinanceProvider {
    fn source(&self) -> &Source {
        &self.source
    }

    fn server(&self) -> &'static str {
        MARKET_INDEX_PROVIDER
    }

    fn tool(&self) -> DiscoveredTool {
        let index = json!({
            "type": "string",
            "enum": MARKET_INDICES,
            "description": "The index: SPX for the S&P 500. Nothing else is accepted.",
        });
        let schema = json!({
            "type": "object",
            "properties": {ARG_INDEX: index},
            "required": [ARG_INDEX],
            "additionalProperties": false,
        });
        read_only_tool(INDEX_LEVEL, DESCRIPTION, &schema)
    }

    fn check_arguments(&self, arguments: &Arguments) -> Result<Lookup, ArgumentRefusal> {
        single_member(arguments, ARG_INDEX, &MARKET_INDICES)
    }

    async fn fetch(&self, lookup: &Lookup) -> Result<Quote, ProviderError> {
        let index = INDICES.iter().find(|(index, ..)| lookup.terms == [*index]);
        let Some((_, symbol, name)) = index else {
            return Err(ProviderError::Unsupported("not a known index".into()));
        };
        let request = Request::get(&self.source.endpoint)?
            .query([
                ("engine", "google_finance"),
                ("q", symbol),
                ("api_key", &self.api_key),
            ])
            .timeout(self.source.timeout);
        let response = self.source.client.send(request).await?;
        // Taken before parsing, as close to the answer's arrival as possible.
        let retrieved = self.source.retrieved_at();
        let payload = read_json(&response, GOOGLE_FINANCE_LABEL)?;
        if !text_at(&payload, "error").is_empty() {
            let message = "serpapi reported an error for this lookup";
            return Err(ProviderError::unavailable(message));
        }
        let level = decimal_at(&mapping_at(&payload, "summary"), "extracted_price");
        let unusable = || ProviderError::unavailable("google finance returned no usable level");
        Ok(Quote {
            instrument: (*name).into(),
            value: level.ok_or_else(unusable)?,
            unit: "points".into(),
            source: GOOGLE_FINANCE_LABEL,
            url: format!("https://www.google.com/finance/quote/{symbol}"),
            timing: Timing::RetrievalTime,
            as_of: AsOf::Moment(retrieved),
            stale: false,
        })
    }
}
