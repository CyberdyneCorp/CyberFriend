//! Portfolio totals: the arithmetic, the reads, the clearance and the answer.
//!
//! The figures are reduced from a live read of two real wallets.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use cyberfriend_adapters::{
    chain::{
        aave::ReserveCache,
        abi,
        clearance::{Cleared, Gate, MAX_ADDRESSES},
        deployments::DEPLOYMENTS,
        node::{Node, rate_limited},
        portfolio::{ChainPortfolio, ChainWallet, Held, Section, WalletPortfolio, total},
        portfolio_render::{portfolio_language, render_portfolio},
        positions::{ChainLending, ChainLiquidity, LendingAsset, LiquidityPosition, TokenInfo},
        positions_provider::{PORTFOLIO_TOOL, PositionsProvider},
        provider::{PriceLookup, PricedAsset},
        rpc::ChainReader,
        tokens::{ARBITRUM, BASE, Chain, ETHEREUM, tokens_for},
    },
    http::{Request, Response},
    mcp_client::session::ToolResult,
    web::limits::CallBudget,
};
use cyberfriend_core::{
    app::{
        egress::{DEFI_POSITIONS_PROVIDER, authorized},
        language::Language,
    },
    ports::facts::MAX_WALLETS_PER_KIND,
    pydecimal::{PyDecimal, dec},
};
use serde_json::{Value, json};

use crate::support::{
    AAVE_POOL, AaveReserve, CBBTC, FakeChain, ManualClock, Sent, SharedChain, USDC, WETH,
    authorize, body, clearance, client, decode_aggregate3_call, lock, n, unlimited,
};

const WALLET: &str = "0xdd8ac30cb0a219af4963eab5e30ed065b5e63d68";
const SECOND: &str = "0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0";

fn weth() -> TokenInfo {
    TokenInfo::new(WETH, "WETH", 18)
}

fn usdc() -> TokenInfo {
    TokenInfo::new(USDC, "USDC", 6)
}

fn cbbtc() -> TokenInfo {
    TokenInfo::new(CBBTC, "cbBTC", 8)
}

// --- the arithmetic -------------------------------------------------------------------

fn asset(token: TokenInfo, supplied: &str, borrowed: &str, price: &str) -> LendingAsset {
    LendingAsset {
        token,
        supplied: dec(supplied),
        borrowed: dec(borrowed),
        supply_apy: PyDecimal::zero(),
        borrow_apy: PyDecimal::zero(),
        usd_price: Some(dec(price)),
        collateral: true,
    }
}

fn position(fees0: &str) -> LiquidityPosition {
    LiquidityPosition {
        protocol: "Uniswap v3",
        token_id: n(4_558_452),
        token0: weth(),
        token1: usdc(),
        fee: 500,
        liquidity: n(1),
        tick: 0,
        tick_lower: -10,
        tick_upper: 10,
        price: dec("2000"),
        price_lower: dec("1"),
        price_upper: dec("3000"),
        amount0: dec("1"),
        amount1: dec("1000"),
        fees0: dec(fees0),
        fees1: dec("0"),
        usd0: Some(dec("2000")),
        usd1: Some(dec("1")),
        pool_priced: false,
        pool_ref: String::new(),
    }
}

fn held(symbol: &str, amount: &str, price: Option<&str>) -> Held {
    Held {
        symbol: symbol.into(),
        amount: dec(amount),
        usd_price: price.map(dec),
    }
}

fn empty(chain: Chain) -> ChainPortfolio {
    ChainPortfolio {
        wallet: ChainWallet::new(chain),
        liquidity: ChainLiquidity::new(chain),
        lending: ChainLending::new(chain),
    }
}

fn on_base(
    holdings: Vec<Held>,
    positions: Vec<LiquidityPosition>,
    assets: Vec<LendingAsset>,
) -> ChainPortfolio {
    let mut chain = empty(BASE);
    chain.wallet.holdings = holdings;
    chain.liquidity.positions = positions;
    chain.lending.assets = assets;
    chain
}

fn arbitrum_without_aave() -> ChainPortfolio {
    let mut chain = empty(ARBITRUM);
    chain.lending.unreachable = "timed out".into();
    chain
}

fn wallet(address: &str, chains: Vec<ChainPortfolio>) -> WalletPortfolio {
    WalletPortfolio {
        address: address.into(),
        chains,
    }
}

#[test]
fn the_total_is_wallet_plus_positions_with_fees_plus_the_aave_net() {
    let chain = on_base(
        vec![
            held("ETH", "0.5", Some("2000")),
            held("USDC", "100", Some("1")),
        ],
        vec![position("0.01")],
        vec![asset(weth(), "1", "0", "2000")],
    );
    assert_eq!(chain.fees_usd(), dec("20"));

    let grand = total(&[wallet(WALLET, vec![chain])]);

    // 1,000 + 100 in the wallet; 2,000 + 1,000 in the pool and 20 of fees; 2,000 on Aave.
    assert_eq!(grand.usd, dec("6120"));
    assert!(grand.complete());
}

#[test]
fn a_debt_is_subtracted_and_never_counted_as_an_asset() {
    let assets = vec![
        asset(weth(), "1", "0", "2000"),
        asset(usdc(), "0", "1500", "1"),
    ];
    let chain = on_base(Vec::new(), Vec::new(), assets);
    assert_eq!(chain.lending_net_usd(), dec("500"));
}

/// The account's collateral minus debt would report 2,000 - 1,500 here and leave the 80,000 of
/// cbBTC out.
#[test]
fn the_aave_net_counts_a_supply_that_is_not_collateral() {
    let not_collateral = LendingAsset {
        collateral: false,
        ..asset(cbbtc(), "1", "0", "80000")
    };
    let assets = vec![
        asset(weth(), "1", "0", "2000"),
        asset(usdc(), "0", "1500", "1"),
        not_collateral,
    ];
    let mut chain = on_base(Vec::new(), Vec::new(), assets);
    chain.lending.collateral_usd = dec("2000");
    chain.lending.debt_usd = dec("1500");
    assert_eq!(chain.lending_net_usd(), dec("80500"));
}

#[test]
fn an_unreadable_section_makes_the_total_a_lower_bound_and_is_named() {
    let read = on_base(vec![held("ETH", "1", Some("2000"))], Vec::new(), Vec::new());

    let grand = total(&[wallet(WALLET, vec![read, arbitrum_without_aave()])]);

    assert_eq!(grand.usd, dec("2000"));
    assert!(!grand.complete());
    assert_eq!(grand.missing, [(ARBITRUM, Section::Lending)]);
}

#[test]
fn something_with_no_price_is_named_and_not_summed() {
    let unpriced = LiquidityPosition {
        usd0: None,
        ..position("0")
    };
    let holdings = vec![held("ETH", "1", Some("2000")), held("FOO", "10", None)];
    let chain = on_base(holdings, vec![unpriced], Vec::new());
    assert_eq!(chain.usd(), dec("2000"));
    assert_eq!(chain.unpriced(), ["FOO", "Uniswap v3 #4558452"]);
}

#[test]
fn two_wallets_are_summed_with_a_subtotal_each() {
    let holding = |holding| vec![on_base(vec![holding], Vec::new(), Vec::new())];
    let first = wallet(WALLET, holding(held("ETH", "1", Some("2000"))));
    let second = wallet(SECOND, holding(held("USDC", "50", Some("1"))));

    let text = render_portfolio(&[first, second], Language::English, None);

    assert!(text.contains("__Wallet …3d68__ — $2,000.00"), "{text}");
    assert!(text.contains("__Wallet …75e0__ — $50.00"));
    assert!(text.contains("**Total ≈ $2,050.00**"));
    // Only the header, which the verbatim answer drops, spells an address out.
    let (_, rest) = text.split_once('\n').unwrap();
    assert!(!rest.contains(WALLET) && !rest.contains(SECOND));
}

// --- the answer --------------------------------------------------------------------------

#[test]
fn portuguese_figures_and_a_lower_bound_name_the_chain() {
    let base = on_base(
        vec![held("USDC", "1234.5", Some("1"))],
        Vec::new(),
        Vec::new(),
    );
    let wallet = wallet(WALLET, vec![base, arbitrum_without_aave()]);

    let text = render_portfolio(&[wallet], Language::Portuguese, None);

    for shown in [
        "**Base** — US$ 1.234,50",
        "Carteira US$ 1.234,50 · 1.234,50 USDC",
        "**Arbitrum** — pelo menos US$ 0,00",
        "**Pelo menos US$ 1.234,50** — não lido: Arbitrum (Aave)",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(!text.contains("Total ≈"));
}

#[test]
fn chains_holding_nothing_share_one_line_and_fees_are_on_the_liquidity_line() {
    let base = on_base(Vec::new(), vec![position("0.01")], Vec::new());
    let wallet = wallet(WALLET, vec![empty(ETHEREUM), base, empty(ARBITRUM)]);

    let text = render_portfolio(&[wallet], Language::English, None);

    assert!(
        text.contains("**Ethereum**, **Arbitrum** — nothing held"),
        "{text}"
    );
    let liquidity =
        "Liquidity $3,020.00 (incl. $20.00 uncollected fees) · 1 Uniswap position, 1 in range";
    assert!(text.contains(liquidity), "{text}");
}

#[test]
fn the_answer_is_in_the_language_of_the_question() {
    for (question, language) in [
        ("quanto eu tenho no total?", Language::Portuguese),
        ("meu portfólio 0xabc", Language::Portuguese),
        ("what is my portfolio worth?", Language::English),
        (WALLET, Language::English),
    ] {
        assert_eq!(portfolio_language(question), language, "{question}");
    }
}

// --- the reads -----------------------------------------------------------------------------

#[test]
fn a_cached_reserve_list_expires() {
    let clock = ManualClock::default();
    let cache = ReserveCache::new(Duration::from_secs(10), clock.read());
    cache.put("base:pool", vec![usdc()]);
    assert_eq!(cache.get("base:pool"), Some(vec![usdc()]));
    clock.advance(10);
    assert_eq!(cache.get("base:pool"), None);
}

// --- back-off on the balances path -------------------------------------------------------------

/// Regression: `ChainReader` had no back-off, so a balance read straight after a positions read
/// came back "could not be reached" on Arbitrum, and the same read a moment later answered.
#[tokio::test]
async fn a_rate_limited_balance_read_is_retried_rather_than_failing_the_chain() {
    let sent = Sent::default();
    let earlier = sent.clone();
    let node = sent.recording(client(move |request| {
        if earlier.len() == 1 {
            let limited = json!([{"jsonrpc": "2.0", "id": 0, "error": {"code": -32005}}]);
            return Ok(Response::json(200, &limited));
        }
        let calls = body(request);
        let zero = |call: &Value| json!({"jsonrpc": "2.0", "id": call["id"], "result": "0x0"});
        let answers: Value = calls.as_array().unwrap().iter().map(zero).collect();
        Ok(Response::json(200, &answers))
    }));

    let reader = ChainReader::new(ARBITRUM, "key", node).with_backoff(&[Duration::ZERO]);
    let found = reader.balances(WALLET, &[]).await;

    assert!(found.ok());
    assert_eq!(sent.len(), 2);
}

#[test]
fn one_rate_limited_entry_marks_a_whole_batch() {
    let entry = json!({"id": 0, "result": "0x0"});
    let limited = json!([entry, {"id": 1, "error": {"code": -32005}}]);
    assert!(rate_limited(&Response::json(200, &limited)));
    assert!(!rate_limited(&Response::json(200, &json!([entry]))));
}

#[tokio::test]
async fn the_native_balance_is_read_through_the_node() {
    let one_ether = client(|request| {
        assert_eq!(body(request)["method"], "eth_getBalance");
        let answer = json!({"jsonrpc": "2.0", "id": 1, "result": "0xde0b6b3a7640000"});
        Ok(Response::json(200, &answer))
    });

    let node = Node::new("https://x", one_ether, "");

    assert_eq!(
        node.native_balance(WALLET).await.unwrap(),
        n(10_u128.pow(18))
    );
}

// --- the reads -------------------------------------------------------------------------------

/// What a wallet with a bit of everything holds on Base.
fn base_chain() -> FakeChain {
    let mut chain = FakeChain::new(DEPLOYMENTS[1]);
    chain.native.insert(WALLET, dec("0.5"));
    chain.balances.insert((USDC, WALLET), dec("100"));
    chain.balances.insert((CBBTC, WALLET), dec("0.001"));
    chain.prices.insert(WETH, dec("2000"));
    chain.prices.insert(USDC, dec("1"));
    chain.prices.insert(CBBTC, dec("80000"));
    let bitcoin = AaveReserve {
        collateral: false,
        ..AaveReserve::new("0.01", "0")
    };
    chain
        .lending
        .insert((WALLET, WETH), AaveReserve::new("1", "0"));
    chain
        .lending
        .insert((WALLET, USDC), AaveReserve::new("0", "500"));
    chain.lending.insert((WALLET, CBBTC), bitcoin);
    chain
}

/// Every chain, all but Base empty, with each request noted.
struct Recording {
    chain: SharedChain,
    sent: Sent,
    /// Run before Base answers a request.
    before: fn(&mut FakeChain, &Request),
    after: fn(&mut FakeChain, &Request),
}

impl Recording {
    fn new(chain: FakeChain) -> Self {
        Self {
            chain: chain.shared(),
            sent: Sent::default(),
            before: |_, _| {},
            after: |_, _| {},
        }
    }

    fn provider(&self) -> PositionsProvider {
        let empty = DEPLOYMENTS.map(|d| {
            let mut chain = FakeChain::new(d);
            chain.prices.insert(d.weth, dec("2000"));
            chain.shared()
        });
        let (base, before, after) = (self.chain.clone(), self.before, self.after);
        let node = client(move |request| {
            let Some(at) = DEPLOYMENTS
                .iter()
                .position(|d| request.host() == format!("{}.infura.io", d.chain.infura_host))
            else {
                // An explorer that knows of no position.
                return Ok(Response::json(200, &json!({"items": []})));
            };
            let chain = if at == 1 { &base } else { &empty[at] };
            let mut chain = lock(chain);
            before(&mut chain, request);
            let answer = chain.handle(request);
            after(&mut chain, request);
            Ok(answer)
        });
        let budget = CallBudget::new(5).unwrap();
        let client = self.sent.recording(node);
        PositionsProvider::new(&DEPLOYMENTS, "e2e-infura", client, budget)
            .unwrap()
            .with_limiter(unlimited())
    }

    async fn portfolio(&self, addresses: &[&str]) -> String {
        self.provider().portfolio(&cleared(addresses)).await
    }

    /// The calls Base was sent, multicalls unfolded.
    fn calls(&self) -> Vec<(String, String)> {
        let sent = self.sent.all();
        let base = sent.iter().filter(|r| r.host().starts_with("base-mainnet"));
        let calls = base.map(body).filter(|call| call["method"] == "eth_call");
        let unfolded = calls.flat_map(|call| {
            let field = |name| call["params"][0][name].as_str().unwrap().to_owned();
            let data = field("data");
            if data.starts_with(abi::AGGREGATE3) {
                decode_aggregate3_call(&data)
            } else {
                vec![(field("to"), data)]
            }
        });
        unfolded.collect()
    }

    fn asked(&self, selector: &str) -> usize {
        let calls = self.calls();
        calls
            .iter()
            .filter(|(_, data)| data.starts_with(selector))
            .count()
    }
}

fn cleared(addresses: &[&str]) -> Cleared {
    Cleared {
        addresses: addresses.iter().map(ToString::to_string).collect(),
        question: "what is my portfolio worth?".into(),
        private: false,
    }
}

#[tokio::test]
async fn aave_reserve_assets_are_read_so_a_token_outside_the_named_set_is_found() {
    let text = Recording::new(base_chain()).portfolio(&[WALLET]).await;

    assert!(text.contains("0.001 cbBTC"), "{text}");
    // 1,000 of ether, 100 USDC and 80 of cbBTC in the wallet; 2,000 - 500 + 800 on Aave.
    assert!(text.contains("**Total ≈ $3,480.00**"), "{text}");
}

/// An Aave position is counted once, in the Aave section.
#[tokio::test]
async fn only_underlying_tokens_are_read_never_an_atoken_or_debt_token() {
    let recording = Recording::new(base_chain());
    recording.portfolio(&[WALLET]).await;

    let calls = recording.calls();
    let balances = calls
        .iter()
        .filter(|(_, data)| data.starts_with(abi::BALANCE_OF));
    let read: Vec<&str> = balances.map(|(target, _)| &**target).collect();
    assert!(
        read.contains(&CBBTC),
        "a reserve's underlying token is read"
    );
    let base = DEPLOYMENTS[1];
    // Position NFTs are counted with `balanceOf` too, on their managers.
    let managers = [base.v3_position_manager, base.v4_position_manager];
    let named = tokens_for(&BASE).iter().map(|t| t.contract);
    let expected: Vec<&str> = named.chain(managers).chain([WETH, USDC, CBBTC]).collect();
    for target in read {
        assert!(expected.contains(&target), "{target}");
    }
}

#[tokio::test]
async fn a_section_that_fails_twice_is_named_and_the_rest_still_counted() {
    let mut chain = base_chain();
    chain.reverting.insert(abi::AAVE_ACCOUNT_DATA);
    let recording = Recording::new(chain);

    let text = recording.portfolio(&[WALLET]).await;

    let bound = "**At least $1,180.00** — not read: Base (Aave)";
    assert!(text.contains(bound), "{text}");
    assert_eq!(recording.asked(abi::AAVE_ACCOUNT_DATA), 2);
}

#[tokio::test]
async fn a_section_that_fails_once_is_read_on_the_retry() {
    let mut chain = base_chain();
    chain.reverting.insert(abi::AAVE_ACCOUNT_DATA);
    let recording = Recording {
        after: |chain, request| {
            if String::from_utf8_lossy(&request.body).contains(abi::AAVE_ACCOUNT_DATA) {
                chain.reverting.clear();
            }
        },
        ..Recording::new(chain)
    };

    let text = recording.portfolio(&[WALLET]).await;

    assert!(text.contains("**Total ≈ $3,480.00**"), "{text}");
}

#[tokio::test]
async fn two_wallets_share_one_node_and_one_contract_lookup_per_chain() {
    let mut chain = base_chain();
    chain.native.insert(SECOND, dec("1"));
    let recording = Recording::new(chain);

    let text = recording.portfolio(&[WALLET, SECOND]).await;

    assert!(text.contains("__Wallet …75e0__ — $2,000.00"), "{text}");
    assert!(text.contains("**Total ≈ $5,480.00**"), "{text}");
    assert_eq!(recording.asked(abi::AAVE_GET_POOL), 1);
}

/// Ether at 1,900 dollars, noting the asks.
#[derive(Default)]
struct FixedPrice(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl PriceLookup for FixedPrice {
    async fn usd_price(&self, symbol: &str) -> Option<PricedAsset> {
        self.0.lock().unwrap().push(symbol.into());
        Some(PricedAsset {
            symbol: symbol.into(),
            usd: dec("1900"),
            as_of: "2026-09-23 20:17Z".into(),
            source: "CoinGecko",
        })
    }
}

#[tokio::test]
async fn ether_is_priced_by_coingecko_only_when_the_oracle_does_not_answer() {
    let prices = Arc::new(FixedPrice::default());
    let recording = Recording::new(base_chain());
    let provider = recording.provider().with_prices(Some(prices.clone()));
    let text = provider.portfolio(&cleared(&[WALLET])).await;
    assert!(!text.contains("CoinGecko"), "{text}");

    prices.0.lock().unwrap().clear();
    let recording = Recording {
        // Only the oracle's multicall fails.
        before: |chain, request| {
            let oracle = abi::AAVE_ASSET_PRICE.trim_start_matches("0x");
            chain.reverting.clear();
            if String::from_utf8_lossy(&request.body).contains(oracle) {
                chain.reverting.insert(abi::AGGREGATE3);
            }
        },
        ..Recording::new(base_chain())
    };
    let provider = recording.provider().with_prices(Some(prices.clone()));
    let text = provider.portfolio(&cleared(&[WALLET])).await;

    let asked = prices.0.lock().unwrap().clone();
    assert!(
        !asked.is_empty() && asked.iter().all(|a| a == "ETH"),
        "{asked:?}"
    );
    assert!(text.contains("ETH from CoinGecko"), "{text}");
}

#[tokio::test]
async fn the_reserve_list_is_read_once_per_process() {
    let recording = Recording::new(base_chain());
    let provider = recording.provider();

    provider.portfolio(&cleared(&[WALLET])).await;
    provider.portfolio(&cleared(&[WALLET])).await;

    let calls = recording.calls();
    let list = (AAVE_POOL.to_owned(), abi::AAVE_RESERVES_LIST.to_owned());
    let lists = calls.iter().filter(|call| **call == list).count();
    // Once for the wallet's reserves; `lending` reads its own each time.
    assert_eq!(lists - 2, 1);
}

// --- the clearance ------------------------------------------------------------------------------

async fn clear(text: &str, question: &str, limit: usize) -> Result<Cleared, ToolResult> {
    let budget = CallBudget::new(3).unwrap();
    let limiter = unlimited();
    let gate = Gate {
        server: DEFI_POSITIONS_PROVIDER,
        tool: PORTFOLIO_TOOL,
        budget: &budget,
        limiter: &limiter,
    };
    let cleared = clearance(DEFI_POSITIONS_PROVIDER, text, question);
    authorized(cleared, gate.clear_addresses(limit)).await
}

fn numbered(count: usize) -> String {
    let addresses: Vec<_> = (1..=count).map(|i| format!("0x{i:040x}")).collect();
    addresses.join(" ")
}

#[tokio::test]
async fn every_address_the_asker_wrote_is_cleared() {
    let question = format!("my portfolio {WALLET} and {SECOND}");
    let text = format!("{WALLET} {SECOND}");
    let cleared = clear(&text, &question, MAX_ADDRESSES).await.unwrap();
    assert_eq!(cleared.addresses, [WALLET, SECOND]);
    assert_eq!(cleared.question, question);

    // Once each, however they are separated.
    let text = format!("{WALLET}, {SECOND};{}", WALLET.replace("dd8a", "DD8A"));
    let cleared = clear(&text, &question, MAX_ADDRESSES).await.unwrap();
    assert_eq!(cleared.addresses, [WALLET, SECOND]);
}

#[tokio::test]
async fn an_address_beside_a_word_is_refused_not_trimmed() {
    let text = format!("{WALLET} portfolio");
    let question = format!("my portfolio {WALLET}");
    let refused = clear(&text, &question, MAX_ADDRESSES).await.unwrap_err();
    assert!(refused.text.contains("not_an_address"));
}

/// A lower limit, because past five addresses the 256-character query bound refuses first.
#[tokio::test]
async fn more_wallets_than_a_person_has_is_refused() {
    let many = numbered(3);
    let refused = clear(&many, &format!("portfolio {many}"), 2)
        .await
        .unwrap_err();
    assert!(refused.text.contains("too_many_addresses"));
}

#[tokio::test]
async fn every_wallet_a_person_may_save_fits_one_portfolio_call() {
    assert_eq!(MAX_ADDRESSES, MAX_WALLETS_PER_KIND);
    let five = numbered(MAX_ADDRESSES);
    let question = format!("my portfolio {five}");
    let cleared = clear(&five, &question, MAX_ADDRESSES).await.unwrap();
    assert_eq!(cleared.addresses.len(), MAX_ADDRESSES);
}

#[test]
fn an_address_the_asker_did_not_write_never_gets_a_clearance() {
    let text = format!("{WALLET} {SECOND}");
    let question = format!("my portfolio {WALLET}");
    assert!(authorize(DEFI_POSITIONS_PROVIDER, &text, &question, true).is_err());
}
