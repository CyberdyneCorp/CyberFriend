//! Liquidity and lending positions: the arithmetic, the reads and how they are presented.
//!
//! Figures are checked against values worked by hand, and the reads against a fake chain that
//! answers by function selector, the same shape as the real contracts.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use cyberfriend_adapters::{
    chain::{
        aave::AaveReader,
        abi,
        deployments::{DEPLOYMENTS, Deployment, NATIVE},
        liquidity_math::{
            amounts, apy_from_ray, fees_owed, in_range, price_at_tick, price_from_sqrt,
        },
        node::{Call, Node},
        positions::{
            ChainLending, ChainLiquidity, LendingAsset, LiquidityPosition, TokenDirectory,
            TokenInfo,
        },
        positions_provider::{LENDING_TOOL, LIQUIDITY_TOOL, PositionsProvider},
        positions_render::{amount, fee_tier, render_lending, render_liquidity},
        tokens::{ARBITRUM, BASE, ETHEREUM},
        uniswap::UniswapReader,
    },
    http::{HttpClient, HttpError, Request, Response},
    mcp_client::session::{ToolResult, ToolSession},
    web::limits::CallBudget,
};
use cyberfriend_core::{
    app::egress::{
        DEFI_POSITIONS_PROVIDER, EgressGuard, EgressRequest, ProvenancedQuery, QueryOrigin,
    },
    domain::identity::PersonRef,
    ports::alerts::is_plain_symbol,
    pydecimal::{Context, PyDecimal, dec},
};
use ruint::aliases::U256;
use serde_json::{Value, json};

use crate::support::{
    Client, FakeChain, Returned, Sent, USDC, WETH, arguments, at, body, by_host, call, clearance,
    client, encode, encode_aggregate3_result, eth_call, hexed, n, reply, serve_chain, unlimited,
    unreachable, v4_info,
};

pub const OWNER: &str = "0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0";
const STRANGER: &str = "0x00000000219ab540356cbb839cbe05303d7705fa";

const Q96: U256 = U256::from_limbs([0, 1 << 32, 0, 0]);
const Q128: U256 = U256::from_limbs([0, 0, 1, 0]);

// --- the ABI --------------------------------------------------------------------

/// Selectors are hand-written constants; a typo would call the wrong function and decode its answer
/// as if it were the right one.
#[test]
fn every_selector_matches_its_signature() {
    assert!(abi::SELECTORS.len() >= 20);
    for (value, signature) in abi::SELECTORS {
        assert_eq!(abi::selector(signature), *value, "{signature}");
    }
}

#[test]
fn the_transfer_topic_is_the_erc721_event() {
    let expected = abi::keccak256(b"Transfer(address,address,uint256)");
    assert_eq!(hexed(&expected), abi::TRANSFER_TOPIC);
}

#[test]
fn aggregate3_encodes_one_call_as_the_abi_specifies() {
    let encoded = abi::aggregate3(&[(WETH, "0x313ce567")]).unwrap();
    let body = encoded.strip_prefix(abi::AGGREGATE3).unwrap();
    let words: Vec<&str> = (0..body.len())
        .step_by(64)
        .map(|i| &body[i..body.len().min(i + 64)])
        .collect();
    let number = |i: usize| U256::from_str_radix(words[i], 16).unwrap();
    assert_eq!(number(0), n(0x20), "offset of the array");
    assert_eq!(number(1), n(1), "one call");
    assert_eq!(number(2), n(0x20), "offset of that call's tuple");
    assert_eq!(words[3], abi::address(WETH));
    assert_eq!(number(4), n(1), "allowFailure");
    assert_eq!(number(5), n(0x60), "offset of calldata within the tuple");
    assert_eq!(number(6), n(4), "calldata length");
    assert!(words[7].starts_with("313ce567"));
}

#[test]
fn aggregate3_results_decode_with_failures_as_none() {
    let values = vec![Some(encode(&[n(7)])), None, Some(vec![1; 40])];
    let answer = encode_aggregate3_result(&values);
    assert_eq!(abi::decode_aggregate3(&answer).unwrap(), values);
}

/// "USDC" as an ABI string, or as the bytes32 old tokens answer with.
fn text_answer(text: &str, as_string: bool) -> Vec<u8> {
    let mut answer = Vec::new();
    if as_string {
        answer = encode(&[n(32), n(text.len() as u128)]);
    }
    answer.extend(text.as_bytes());
    answer.resize(answer.len().next_multiple_of(32), 0);
    answer
}

#[test]
fn a_string_and_a_bytes32_symbol_both_decode() {
    assert_eq!(abi::decode_string(&text_answer("USDC", true)), "USDC");
    assert_eq!(abi::decode_string(&text_answer("MKR", false)), "MKR");
}

#[test]
fn int24_ticks_are_sign_extended() {
    assert_eq!(abi::int24(n((1 << 24) - 196_200)), -196_200);
    let word = U256::from_str_radix(&abi::int(-5), 16).unwrap();
    assert_eq!(abi::int24(word), -5);
}

// --- the node -------------------------------------------------------------------

/// Reading three chains at once tripped Infura's per-second limit in testing; the chain was then
/// reported unreadable though nothing was wrong.
#[tokio::test]
async fn a_rate_limited_call_is_retried_rather_than_failing_the_chain() {
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let busy_twice = client(move |_| {
        *counter.lock().unwrap() += 1;
        if *counter.lock().unwrap() < 3 {
            return Ok(Response::json(429, &json!({"error": {"code": -32005}})));
        }
        let seven = hexed(&encode(&[n(7)]));
        let answer = json!({"jsonrpc": "2.0", "id": 1, "result": seven});
        Ok(Response::json(200, &answer))
    });

    let node = Node::new("https://x/v3/k", busy_twice, "").with_backoff(&[Duration::ZERO; 3]);

    let answer = node.eth_call(WETH, "0x313ce567").await.unwrap();
    assert_eq!(abi::words(&answer), [n(7)]);
    assert_eq!(*attempts.lock().unwrap(), 3);
}

#[tokio::test]
async fn the_key_never_appears_in_a_node_error() {
    // The second answer has the key where Python's limit of 200 characters would cut it in two.
    for padding in [0, 180] {
        let refused = client(move |_| {
            let text = format!(
                "{}bad key s3cret for https://x/v3/s3cret",
                " ".repeat(padding)
            );
            Ok(Response::new(401, text))
        });
        let node = Node::new("https://x/v3/s3cret", refused, "s3cret").with_backoff(&[]);
        let error = node.eth_call(WETH, "0x313ce567").await.unwrap_err();
        assert!(!error.to_string().contains("s3c"), "{error}");
    }
}

#[tokio::test]
async fn a_multicall_is_sent_in_chunks() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sizes = sent.clone();
    let counting = client(move |request| {
        let call = body(request);
        let data = call["params"][0]["data"].as_str().unwrap();
        let count = u128::from_str_radix(&data[10 + 64 + 32..10 + 128], 16).unwrap();
        sizes.lock().unwrap().push(count);
        let results: Vec<_> = (0..count).map(|i| Some(encode(&[n(i)]))).collect();
        let result = hexed(&encode_aggregate3_result(&results));
        Ok(Response::json(200, &reply(&call, Some(result.into()))))
    });

    let node = Node::new("https://x", counting, "")
        .with_backoff(&[])
        .with_chunk(2);
    let calls = vec![Call::new(WETH, abi::DECIMALS); 5];

    assert_eq!(node.multicall(&calls).await.unwrap().len(), 5);
    assert_eq!(*sent.lock().unwrap(), [2, 2, 1]);
}

// --- the arithmetic ---------------------------------------------------------------

fn float(value: &PyDecimal) -> f64 {
    value.to_string().parse().unwrap()
}

fn close(a: f64, b: f64, relative: f64) -> bool {
    (a - b).abs() <= relative * b.abs()
}

#[test]
fn price_at_tick_zero_is_one_before_decimals() {
    assert_eq!(price_at_tick(0, 18, 18), dec("1"));
    // WETH (18) / USDC (6): one raw unit ratio of 1 is 10^12 USDC per WETH.
    assert_eq!(price_at_tick(0, 18, 6), dec("1E+12"));
}

#[test]
fn the_current_price_matches_the_tick_it_came_from() {
    let tick = -196_200;
    let root = Context::DEFAULT.pow_halves(&dec("1.0001"), tick.into());
    let sqrt = (root * dec(&Q96.to_string())).rescale(0).plain();
    let sqrt = U256::from_str_radix(&sqrt, 10).unwrap();

    let expected = float(&price_at_tick(tick, 18, 6));

    assert!(close(float(&price_from_sqrt(sqrt, 18, 6)), expected, 1e-9));
}

#[test]
fn a_range_below_the_price_is_all_token1_and_above_is_all_token0() {
    let liquidity = n(10_u128.pow(18));
    let at_one = Q96; // price 1, tick 0
    let below = amounts(liquidity, at_one, -200, -100);
    let above = amounts(liquidity, at_one, 100, 200);
    let inside = amounts(liquidity, at_one, -100, 100);
    assert!(below.0.is_zero() && below.1.is_positive());
    assert!(above.0.is_positive() && above.1.is_zero());
    assert!(inside.0.is_positive() && inside.1.is_positive());
    // Symmetric range around price 1: the two sides hold (almost) the same.
    assert!(close(float(&inside.0), float(&inside.1), 1e-3));
}

#[test]
fn the_upper_tick_is_exclusive_as_in_the_pool() {
    assert!(in_range(100, 100, 200));
    assert!(!in_range(200, 100, 200));
}

/// The counters overflow by design; the difference is taken mod 2^256.
#[test]
fn fee_growth_that_wrapped_still_yields_the_right_fees() {
    let last = U256::ZERO.wrapping_sub(Q128); // one unit of growth before wrapping
    let inside = Q128; // one unit after
    assert_eq!(fees_owed(inside, last, n(1000)).to_string(), "2000");
}

#[test]
fn an_aave_rate_becomes_an_apy() {
    let five_percent = n(5 * 10_u128.pow(25)); // 0.05 in ray
    let off = apy_from_ray(five_percent) - dec("0.05127");
    assert!(off.abs() <= dec("0.00001"), "{off}");
}

// --- presenting ----------------------------------------------------------------------

fn eth_token() -> TokenInfo {
    TokenInfo::new(WETH, "WETH", 18)
}

fn usdc_token() -> TokenInfo {
    TokenInfo::new(USDC, "USDC", 6)
}

pub fn position() -> LiquidityPosition {
    LiquidityPosition {
        protocol: "Uniswap v3",
        token_id: n(1),
        token0: eth_token(),
        token1: usdc_token(),
        fee: 500,
        liquidity: n(10),
        tick: 0,
        tick_lower: -10,
        tick_upper: 10,
        price: dec("2700"),
        price_lower: dec("2000"),
        price_upper: dec("3000"),
        amount0: dec("1"),
        amount1: dec("2700"),
        fees0: dec("0.01"),
        fees1: dec("5"),
        usd0: Some(dec("2700")),
        usd1: Some(dec("1")),
        pool_priced: false,
        pool_ref: String::new(),
    }
}

fn on_base(position: LiquidityPosition) -> [ChainLiquidity; 1] {
    [ChainLiquidity {
        positions: vec![position],
        ..ChainLiquidity::new(BASE)
    }]
}

#[test]
fn a_position_shows_every_field_that_was_asked_for() {
    let text = render_liquidity(OWNER, &on_base(position()), None);
    for shown in [
        "WETH/USDC 0.05%", // pair and fee tier
        "in range",        // in / out
        "Range: 2,000.00 – 3,000.00 USDC per WETH · now 2,700.00",
        "≈ $5,400.00", // value
        "Uncollected: 0.01 WETH + 5 USDC ≈ $32.00",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    // Only open positions exist in the result, so nothing about closed ones is said at all.
    assert!(!text.contains("closed"));
}

/// USDC/WETH pools price WETH per USDC; people read USDC per WETH.
#[test]
fn a_stablecoin_first_pair_is_quoted_in_the_stablecoin() {
    let inverted = |price: &str| dec("1") / dec(price);
    let position = LiquidityPosition {
        token0: usdc_token(),
        token1: eth_token(),
        price: inverted("2700"),
        price_lower: inverted("3000"),
        price_upper: inverted("2000"),
        amount0: dec("2700"),
        amount1: dec("1"),
        usd0: Some(dec("1")),
        usd1: Some(dec("2700")),
        ..position()
    };
    let text = render_liquidity(OWNER, &on_base(position), None);
    assert!(text.contains("Range: 2,000.00 – 3,000.00 USDC per WETH · now 2,700.00"));
}

#[test]
fn out_of_range_and_dynamic_fee_are_said_plainly() {
    let position = LiquidityPosition {
        tick: 50,
        fee: 0x80_0000,
        ..position()
    };
    let text = render_liquidity(OWNER, &on_base(position), None);
    assert!(text.contains("out of range"));
    assert!(text.contains("dynamic fee"));
    assert_eq!(fee_tier(3000), "0.3%");
    assert_eq!(fee_tier(100), "0.01%");
}

#[test]
fn a_pool_priced_value_is_flagged() {
    let position = LiquidityPosition {
        pool_priced: true,
        ..position()
    };
    let text = render_liquidity(OWNER, &on_base(position), None);
    assert!(text.contains("valued at this pool's own price"));
}

#[test]
fn an_unreadable_chain_is_named_and_never_shown_as_empty() {
    let unread = ChainLiquidity {
        unreachable: "timed out".into(),
        ..ChainLiquidity::new(ARBITRUM)
    };
    let text = render_liquidity(OWNER, &[ChainLiquidity::new(ETHEREUM), unread], None);
    assert!(text.contains("**Ethereum** — no open Uniswap positions"));
    assert!(text.contains("**Arbitrum** — could not be read (timed out)"));
}

pub fn asset(symbol: &str, supplied: &str, borrowed: &str, price: &str) -> LendingAsset {
    LendingAsset {
        token: TokenInfo::new(format!("0x{}", "1".repeat(40)), symbol, 18),
        supplied: dec(supplied),
        borrowed: dec(borrowed),
        supply_apy: dec("0.0148"),
        borrow_apy: dec("0.05"),
        usd_price: Some(dec(price)),
        collateral: true,
    }
}

#[test]
fn aave_lists_supplies_and_borrows_and_hides_dust() {
    let chain = ChainLending {
        collateral_usd: dec("27914.22"),
        debt_usd: dec("15220.55"),
        health_factor: Some(dec("1.438")),
        assets: vec![
            asset("WETH", "0.8386", "0", "2721"),
            asset("USDC", "14733.42", "15220.91", "1"),
            asset("cbBTC", "0.00000001", "0", "85707"),
        ],
        ..ChainLending::new(BASE)
    };
    let text = render_lending(OWNER, &[chain], None);
    let totals = "Collateral $27,914.22 · Debt $15,220.55 · Health factor: 1.44";
    assert!(text.contains(totals), "{text}");
    let (_, listed) = text.split_once("Supplied:").unwrap();
    let (supplied, borrowed) = listed.split_once("Borrowed:").unwrap();
    assert!(supplied.contains("WETH") && supplied.contains("14,733.42 USDC"));
    assert!(borrowed.contains("15,220.91 USDC") && borrowed.contains("5.00% APY"));
    assert!(!text.contains("cbBTC"));
    assert!(text.contains("1 balance(s) under $0.01 not shown"));
}

#[test]
fn no_debt_is_not_a_health_factor() {
    let chain = ChainLending {
        collateral_usd: dec("5"),
        assets: vec![asset("WETH", "0.002", "0", "2700")],
        ..ChainLending::new(BASE)
    };
    let text = render_lending(OWNER, &[chain], None);
    assert!(text.contains("Health factor: n/a (no debt)"));
}

#[test]
fn a_health_factor_near_one_is_flagged() {
    let chain = ChainLending {
        collateral_usd: dec("100"),
        debt_usd: dec("95"),
        health_factor: Some(dec("1.05")),
        ..ChainLending::new(BASE)
    };
    let text = render_lending(OWNER, &[chain], None);
    assert!(text.contains("liquidation happens below 1.00"));
}

#[test]
fn amounts_read_well_at_any_size() {
    for (value, shown) in [
        ("15220.9112", "15,220.91"),
        ("1.60090000", "1.6009"),
        ("0.000573728", "0.000573728"),
        ("0.00008805", "0.00008805"),
        ("0.00000001", "0.00000001"),
    ] {
        assert_eq!(amount(&dec(value)), shown, "{value}");
    }
}

// --- reading, against a fake chain ---------------------------------------------------------

const POOL: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DATA: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ORACLE: &str = "0xcccccccccccccccccccccccccccccccccccccccc";
const D: Deployment = DEPLOYMENTS[1];

type Contracts = fn(&str, &str) -> Returned;

/// A node answering by (target, selector), with an owner's history of v4 transfers behind it.
struct FakeNode {
    answer: Contracts,
    /// Token ids transferred to the owner, by block.
    transfers_in: BTreeMap<u64, Vec<u64>>,
    head: u64,
    /// Archive state before this block fails, as pre-Nitro Arbitrum does.
    unreadable_before: u64,
    log_ranges: Mutex<Vec<(u64, u64)>>,
    history_reads: Mutex<usize>,
}

impl FakeNode {
    fn new(answer: Contracts, transfers_in: &[(u64, u64)]) -> Self {
        Self {
            answer,
            transfers_in: transfers_in.iter().map(|(b, t)| (*b, vec![*t])).collect(),
            head: 100_000,
            unreadable_before: 0,
            log_ranges: Mutex::default(),
            history_reads: Mutex::default(),
        }
    }

    fn logs(&self, query: &Value) -> Value {
        let (low, high) = (block(&query["fromBlock"]), block(&query["toBlock"]));
        assert!(high - low < 10_000, "Infura refuses wider ranges");
        self.log_ranges.lock().unwrap().push((low, high));
        let arrivals = self.transfers_in.range(low..=high);
        let log = |token: &u64| {
            let topics = [
                abi::TRANSFER_TOPIC,
                "0x0",
                query["topics"][2].as_str().unwrap(),
            ];
            let id = format!("{token:#x}");
            json!({"topics": [topics[0], topics[1], topics[2], id]})
        };
        arrivals
            .flat_map(|(_, tokens)| tokens.iter().map(log))
            .collect()
    }

    /// The owner's balance at a block: every transfer in up to it.
    fn balance_at(&self, block: u64) -> Option<Value> {
        *self.history_reads.lock().unwrap() += 1;
        if block < self.unreadable_before {
            return None;
        }
        let held: usize = self
            .transfers_in
            .range(..=block)
            .map(|(_, t)| t.len())
            .sum();
        Some(hexed(&encode(&[n(held as u128)])).into())
    }

    fn call(&self, call: &Value) -> Option<Value> {
        let data = call["params"][0]["data"].as_str().unwrap();
        if call["params"][1] != "latest" && data.starts_with(abi::BALANCE_OF) {
            return self.balance_at(block(&call["params"][1]));
        }
        eth_call(call, self.answer).map(|returned| hexed(&returned).into())
    }
}

fn block(number: &Value) -> u64 {
    let digits = number.as_str().unwrap().strip_prefix("0x").unwrap();
    u64::from_str_radix(digits, 16).unwrap()
}

#[async_trait::async_trait]
impl HttpClient for FakeNode {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        let call = body(&request);
        let result = match call["method"].as_str().unwrap() {
            "eth_blockNumber" => Some(format!("{:#x}", self.head).into()),
            "eth_getLogs" => Some(self.logs(&call["params"][0])),
            "eth_call" => self.call(&call),
            other => panic!("not modelled: {other}"),
        };
        Ok(Response::json(200, &reply(&call, result)))
    }
}

/// An owner holding v4 position 1, and position 2 the explorer wrongly attributes to them. Native
/// ETH / USDC, price 1 raw (tick 0).
fn v4_chain(target: &str, data: &str) -> Returned {
    let words = match &data[..10] {
        abi::BALANCE_OF => vec![n(u128::from(target == D.v4_position_manager))],
        abi::OWNER_OF if at(&data[10..74]) == n(1) => vec![at(OWNER)],
        abi::OWNER_OF => vec![at(STRANGER)],
        abi::V4_POOL_AND_POSITION => {
            vec![at(NATIVE), at(USDC), n(500), n(10), n(0), v4_info(-20, 20)]
        }
        abi::V4_POSITION_LIQUIDITY => vec![n(1000)],
        abi::V4_SLOT0 => vec![Q96, n(0), n(0), n(500)],
        abi::V4_FEE_GROWTH_INSIDE => vec![Q128 << 1, n(0)],
        abi::V4_POSITION_INFO => vec![n(1000), Q128, n(0)],
        abi::SYMBOL => return Some(text_answer("USDC", true)),
        abi::DECIMALS => vec![n(6)],
        abi::AAVE_GET_POOL => vec![at(POOL)],
        abi::AAVE_GET_DATA_PROVIDER => vec![at(DATA)],
        abi::AAVE_GET_ORACLE => vec![at(ORACLE)],
        abi::AAVE_ASSET_PRICE if data.ends_with(&D.weth[2..]) => vec![n(2000 * 100_000_000)],
        abi::AAVE_ASSET_PRICE => vec![n(100_000_000)],
        _ => return None,
    };
    Some(encode(&words))
}

fn explorer(ids: Option<&'static [u64]>) -> Client {
    client(move |_| {
        let Some(ids) = ids else {
            return Ok(Response::new(503, ""));
        };
        let items: Vec<_> = ids.iter().map(|id| json!({"id": id.to_string()})).collect();
        Ok(Response::json(200, &json!({"items": items})))
    })
}

async fn read(node: &Arc<FakeNode>, explorer: Client) -> ChainLiquidity {
    let node = Arc::new(Node::new("https://x", node.clone(), ""));
    let tokens = Arc::new(TokenDirectory::new(node.clone()));
    let aave = Arc::new(AaveReader::new(node.clone(), D, tokens.clone()));
    let reader = UniswapReader::new(node, D, tokens, aave, explorer);
    reader.liquidity(OWNER).await.unwrap()
}

fn ids(found: &ChainLiquidity) -> Vec<U256> {
    found.positions.iter().map(|p| p.token_id).collect()
}

/// The explorer finds IDs; only the chain says whose they are.
#[tokio::test]
async fn a_v4_position_the_chain_does_not_confirm_is_dropped() {
    let node = Arc::new(FakeNode::new(v4_chain, &[]));
    let found = read(&node, explorer(Some(&[1, 2]))).await;

    assert_eq!(ids(&found), [n(1)]);
    let position = &found.positions[0];
    assert_eq!(position.protocol, "Uniswap v4");
    assert_eq!(
        position.token0.symbol, "ETH",
        "native, never a contract call"
    );
    assert!(position.in_range());
    // (2 - 1) units of fee growth per unit of liquidity, 1000 liquidity.
    assert_eq!(position.fees0, dec("1000E-18"));
    // Native ETH, priced as WETH by the oracle.
    assert_eq!(position.usd0, Some(dec("2000")));
}

/// Regression, from production: a v4 position minted twenty minutes before the question was missing
/// from Blockscout on Arbitrum, and the answer said "1 Uniswap v4 position(s) could not be listed".
#[tokio::test]
async fn a_position_the_explorer_has_not_indexed_is_found_by_its_arrival_block() {
    let node = Arc::new(FakeNode::new(v4_chain, &[(85_000, 1)]));
    let found = read(&node, explorer(Some(&[]))).await;

    assert_eq!(ids(&found), [n(1)]);
    assert!(found.notes.is_empty());
    // One log read, of the one block the position arrived in.
    assert_eq!(*node.log_ranges.lock().unwrap(), [(85_000, 85_000)]);
}

/// Regression, from production: a day-old v4 position on Arbitrum was out of reach of the
/// recent-blocks scan and Blockscout never indexed it. The history search has no age limit.
#[tokio::test]
async fn an_old_position_the_explorer_never_indexed_is_still_found() {
    let node = Arc::new(FakeNode {
        head: 500_000_000,
        ..FakeNode::new(v4_chain, &[(1_000, 1)])
    });
    let found = read(&node, explorer(Some(&[]))).await;

    assert_eq!(ids(&found), [n(1)]);
    let reads = *node.history_reads.lock().unwrap();
    assert!(reads <= 32, "a binary search, not a scan: {reads}");
}

/// Arbitrum refuses pre-Nitro state; before v4 existed, the balance was 0.
#[tokio::test]
async fn state_older_than_the_chain_serves_counts_as_empty() {
    let node = Arc::new(FakeNode {
        head: 500_000,
        unreadable_before: 300_000,
        ..FakeNode::new(v4_chain, &[(400_000, 1)])
    });
    let found = read(&node, explorer(None)).await;

    assert_eq!(ids(&found), [n(1)]);
}

/// A position transferred in and out again is in the logs, not the wallet.
#[tokio::test]
async fn a_recent_transfer_the_chain_does_not_confirm_is_dropped() {
    let node = Arc::new(FakeNode::new(v4_chain, &[(99_000, 2)]));
    let found = read(&node, explorer(None)).await;

    assert!(found.positions.is_empty());
    assert_eq!(
        found.notes,
        ["1 Uniswap v4 position(s) could not be listed"]
    );
    let text = render_liquidity(OWNER, &[found], None);
    assert!(text.contains("could not be listed"));
}

/// Two v3 NFTs: #1 withdrawn with fees left in it, #2 open.
fn v3_chain(target: &str, data: &str) -> Returned {
    let args = &data[10..];
    let words = match &data[..10] {
        abi::BALANCE_OF => vec![n(2 * u128::from(target == D.v3_position_manager))],
        abi::TOKEN_OF_OWNER_BY_INDEX => vec![at(&args[64..128]) + n(1)],
        abi::V3_POSITIONS => {
            let withdrawn = at(&args[..64]) == n(1);
            let (liquidity, owed) = if withdrawn { (0, 5_000_000) } else { (1000, 0) };
            let ticks = [-20, 20].map(crate::support::signed);
            let mut words = vec![n(0), n(0), at(WETH), at(USDC), n(500), ticks[0], ticks[1]];
            words.extend([n(liquidity), n(0), n(0), n(owed), n(owed)]);
            words
        }
        abi::V3_GET_POOL => vec![at("0xdddddddddddddddddddddddddddddddddddddddd")],
        abi::V3_SLOT0 => vec![Q96, n(0)],
        abi::V3_COLLECT => vec![n(7), n(9)],
        _ => return v4_chain(target, data),
    };
    Some(encode(&words))
}

/// A withdrawn NFT is left out even with fees in it: the report is of the positions that are
/// earning, not the history of every one ever opened.
#[tokio::test]
async fn only_open_positions_are_read_and_reported() {
    let node = Arc::new(FakeNode::new(v3_chain, &[]));
    let found = read(&node, explorer(Some(&[]))).await;

    assert_eq!(ids(&found), [n(2)]);
    assert_eq!(found.positions[0].protocol, "Uniswap v3");
    let text = render_liquidity(OWNER, &[found], None);
    assert!(!text.contains("#1") && !text.contains("closed"));
}

// --- the provider: clearance and isolation ---------------------------------------------------

fn provider(client: Client, budget: usize) -> PositionsProvider {
    let budget = CallBudget::new(budget).unwrap();
    PositionsProvider::new(&DEPLOYMENTS, "key", client, budget)
        .unwrap()
        .with_limiter(unlimited())
        .with_timeout(Duration::from_secs(2))
}

/// No chain and no explorer answers.
fn down(sent: &Sent) -> Client {
    sent.recording(client(|_| Ok(Response::new(500, ""))))
}

/// The address a channel message mentions can never become a lookup.
#[test]
fn an_address_not_in_the_question_is_refused_clearance() {
    for origin in [QueryOrigin::Asker, QueryOrigin::RetrievedContent] {
        let query = ProvenancedQuery::from_asker(&format!("pools of {OWNER}"));
        let query = query.derived(STRANGER, origin);
        let asker = PersonRef::new("discord", 7);
        let request = EgressRequest::new(asker, query, DEFI_POSITIONS_PROVIDER);
        assert!(
            EgressGuard::default().authorize(&request).is_err(),
            "{origin:?}"
        );
    }
}

async fn ask(provider: &PositionsProvider, tool: &str, question: &str) -> ToolResult {
    let cleared = clearance(DEFI_POSITIONS_PROVIDER, OWNER, question);
    call(provider, cleared, tool, json!({"address": OWNER})).await
}

/// The arguments are model output; the clearance is the asker's question.
#[tokio::test]
async fn the_address_sent_is_the_cleared_one_not_the_models_argument() {
    let sent = Sent::default();
    let cleared = clearance(DEFI_POSITIONS_PROVIDER, OWNER, &format!("pools of {OWNER}"));
    let stranger = json!({"address": STRANGER});
    call(&provider(down(&sent), 3), cleared, LIQUIDITY_TOOL, stranger).await;

    let sent = sent.all().into_iter();
    let sent: Vec<String> = sent
        .map(|r| format!("{} {}", r.url, String::from_utf8_lossy(&r.body)).to_lowercase())
        .collect();
    let mentions = |address: &str| sent.iter().any(|r| r.contains(&address[2..]));
    assert!(mentions(OWNER));
    assert!(!mentions(STRANGER));
}

#[tokio::test]
async fn a_rooted_word_that_is_not_an_address_is_refused() {
    let sent = Sent::default();
    let cleared = clearance(DEFI_POSITIONS_PROVIDER, "pools", "show my pools");
    let word = json!({"address": "pools"});
    let result = call(&provider(down(&sent), 3), cleared, LIQUIDITY_TOOL, word).await;

    assert!(result.is_error && result.text.contains("not_an_address"));
    assert_eq!(sent.len(), 0);
}

#[tokio::test]
async fn without_a_clearance_nothing_runs() {
    let sent = Sent::default();
    let address = arguments(json!({"address": OWNER}));
    let provider = provider(down(&sent), 3);
    let result = provider.call_tool(LENDING_TOOL, &address).await.unwrap();

    assert!(result.is_error && result.text.contains("egress_refused"));
    assert_eq!(sent.len(), 0);
}

/// Budget per tool and address: asking for loans after pools must not be refused as the same question
/// asked twice.
#[tokio::test]
async fn pools_then_loans_about_one_wallet_are_two_questions() {
    let provider = provider(down(&Sent::default()), 1);
    let question = format!("pools and aave of {OWNER}");

    assert!(!ask(&provider, LIQUIDITY_TOOL, &question).await.is_error);
    assert!(!ask(&provider, LENDING_TOOL, &question).await.is_error);
    let third = ask(&provider, LIQUIDITY_TOOL, &question).await;
    assert!(third.is_error && third.text.contains("exhausted"));
}

/// "A carteira que eu acabei de passar" re-reads the wallet two questions after it was typed: a new
/// question, not the same run asking again.
#[tokio::test]
async fn a_new_question_about_the_same_wallet_has_its_own_budget() {
    let provider = provider(down(&Sent::default()), 1);
    let pools = format!("pools of {OWNER}");
    let reais = format!("why not in reais {OWNER}");

    assert!(!ask(&provider, LIQUIDITY_TOOL, &pools).await.is_error);
    assert!(!ask(&provider, LIQUIDITY_TOOL, &reais).await.is_error);
    let again = ask(&provider, LIQUIDITY_TOOL, &pools).await;
    assert!(again.is_error && again.text.contains("exhausted"));
}

#[tokio::test]
async fn one_chain_failing_does_not_hide_the_others() {
    let empty = |d| serve_chain(&FakeChain::new(d).shared());
    let explorer = || client(|_| Ok(Response::json(200, &json!({"items": []}))));
    let client = by_host([
        ("mainnet.infura.io", empty(DEPLOYMENTS[0])),
        ("base-mainnet.infura.io", empty(DEPLOYMENTS[1])),
        ("arbitrum-mainnet.infura.io", client(unreachable)),
        ("eth.blockscout.com", explorer()),
        ("base.blockscout.com", explorer()),
        ("arbitrum.blockscout.com", explorer()),
    ]);
    let text = provider(client, 3).report(LIQUIDITY_TOOL, OWNER, "").await;

    for shown in [
        "**Ethereum** — no open Uniswap positions",
        "**Base** — no open Uniswap positions",
        "**Arbitrum** — could not be read",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(!text.contains("/v3/key"));
}

/// Anybody can send somebody a position in a token they named themselves.
#[test]
fn only_a_symbol_that_is_no_markdown_can_be_shown() {
    for real in ["USDC", "USD₮0", "UNI-V2", "wstETH", "$WIF", "日本円"] {
        assert!(is_plain_symbol(real), "{real}");
    }
    let long = "A".repeat(33);
    for made_up in [
        "",
        "[Verify](https://evil.example)",
        "a b",
        "@everyone",
        "**X**",
        &long,
    ] {
        assert!(!is_plain_symbol(made_up), "{made_up}");
    }
}
