//! What a positions lookup found, per chain, and the token facts it needs.
//!
//! Every result type carries `unreachable`, as `ChainBalances` does: a chain that could not be read
//! is a different answer from a chain where the address has no positions.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

use cyberfriend_core::{ports::alerts::is_plain_symbol, pydecimal::PyDecimal};
use ruint::aliases::U256;

use super::{
    abi,
    deployments::NATIVE,
    node::{Call, Node},
    tokens::Chain,
};

const STABLECOINS: [&str; 13] = [
    "USDC", "USDT", "DAI", "USDC.E", "USDBC", "USDS", "GHO", "FRAX", "LUSD", "PYUSD", "USDT0",
    "USDE", "CRVUSD",
];
const ETHER: [&str; 2] = ["ETH", "WETH"];

const DEFAULT_DECIMALS: i32 = 18;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub address: String,
    pub symbol: String,
    pub decimals: i32,
}

impl TokenInfo {
    pub fn new(address: impl Into<String>, symbol: impl Into<String>, decimals: i32) -> Self {
        Self {
            address: address.into(),
            symbol: symbol.into(),
            decimals,
        }
    }

    pub fn is_stable(&self) -> bool {
        STABLECOINS.contains(&&*self.symbol.to_uppercase())
    }

    pub fn is_ether(&self) -> bool {
        ETHER.contains(&&*self.symbol.to_uppercase())
    }
}

/// One Uniswap position, in whole units, priced where a price is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiquidityPosition {
    pub protocol: &'static str,
    pub token_id: U256,
    pub token0: TokenInfo,
    pub token1: TokenInfo,
    /// Fee tier in hundredths of a basis point (500 = 0.05%).
    pub fee: u32,
    pub liquidity: U256,
    pub tick: i32,
    pub tick_lower: i32,
    pub tick_upper: i32,
    /// Token1 per token0, whole units.
    pub price: PyDecimal,
    pub price_lower: PyDecimal,
    pub price_upper: PyDecimal,
    pub amount0: PyDecimal,
    pub amount1: PyDecimal,
    pub fees0: PyDecimal,
    pub fees1: PyDecimal,
    pub usd0: Option<PyDecimal>,
    pub usd1: Option<PyDecimal>,
    /// One side has no oracle price and was valued at this pool's own price, which for a thin pool
    /// can be far from anything it would sell for.
    pub pool_priced: bool,
    /// The v3 pool address or the v4 pool id: what an alert reads the tick from.
    pub pool_ref: String,
}

impl LiquidityPosition {
    pub fn in_range(&self) -> bool {
        !self.liquidity.is_zero() && (self.tick_lower..self.tick_upper).contains(&self.tick)
    }

    pub fn value_usd(&self) -> Option<PyDecimal> {
        self.usd(&self.amount0, &self.amount1)
    }

    pub fn fees_usd(&self) -> Option<PyDecimal> {
        self.usd(&self.fees0, &self.fees1)
    }

    fn usd(&self, amount0: &PyDecimal, amount1: &PyDecimal) -> Option<PyDecimal> {
        Some(worth(amount0, self.usd0.as_ref())? + worth(amount1, self.usd1.as_ref())?)
    }
}

/// A side holding nothing needs no price; a side holding something does.
fn worth(amount: &PyDecimal, price: Option<&PyDecimal>) -> Option<PyDecimal> {
    match price {
        Some(price) => Some(amount * price),
        None => amount.is_zero().then(PyDecimal::zero),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainLiquidity {
    pub chain: Chain,
    /// Open positions only; withdrawn NFTs are neither listed nor counted.
    pub positions: Vec<LiquidityPosition>,
    /// Things that could not be read, said in the answer rather than hidden.
    pub notes: Vec<String>,
    /// Why it could not be read, or "".
    pub unreachable: String,
}

impl ChainLiquidity {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            positions: Vec::new(),
            notes: Vec::new(),
            unreachable: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LendingAsset {
    pub token: TokenInfo,
    pub supplied: PyDecimal,
    pub borrowed: PyDecimal,
    pub supply_apy: PyDecimal,
    pub borrow_apy: PyDecimal,
    pub usd_price: Option<PyDecimal>,
    pub collateral: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainLending {
    pub chain: Chain,
    pub collateral_usd: PyDecimal,
    pub debt_usd: PyDecimal,
    pub available_usd: PyDecimal,
    /// `None` when there is no debt: the contract reports the largest uint256, which is "not
    /// applicable", not a number anybody should read.
    pub health_factor: Option<PyDecimal>,
    pub assets: Vec<LendingAsset>,
    /// Why it could not be read, or "".
    pub unreachable: String,
}

impl ChainLending {
    pub fn new(chain: Chain) -> Self {
        Self {
            chain,
            collateral_usd: PyDecimal::zero(),
            debt_usd: PyDecimal::zero(),
            available_usd: PyDecimal::zero(),
            health_factor: None,
            assets: Vec::new(),
            unreachable: String::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty() && self.collateral_usd.is_zero() && self.debt_usd.is_zero()
    }
}

/// Symbols and decimals, read once per lookup and shared by its readers.
pub struct TokenDirectory {
    node: Arc<Node>,
    known: Mutex<HashMap<String, TokenInfo>>,
}

impl TokenDirectory {
    pub fn new(node: Arc<Node>) -> Self {
        let ether = TokenInfo::new(NATIVE, "ETH", DEFAULT_DECIMALS);
        Self {
            node,
            known: Mutex::new(HashMap::from([(NATIVE.into(), ether)])),
        }
    }

    /// The facts of each address, keyed by it in lower case.
    pub async fn load(
        &self,
        addresses: &BTreeSet<String>,
    ) -> anyhow::Result<BTreeMap<String, TokenInfo>> {
        let asked: BTreeSet<String> = addresses.iter().map(|a| a.to_lowercase()).collect();
        let mut found = self.remembered(&asked);
        let wanted: Vec<&String> = asked.iter().filter(|a| !found.contains_key(*a)).collect();
        if wanted.is_empty() {
            return Ok(found);
        }
        let ask = |selector: &'static str| wanted.iter().map(move |a| Call::new(*a, selector));
        let calls: Vec<Call> = ask(abi::SYMBOL).chain(ask(abi::DECIMALS)).collect();
        let results = self.node.multicall(&calls).await?;
        let (symbols, decimals) = results.split_at(wanted.len());
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        for ((address, symbol), decimals) in wanted.into_iter().zip(symbols).zip(decimals) {
            let token = described(address, abi::answered(symbol), abi::answered(decimals))?;
            known.insert(address.clone(), token.clone());
            found.insert(address.clone(), token);
        }
        Ok(found)
    }

    fn remembered(&self, asked: &BTreeSet<String>) -> BTreeMap<String, TokenInfo> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let token = |a: &String| Some((a.clone(), known.get(a)?.clone()));
        asked.iter().filter_map(token).collect()
    }
}

/// A token with no symbol, or one that cannot be shown, goes by the start of its address. `decimals()` is a `uint8`: an answer
/// that does not fit one is not an answer.
fn described(
    address: &str,
    symbol: Option<&[u8]>,
    decimals: Option<&[u8]>,
) -> Result<TokenInfo, abi::AbiError> {
    let mut symbol = symbol.map(abi::decode_string).unwrap_or_default();
    if !is_plain_symbol(&symbol) {
        symbol = address.chars().take(8).collect();
    }
    let decimals = decimals.map(abi::first_word).transpose()?;
    let decimals = decimals.and_then(|word| u8::try_from(word).ok());
    let decimals = decimals.map_or(DEFAULT_DECIMALS, i32::from);
    Ok(TokenInfo::new(address, symbol, decimals))
}
