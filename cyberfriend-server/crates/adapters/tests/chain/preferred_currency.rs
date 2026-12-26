//! The preferred currency: how it is read, converted and shown beside dollars.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use cyberfriend_adapters::{
    chain::{
        clearance::Cleared,
        deployments::DEPLOYMENTS,
        positions::{ChainLending, ChainLiquidity},
        positions_provider::{LIQUIDITY_TOOL, PositionsProvider},
        positions_render::{dollars, render_lending, render_liquidity, usd},
        provider::{WALLET_TOOL, WalletProvider},
        rpc::ChainReader,
        tokens::{BASE, ETHEREUM},
    },
    http::{HttpClient, HttpError, Request, Response},
    market::{
        coingecko::CoinGeckoProvider,
        frankfurter::FrankfurterProvider,
        provider::MarketProvider,
        quotes::{AsOf, Quote, Timing},
        usd_rates::UsdReferenceRates,
    },
    mcp_client::session::ToolSession,
    web::limits::CallBudget,
};
use cyberfriend_core::{
    app::{
        asker::{AskerFacts, answering_with_facts},
        clock::fixed_clock,
        currency::{
            Conversion, PreferredCurrencies, UsdRates, asker_conversion, beside, conversion_to,
            money, rate_note,
        },
        egress::{CHAIN_BALANCES_PROVIDER, ISO_4217_CODES, authorized},
        language::Language,
        routing::{FactAction, FactIntent, fact_intent},
    },
    domain::{
        currency::{currency_code, supported, supported_codes},
        identity::{PersonRef, Viewer},
    },
    ports::facts::{
        FactKind, FactStore, PersonFactEraser, PersonalFact, PersonalFacts, StoredFact,
    },
    pydecimal::{PyDecimal, dec},
};
use serde_json::json;

use crate::{
    activity_rows::{AUSDC, AWETH, DEBT_USDC, WALLET, base_week},
    defi_positions::{OWNER, asset, position},
    support::{
        Client, FakeChain, ManualClock, Sent, USDC, V3Position, WETH, arguments, clearance, client,
        unlimited,
    },
    wallet_activity::render_week,
    wallet_balances::{FIVE_USDC, ONE_ETHER, Priced, rpc},
};

const EN: Language = Language::English;
const PT: Language = Language::Portuguese;

fn reais(language: Language) -> Conversion {
    Conversion {
        currency: supported("BRL").unwrap(),
        rate: dec("5.46"),
        language,
    }
}

/// `UsdRates` answering one rate, or none, and noting the asks.
struct FixedRates {
    rate: Option<PyDecimal>,
    asked: Mutex<Vec<String>>,
}

impl FixedRates {
    fn new(rate: Option<PyDecimal>) -> Self {
        Self {
            rate,
            asked: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl UsdRates for FixedRates {
    async fn usd_to(&self, code: &str) -> Option<PyDecimal> {
        self.asked.lock().unwrap().push(code.into());
        self.rate.clone()
    }
}

/// `answer`, for somebody who prefers reais.
async fn in_reais<F: Future>(answer: F) -> F::Output {
    let facts = AskerFacts {
        preferred_currency: Some("BRL".into()),
        ..AskerFacts::new(PersonRef::new("discord", 1))
    };
    answering_with_facts(Some(facts), answer).await
}

fn rates(rate: Option<&str>) -> Arc<FixedRates> {
    Arc::new(FixedRates::new(rate.map(dec)))
}

// --- the vocabulary ---------------------------------------------------------------

#[test]
fn a_currency_is_read_from_its_name_in_either_language() {
    for (said, code) in [
        ("reais", "BRL"),
        ("o real brasileiro", "BRL"),
        ("Real Brasileiro", "BRL"),
        ("BRL", "BRL"),
        ("brl", "BRL"),
        ("euros", "EUR"),
        ("o euro", "EUR"),
        ("libra", "GBP"),
        ("pound sterling", "GBP"),
        ("iene", "JPY"),
        ("yen", "JPY"),
        ("dólares", "USD"),
        ("peso mexicano", "MXN"),
        ("franco suíço", "CHF"),
    ] {
        assert_eq!(currency_code(said), Some(code), "{said}");
    }
}

#[test]
fn a_currency_the_source_does_not_publish_is_not_a_code() {
    for said in [
        "peso argentino",
        "dogecoin",
        "bitcoin",
        "ARS",
        "reais e sou dev",
    ] {
        assert_eq!(currency_code(said), None, "{said}");
    }
}

// --- writing a figure -----------------------------------------------------------------

#[test]
fn a_figure_is_written_as_its_reader_writes_it() {
    for (value, code, language, shown) in [
        ("345120", "BRL", PT, "R$ 345.120,00"),
        ("345120", "BRL", EN, "R$345,120.00"),
        ("1234.5", "EUR", PT, "€ 1.234,50"),
        ("1234.567", "JPY", EN, "¥1,235"),
        ("1234.5", "CHF", EN, "CHF 1,234.50"),
        ("1234.5", "CHF", PT, "CHF 1.234,50"),
    ] {
        assert_eq!(
            money(&dec(value), supported(code).unwrap(), language),
            shown
        );
    }
}

#[test]
fn a_dollar_figure_gets_the_converted_one_beside_it() {
    let (hundred, reais) = (dec("100"), reais(PT));
    assert_eq!(usd(Some(&hundred), Some(&reais)), " ≈ $100.00 (R$ 546,00)");
    assert_eq!(dollars(&hundred, Some(&reais)), "$100.00 (R$ 546,00)");
    assert_eq!(usd(Some(&hundred), None), " ≈ $100.00");
    assert_eq!(beside(None, &hundred), "");
    assert_eq!(
        rate_note(Some(&reais)),
        "_BRL pela taxa de referência diária: 1 USD = 5,4600 BRL (Frankfurter/BCE)._"
    );
}

// --- the conversion -----------------------------------------------------------------------

#[tokio::test]
async fn dollars_as_the_preference_add_nothing_and_read_no_rate() {
    let rates = FixedRates::new(Some(dec("5.46")));
    for code in [Some("USD"), None] {
        assert!(conversion_to(code, Some(&rates), EN).await.is_none());
    }
    assert!(rates.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_rate_means_no_second_figure() {
    let rates = FixedRates::new(None);
    assert!(conversion_to(Some("BRL"), Some(&rates), PT).await.is_none());
}

// --- the rate -------------------------------------------------------------------------------

/// Without a cache of its own, so that what is reused is the rate's.
fn frankfurter(client: Client) -> FrankfurterProvider {
    FrankfurterProvider::new(client)
        .with_ttl(Duration::ZERO)
        .with_limiter(unlimited())
}

fn rates_answer(sent: &Sent, status: u16) -> Arc<FrankfurterProvider> {
    let body = json!({"base": "USD", "date": "2026-09-01", "rates": {"BRL": 5.46}});
    let answer = client(move |_| Ok(Response::json(status, &body)));
    Arc::new(frankfurter(sent.recording(answer)))
}

#[tokio::test]
async fn one_rate_is_read_and_then_served_from_the_cache() {
    let (sent, clock) = (Sent::default(), ManualClock::default());
    let ten_minutes = Duration::from_secs(600);
    let rates = UsdReferenceRates::with(rates_answer(&sent, 200), ten_minutes, clock.read());

    assert_eq!(rates.usd_to("BRL").await, Some(dec("5.46")));
    assert_eq!(rates.usd_to("BRL").await, Some(dec("5.46")));
    let [request] = <[_; 1]>::try_from(sent.all()).unwrap();
    assert_eq!(request.host(), "api.frankfurter.dev");
    assert_eq!(
        request.url.query(),
        Some("from=USD&to=BRL"),
        "two codes, no amount"
    );

    clock.advance(601);
    assert_eq!(rates.usd_to("BRL").await, Some(dec("5.46")));
    assert_eq!(sent.len(), 2, "an expired rate is read again, never reused");
}

#[tokio::test]
async fn a_failing_rate_source_is_no_rate_and_no_exception() {
    let rates = UsdReferenceRates::new(rates_answer(&Sent::default(), 503));
    assert_eq!(rates.usd_to("BRL").await, None);
}

#[tokio::test]
async fn only_a_supported_code_ever_leaves() {
    let sent = Sent::default();
    let rates = UsdReferenceRates::new(rates_answer(&sent, 200));
    assert_eq!(rates.usd_to("ARS").await, None);
    assert_eq!(rates.usd_to("USD").await, None);
    assert_eq!(sent.len(), 0);
}

// --- every dollar figure the chain tools render ------------------------------------------------

#[test]
fn a_liquidity_position_values_holdings_and_fees_in_both() {
    let chain = ChainLiquidity {
        positions: vec![position()],
        ..ChainLiquidity::new(BASE)
    };
    let text = render_liquidity(OWNER, &[chain], Some(&reais(EN)));
    assert!(text.contains("≈ $5,400.00 (R$29,484.00)"), "{text}");
    assert!(text.contains("Uncollected: 0.01 WETH + 5 USDC ≈ $32.00 (R$174.72)"));
}

#[test]
fn an_aave_account_values_totals_and_assets_in_both() {
    let chain = ChainLending {
        collateral_usd: dec("1000"),
        debt_usd: dec("400"),
        health_factor: Some(dec("2")),
        assets: vec![
            asset("WETH", "1", "0", "2000"),
            asset("USDC", "0", "400", "1"),
        ],
        ..ChainLending::new(BASE)
    };
    let text = render_lending(OWNER, &[chain], Some(&reais(EN)));
    let totals = "Collateral $1,000.00 (R$5,460.00) · Debt $400.00 (R$2,184.00)";
    assert!(text.contains(totals), "{text}");
    assert!(text.contains("1 WETH ≈ $2,000.00 (R$10,920.00)"));
    assert!(text.contains("400 USDC ≈ $400.00 (R$2,184.00)"));
}

// --- a slow rate host is not waited on ------------------------------------------------------------

#[tokio::test]
async fn a_hanging_rate_host_is_given_up_on_within_the_timeout() {
    struct Hanging;

    #[async_trait::async_trait]
    impl HttpClient for Hanging {
        async fn send(&self, _: Request) -> Result<Response, HttpError> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Response::new(200, ""))
        }
    }

    let provider = frankfurter(Arc::new(Hanging)).with_timeout(Duration::from_millis(50));
    let rates = UsdReferenceRates::new(Arc::new(provider));
    let asked = tokio::time::timeout(Duration::from_secs(2), rates.usd_to("BRL")).await;
    assert_eq!(asked, Ok(None));
}

#[test]
fn every_supported_code_is_an_iso_code_the_fx_tool_accepts() {
    for code in supported_codes() {
        assert!(ISO_4217_CODES.contains(code), "{code}");
    }
}

// --- the crypto price ------------------------------------------------------------------------

const BITCOIN: &str = "Bitcoin (BTC): 63,210 USD";

async fn annotated(rates: Arc<FixedRates>) -> String {
    let nowhere = client(|request| panic!("{request:?}"));
    let provider = CoinGeckoProvider::new(nowhere, "").with_rates(rates);
    let quote = Quote {
        instrument: "Bitcoin (BTC)".into(),
        value: dec("63210"),
        unit: "USD".into(),
        source: "CoinGecko",
        url: String::new(),
        timing: Timing::QuoteTime,
        as_of: AsOf::Moment("2026-09-18T10:00:00Z".parse().unwrap()),
        stale: false,
    };
    let question = "qual o preço do bitcoin?";
    in_reais(provider.annotate(BITCOIN.into(), &quote, question)).await
}

#[tokio::test]
async fn the_crypto_price_carries_the_converted_figure_itself() {
    let shown = annotated(rates(Some("5.46"))).await;
    let expected = format!(
        "{BITCOIN} (R$ 345.126,60)\n\
         _BRL pela taxa de referência diária: 1 USD = 5,4600 BRL (Frankfurter/BCE)._"
    );
    assert_eq!(shown, expected);
}

#[tokio::test]
async fn without_a_rate_the_crypto_price_is_in_dollars_only() {
    assert_eq!(annotated(rates(None)).await, BITCOIN);
}

// --- the wallet tools ---------------------------------------------------------------------------

#[test]
fn wallet_activity_values_each_line_in_both_and_names_the_rate() {
    let text = render_week(EN, true, Some(&reais(EN)));
    assert!(
        text.contains("Aave: supplied 0.0222090 ETH (≈ $88.84 · R$485.04)"),
        "{text}"
    );
    let rate = "_BRL at the daily reference rate: 1 USD = 5.4600 BRL (Frankfurter/ECB)._";
    assert!(text.ends_with(rate), "{text}");
}

#[tokio::test]
async fn wallet_balances_value_native_and_pegged_tokens_in_both() {
    const ADDRESS: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
    let rates = rates(Some("5.46"));
    let reader = ChainReader::new(ETHEREUM, "key", rpc(&[ONE_ETHER, FIVE_USDC]));
    let provider = WalletProvider::new(vec![reader], CallBudget::new(3).unwrap())
        .unwrap()
        .with_prices(Some(Arc::new(Priced)))
        .with_rates(Some(rates.clone()));
    let question = format!("what does {ADDRESS} hold?");
    let cleared = clearance(CHAIN_BALANCES_PROVIDER, ADDRESS, &question);
    let address = arguments(json!({"address": ADDRESS}));
    let dispatched = authorized(cleared, provider.call_tool(WALLET_TOOL, &address));

    let text = in_reais(dispatched).await.unwrap().text;

    for shown in [
        "1.000000 ETH (~$2,000.00 · R$10,920.00 at 2026-09-18T10:00Z)",
        "5.000000 USDC (~$5.00 · R$27.30)",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(
        text.ends_with("1 USD = 5.4600 BRL (Frankfurter/ECB)._"),
        "{text}"
    );
    assert_eq!(*rates.asked.lock().unwrap(), ["BRL"]);
}

/// One wallet's chains, all holding the same, and Base's explorer knowing of a week of activity.
fn positions(chain: fn(&mut FakeChain), rates: Arc<FixedRates>) -> PositionsProvider {
    let chains = DEPLOYMENTS.map(|deployment| {
        let mut fake = FakeChain::new(deployment);
        fake.prices.insert(WETH, dec("4000"));
        fake.prices.insert(USDC, dec("1"));
        chain(&mut fake);
        (format!("{}.infura.io", deployment.chain.infura_host), fake)
    });
    let everywhere = client(move |request| {
        if let Some((_, chain)) = chains.iter().find(|(host, _)| host == request.host()) {
            return Ok(chain.handle(request));
        }
        let filters = request.url.path().ends_with("/advanced-filters");
        let items = match request.host() {
            "base.blockscout.com" if filters => json!(base_week()),
            _ => json!([]),
        };
        let page = json!({"items": items, "next_page_params": null});
        Ok(Response::json(200, &page))
    });
    let budget = CallBudget::new(3).unwrap();
    PositionsProvider::new(&DEPLOYMENTS, "key", everywhere, budget)
        .unwrap()
        .with_limiter(unlimited())
        .with_clock(fixed_clock("2026-09-24T14:05:00Z".parse().unwrap()))
        .with_rates(Some(rates))
}

#[tokio::test]
async fn a_positions_answer_carries_both_figures_and_one_footnote() {
    const POOL: &str = "0xdddddddddddddddddddddddddddddddddddddddd";
    let rates = rates(Some("5.46"));
    let provider = positions(
        |chain| {
            let open = V3Position {
                owner: OWNER,
                pool: POOL,
                tick_lower: -20,
                tick_upper: 20,
                liquidity: 10_u128.pow(18),
            };
            chain.v3.insert(1, open);
            chain.ticks.insert(POOL.into(), 0);
        },
        rates.clone(),
    );

    let text = in_reais(provider.report(LIQUIDITY_TOOL, OWNER, "show my pools")).await;

    let valued: Vec<_> = text.lines().filter(|line| line.contains("≈ $")).collect();
    assert!(valued.len() >= DEPLOYMENTS.len(), "{text}");
    assert!(valued.iter().all(|line| line.contains("(R$")), "{text}");
    let footnotes = text.matches("1 USD = 5.4600 BRL").count();
    assert_eq!(footnotes, 1, "the rate once, for the whole answer");
    assert_eq!(*rates.asked.lock().unwrap(), ["BRL"]);
}

fn asked(address: &str, question: &str) -> Cleared {
    Cleared {
        addresses: vec![address.into()],
        question: question.into(),
        private: true,
    }
}

/// Detected as neither language; the renderer settles on Portuguese. Everything from the explorer's
/// rows and Aave's tokens to the words is real here.
#[tokio::test]
async fn activity_is_converted_in_the_language_the_answer_is_written_in() {
    let provider = positions(
        |chain| {
            chain.wrappers.insert(WETH, (AWETH, DEBT_USDC));
            chain.wrappers.insert(USDC, (AUSDC, DEBT_USDC));
        },
        rates(Some("5.46")),
    );
    let question = format!("movimentacoes {WALLET}");

    let text = in_reais(provider.activity(&asked(WALLET, &question)))
        .await
        .unwrap();

    assert!(text.contains("(≈ US$ 88,84 · R$ 485,04)"), "{text}");
    assert!(
        text.contains("_BRL pela taxa de referência diária: 1 USD = 5,4600 BRL"),
        "{text}"
    );
}

/// Regression: "e no total?" is detected as neither language, and the dollars came out in Portuguese
/// beside reais and a footnote in English.
#[tokio::test]
async fn a_portfolio_follow_up_is_converted_in_the_answers_language() {
    let provider = positions(
        |chain| {
            if chain.deployment.chain.key == "base" {
                chain.balances.insert((USDC, OWNER), dec("1000"));
            }
        },
        rates(Some("5.46")),
    );

    let text = in_reais(provider.portfolio(&asked(OWNER, "e no total?"))).await;

    assert!(text.contains("US$ 1.000,00 (R$ 5.460,00)"), "{text}");
    assert!(
        text.contains("_BRL pela taxa de referência diária: 1 USD = 5,4600 BRL"),
        "{text}"
    );
    assert!(!text.contains("daily reference rate"));
}

// --- recognising the statement ----------------------------------------------------------------

const CURRENCY: FactKind = FactKind::PreferredCurrency;

fn is_currency(intent: &FactIntent) -> bool {
    intent.kind == Some(CURRENCY) || intent.sets.iter().any(|(kind, _)| *kind == CURRENCY)
}

fn assert_stated(text: &str, value: &str) {
    let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
    let found = (intent.action, intent.kind, intent.value.as_deref());
    assert_eq!(
        found,
        (FactAction::Set, Some(CURRENCY), Some(value)),
        "{text}"
    );
}

/// The facts of an introduction, sorted.
fn introduced(text: &str) -> Vec<(FactKind, String)> {
    let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
    assert_eq!(intent.action, FactAction::SetMany, "{text}");
    sorted(intent.sets)
}

fn sorted(mut facts: Vec<(FactKind, String)>) -> Vec<(FactKind, String)> {
    facts.sort_by_key(|(kind, _)| kind.as_str());
    facts
}

#[test]
fn a_preferred_currency_is_recognised() {
    for (text, value) in [
        ("prefiro ver em reais", "reais"),
        ("minha moeda é o real brasileiro", "o real brasileiro"),
        ("my currency is euro", "euro"),
        ("moeda preferida: BRL", "BRL"),
        ("I prefer to see prices in euros", "euros"),
        ("change my currency to yen", "yen"),
        ("minha moeda preferida é euro, por favor", "euro"),
    ] {
        assert_stated(text, value);
    }
}

#[test]
fn a_currency_inside_an_introduction_is_one_of_its_facts() {
    let facts = introduced("Oi, me chamo Leo, moro no Brasil e uso reais");
    assert!(facts.contains(&(CURRENCY, "reais".into())));
    assert!(facts.contains(&(FactKind::PreferredName, "Leo".into())));
}

#[test]
fn words_near_a_currency_are_not_a_preference() {
    for text in [
        "uso o discord",
        "prefiro ver em português",
        "quanto é 100 dólares em reais?",
        "qual o preço do bitcoin?",
    ] {
        assert!(
            !fact_intent(text).is_some_and(|i| is_currency(&i)),
            "{text}"
        );
    }
}

#[test]
fn the_currency_can_be_asked_for_and_forgotten() {
    for (text, action) in [
        ("esqueça minha moeda", FactAction::Forget),
        ("forget my currency", FactAction::Forget),
        ("qual a minha moeda?", FactAction::Show),
        ("what's my currency?", FactAction::Show),
    ] {
        let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(
            (intent.action, intent.kind),
            (action, Some(CURRENCY)),
            "{text}"
        );
    }
}

/// Regression: "I use PHP" was stored as the Philippine peso, and "eu uso bitcoin" answered with the
/// refusal meant for a currency.
#[test]
fn use_with_a_code_or_a_coin_is_not_a_currency_preference() {
    for text in [
        "I use PHP",
        "eu uso PHP",
        "i use CAD",
        "uso CAD",
        "I use TRY",
        "eu uso bitcoin",
        "i use ethereum",
        "uso ether",
    ] {
        assert!(
            !fact_intent(text).is_some_and(|i| is_currency(&i)),
            "{text}"
        );
    }
}

#[test]
fn an_introduction_that_uses_a_code_or_a_coin_saves_no_currency() {
    for text in [
        "Hi, my name is Leo and I use PHP",
        "Oi, me chamo Leo e uso ethereum",
    ] {
        let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
        assert!(!is_currency(&intent), "{text}");
    }
}

#[test]
fn codes_and_coins_are_still_read_where_only_money_is_meant() {
    for (text, value) in [
        ("prefiro ver em BRL", "BRL"),
        ("show me prices in EUR", "EUR"),
        ("minha moeda é bitcoin", "bitcoin"),
    ] {
        let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(
            (intent.kind, intent.value.as_deref()),
            (Some(CURRENCY), Some(value)),
            "{text}"
        );
    }
}

/// Regression: the currency was dropped silently when anything followed it, while the other facts
/// were saved and confirmed.
#[test]
fn a_loose_currency_clause_may_run_on_inside_an_introduction() {
    let name = || (FactKind::PreferredName, "Leo".to_owned());
    let home = (FactKind::HomeAddress, "Brasil".to_owned());
    for (text, mut expected) in [
        (
            "Oi, me chamo Leo, moro no Brasil e uso reais. Qual o preço do bitcoin?",
            vec![name(), home],
        ),
        ("Oi, me chamo Leo e uso reais no dia a dia", vec![name()]),
    ] {
        expected.push((CURRENCY, "reais".into()));
        assert_eq!(introduced(text), sorted(expected), "{text}");
    }
}

#[test]
fn moeda_preferida_starts_a_clause_of_its_own() {
    let expected = vec![
        (FactKind::PreferredName, "Leo".into()),
        (CURRENCY, "BRL".into()),
    ];
    let found = introduced("Oi, me chamo Leo, moeda preferida: BRL");
    assert_eq!(found, sorted(expected));
}

#[test]
fn alone_a_loose_statement_must_end_at_the_currency() {
    assert_eq!(fact_intent("uso reais para pagar o aluguel"), None);
}

// --- whose preference ---------------------------------------------------------------------------

#[tokio::test]
async fn the_askers_preference_comes_from_their_facts_for_this_answer() {
    let rates = rates(Some("5.46"));
    let question = "qual o preço do bitcoin?";
    assert_eq!(
        asker_conversion(Some(rates.as_ref()), question, None).await,
        None
    );

    let conversion = in_reais(asker_conversion(Some(rates.as_ref()), question, None)).await;

    assert_eq!(conversion, Some(reais(PT)));
    assert_eq!(*rates.asked.lock().unwrap(), ["BRL"]);
}

/// One person, who prefers reais.
struct OnePreference(PersonRef);

#[async_trait::async_trait]
impl PersonFactEraser for OnePreference {
    async fn forget_all_facts(&self, _person: &PersonRef) -> anyhow::Result<u64> {
        anyhow::bail!("read only")
    }
}

#[async_trait::async_trait]
impl FactStore for OnePreference {
    async fn set_fact(&self, _person: &PersonRef, _fact: &PersonalFact) -> anyhow::Result<bool> {
        anyhow::bail!("read only")
    }

    async fn facts_of(&self, viewer: &Viewer) -> anyhow::Result<PersonalFacts> {
        let stored = StoredFact {
            fact: PersonalFact::new(CURRENCY, "BRL")?,
            updated_at: chrono::DateTime::UNIX_EPOCH,
        };
        let is_theirs = viewer.person == self.0;
        Ok(PersonalFacts {
            facts: is_theirs.then_some(stored).into_iter().collect(),
        })
    }

    async fn forget_fact(
        &self,
        _person: &PersonRef,
        _kind: FactKind,
        _value: Option<&str>,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("read only")
    }
}

#[tokio::test]
async fn an_alert_owner_is_priced_from_their_stored_preference() {
    let owner = PersonRef::new("discord", 7);
    let store = Arc::new(OnePreference(owner.clone()));
    let currencies = PreferredCurrencies::new(store, rates(Some("5.46")));

    assert_eq!(currencies.conversion_for(&owner, PT).await, Some(reais(PT)));
    let other = PersonRef::new("discord", 8);
    assert_eq!(currencies.conversion_for(&other, PT).await, None);
}
