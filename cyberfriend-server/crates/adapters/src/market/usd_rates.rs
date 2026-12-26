//! US dollar rates for the asker's preferred currency, from the FX provider.
//!
//! The same class, host and request as a conversion the asker asks for, so a second figure reaches no
//! host the conversion tool does not.
//!
//! The rate is a daily ECB reference rate, so a short cache loses nothing. A rate that cannot be read
//! is `None`, and never a fallback: the answer is then in dollars alone.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::currency::UsdRates,
    domain::currency::{USD, supported},
    pydecimal::PyDecimal,
    pytext,
};

use super::{cache::FreshCache, frankfurter::FrankfurterProvider, provider::MarketProvider};
use crate::web::limits::{Monotonic, monotonic};

pub const DEFAULT_TTL: Duration = Duration::from_secs(600);

/// USD to a supported code, cached briefly.
pub struct UsdReferenceRates {
    provider: Arc<FrankfurterProvider>,
    cache: FreshCache<&'static str, PyDecimal>,
}

impl UsdReferenceRates {
    pub fn new(provider: Arc<FrankfurterProvider>) -> Self {
        Self::with(provider, DEFAULT_TTL, monotonic())
    }

    pub fn with(provider: Arc<FrankfurterProvider>, ttl: Duration, clock: Monotonic) -> Self {
        Self {
            provider,
            cache: FreshCache::with(ttl, super::cache::DEFAULT_ENTRIES, clock),
        }
    }
}

#[async_trait]
impl UsdRates for UsdReferenceRates {
    async fn usd_to(&self, code: &str) -> Option<PyDecimal> {
        // Checked here as well as by the fact's validation: this is the last point before a code
        // leaves, and only a member of the set may.
        let code = supported(code).filter(|c| c.code != USD)?.code;
        if let Some(cached) = self.cache.get(&code) {
            return Some(cached);
        }
        match self.provider.reference_rate(USD, code).await {
            Ok(rate) => {
                self.cache.put(code, rate.clone());
                Some(rate)
            }
            Err(error) => {
                let error = self.provider.source().redact(&error.to_string());
                let error = pytext::head(&error, 200);
                tracing::warn!(currency = code, error, "market.usd_rate_unavailable");
                None
            }
        }
    }
}
