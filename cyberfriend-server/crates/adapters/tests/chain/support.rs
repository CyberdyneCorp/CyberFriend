//! A node that holds a few positions, a pair of price feeds, and what else the tests share.
//!
//! The node answers the exact calls the readers make, from state a test can change between reads.
//! A call it does not model reverts, as a contract would. Figures are whole units and dollars,
//! converted here, so that a scenario reads like the answer it expects.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex, MutexGuard, Once},
    time::Duration,
};

use cyberfriend_adapters::{
    chain::{
        aave::NO_DEBT_HEALTH,
        abi::{self, WORD},
        chainlink::FEEDS,
        deployments::Deployment,
        node::MULTICALL3,
    },
    http::{HttpClient, HttpError, Request, Response},
    mcp_client::session::{ToolResult, ToolSession},
    web::limits::{Monotonic, RateLimiter},
};
use cyberfriend_core::{
    app::{
        authorization::Arguments,
        egress::{
            AuthorizedQuery, EgressGuard, EgressRefused, EgressRequest, ProvenancedQuery,
            QueryOrigin, authorized,
        },
    },
    domain::identity::PersonRef,
    pydecimal::{PyDecimal, dec},
};
use ruint::aliases::U256;
use serde_json::{Value, json};

pub const AAVE_POOL: &str = "0xa238dd80c259a72e81d7e4664a9801593f98d1c5";
pub const WETH: &str = "0x4200000000000000000000000000000000000006";
pub const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
/// On Base: an Aave reserve, and outside the named token set.
pub const CBBTC: &str = "0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf";
const AAVE_DATA_PROVIDER: &str = "0x0f43731eb8d45a581f4a36dd74f5f358bc90c73a";
const AAVE_ORACLE: &str = "0x2cc0fc26ed4563a5ce5e8bdcfe1a2878676ae156";

pub type Client = Arc<dyn HttpClient>;
/// What a contract returned, `None` where it reverted.
pub type Returned = Option<Vec<u8>>;

// --- clients ------------------------------------------------------------------

/// A client answering with `handle`, so that its parameter's type need not be written out.
pub fn client<F>(handle: F) -> Client
where
    F: Fn(&Request) -> Result<Response, HttpError> + Send + Sync + 'static,
{
    Arc::new(handle)
}

/// Every request a client was sent.
#[derive(Clone, Default)]
pub struct Sent(Arc<Mutex<Vec<Request>>>);

impl Sent {
    /// `inner`, with each request noted here first.
    pub fn recording(&self, inner: Client) -> Client {
        Arc::new(Recording {
            sent: self.clone(),
            inner,
        })
    }

    pub fn all(&self) -> Vec<Request> {
        self.0.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub fn hosts(&self) -> Vec<String> {
        self.all().iter().map(|r| r.host().to_owned()).collect()
    }
}

struct Recording {
    sent: Sent,
    inner: Client,
}

#[async_trait::async_trait]
impl HttpClient for Recording {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        self.sent.0.lock().unwrap().push(request.clone());
        self.inner.send(request).await
    }
}

/// Answers by host. A host nobody scripted is a panic: a test that reaches somewhere new has
/// changed, and should say so.
pub fn by_host(clients: impl IntoIterator<Item = (&'static str, Client)>) -> Client {
    struct ByHost(BTreeMap<&'static str, Client>);

    #[async_trait::async_trait]
    impl HttpClient for ByHost {
        async fn send(&self, request: Request) -> Result<Response, HttpError> {
            let scripted = self.0.get(request.host());
            let Some(client) = scripted else {
                panic!("no fixture for {request:?}");
            };
            client.send(request).await
        }
    }
    Arc::new(ByHost(clients.into_iter().collect()))
}

/// A connection error that quotes the URL, key and all.
pub fn unreachable(request: &Request) -> Result<Response, HttpError> {
    let message = format!("cannot reach {}", request.url);
    Err(HttpError::Connection(message))
}

pub fn body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

pub fn unlimited() -> RateLimiter {
    RateLimiter::new(Duration::ZERO)
}

// --- the clearance ------------------------------------------------------------

/// What the real guard says to sending `text` for `question`, as the invoker would ask it.
pub fn authorize(
    provider: &str,
    text: &str,
    question: &str,
    private: bool,
) -> Result<AuthorizedQuery, EgressRefused> {
    let query = ProvenancedQuery {
        text: text.into(),
        origin: QueryOrigin::ModelReformulation,
        question: question.into(),
        asker_facts: BTreeSet::new(),
    };
    EgressGuard::default().authorize(&EgressRequest {
        private,
        ..EgressRequest::new(PersonRef::new("discord", 42), query, provider)
    })
}

/// A clearance the guard must grant, for an answer read in a channel.
pub fn clearance(provider: &str, text: &str, question: &str) -> AuthorizedQuery {
    authorize(provider, text, question, false).unwrap()
}

/// From `json!({...})`.
pub fn arguments(value: Value) -> Arguments {
    let Value::Object(arguments) = value else {
        panic!("not an object: {value}")
    };
    arguments
}

/// One tool call, dispatched under `clearance` as the invoker dispatches it.
pub async fn call(
    session: &dyn ToolSession,
    clearance: AuthorizedQuery,
    tool: &str,
    sent: Value,
) -> ToolResult {
    let sent = arguments(sent);
    let dispatched = authorized(clearance, session.call_tool(tool, &sent));
    dispatched.await.unwrap()
}

// --- a clock that only moves when told --------------------------------------

#[derive(Clone, Default)]
pub struct ManualClock(Arc<Mutex<Duration>>);

impl ManualClock {
    pub fn advance(&self, seconds: u64) {
        *self.0.lock().unwrap() += Duration::from_secs(seconds);
    }

    pub fn read(&self) -> Monotonic {
        let now = self.0.clone();
        Arc::new(move || *now.lock().unwrap())
    }
}

// --- log lines ----------------------------------------------------------------

thread_local! {
    static CAPTURED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// The subscriber's writer: to the buffer of the thread, and so of the test, that logs.
struct ThisThread;

impl io::Write for ThisThread {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        CAPTURED.with_borrow_mut(|captured| captured.extend_from_slice(line));
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Notes what this test logs from here on, fields included.
///
/// One subscriber for the whole process: with one per test, a log line that another thread is the
/// first to reach stays switched off for every test.
pub fn capture_logs() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| ThisThread)
            .init();
        tracing::callsite::rebuild_interest_cache();
    });
    CAPTURED.take();
}

/// Everything logged since [`capture_logs`].
pub fn logged() -> String {
    String::from_utf8(CAPTURED.take()).unwrap()
}

// --- ABI words --------------------------------------------------------------

pub fn n(value: u128) -> U256 {
    U256::from(value)
}

/// An address as the word that holds it.
pub fn at(address: &str) -> U256 {
    U256::from_str_radix(address.trim_start_matches("0x"), 16).unwrap()
}

pub fn signed(value: i32) -> U256 {
    U256::from_str_radix(&abi::int(value), 16).unwrap()
}

pub fn encode(words: &[U256]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes::<32>()).collect()
}

/// `value` in the smallest unit of something with this many decimals.
pub fn raw(value: &PyDecimal, decimals: i64) -> U256 {
    let whole = value.scaleb(decimals).rescale(0);
    U256::from_str_radix(&whole.plain(), 10).unwrap()
}

fn unhex(data: &str) -> Vec<u8> {
    hex::decode(data.trim_start_matches("0x")).unwrap()
}

pub fn hexed(data: &[u8]) -> String {
    format!("0x{}", hex::encode(data))
}

/// (target, calldata) of each call in an `aggregate3`, as `abi::aggregate3` wrote them.
pub fn decode_aggregate3_call(data: &str) -> Vec<(String, String)> {
    let raw = &unhex(data)[4..];
    let word = |offset: usize| U256::from_be_slice(&raw[offset..offset + WORD]);
    let index = |offset: usize| usize::try_from(word(offset)).unwrap();
    let base = index(0);
    let call = |i: usize| {
        let element = base + WORD + index(base + WORD + WORD * i);
        let start = element + index(element + 2 * WORD);
        let data = &raw[start + WORD..start + WORD + index(start)];
        (abi::as_address(word(element)), hexed(data))
    };
    (0..index(base)).map(call).collect()
}

/// `(bool success, bytes returnData)[]`, the shape `abi::decode_aggregate3` reads.
pub fn encode_aggregate3_result(results: &[Returned]) -> Vec<u8> {
    let mut offsets = Vec::new();
    let mut elements = Vec::new();
    for result in results {
        offsets.push(n((WORD * results.len() + elements.len()) as u128));
        let payload = result.clone().unwrap_or_default();
        let success = n(u128::from(result.is_some()));
        elements.extend(encode(&[success, n(64), n(payload.len() as u128)]));
        elements.extend(&payload);
        elements.resize(elements.len().next_multiple_of(WORD), 0);
    }
    let head = encode(&[n(32), n(results.len() as u128)]);
    [head, encode(&offsets), elements].concat()
}

/// The answer to an `eth_call`, multicalls unfolded, from what each contract returns.
pub fn eth_call(call: &Value, answer: impl Fn(&str, &str) -> Returned) -> Returned {
    let target = call["params"][0]["to"].as_str().unwrap().to_lowercase();
    let data = call["params"][0]["data"].as_str().unwrap();
    if target != MULTICALL3 {
        return answer(&target, data);
    }
    let calls = decode_aggregate3_call(data);
    let results: Vec<_> = calls.iter().map(|(t, d)| answer(t, d)).collect();
    Some(encode_aggregate3_result(&results))
}

/// A JSON-RPC reply: `None` is an execution error.
pub fn reply(call: &Value, result: Option<Value>) -> Value {
    match result {
        Some(result) => json!({"jsonrpc": "2.0", "id": call["id"], "result": result}),
        None => {
            let error = json!({"code": -32000, "message": "execution reverted"});
            json!({"jsonrpc": "2.0", "id": call["id"], "error": error})
        }
    }
}

// --- one chain's contracts ----------------------------------------------------

#[derive(Clone)]
pub struct V3Position {
    pub owner: &'static str,
    pub pool: &'static str,
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub liquidity: u128,
}

#[derive(Clone)]
pub struct V4Position {
    pub owner: &'static str,
    pub key: [U256; 5],
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub liquidity: u128,
}

impl V4Position {
    pub fn pool_id(&self) -> String {
        hexed(&abi::keccak256(&encode(&self.key)))
    }
}

pub struct AaveAccount {
    pub collateral_usd: PyDecimal,
    pub debt_usd: PyDecimal,
    pub health_factor: Option<PyDecimal>,
}

impl AaveAccount {
    pub fn new(collateral: &str, debt: &str, health: Option<&str>) -> Self {
        Self {
            collateral_usd: dec(collateral),
            debt_usd: dec(debt),
            health_factor: health.map(dec),
        }
    }
}

/// One person's supply and borrow of one reserve, in whole units.
pub struct AaveReserve {
    pub supplied: PyDecimal,
    pub borrowed: PyDecimal,
    pub collateral: bool,
}

impl AaveReserve {
    pub fn new(supplied: &str, borrowed: &str) -> Self {
        Self {
            supplied: dec(supplied),
            borrowed: dec(borrowed),
            collateral: true,
        }
    }
}

/// One chain's contracts, as far as alerts and portfolios read them.
pub struct FakeChain {
    pub deployment: Deployment,
    pub v3: BTreeMap<u64, V3Position>,
    pub v4: BTreeMap<u64, V4Position>,
    /// Current tick by v3 pool address or v4 pool id.
    pub ticks: BTreeMap<String, i32>,
    pub aave: BTreeMap<&'static str, AaveAccount>,
    /// Symbol and decimals by token address.
    pub tokens: BTreeMap<&'static str, (&'static str, u128)>,
    /// ETH held, by owner.
    pub native: BTreeMap<&'static str, PyDecimal>,
    /// ERC-20 held, by token and owner.
    pub balances: BTreeMap<(&'static str, &'static str), PyDecimal>,
    /// Aave's reserve list: underlyings.
    pub reserves: Vec<&'static str>,
    /// The Aave oracle's USD price by asset; one not listed prices at zero.
    pub prices: BTreeMap<&'static str, PyDecimal>,
    /// Aave supplies and borrows by owner and asset.
    pub lending: BTreeMap<(&'static str, &'static str), AaveReserve>,
    /// The pool's aToken and variable-debt token by reserve; one not listed reverts.
    pub wrappers: BTreeMap<&'static str, (&'static str, &'static str)>,
    /// Direct `eth_call`s with these selectors answer an error.
    pub reverting: BTreeSet<&'static str>,
    /// Answer every request with HTTP 500.
    pub failing: bool,
}

pub type SharedChain = Arc<Mutex<FakeChain>>;

pub fn lock<T>(shared: &Arc<Mutex<T>>) -> MutexGuard<'_, T> {
    shared.lock().unwrap()
}

pub fn serve_chain(chain: &SharedChain) -> Client {
    let chain = chain.clone();
    client(move |request| Ok(lock(&chain).handle(request)))
}

impl FakeChain {
    pub fn new(deployment: Deployment) -> Self {
        Self {
            deployment,
            v3: BTreeMap::new(),
            v4: BTreeMap::new(),
            ticks: BTreeMap::new(),
            aave: BTreeMap::new(),
            tokens: BTreeMap::from([
                (WETH, ("WETH", 18)),
                (USDC, ("USDC", 6)),
                (CBBTC, ("cbBTC", 8)),
            ]),
            native: BTreeMap::new(),
            balances: BTreeMap::new(),
            reserves: vec![WETH, USDC, CBBTC],
            prices: BTreeMap::new(),
            lending: BTreeMap::new(),
            wrappers: BTreeMap::new(),
            reverting: BTreeSet::new(),
            failing: false,
        }
    }

    pub fn shared(self) -> SharedChain {
        Arc::new(Mutex::new(self))
    }

    pub fn handle(&self, request: &Request) -> Response {
        if self.failing {
            return Response::new(500, "upstream error");
        }
        let call = body(request);
        let result = match call["method"].as_str() {
            Some("eth_call") => self.called(&call),
            Some("eth_getBalance") => {
                let owner = call["params"][0].as_str().unwrap();
                let held = self.native.get(owner).cloned().unwrap_or_default();
                Some(hexed(&encode(&[raw(&held, 18)])))
            }
            // No block to speak of, and so no logs in it.
            _ => Some(hexed(&encode(&[U256::ZERO]))),
        };
        Response::json(200, &reply(&call, result.map(Into::into)))
    }

    fn called(&self, call: &Value) -> Option<String> {
        let data = call["params"][0]["data"].as_str().unwrap();
        if self.reverting.contains(&data[..10]) {
            return None;
        }
        let returned = eth_call(call, |target, data| self.answer(target, data));
        // A revert comes back from this node as nothing at all.
        Some(hexed(&returned.unwrap_or_default()))
    }

    fn answer(&self, target: &str, data: &str) -> Returned {
        let selector = &data[..10];
        let args = abi::words(&unhex(&data[10..]));
        let d = &self.deployment;
        match (target, selector) {
            (AAVE_POOL, abi::AAVE_ACCOUNT_DATA) => Some(self.account(&abi::as_address(args[0]))),
            (AAVE_POOL, abi::AAVE_RESERVES_LIST) => {
                let head = [n(32), n(self.reserves.len() as u128)];
                let listed = self.reserves.iter().map(|asset| at(asset));
                Some(encode(&head.into_iter().chain(listed).collect::<Vec<_>>()))
            }
            (AAVE_POOL, abi::AAVE_RESERVE_DATA) => self.pool_reserve(args[0]),
            (AAVE_DATA_PROVIDER, abi::AAVE_USER_RESERVE) => Some(self.user_reserve(&args)),
            (AAVE_DATA_PROVIDER, abi::AAVE_RESERVE_DATA) => Some(encode(&[U256::ZERO; 12])),
            (AAVE_ORACLE, abi::AAVE_ASSET_PRICE) => {
                let asset = abi::as_address(args[0]);
                let price = self.prices.get(&*asset).cloned().unwrap_or_default();
                Some(encode(&[raw(&price, 8)]))
            }
            (_, abi::V3_SLOT0) => self.slot0(target),
            _ if target == d.aave_addresses_provider => self.aave_address(selector),
            _ if target == d.v3_position_manager => self.v3_manager(selector, &args),
            _ if target == d.v3_factory && selector == abi::V3_GET_POOL => self.pool(&args),
            _ if target == d.v4_position_manager => self.v4_manager(selector, &args),
            _ if target == d.v4_state_view && selector == abi::V4_SLOT0 => {
                self.slot0(&format!("0x{}", &data[10..74]))
            }
            _ => self.token(target, selector, &args),
        }
    }

    fn aave_address(&self, selector: &str) -> Returned {
        let address = match selector {
            abi::AAVE_GET_POOL => AAVE_POOL,
            abi::AAVE_GET_DATA_PROVIDER => AAVE_DATA_PROVIDER,
            abi::AAVE_GET_ORACLE => AAVE_ORACLE,
            _ => return None,
        };
        Some(encode(&[at(address)]))
    }

    /// The pool's `ReserveData`: the aToken at word 8, variable debt at 10.
    fn pool_reserve(&self, asset: U256) -> Returned {
        let (supply, debt) = self.wrappers.get(&*abi::as_address(asset))?;
        let mut words = [U256::ZERO; 15];
        (words[8], words[10]) = (at(supply), at(debt));
        Some(encode(&words))
    }

    fn user_reserve(&self, args: &[U256]) -> Vec<u8> {
        let (asset, owner) = (abi::as_address(args[0]), abi::as_address(args[1]));
        let mut words = [U256::ZERO; 9];
        if let Some(entry) = self.lending.get(&(&*owner, &*asset)) {
            let decimals = self.tokens[&*asset].1.try_into().unwrap();
            words[0] = raw(&entry.supplied, decimals);
            words[2] = raw(&entry.borrowed, decimals);
            words[8] = n(entry.collateral.into());
        }
        encode(&words)
    }

    fn token(&self, target: &str, selector: &str, args: &[U256]) -> Returned {
        let (token, (symbol, decimals)) = self.tokens.get_key_value(target)?;
        match selector {
            abi::BALANCE_OF => {
                let owner = abi::as_address(args[0]);
                let held = self.balances.get(&(*token, &*owner));
                let decimals = (*decimals).try_into().unwrap();
                Some(encode(&[raw(&held.cloned().unwrap_or_default(), decimals)]))
            }
            abi::DECIMALS => Some(encode(&[n(*decimals)])),
            abi::SYMBOL => {
                let mut word = symbol.as_bytes().to_vec();
                word.resize(WORD, 0);
                Some(word)
            }
            _ => None,
        }
    }

    fn owned_v3(&self, owner: U256) -> Vec<u64> {
        let own = self.v3.iter().filter(|(_, p)| at(p.owner) == owner);
        own.map(|(id, _)| *id).collect()
    }

    fn v3_manager(&self, selector: &str, args: &[U256]) -> Returned {
        match selector {
            abi::BALANCE_OF => Some(encode(&[n(self.owned_v3(args[0]).len() as u128)])),
            abi::TOKEN_OF_OWNER_BY_INDEX => {
                let index = usize::try_from(args[1]).unwrap();
                let id = *self.owned_v3(args[0]).get(index)?;
                Some(encode(&[n(id.into())]))
            }
            abi::V3_COLLECT => Some(encode(&[U256::ZERO; 2])),
            _ => self.v3_position(selector, args[0]),
        }
    }

    fn v3_position(&self, selector: &str, token_id: U256) -> Returned {
        let p = self.v3.get(&u64::try_from(token_id).unwrap())?;
        match selector {
            abi::OWNER_OF => Some(encode(&[at(p.owner)])),
            abi::V3_POSITIONS => {
                let mut words = [U256::ZERO; 12];
                words[2..8].copy_from_slice(&[
                    at(WETH),
                    at(USDC),
                    n(500),
                    signed(p.tick_lower),
                    signed(p.tick_upper),
                    n(p.liquidity),
                ]);
                Some(encode(&words))
            }
            _ => None,
        }
    }

    fn pool(&self, args: &[U256]) -> Returned {
        assert_eq!(args[..3], [at(WETH), at(USDC), n(500)]);
        let position = self.v3.values().next()?;
        Some(encode(&[at(position.pool)]))
    }

    fn v4_manager(&self, selector: &str, args: &[U256]) -> Returned {
        if selector == abi::BALANCE_OF {
            let own = self.v4.values().filter(|p| at(p.owner) == args[0]);
            return Some(encode(&[n(own.count() as u128)]));
        }
        let p = self.v4.get(&u64::try_from(args[0]).unwrap())?;
        match selector {
            abi::OWNER_OF => Some(encode(&[at(p.owner)])),
            abi::V4_POOL_AND_POSITION => Some(encode(
                &[&p.key[..], &[v4_info(p.tick_lower, p.tick_upper)]].concat(),
            )),
            abi::V4_POSITION_LIQUIDITY => Some(encode(&[n(p.liquidity)])),
            _ => None,
        }
    }

    fn slot0(&self, pool: &str) -> Returned {
        let tick = self.ticks.get(&pool.to_lowercase())?;
        let mut words = [U256::ZERO; 7];
        words[0] = n(1 << 96);
        words[1] = signed(*tick);
        words[6] = n(1);
        Some(encode(&words))
    }

    fn account(&self, user: &str) -> Vec<u8> {
        let Some(account) = self.aave.get(user) else {
            let mut nothing = [U256::ZERO; 6];
            nothing[5] = NO_DEBT_HEALTH;
            return encode(&nothing);
        };
        let health = account.health_factor.as_ref();
        encode(&[
            raw(&account.collateral_usd, 8),
            raw(&account.debt_usd, 8),
            U256::ZERO,
            n(8250),
            n(7800),
            health.map_or(NO_DEBT_HEALTH, |h| raw(h, 18)),
        ])
    }
}

/// A v4 position's packed ticks: the lower at bit 8, the upper at bit 32.
pub fn v4_info(tick_lower: i32, tick_upper: i32) -> U256 {
    let packed = |tick: i32| n(u128::from(tick.cast_unsigned() & 0xff_ffff));
    (packed(tick_lower) << 8) | (packed(tick_upper) << 32)
}

// --- the price feeds ----------------------------------------------------------

/// 2026-09-01 11:59 UTC.
pub const FEEDS_UPDATED: i64 = 1_788_263_940;

/// Chainlink's BTC/USD and ETH/USD proxies on mainnet, behind Multicall3.
pub struct FakeFeeds {
    pub prices: BTreeMap<&'static str, PyDecimal>,
    /// Unix seconds by ticker; one not listed answers [`FEEDS_UPDATED`].
    pub updated_at: BTreeMap<&'static str, i64>,
    pub decimals: i64,
    pub failing: bool,
}

impl Default for FakeFeeds {
    fn default() -> Self {
        Self {
            prices: BTreeMap::from([("BTC", dec("63210.12")), ("ETH", dec("2672.57"))]),
            updated_at: BTreeMap::new(),
            decimals: 8,
            failing: false,
        }
    }
}

impl FakeFeeds {
    pub fn handle(&self, request: &Request) -> Response {
        if self.failing {
            return Response::new(500, "upstream error");
        }
        let call = body(request);
        assert_eq!(call["params"][0]["to"], MULTICALL3);
        let result = eth_call(&call, |target, data| self.answer(target, data)).unwrap();
        Response::json(200, &reply(&call, Some(hexed(&result).into())))
    }

    fn answer(&self, target: &str, data: &str) -> Returned {
        let feed = FEEDS.iter().find(|feed| feed.address == target)?;
        match data {
            abi::DECIMALS => Some(encode(&[n(self.decimals.unsigned_abs().into())])),
            abi::FEED_DESCRIPTION => {
                let text = feed.description.as_bytes();
                let mut answer = encode(&[n(32), n(text.len() as u128)]);
                answer.extend(text);
                answer.resize(answer.len().next_multiple_of(WORD), 0);
                Some(answer)
            }
            abi::FEED_LATEST_ROUND => {
                let answer = raw(&self.prices[feed.asset], self.decimals);
                let updated = self.updated_at.get(feed.asset).unwrap_or(&FEEDS_UPDATED);
                let updated = n(u128::from(updated.unsigned_abs()));
                Some(encode(&[n(7), answer, updated, updated, n(7)]))
            }
            _ => None,
        }
    }
}

pub fn set<T: Ord + Clone>(items: &[T]) -> BTreeSet<T> {
    items.iter().cloned().collect()
}
