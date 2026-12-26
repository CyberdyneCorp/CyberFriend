//! The market sources: that CoinGecko, Frankfurter and SerpApi answer the requests built here. The
//! lookups go through the real guards, so the closed vocabulary lets a real one out.
use cyberfriend_adapters::{
    http::Request,
    market::{
        coingecko::COINGECKO_ENDPOINT,
        frankfurter::FRANKFURTER_ENDPOINT,
        registration::{MarketToolsConfig, build_market_tools},
    },
};
use serde_json::json;

use crate::support::{Governed, TIMEOUT, assert_matches, http, key, online, text_of};

pub const CRYPTO: &str = "market_crypto:crypto_price";
const FX: &str = "market_fx:convert";

pub async fn governed(config: MarketToolsConfig) -> Governed {
    let config = MarketToolsConfig {
        timeout: TIMEOUT,
        ..config
    };
    let tools = build_market_tools(&config, &http()).unwrap();
    Governed::over(&tools.tools).await
}

/// Only Frankfurter: CoinGecko's keyless tier limits hard, and a request spent on asking is one the
/// test cannot make.
async fn is_online() -> bool {
    online(&format!("{FRANKFURTER_ENDPOINT}/currencies")).await
}

/// CoinGecko refuses whole addresses (a CI runner's, for one). Nothing here can be tested against a
/// provider that will not answer.
async fn coingecko_answers() -> bool {
    let request = Request::get(COINGECKO_ENDPOINT).unwrap();
    let request = request.query([("ids", "bitcoin"), ("vs_currencies", "usd")]);
    let status = http().send(request.timeout(TIMEOUT)).await.unwrap().status;
    let is_refused = [403, 429].contains(&status);
    if is_refused {
        println!("skipped: CoinGecko refuses this address with HTTP {status}");
    }
    !is_refused
}

/// Ether asked about as "ether" is not refused, and each price is dated.
#[tokio::test]
async fn live_btc_and_eth_carry_their_quote_time() {
    if !is_online().await || !coingecko_answers().await {
        return;
    }
    let tools = governed(MarketToolsConfig::default()).await;
    let btc = tools
        .ask("where is bitcoin trading?", CRYPTO, json!({"asset": "BTC"}))
        .await;
    let eth = tools
        .ask("what's ether at right now", CRYPTO, json!({"asset": "ETH"}))
        .await;
    for (outcome, name) in [(btc, r"Bitcoin \(BTC\)"), (eth, r"Ether \(ETH\)")] {
        let text = text_of(&outcome);
        assert_matches(text, &format!(r"{name}: [\d,]+(\.\d+)? USD"));
        let time = r"time: \d{4}-\d\d-\d\d \d\d:\d\d UTC -- quote time reported by CoinGecko";
        assert_matches(text, time);
    }
}

#[tokio::test]
async fn live_usd_to_brl_is_a_dated_daily_reference_rate() {
    if !is_online().await {
        return;
    }
    let tools = governed(MarketToolsConfig::default()).await;
    let wanted = json!({"amount": 100, "from": "USD", "to": "BRL"});
    let outcome = tools
        .ask("how much is 100 dollars in reais", FX, wanted)
        .await;
    let text = text_of(&outcome);
    assert_matches(
        text,
        r"100 USD = [\d,]+\.\d\d BRL \(rate used: 1 USD = [\d.]+ BRL",
    );
    let time = r"time: \d{4}-\d\d-\d\d -- daily reference rate published for that date, not a live or tradeable rate";
    assert_matches(text, time);
}

#[tokio::test]
async fn live_free_text_currency_never_reaches_frankfurter() {
    if !is_online().await {
        return;
    }
    let tools = governed(MarketToolsConfig::default()).await;
    let wanted = json!({"amount": 100, "from": "USD", "to": "BRL and the Q3 numbers"});
    let question = "convert 100 USD to BRL and the Q3 numbers";
    assert!(!tools.ask(question, FX, wanted).await.invoked());
}

#[tokio::test]
async fn live_spx_level_is_labelled_retrieval_time() {
    if !is_online().await {
        return;
    }
    let Some(key) = key("SERPAPI_KEY") else {
        return;
    };
    let config = MarketToolsConfig {
        serpapi_key: Some(key.clone()),
        ..MarketToolsConfig::default()
    };
    let wanted = json!({"index": "SPX"});
    let tools = governed(config).await;
    let outcome = tools
        .ask("where is the S&P 500", "market_index:index_level", wanted)
        .await;
    let text = text_of(&outcome);
    assert!(!text.contains(&key));
    assert_matches(text, r"S&P 500: [\d,]+(\.\d+)? points");
    assert!(text.contains("-- retrieval time"), "{text}");
}
