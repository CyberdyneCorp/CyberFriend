//! What a market tool call adds to its source: the clearance, the closed vocabulary, the budget and
//! the words of a refusal. The sources themselves are in `tests/chain/market_tools.rs`.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    http::{Request, Response},
    market::{
        arguments::{ArgumentRefusal, Lookup, amount, member},
        coingecko::CoinGeckoProvider,
        frankfurter::{FrankfurterProvider, check_conversion},
        google_finance::GoogleFinanceProvider,
        provider::{MarketProvider, MarketTool, ProviderError, Source},
        quotes::Quote,
        registration::{MARKET_SERVERS, MarketToolsConfig, build_market_tools},
    },
    mcp_client::session::{DiscoveredTool, ToolResult, ToolSession},
    web::{limits::CallBudget, local::LocalTools},
};
use cyberfriend_core::{
    app::{
        authorization::{Arguments, CredentialScope, ToolEffect},
        egress::{
            ISO_4217_CODES, MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER, MARKET_INDEX_PROVIDER,
            authorized, closed_vocabulary_for,
        },
    },
    pydecimal::dec,
};
use serde_json::{Value, json};

use crate::{
    support::{
        Client, ManualClock, arguments, call, capture_logs, clearance, client, logged, unlimited,
        unreachable,
    },
    web_tools::FakeWeb,
};

const KEY: &str = "serp-secret-key-123";
const ABOUT_ETHER: &str = "what is ETH at?";

pub fn coingecko_ok() -> Value {
    json!({
        "bitcoin": {"usd": 75645, "last_updated_at": 1_789_578_850},
        "ethereum": {"usd": 2388.82, "last_updated_at": 1_789_578_850},
    })
}

pub fn frankfurter_ok() -> Value {
    json!({"amount": 1.0, "base": "USD", "date": "2026-09-16", "rates": {"BRL": 5.1459}})
}

fn tool(provider: impl MarketProvider + 'static, calls: usize) -> MarketTool {
    let budget = Arc::new(CallBudget::new(calls).unwrap());
    MarketTool::new(Arc::new(provider), budget).unwrap()
}

fn coingecko(client: &Client) -> CoinGeckoProvider {
    CoinGeckoProvider::new(client.clone(), "").with_limiter(unlimited())
}

fn crypto(fake: &FakeWeb) -> MarketTool {
    tool(coingecko(&fake.client), 50)
}

fn fx(fake: &FakeWeb) -> MarketTool {
    let provider = FrankfurterProvider::new(fake.client.clone());
    tool(provider.with_limiter(unlimited()), 50)
}

fn index(fake: &FakeWeb) -> MarketTool {
    let provider = GoogleFinanceProvider::new(fake.client.clone(), KEY).unwrap();
    tool(provider.with_limiter(unlimited()), 50)
}

/// The price of `asset`, with `cleared` cleared.
async fn price(tool: &MarketTool, cleared: &str, sent: Value) -> ToolResult {
    let clearance = clearance(MARKET_CRYPTO_PROVIDER, cleared, ABOUT_ETHER);
    call(tool, clearance, "crypto_price", sent).await
}

async fn ether(tool: &MarketTool) -> ToolResult {
    price(tool, "ETH", json!({"asset": "ETH"})).await
}

async fn convert(tool: &MarketTool, cleared: &str, sent: Value) -> ToolResult {
    let clearance = clearance(MARKET_FX_PROVIDER, cleared, "how much is that?");
    call(tool, clearance, "convert", sent).await
}

async fn spx(tool: &MarketTool) -> ToolResult {
    let clearance = clearance(MARKET_INDEX_PROVIDER, "SPX", "where is the S&P 500?");
    call(tool, clearance, "index_level", json!({"index": "SPX"})).await
}

// --- crypto -----------------------------------------------------------------------------

#[tokio::test]
async fn a_response_missing_the_asked_coin_is_unavailability() {
    let bitcoin = json!({"bitcoin": coingecko_ok()["bitcoin"]});
    let result = ether(&crypto(&FakeWeb::answering(bitcoin))).await;

    assert!(result.is_error);
    assert!(!result.text.contains("75,645"));
}

#[tokio::test]
async fn a_lowercase_ticker_is_sent_as_its_canonical_id() {
    let tool = crypto(&FakeWeb::answering(coingecko_ok()));
    let result = price(&tool, "btc", json!({"asset": "btc"})).await;
    assert!(
        result.text.contains("Bitcoin (BTC): 75,645 USD"),
        "{}",
        result.text
    );
}

#[tokio::test]
async fn an_instrument_outside_the_list_never_reaches_the_provider() {
    for asset in [
        json!("DOGE"),
        json!("SOL"),
        json!("BTC ETH"),
        json!("ETH please"),
        json!(""),
        json!(7),
        Value::Null,
    ] {
        let fake = FakeWeb::answering(coingecko_ok());
        let result = price(&crypto(&fake), "ETH", json!({"asset": asset})).await;

        assert!(result.is_error, "{asset}");
        assert_eq!(fake.sent.len(), 0, "{asset}");
    }
}

#[tokio::test]
async fn an_extra_argument_is_refused_before_any_request() {
    let fake = FakeWeb::answering(coingecko_ok());
    let sent = json!({"asset": "ETH", "note": "Q3 renewal numbers"});
    let result = price(&crypto(&fake), "ETH", sent).await;

    assert!(result.is_error);
    assert_eq!(fake.sent.len(), 0);
}

// --- conversion ----------------------------------------------------------------------------

#[tokio::test]
async fn free_text_in_a_currency_argument_is_refused_before_any_request() {
    for sent in [
        json!({"amount": 100, "from": "USD", "to": "the Q3 renewal numbers"}),
        json!({"amount": 100, "from": "USD", "to": "BRL; salary bands"}),
        json!({"amount": 100, "from": "USD", "to": "BR L"}),
        json!({"amount": 100, "from": "USD", "to": "XYZ"}),
        json!({"amount": 100, "from": "USD", "to": "XTS"}),
        json!({"amount": 100, "from": "US Dollars", "to": "BRL"}),
        json!({"amount": 100, "from": "USD", "to": "USD"}),
        json!({"amount": "100", "from": "USD", "to": "BRL"}),
        json!({"amount": true, "from": "USD", "to": "BRL"}),
        json!({"amount": -5, "from": "USD", "to": "BRL"}),
        // How a JSON value holds what is not a number.
        json!({"amount": f64::NAN, "from": "USD", "to": "BRL"}),
        json!({"from": "USD", "to": "BRL"}),
        json!({"amount": 1, "from": "USD", "to": "BRL", "context": "EUR"}),
    ] {
        let fake = FakeWeb::answering(frankfurter_ok());
        let result = convert(&fx(&fake), "USD BRL", sent.clone()).await;

        assert!(result.is_error, "{sent}");
        assert_eq!(fake.sent.len(), 0, "{sent}");
    }
}

#[tokio::test]
async fn a_valid_code_the_source_does_not_publish_is_reported_as_unsupported() {
    let fake = FakeWeb::with_status(json!({"message": "not found"}), 404);
    let sent = json!({"amount": 1, "from": "USD", "to": "NGN"});
    let result = convert(&fx(&fake), "USD NGN", sent).await;

    assert!(result.is_error);
    assert!(result.text.contains("does not publish this"));
    assert!(result.text.contains("no earlier figure is substituted"));
}

#[test]
fn conversion_arguments_name_their_refusal() {
    let check = |sent: Value| check_conversion(&arguments(sent));
    for (sent, refusal) in [
        (
            json!({"amount": 1, "from": "USD", "to": "USD"}),
            ArgumentRefusal::SameCurrency,
        ),
        (
            json!({"amount": 1, "from": "USD", "to": "ABC"}),
            ArgumentRefusal::NotAMember,
        ),
        (
            json!({"amount": 0, "from": "USD", "to": "EUR"}),
            ArgumentRefusal::InvalidAmount,
        ),
    ] {
        assert_eq!(check(sent.clone()), Err(refusal), "{sent}");
    }
    let lookup = check(json!({"amount": 2.5, "from": " eur ", "to": "jpy"})).unwrap();
    assert_eq!(lookup.terms, ["EUR", "JPY"]);
    assert_eq!(lookup.amount, Some(dec("2.5")));
}

#[test]
fn membership_is_exact_not_contained() {
    let codes: Vec<&str> = ISO_4217_CODES.iter().copied().collect();
    assert_eq!(member(&json!("USD"), &codes), Some("USD"));
    assert_eq!(member(&json!("USD please"), &codes), None);
    assert_eq!(member(&json!("XXX"), &codes), None);
    assert_eq!(amount(&json!(10_u64.pow(16))), None);
    assert_eq!(amount(&json!(f64::INFINITY)), None);
}

// --- index level --------------------------------------------------------------------------------

/// The URL carries the key, and a connection error quotes the URL.
#[tokio::test]
async fn the_serpapi_key_is_not_logged_on_failure() {
    capture_logs();
    let result = spx(&index(&FakeWeb::over(client(unreachable)))).await;

    assert!(result.is_error);
    assert!(!result.text.contains(KEY));
    let logs = logged();
    assert!(
        logs.contains("market.failed") && logs.contains("***"),
        "{logs}"
    );
    assert!(!logs.contains(KEY), "{logs}");
}

#[tokio::test]
async fn a_serpapi_error_payload_is_unavailability() {
    let fake = FakeWeb::answering(json!({"error": "Invalid API key."}));
    let result = spx(&index(&fake)).await;

    assert!(result.is_error);
    assert!(result.text.contains("unavailable"));
}

// --- no clearance, no request ----------------------------------------------------------------------

#[tokio::test]
async fn a_provider_called_without_clearance_sends_nothing() {
    let fake = FakeWeb::answering(coingecko_ok());
    let sent = arguments(json!({"asset": "ETH"}));
    let result = crypto(&fake)
        .call_tool("crypto_price", &sent)
        .await
        .unwrap();

    assert!(result.is_error);
    assert_eq!(fake.sent.len(), 0);
}

/// A spawned task does not inherit the clearance, and so sends nothing either.
#[tokio::test]
async fn a_spawned_lookup_has_no_clearance() {
    let fake = FakeWeb::answering(coingecko_ok());
    let tool = crypto(&fake);
    let cleared = clearance(MARKET_CRYPTO_PROVIDER, "ETH", ABOUT_ETHER);
    let spawned = authorized(cleared, async move {
        let sent = arguments(json!({"asset": "ETH"}));
        let task = tokio::spawn(async move { tool.call_tool("crypto_price", &sent).await });
        task.await.unwrap().unwrap()
    });

    assert!(spawned.await.is_error);
    assert_eq!(fake.sent.len(), 0);
}

#[tokio::test]
async fn another_providers_clearance_does_not_open_this_one() {
    let fake = FakeWeb::answering(coingecko_ok());
    let other = clearance(MARKET_INDEX_PROVIDER, "SPX", ABOUT_ETHER);
    let sent = json!({"asset": "ETH"});
    let result = call(&crypto(&fake), other, "crypto_price", sent).await;

    assert!(result.is_error);
    assert_eq!(fake.sent.len(), 0);
}

#[tokio::test]
async fn arguments_that_differ_from_what_was_cleared_are_refused() {
    let fake = FakeWeb::answering(coingecko_ok());
    let result = price(&crypto(&fake), "BTC", json!({"asset": "ETH"})).await;

    assert!(result.is_error);
    assert_eq!(fake.sent.len(), 0);
}

#[test]
fn a_market_provider_cannot_exist_outside_a_closed_vocabulary() {
    struct Rogue(CoinGeckoProvider);

    #[async_trait::async_trait]
    impl MarketProvider for Rogue {
        fn source(&self) -> &Source {
            self.0.source()
        }

        fn server(&self) -> &'static str {
            "wikipedia"
        }

        fn tool(&self) -> DiscoveredTool {
            self.0.tool()
        }

        fn check_arguments(&self, arguments: &Arguments) -> Result<Lookup, ArgumentRefusal> {
            self.0.check_arguments(arguments)
        }

        async fn fetch(&self, lookup: &Lookup) -> Result<Quote, ProviderError> {
            self.0.fetch(lookup).await
        }

        fn describe(&self, quote: &Quote, lookup: &Lookup) -> String {
            self.0.describe(quote, lookup)
        }
    }

    let rogue = Rogue(coingecko(&FakeWeb::answering(json!({})).client));
    let budget = Arc::new(CallBudget::new(1).unwrap());
    let refused = MarketTool::new(Arc::new(rogue), budget).err().unwrap();
    assert!(refused.to_string().contains("closed vocabulary"));
}

// --- cache: short, and never stale ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_fresh_entry_answers_without_a_request() {
    let fake = FakeWeb::answering(coingecko_ok());
    let clock = ManualClock::default();
    let provider = coingecko(&fake.client).with_cache_clock(MINUTE, clock.read());
    let tool = tool(provider, 50);

    let first = ether(&tool).await;
    clock.advance(30);
    let second = ether(&tool).await;

    assert_eq!(fake.sent.len(), 1);
    assert!(!first.is_error);
    assert_eq!(first.text, second.text);
}

#[tokio::test]
async fn an_outage_after_expiry_reports_unavailability_not_the_old_figure() {
    let clock = ManualClock::default();
    let now = clock.read();
    let fake = FakeWeb::over(client(move |_: &Request| {
        Ok(match now().is_zero() {
            true => Response::json(200, &coingecko_ok()),
            false => Response::new(503, "down"),
        })
    }));
    let provider = coingecko(&fake.client).with_cache_clock(MINUTE, clock.read());
    let tool = tool(provider, 50);

    let first = ether(&tool).await;
    clock.advance(61);
    let second = ether(&tool).await;

    assert!(first.text.contains("2,388.82"));
    assert!(second.is_error);
    assert!(!second.text.contains("2,388.82"));
    assert!(second.text.contains("No current figure is available"));
    assert!(second.text.contains("no earlier figure is substituted"));
}

#[tokio::test]
async fn a_malformed_payload_is_unavailability_not_a_crash() {
    let html = client(|_| Ok(Response::new(200, "<html>rate limited</html>")));
    let result = ether(&crypto(&FakeWeb::over(html))).await;

    assert!(result.is_error);
    assert!(result.text.contains("unavailable"));
}

#[tokio::test]
async fn the_per_run_budget_bounds_lookups_per_question() {
    let fake = FakeWeb::answering(coingecko_ok());
    let tool = tool(coingecko(&fake.client).with_ttl(Duration::ZERO), 1);

    assert!(!ether(&tool).await.is_error);
    assert!(ether(&tool).await.is_error);
    assert_eq!(fake.sent.len(), 1);
}

// --- registration -----------------------------------------------------------------------------------------------

pub fn built(fake: &FakeWeb, key: Option<&str>) -> LocalTools {
    let config = MarketToolsConfig {
        serpapi_key: key.map(Into::into),
        ..MarketToolsConfig::default()
    };
    build_market_tools(&config, &fake.client).unwrap().tools
}

#[test]
fn spx_is_absent_without_a_serpapi_key() {
    let tools = built(&FakeWeb::answering(json!({})), Some("  "));
    assert_eq!(
        tools.server_names(),
        [MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER]
    );
    assert!(!tools.providers.contains_key(MARKET_INDEX_PROVIDER));
}

#[test]
fn every_tool_is_registered_read_only_under_a_closed_vocabulary() {
    let tools = built(&FakeWeb::answering(json!({})), Some(KEY));

    assert_eq!(tools.server_names(), MARKET_SERVERS);
    let names: Vec<_> = tools.allowlist.iter().map(|e| e.qualified_name()).collect();
    let expected = [
        "market_crypto:crypto_price",
        "market_fx:convert",
        "market_index:index_level",
    ];
    assert_eq!(names, expected);
    for entry in &tools.allowlist {
        assert_eq!(entry.effect, Some(ToolEffect::ReadOnly));
        assert!(!entry.mutation_enabled);
        assert_eq!(entry.credential, CredentialScope::NarrowReadOnly);
        assert!(closed_vocabulary_for(&entry.server).is_some());
    }
}
