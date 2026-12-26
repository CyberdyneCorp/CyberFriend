//! Currency conversion from Frankfurter's ECB reference rates.
//!
//! The rates are published once per business day, and every result says so with the rate's date: a
//! reader must not come away believing they could exchange money at that rate now.
//!
//! The amount never leaves. Frankfurter can convert an amount itself, but a number sent to it is a
//! number the egress guard never checked. So only the two currency codes are sent and the
//! multiplication happens here, which also lets one cached rate serve every amount.
//!
//! The endpoint is `api.frankfurter.dev/v1`. The old `api.frankfurter.app` host answers with a 301,
//! and redirects are not followed.
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use async_trait::async_trait;
use chrono::NaiveDate;
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        clock::system_clock,
        egress::{ISO_4217_CODES, MARKET_FX_PROVIDER},
    },
    pydecimal::PyDecimal,
};
use serde_json::json;

use super::{
    arguments::{ArgumentRefusal, Lookup, amount, member, only},
    cache::FreshCache,
    provider::{
        DEFAULT_TIMEOUT, MarketProvider, ProviderError, Source, decimal_at, mapping_at, read_json,
        text_at,
    },
    quotes::{AsOf, Quote, Timing, figure, money},
};
use crate::{
    http::{HttpClient, Request},
    mcp_client::session::DiscoveredTool,
    web::{limits::RateLimiter, local::read_only_tool, provider::identified},
};

pub const FRANKFURTER_ENDPOINT: &str = "https://api.frankfurter.dev/v1";
pub const FRANKFURTER_LABEL: &str = "Frankfurter (ECB reference rates)";
pub const FRANKFURTER_PAGE: &str = "https://frankfurter.dev";
pub const DEFAULT_TTL: Duration = Duration::from_secs(300);

pub const CONVERT: &str = "convert";
const ARG_AMOUNT: &str = "amount";
const ARG_FROM: &str = "from";
const ARG_TO: &str = "to";
const ARGUMENTS: [&str; 3] = [ARG_AMOUNT, ARG_FROM, ARG_TO];
const DESCRIPTION: &str = "Convert an amount of money from one currency to another, for example \
     dollars to reais or euros, using the daily exchange rate reference published by the European \
     Central Bank. Gives the converted amount, the rate used and the rate's date.";

static CODES: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| ISO_4217_CODES.iter().copied().collect());

/// What Frankfurter answers for a valid ISO code it does not publish.
const UNSUPPORTED_STATUSES: [u16; 2] = [404, 422];

/// Frankfurter's latest reference rates.
pub struct FrankfurterProvider {
    source: Source,
}

impl FrankfurterProvider {
    pub fn new(client: Arc<dyn HttpClient>) -> Self {
        Self {
            source: Source {
                label: FRANKFURTER_LABEL.into(),
                endpoint: FRANKFURTER_ENDPOINT.into(),
                client: identified(client),
                timeout: DEFAULT_TIMEOUT,
                limiter: RateLimiter::default(),
                cache: FreshCache::new(DEFAULT_TTL),
                clock: system_clock(),
                secrets: Vec::new(),
            },
        }
    }

    pub fn with_endpoint(mut self, endpoint: &str) -> Self {
        self.source.endpoint = endpoint.trim_end_matches('/').into();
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

    /// The daily reference rate of `source` in `target`, for a second figure.
    ///
    /// Not through the egress guard: nobody asked for a conversion, the asker's stored preference
    /// did. What leaves is the same request a tool call sends, two codes and no amount, and the
    /// caller has checked that both are supported currencies.
    pub async fn reference_rate(
        &self,
        source: &str,
        target: &str,
    ) -> Result<PyDecimal, ProviderError> {
        let terms = [source, target];
        if let Some(cached) = self.source.cached(&terms) {
            return Ok(cached.value);
        }
        let quote = self.fetch_in_time(&Lookup::new(&terms)).await?;
        let rate = quote.value.clone();
        self.source.remember(&terms, quote);
        Ok(rate)
    }
}

/// Two ISO 4217 codes and a positive amount, or a refusal.
pub fn check_conversion(arguments: &Arguments) -> Result<Lookup, ArgumentRefusal> {
    only(arguments, &ARGUMENTS)?;
    let code = |name| member(&arguments[name], &CODES).ok_or(ArgumentRefusal::NotAMember);
    let (source, target) = (code(ARG_FROM)?, code(ARG_TO)?);
    if source == target {
        return Err(ArgumentRefusal::SameCurrency);
    }
    let given = amount(&arguments[ARG_AMOUNT]).ok_or(ArgumentRefusal::InvalidAmount)?;
    Ok(Lookup {
        amount: Some(given),
        ..Lookup::new(&[source, target])
    })
}

/// The two currencies of a lookup.
fn pair(lookup: &Lookup) -> Option<(&str, &str)> {
    match &lookup.terms[..] {
        [source, target] => Some((source, target)),
        _ => None,
    }
}

#[async_trait]
impl MarketProvider for FrankfurterProvider {
    fn source(&self) -> &Source {
        &self.source
    }

    fn server(&self) -> &'static str {
        MARKET_FX_PROVIDER
    }

    fn tool(&self) -> DiscoveredTool {
        let code = json!({
            "type": "string",
            "pattern": "^[A-Z]{3}$",
            "description":
                "An ISO 4217 currency code such as USD, EUR or BRL. Nothing else is accepted.",
        });
        let amount = json!({
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "The amount to convert, as a number.",
        });
        let schema = json!({
            "type": "object",
            "properties": {ARG_AMOUNT: amount, ARG_FROM: code, ARG_TO: code},
            "required": ARGUMENTS,
            "additionalProperties": false,
        });
        read_only_tool(CONVERT, DESCRIPTION, &schema)
    }

    fn check_arguments(&self, arguments: &Arguments) -> Result<Lookup, ArgumentRefusal> {
        check_conversion(arguments)
    }

    async fn fetch(&self, lookup: &Lookup) -> Result<Quote, ProviderError> {
        let no_rate = || ProviderError::unavailable("frankfurter returned no usable rate");
        let (source, target) = pair(lookup).ok_or_else(no_rate)?;
        // The two codes. Not the amount -- see the module's text.
        let request = Request::get(&format!("{}/latest", self.source.endpoint))?
            .query([("from", source), ("to", target)])
            .timeout(self.source.timeout);
        let response = self.source.client.send(request).await?;
        if UNSUPPORTED_STATUSES.contains(&response.status) {
            let message = format!("frankfurter does not publish {source}/{target}");
            return Err(ProviderError::Unsupported(message));
        }
        let payload = read_json(&response, FRANKFURTER_LABEL)?;
        let rate = decimal_at(&mapping_at(&payload, "rates"), target);
        let rate = rate.filter(|_| text_at(&payload, "base") == source);
        Ok(Quote {
            instrument: format!("{source}/{target}"),
            value: rate.ok_or_else(no_rate)?,
            unit: target.into(),
            source: FRANKFURTER_LABEL,
            url: FRANKFURTER_PAGE.into(),
            timing: Timing::ReferenceDate,
            as_of: AsOf::Day(published(&text_at(&payload, "date"))?),
            stale: false,
        })
    }

    fn describe(&self, quote: &Quote, lookup: &Lookup) -> String {
        let (source, target) = pair(lookup).unwrap_or_default();
        let given = lookup.amount.clone().unwrap_or_default();
        let converted = money(&(&given * &quote.value));
        let (given, rate) = (figure(&given), figure(&quote.value));
        format!(
            "{given} {source} = {converted} {target} \
             (rate used: 1 {source} = {rate} {target}, daily reference rate)"
        )
    }
}

/// Undated, the rate cannot be stated honestly, so it is not stated.
fn published(date: &str) -> Result<NaiveDate, ProviderError> {
    let parsed = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok();
    parsed.filter(|day| day.to_string() == date).ok_or_else(|| {
        ProviderError::unavailable("frankfurter returned a rate without a valid date")
    })
}
