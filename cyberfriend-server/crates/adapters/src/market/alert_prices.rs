//! Price alerts' readings: the market tools' crypto provider, read once a sweep.
//!
//! Both the baseline a price-alert confirmation shows and a sweep's readings come from one
//! `CoinGeckoProvider`, so a price alert reaches no host the market tools do not already reach, and
//! every due price alert is answered by one request. A stale feed reading is no reading: an alert
//! never fires, and a confirmation never shows "now", on a price older than its feed's heartbeat.
//!
//! What leaves carries nothing about anybody: not the asset watched, not the level, not who watches
//! it. That is why this path needs no clearance.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use chrono::NaiveTime;
use cyberfriend_core::{
    ports::alerts::{
        Observation, PositionAlert, PositionObserver, PriceFeed, PriceObservation, ReadFailure,
    },
    pytext,
};

use super::{
    coingecko::CoinGeckoProvider,
    quotes::{AsOf, Quote},
};

pub struct AlertPrices {
    provider: Arc<CoinGeckoProvider>,
}

impl AlertPrices {
    pub fn new(provider: Arc<CoinGeckoProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl PriceFeed for AlertPrices {
    async fn latest(&self) -> anyhow::Result<BTreeMap<String, PriceObservation>> {
        let quotes = self.provider.latest().await?;
        let (stale, fresh): (BTreeMap<_, _>, BTreeMap<_, _>) =
            quotes.into_iter().partition(|(_, quote)| quote.stale);
        if !stale.is_empty() {
            let assets: Vec<&str> = stale.into_keys().collect();
            tracing::warn!(?assets, "alerts.prices_stale");
        }
        let observed = |(asset, quote)| Some((String::from(asset), observation(asset, &quote)?));
        Ok(fresh.into_iter().filter_map(observed).collect())
    }
}

#[async_trait]
impl PositionObserver for AlertPrices {
    async fn observe(
        &self,
        alerts: &[PositionAlert],
    ) -> anyhow::Result<BTreeMap<i64, Observation>> {
        let failed = |reason: &str| {
            Observation::Failure(ReadFailure {
                reason: reason.into(),
            })
        };
        let prices = match self.latest().await {
            Ok(prices) => prices,
            Err(error) => {
                let error = error.to_string();
                let error = pytext::head(&error, 200);
                tracing::warn!(alerts = alerts.len(), error, "alerts.prices_failed");
                let unread = |a: &PositionAlert| (a.id, failed("price unavailable"));
                return Ok(alerts.iter().map(unread).collect());
            }
        };
        let reading = |alert: &PositionAlert| {
            let price = alert.price.as_ref().and_then(|p| prices.get(&p.asset));
            let observed = price.cloned().map(Observation::Price);
            let observed = observed.unwrap_or_else(|| failed("no price for this asset"));
            (alert.id, observed)
        };
        Ok(alerts.iter().map(reading).collect())
    }
}

/// `None` for a price too large for an alert to hold, which is no price of anything.
fn observation(asset: &str, quote: &Quote) -> Option<PriceObservation> {
    let as_of = match quote.as_of {
        AsOf::Moment(moment) => moment,
        AsOf::Day(day) => day.and_time(NaiveTime::MIN).and_utc(),
    };
    Some(PriceObservation {
        asset: asset.into(),
        price: quote.value.to_rust_decimal()?,
        as_of,
        source: quote.source.into(),
    })
}
