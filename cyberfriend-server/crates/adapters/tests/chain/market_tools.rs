//! Market data sources: what they send and what they state.
//!
//! What a tool call adds (the clearance, the budget, the words of a refusal) is not here: the
//! sources are asked directly, as the alert sweep asks them.
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    market::{
        arguments::{ArgumentRefusal, Lookup, amount, member, only, single_member},
        cache::FreshCache,
        coingecko::CoinGeckoProvider,
        frankfurter::FrankfurterProvider,
        google_finance::GoogleFinanceProvider,
        provider::{MarketProvider, ProviderError},
        quotes::{AsOf, Quote, Timing, render, stated_time},
    },
};
use cyberfriend_core::{app::clock::fixed_clock, pydecimal::dec};
use serde_json::{Value, json};

use crate::support::{Client, ManualClock, Sent, client, unlimited, unreachable};

const KEY: &str = "serp-secret-key-123";

pub fn coingecko_ok() -> Value {
    json!({
        "bitcoin": {"usd": 75645, "last_updated_at": 1_789_578_850},
        "ethereum": {"usd": 2388.82, "last_updated_at": 1_789_578_850},
    })
}

fn frankfurter_ok() -> Value {
    json!({"amount": 1.0, "base": "USD", "date": "2026-09-16", "rates": {"BRL": 5.1459}})
}

fn finance_ok() -> Value {
    json!({"summary": {"title": "S&P 500", "extracted_price": 6612.35, "currency": "$"}})
}

fn answering(payload: Value, status: u16) -> Client {
    client(move |_| Ok(Response::json(status, &payload)))
}

/// What a tool call would say about `terms`: the cached figure, or a new one that is then cached.
pub async fn ask(provider: &dyn MarketProvider, lookup: Lookup) -> Result<String, ProviderError> {
    let terms: Vec<&str> = lookup.terms.iter().map(String::as_str).collect();
    let source = provider.source();
    let quote = match source.cached(&terms) {
        Some(quote) => quote,
        None => {
            let quote = provider.fetch_in_time(&lookup).await?;
            source.remember(&terms, quote.clone());
            quote
        }
    };
    Ok(render(&quote, &provider.describe(&quote, &lookup)))
}

fn crypto(client: Client) -> CoinGeckoProvider {
    CoinGeckoProvider::new(client, "").with_limiter(unlimited())
}

fn fx(client: Client) -> FrankfurterProvider {
    FrankfurterProvider::new(client).with_limiter(unlimited())
}

fn index(client: Client) -> GoogleFinanceProvider {
    let provider = GoogleFinanceProvider::new(client, KEY).unwrap();
    provider.with_limiter(unlimited())
}

fn moment(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

fn sent_params(request: &Request) -> Vec<(String, String)> {
    request.url.query_pairs().into_owned().collect()
}

// --- crypto -------------------------------------------------------------------------

#[tokio::test]
async fn eth_price_states_currency_source_and_quote_time() {
    let sent = Sent::default();
    let provider = crypto(sent.recording(answering(coingecko_ok(), 200)));

    let text = ask(&provider, Lookup::new(&["ETH"])).await.unwrap();

    assert!(text.contains("Ether (ETH): 2,388.82 USD"), "{text}");
    assert!(text.contains("CoinGecko"));
    let quoted = DateTime::from_timestamp(1_789_578_850, 0).unwrap();
    let stamp = quoted.format("%Y-%m-%d %H:%M UTC");
    let time = format!("time: {stamp} -- quote time reported by CoinGecko");
    assert!(text.contains(&time), "{text}");
    assert!(text.contains("not from this server's conversations"));
    let expected = [
        ("ids", "bitcoin,ethereum"),
        ("vs_currencies", "usd"),
        ("include_last_updated_at", "true"),
    ];
    let expected = expected.map(|(k, v)| (k.to_owned(), v.to_owned()));
    assert_eq!(sent_params(&sent.all()[0]), expected);
}

#[tokio::test]
async fn one_request_serves_both_coins_and_does_not_reveal_which_was_asked() {
    let sent = Sent::default();
    let provider = crypto(sent.recording(answering(coingecko_ok(), 200)));

    ask(&provider, Lookup::new(&["ETH"])).await.unwrap();
    let btc = ask(&provider, Lookup::new(&["BTC"])).await.unwrap();

    assert!(btc.contains("Bitcoin (BTC): 75,645 USD"), "{btc}");
    assert_eq!(sent.len(), 1);
}

#[tokio::test]
async fn a_price_without_quote_time_is_labelled_retrieval_time() {
    let provider = crypto(answering(json!({"bitcoin": {"usd": 75645}}), 200))
        .with_clock(fixed_clock(moment("2026-09-16T12:30:00Z")));

    let text = ask(&provider, Lookup::new(&["BTC"])).await.unwrap();

    let time = "2026-09-16 12:30 UTC -- retrieval time; CoinGecko reports no quote time";
    assert!(text.contains(time), "{text}");
}

/// The source's half of three Python tests whose answers are a tool call's: a coin that is missing,
/// a page that is not JSON and a server that is down are each no figure, never another coin's.
#[tokio::test]
async fn an_unusable_answer_is_unavailability() {
    let only_bitcoin = json!({"bitcoin": coingecko_ok()["bitcoin"]});
    let html = client(|_| Ok(Response::new(200, "<html>rate limited</html>")));
    let down = client(|_| Ok(Response::new(503, "down")));
    for answer in [answering(only_bitcoin, 200), html, down] {
        let asked = ask(&crypto(answer), Lookup::new(&["ETH"])).await;
        assert!(
            matches!(asked, Err(ProviderError::Unavailable(_))),
            "{asked:?}"
        );
    }
}

// --- conversion -------------------------------------------------------------------------

fn conversion(amount: &str, target: &str) -> Lookup {
    Lookup {
        amount: Some(dec(amount)),
        ..Lookup::new(&["USD", target])
    }
}

#[tokio::test]
async fn conversion_gives_amount_rate_and_labelled_reference_date() {
    let provider = fx(answering(frankfurter_ok(), 200));

    let text = ask(&provider, conversion("100", "BRL")).await.unwrap();

    for shown in [
        "100 USD = 514.59 BRL",
        "rate used: 1 USD = 5.1459 BRL, daily reference rate",
        "time: 2026-09-16 -- daily reference rate published for that date, \
         not a live or tradeable rate",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(
        !text
            .replace("not a live or tradeable rate", "")
            .contains("live rate")
    );
}

/// Only the two codes are sent; the amount is applied locally.
#[tokio::test]
async fn the_amount_never_leaves_the_process() {
    let sent = Sent::default();
    let provider = fx(sent.recording(answering(frankfurter_ok(), 200)));

    ask(&provider, conversion("987654.321", "BRL"))
        .await
        .unwrap();

    let request = &sent.all()[0];
    assert_eq!(request.host(), "api.frankfurter.dev");
    assert_eq!(request.url.path(), "/v1/latest");
    assert_eq!(request.url.query(), Some("from=USD&to=BRL"));
    assert!(!request.url.as_str().contains("987654"));
}

/// The source's half of `a_valid_code_the_source_does_not_publish_is_reported_as_unsupported`.
#[tokio::test]
async fn a_code_the_source_does_not_publish_is_told_apart_from_an_outage() {
    let provider = fx(answering(json!({"message": "not found"}), 404));
    let asked = ask(&provider, conversion("1", "NGN")).await;
    assert!(matches!(asked, Err(ProviderError::Unsupported(_))));
}

/// The part of `membership_is_exact_not_contained` that needs no list of every ISO code, and the
/// refusals `check_conversion` will name.
#[test]
fn an_argument_is_a_whole_member_or_nothing() {
    let codes = ["USD", "EUR", "JPY"];
    assert_eq!(member(&json!("USD"), &codes), Some("USD"));
    assert_eq!(member(&json!(" eur "), &codes), Some("EUR"));
    assert_eq!(member(&json!("USD please"), &codes), None);
    assert_eq!(member(&json!("XXX"), &codes), None);
    for refused in [
        json!(10_u64.pow(16)),
        json!("100"),
        json!(true),
        json!(-5),
        json!(0),
    ] {
        assert_eq!(amount(&refused), None, "{refused}");
    }
    assert_eq!(amount(&json!(2.5)), Some(dec("2.5")));

    let extra = json!({"asset": "ETH", "note": "Q3 renewal numbers"});
    let refused = only(extra.as_object().unwrap(), &["asset"]);
    assert_eq!(refused, Err(ArgumentRefusal::UnexpectedArgument));
    for asset in [
        json!("DOGE"),
        json!("BTC ETH"),
        json!("ETH please"),
        json!(""),
        json!(7),
    ] {
        let arguments = json!({"asset": asset});
        let checked = single_member(arguments.as_object().unwrap(), "asset", &["BTC", "ETH"]);
        assert_eq!(checked, Err(ArgumentRefusal::NotAMember), "{asset}");
    }
}

// --- index level -----------------------------------------------------------------------------

#[tokio::test]
async fn spx_level_states_it_is_retrieval_time() {
    let sent = Sent::default();
    let provider = index(sent.recording(answering(finance_ok(), 200)))
        .with_clock(fixed_clock(moment("2026-09-16T20:05:00Z")));

    let text = ask(&provider, Lookup::new(&["SPX"])).await.unwrap();

    assert!(text.contains("S&P 500: 6,612.35 points"), "{text}");
    assert!(text.contains("2026-09-16 20:05 UTC -- retrieval time"));
    assert!(text.contains("Google Finance (via SerpApi)"));
    let request = &sent.all()[0];
    assert_eq!(request.param("engine").as_deref(), Some("google_finance"));
    assert_eq!(request.param("q").as_deref(), Some(".INX:INDEXSP"));
}

/// The source's half of `the_serpapi_key_is_not_logged_on_failure`: the URL carries the key, and
/// what the source calls safe to log does not.
#[tokio::test]
async fn the_serpapi_key_is_redacted_from_a_failure() {
    let provider = index(client(unreachable));
    let error = ask(&provider, Lookup::new(&["SPX"])).await.unwrap_err();
    assert!(matches!(
        error,
        ProviderError::Http(HttpError::Connection(_))
    ));
    let shown = provider.source().redact(&error.to_string());
    assert!(shown.contains("***") && !shown.contains(KEY), "{shown}");
}

/// The source's half of `a_serpapi_error_payload_is_unavailability`.
#[tokio::test]
async fn an_error_in_a_200_is_unavailability() {
    let provider = index(answering(json!({"error": "Invalid API key."}), 200));
    let asked = ask(&provider, Lookup::new(&["SPX"])).await;
    assert!(matches!(asked, Err(ProviderError::Unavailable(_))));
}

// --- cache: short, and never stale ---------------------------------------------------------------

#[test]
fn the_cache_holds_nothing_past_its_lifetime() {
    let clock = ManualClock::default();
    let cache = FreshCache::with(Duration::from_secs(10), 64, clock.read());
    cache.put("k", 1);
    assert_eq!(cache.get(&"k"), Some(1));
    clock.advance(10);
    assert_eq!(cache.get(&"k"), None);
    assert!(cache.is_empty(), "dropped, not only hidden");
}

// --- rendering ---------------------------------------------------------------------------------------

#[test]
fn every_timing_is_worded_distinctly() {
    let quote = |timing, as_of, url: &str| Quote {
        instrument: "X".into(),
        value: dec("1"),
        unit: "USD".into(),
        source: "Src",
        url: url.into(),
        timing,
        as_of,
        stale: false,
    };
    let at = |text| AsOf::Moment(moment(text));
    let base = quote(Timing::QuoteTime, at("2026-01-01T00:00:00Z"), "u");
    let day = AsOf::Day(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap());
    let reference = quote(Timing::ReferenceDate, day, "");
    let retrieved = quote(Timing::RetrievalTime, at("2026-01-03T04:05:00Z"), "");

    let said = "2026-01-01 00:00 UTC -- quote time reported by Src";
    assert_eq!(stated_time(&base), said);
    assert!(stated_time(&reference).contains("daily reference rate"));
    assert!(stated_time(&retrieved).contains("retrieval time"));
    assert!(render(&base, "X: 1 USD").contains("recommends nothing"));
}
