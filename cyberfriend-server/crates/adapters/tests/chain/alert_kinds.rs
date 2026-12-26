//! What a sweep of price alerts reads. The words, the crossings and the messages are tested in core.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use cyberfriend_adapters::{
    http::Response,
    market::{alert_prices::AlertPrices, coingecko::CoinGeckoProvider},
};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::alerts::{
        AlertKind, AlertLanguage, AlertState, NewAlert, Observation, PositionAlert,
        PositionObserver, PriceDirection, PriceFeed, PriceObservation, PriceTarget,
    },
};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::{Sent, client, unlimited};

fn quotes() -> Value {
    json!({
        "bitcoin": {"usd": 100_412.35, "last_updated_at": 1_788_264_000},
        "ethereum": {"usd": 2480.5, "last_updated_at": 1_788_264_000},
    })
}

fn quoted_at() -> DateTime<Utc> {
    DateTime::from_timestamp(1_788_264_000, 0).unwrap()
}

fn decimal(text: &str) -> Decimal {
    text.parse().unwrap()
}

/// The prices of a CoinGecko that answers `payload`, and what it is asked.
fn prices(payload: Value) -> (AlertPrices, Sent) {
    let sent = Sent::default();
    let answering = client(move |_| Ok(Response::json(200, &payload)));
    let provider = CoinGeckoProvider::new(sent.recording(answering), "");
    let provider = provider.with_limiter(unlimited());
    (AlertPrices::new(Arc::new(provider)), sent)
}

fn alert(id: i64, asset: &str, direction: PriceDirection, level: i64) -> PositionAlert {
    let new = NewAlert {
        price: Some(PriceTarget {
            asset: asset.into(),
            direction,
            level: level.into(),
        }),
        state: AlertState::Below,
        ..NewAlert::new(
            PersonRef::new("discord", 7),
            AlertKind::Price,
            AlertLanguage::Portuguese,
        )
    };
    PositionAlert::created(id, new, quoted_at(), quoted_at())
}

fn bitcoin() -> PositionAlert {
    alert(21, "BTC", PriceDirection::Above, 100_000)
}

fn ether() -> PositionAlert {
    alert(22, "ETH", PriceDirection::Below, 2500)
}

#[tokio::test]
async fn one_constant_request_prices_every_asset_and_is_cached() {
    let (prices, sent) = prices(quotes());

    let first = prices.latest().await.unwrap();
    let second = prices.latest().await.unwrap();

    let [request] = <[_; 1]>::try_from(sent.all()).expect("a fresh cache answers the second read");
    assert_eq!(first, second);
    assert_eq!(first["BTC"].price, decimal("100412.35"));
    assert_eq!(first["ETH"].source, "CoinGecko");
    assert_eq!(first["BTC"].as_of, quoted_at());
    assert_eq!(request.host(), "api.coingecko.com");
    assert_eq!(request.param("ids").as_deref(), Some("bitcoin,ethereum"));
}

#[tokio::test]
async fn every_price_alert_in_a_sweep_is_one_request() {
    let (prices, sent) = prices(quotes());

    let readings = prices.observe(&[bitcoin(), ether()]).await.unwrap();

    assert_eq!(sent.len(), 1);
    let expected = PriceObservation {
        asset: "BTC".into(),
        price: decimal("100412.35"),
        as_of: quoted_at(),
        source: "CoinGecko".into(),
    };
    assert_eq!(readings[&21], Observation::Price(expected));
    let is_ether = |price: &PriceObservation| price.asset == "ETH";
    assert!(matches!(&readings[&22], Observation::Price(price) if is_ether(price)));
}

#[tokio::test]
async fn no_price_is_a_failed_read_for_every_price_alert() {
    let (prices, _) = prices(json!({}));
    let readings = prices.observe(&[bitcoin(), ether()]).await.unwrap();
    for id in [21, 22] {
        assert!(matches!(readings[&id], Observation::Failure(_)), "{id}");
    }
}

#[tokio::test]
async fn a_coin_missing_from_the_response_leaves_the_other_priced() {
    let (prices, sent) = prices(json!({"ethereum": quotes()["ethereum"]}));

    let readings = prices.observe(&[bitcoin(), ether()]).await.unwrap();

    assert_eq!(sent.len(), 1);
    assert!(matches!(readings[&21], Observation::Failure(_)));
    let is_priced = |price: &PriceObservation| price.price == decimal("2480.5");
    assert!(matches!(&readings[&22], Observation::Price(price) if is_priced(price)));
}
