//! A market data source, and the governed tool session in front of it.
//!
//! The same door as the web providers. What differs is the clearance rule: a web query must be made of
//! the asker's words, while a market lookup must be made of members of a fixed set, because "ETH" has
//! to leave when someone asked about ether. That rule lives in `app::egress::CLOSED_VOCABULARIES`, and
//! a [`MarketTool`] refuses to exist under a server name that table does not cover.
//!
//! Order of checks in `call_tool`, all before any request: the tool exists; the clearance exists and is
//! for this provider; the arguments are exactly members of their vocabularies; what was cleared is
//! exactly what will be sent. Then a fresh cache entry answers without a request, or the budget, the
//! rate limit, and a bounded fetch. No failure escapes as an error, because `Federation::call` marks a
//! session lost for the rest of the run when one does.
//!
//! A [`MarketProvider`] itself is also read by code that has no asker and needs no clearance: the alert
//! sweep and the daily rate for a second figure. Both send constants.
use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        clock::Clock,
        egress::{AuthorizedQuery, closed_vocabulary_for, current_authorization},
    },
    pydecimal::PyDecimal,
    pytext,
};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use super::{
    arguments::{ArgumentRefusal, Lookup},
    cache::FreshCache,
    quotes::{Quote, figure, render},
};
use crate::{
    http::{self, HttpClient, HttpError, Response},
    mcp_client::session::{DiscoveredTool, ToolResult, ToolSession},
    web::{
        limits::{CallBudget, RateLimiter},
        local::{answered, refusal},
    },
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

/// Why a source gave no figure. Safe to log.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// The source did not produce a figure.
    #[error("{0}")]
    Unavailable(String),
    /// A valid vocabulary member this source does not publish.
    #[error("{0}")]
    Unsupported(String),
    #[error("the source did not answer in time")]
    Timeout,
    #[error(transparent)]
    Http(#[from] HttpError),
}

impl ProviderError {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::Unavailable(message.into())
    }
}

/// Quotes by the terms that were looked up.
pub type QuoteCache = FreshCache<Vec<String>, Quote>;

/// Where a source is asked, how often, and what it said lately.
pub struct Source {
    pub label: String,
    pub endpoint: String,
    pub client: Arc<dyn HttpClient>,
    pub timeout: Duration,
    pub limiter: RateLimiter,
    pub cache: QuoteCache,
    pub clock: Clock,
    /// Scrubbed from every log line.
    pub secrets: Vec<String>,
}

impl Source {
    /// Removes any configured secret from a string about to be logged.
    pub fn redact(&self, text: &str) -> String {
        let hide = |text: String, secret: &String| http::redact(&text, secret);
        self.secrets.iter().fold(text.to_owned(), hide)
    }

    pub fn retrieved_at(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub fn cached(&self, terms: &[&str]) -> Option<Quote> {
        self.cache.get(&Lookup::new(terms).terms)
    }

    /// Caches a figure from the response being handled now, so that it expires on the same schedule
    /// as the one returned.
    pub fn remember(&self, terms: &[&str], quote: Quote) {
        self.cache.put(Lookup::new(terms).terms, quote);
    }
}

/// One market source. Implementors parse and fetch.
#[async_trait]
pub trait MarketProvider: Send + Sync {
    fn source(&self) -> &Source;

    /// The server name it is registered and cleared under.
    fn server(&self) -> &'static str;

    /// Its one tool. One per provider, so that one closed vocabulary covers exactly one tool and the
    /// guard's term cap is that tool's arity.
    fn tool(&self) -> DiscoveredTool;

    /// Validates against the closed sets. Pure; runs before any request.
    fn check_arguments(&self, arguments: &Arguments) -> Result<Lookup, ArgumentRefusal>;

    /// Asks the source. Anything unusable is an error, never a made-up figure.
    async fn fetch(&self, lookup: &Lookup) -> Result<Quote, ProviderError>;

    /// The figure line. Conversion overrides it to apply the amount.
    fn describe(&self, quote: &Quote, _lookup: &Lookup) -> String {
        format!(
            "{}: {} {}",
            quote.instrument,
            figure(&quote.value),
            quote.unit
        )
    }

    /// The figure line with what this source adds for the asker: nothing, by default.
    async fn annotate(&self, line: String, _quote: &Quote, _question: &str) -> String {
        line
    }

    /// [`MarketProvider::fetch`], given up after the source's timeout.
    async fn fetch_in_time(&self, lookup: &Lookup) -> Result<Quote, ProviderError> {
        let asked = tokio::time::timeout(self.source().timeout, self.fetch(lookup)).await;
        asked.unwrap_or(Err(ProviderError::Timeout))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "market provider '{0}' has no closed vocabulary in app::egress; it would be cleared by rooting, \
     not membership"
)]
pub struct NoClosedVocabulary(pub &'static str);

/// One market source as a guarded [`ToolSession`].
pub struct MarketTool {
    provider: Arc<dyn MarketProvider>,
    server: &'static str,
    tool: DiscoveredTool,
    budget: Arc<CallBudget>,
}

impl MarketTool {
    pub fn new(
        provider: Arc<dyn MarketProvider>,
        budget: Arc<CallBudget>,
    ) -> Result<Self, NoClosedVocabulary> {
        let server = provider.server();
        if closed_vocabulary_for(server).is_none() {
            return Err(NoClosedVocabulary(server));
        }
        Ok(Self {
            tool: provider.tool(),
            provider,
            server,
            budget,
        })
    }

    /// The lookup this call may make and the question it was cleared for, or why it may make none.
    fn cleared(&self, arguments: &Arguments) -> Result<(Lookup, String), &'static str> {
        let provider = self.server;
        let clearance = current_authorization(provider).map_err(|refused| {
            let reason = refused.reason.as_str();
            tracing::warn!(provider, reason, "market.egress_refused");
            "egress_refused"
        })?;
        let tool = &self.tool.name;
        let lookup = self
            .provider
            .check_arguments(arguments)
            .map_err(|refused| {
                let reason = refused.as_str();
                tracing::warn!(provider, tool, reason, "market.arguments_refused");
                "invalid_arguments"
            })?;
        if !cleared_exactly(&lookup, &clearance) {
            // Only possible if something between the guard and here changed the arguments, which is
            // itself the thing to refuse.
            tracing::warn!(provider, tool, "market.clearance_mismatch");
            return Err("not_cleared");
        }
        Ok((lookup, clearance.question().to_owned()))
    }

    async fn quote(&self, lookup: &Lookup, question: &str) -> Result<Quote, ToolResult> {
        let source = self.provider.source();
        // A fresh entry only: the cache cannot return anything older.
        if let Some(cached) = source.cache.get(&lookup.terms) {
            return Ok(cached);
        }
        // Keyed by the question the guard cleared, not by anything the model wrote, so the cap per
        // run cannot be dodged by varying an argument.
        if !self.budget.spend(question) {
            tracing::warn!(provider = self.server, "market.budget_exhausted");
            return Err(self.refuse("calls_per_run_exhausted"));
        }
        if !source.limiter.acquire().await {
            tracing::warn!(provider = self.server, "market.rate_limited");
            return Err(self.refuse("rate_limited"));
        }
        let quote = self.provider.fetch_in_time(lookup).await;
        let quote = quote.map_err(|error| self.unavailable(lookup, &error))?;
        source.cache.put(lookup.terms.clone(), quote.clone());
        tracing::info!(provider = self.server, terms = ?lookup.terms, "market.quote");
        Ok(quote)
    }

    fn refuse(&self, reason: &str) -> ToolResult {
        refusal(self.server, &self.tool.name, reason)
    }

    /// Says there is no figure, and that none will be substituted. An error result, so the loop
    /// cannot mistake it for an answer.
    fn unavailable(&self, lookup: &Lookup, error: &ProviderError) -> ToolResult {
        let provider = self.server;
        let source = self.provider.source();
        let why = match error {
            ProviderError::Unsupported(_) => {
                tracing::info!(provider, terms = ?lookup.terms, "market.unsupported");
                "does not publish this"
            }
            ProviderError::Timeout => {
                let timeout = source.timeout.as_secs_f64();
                tracing::warn!(provider, timeout, "market.timeout");
                "did not answer in time"
            }
            ProviderError::Unavailable(_) | ProviderError::Http(_) => {
                let error = source.redact(&error.to_string());
                tracing::warn!(provider, error, "market.failed");
                "is unavailable"
            }
        };
        let text = format!(
            "{provider}:{} did not run: {} {why} for {}. No current figure is available, and no \
             earlier figure is substituted.",
            self.tool.name,
            source.label,
            lookup.terms.join("/"),
        );
        ToolResult {
            is_error: true,
            ..answered(text)
        }
    }
}

#[async_trait]
impl ToolSession for MarketTool {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        Ok(vec![self.tool.clone()])
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        if name != self.tool.name {
            return Ok(self.refuse("unknown_tool"));
        }
        let (lookup, question) = match self.cleared(arguments) {
            Ok(cleared) => cleared,
            Err(reason) => return Ok(self.refuse(reason)),
        };
        let quote = match self.quote(&lookup, &question).await {
            Ok(quote) => quote,
            Err(refused) => return Ok(refused),
        };
        let line = self.provider.describe(&quote, &lookup);
        let line = self.provider.annotate(line, &quote, &question).await;
        Ok(answered(render(&quote, &line)))
    }
}

/// Whether the members about to be sent are the members the guard cleared. Compared sorted, because
/// the guard saw the argument values in whatever order the model wrote the keys.
fn cleared_exactly(lookup: &Lookup, clearance: &AuthorizedQuery) -> bool {
    let mut cleared: Vec<_> = pytext::split(clearance.text())
        .map(str::to_uppercase)
        .collect();
    cleared.sort_unstable();
    let mut sent = lookup.terms.clone();
    sent.sort_unstable();
    cleared == sent
}

/// A JSON object whose values are still as they were written, so that a price keeps its digits.
pub type Payload = HashMap<String, Box<RawValue>>;

/// The JSON object in a 200, or `Unavailable`. JSON that is not an object is an empty one.
pub fn read_json(response: &Response, source: &str) -> Result<Payload, ProviderError> {
    if response.status != 200 {
        let message = format!("{source} returned HTTP {}", response.status);
        return Err(ProviderError::Unavailable(message));
    }
    let whole: Box<RawValue> = response.parse().map_err(|_| {
        ProviderError::Unavailable(format!("{source} returned something other than JSON"))
    })?;
    Ok(serde_json::from_str(whole.get()).unwrap_or_default())
}

/// The object at `key`, or an empty one.
pub fn mapping_at(payload: &Payload, key: &str) -> Payload {
    read_at(payload, key).unwrap_or_default()
}

/// The string at `key`, or "".
pub fn text_at(payload: &Payload, key: &str) -> String {
    read_at(payload, key).unwrap_or_default()
}

/// The positive number at `key`, with every digit it was written with.
pub fn decimal_at(payload: &Payload, key: &str) -> Option<PyDecimal> {
    let number: PyDecimal = payload.get(key)?.get().parse().ok()?;
    number.is_positive().then_some(number)
}

fn read_at<T: DeserializeOwned>(payload: &Payload, key: &str) -> Option<T> {
    serde_json::from_str(payload.get(key)?.get()).ok()
}
