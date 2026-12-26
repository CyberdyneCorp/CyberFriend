//! Aave v3 supplies, borrows and account health for one address on one chain.
//!
//! Also the price source for liquidity positions: the Aave oracle quotes every reserve in USD on the
//! chain being read, so valuing a WETH/USDC range costs no request to anyone but the node already
//! being asked.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use cyberfriend_core::pydecimal::PyDecimal;
use ruint::aliases::{U256, U512};

use super::{
    abi,
    deployments::{Deployment, NATIVE},
    liquidity_math::{apy_from_ray, integer, whole},
    node::{Call, Node, NodeError},
    positions::{ChainLending, LendingAsset, TokenDirectory, TokenInfo},
};
use crate::web::limits::{Monotonic, monotonic};

/// Aave v3 markets on these chains quote the base currency as USD with 8 decimals, for account
/// totals and the oracle alike.
pub const BASE_CURRENCY_DECIMALS: i32 = 8;
pub const HEALTH_DECIMALS: i32 = 18;
/// What the contract reports for an account without debt.
pub const NO_DEBT_HEALTH: U256 = U256::MAX;

/// How long a chain's reserve list is trusted. Aave lists a new asset a few times a year; an hour
/// late is a portfolio missing a token nobody holds yet.
pub const RESERVES_TTL: Duration = Duration::from_secs(3600);

/// A chain's public Aave state, kept per process for a while.
///
/// Keyed by chain and pool, never by who asked: what is held is the same for everyone, so sharing it
/// discloses nothing.
pub struct PublicStateCache<V> {
    ttl: Duration,
    clock: Monotonic,
    entries: Mutex<HashMap<String, (Duration, V)>>,
}

impl<V> Default for PublicStateCache<V> {
    fn default() -> Self {
        Self::new(RESERVES_TTL, monotonic())
    }
}

impl<V> PublicStateCache<V> {
    pub fn new(ttl: Duration, clock: Monotonic) -> Self {
        Self {
            ttl,
            clock,
            entries: Mutex::default(),
        }
    }
}

impl<V: Clone> PublicStateCache<V> {
    pub fn get(&self, key: &str) -> Option<V> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let (stored_at, value) = entries.get(key)?;
        let age = (self.clock)().saturating_sub(*stored_at);
        (age < self.ttl).then(|| value.clone())
    }

    pub fn put(&self, key: impl Into<String>, value: V) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.insert(key.into(), ((self.clock)(), value));
    }
}

/// Each chain's Aave reserve assets with their symbols.
pub type ReserveCache = PublicStateCache<Vec<TokenInfo>>;

/// Each chain's aTokens and debt tokens, by token address.
pub type WrapperCache = PublicStateCache<BTreeMap<String, Wrapper>>;

/// What an Aave token stands for: a supply, or a debt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrapping {
    Supply,
    Debt,
}

/// An aToken or variable-debt token, and the reserve asset behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wrapper {
    pub kind: Wrapping,
    pub underlying: TokenInfo,
}

/// Where the pool's `getReserveData` puts the aToken and the variable-debt token (Aave v3
/// `ReserveData`: configuration, indexes and rates, timestamp, id, then the aToken, stable-debt and
/// variable-debt token addresses).
const RESERVE_ATOKEN_WORD: usize = 8;
const RESERVE_VARIABLE_DEBT_WORD: usize = 10;

/// The market's contracts, from the addresses provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contracts {
    pub pool: String,
    pub data_provider: String,
    pub oracle: String,
}

/// What `getUserAccountData` says about one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub collateral_usd: PyDecimal,
    pub debt_usd: PyDecimal,
    pub available_usd: PyDecimal,
    /// `None` without debt.
    pub health_factor: Option<PyDecimal>,
}

pub fn account(data: &[u8]) -> Result<Account, abi::AbiError> {
    let [collateral, debt, available, _, _, health] = abi::first_words(data)?;
    let dollars = |value| whole(&integer(value), BASE_CURRENCY_DECIMALS);
    let indebted = health != NO_DEBT_HEALTH && !debt.is_zero();
    Ok(Account {
        collateral_usd: dollars(collateral),
        debt_usd: dollars(debt),
        available_usd: dollars(available),
        health_factor: indebted.then(|| whole(&integer(health), HEALTH_DECIMALS)),
    })
}

/// A user's raw amounts in one reserve, not both zero.
struct Stake {
    asset: String,
    supplied: PyDecimal,
    borrowed: PyDecimal,
    collateral: bool,
}

pub struct AaveReader {
    node: Arc<Node>,
    deployment: Deployment,
    tokens: Arc<TokenDirectory>,
    contracts: Mutex<Option<Contracts>>,
    reserves: Arc<ReserveCache>,
    wrappers: Arc<WrapperCache>,
}

impl AaveReader {
    pub fn new(node: Arc<Node>, deployment: Deployment, tokens: Arc<TokenDirectory>) -> Self {
        Self {
            node,
            deployment,
            tokens,
            contracts: Mutex::default(),
            reserves: Arc::default(),
            wrappers: Arc::default(),
        }
    }

    /// The caches a process shares between lookups.
    pub fn with_caches(self, reserves: Arc<ReserveCache>, wrappers: Arc<WrapperCache>) -> Self {
        Self {
            reserves,
            wrappers,
            ..self
        }
    }

    pub async fn contracts(&self) -> anyhow::Result<Contracts> {
        let held = || {
            self.contracts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(known) = held().clone() {
            return Ok(known);
        }
        let ask = |selector| Call::new(self.deployment.aave_addresses_provider, selector);
        let calls = [
            ask(abi::AAVE_GET_POOL),
            ask(abi::AAVE_GET_DATA_PROVIDER),
            ask(abi::AAVE_GET_ORACLE),
        ];
        let results = self.node.multicall(&calls).await?;
        let mut addresses = Vec::new();
        for result in &results {
            let silent = || NodeError("Aave addresses provider did not answer".into());
            let data = abi::answered(result).ok_or_else(silent)?;
            addresses.push(abi::as_address(abi::first_word(data)?));
        }
        let [pool, data_provider, oracle] = <[String; 3]>::try_from(addresses)
            .map_err(|_| NodeError("Aave addresses provider did not answer".into()))?;
        let contracts = Contracts {
            pool,
            data_provider,
            oracle,
        };
        *held() = Some(contracts.clone());
        Ok(contracts)
    }

    /// USD per whole token for each asset the oracle prices, by lower-case address.
    ///
    /// Native ether is asked for as WETH. An asset the oracle does not know is absent from the
    /// result, never zero.
    pub async fn usd_prices(
        &self,
        assets: &BTreeSet<String>,
    ) -> anyhow::Result<BTreeMap<String, PyDecimal>> {
        let oracle = self.contracts().await?.oracle;
        let wanted: BTreeSet<String> = assets.iter().map(|a| a.to_lowercase()).collect();
        let price_of = |asset: &String| {
            let asked = if asset == NATIVE {
                self.deployment.weth
            } else {
                asset
            };
            let data = abi::call(abi::AAVE_ASSET_PRICE, &[abi::address(asked)]);
            Call::new(&oracle, data)
        };
        let calls: Vec<Call> = wanted.iter().map(price_of).collect();
        let results = self.node.multicall(&calls).await?;
        let mut prices = BTreeMap::new();
        for (asset, result) in wanted.into_iter().zip(&results) {
            let Some(data) = abi::answered(result) else {
                continue;
            };
            let value = abi::first_word(data)?;
            if !value.is_zero() {
                prices.insert(asset, whole(&integer(value), BASE_CURRENCY_DECIMALS));
            }
        }
        Ok(prices)
    }

    async fn reserve_addresses(&self, pool: &str) -> anyhow::Result<Vec<String>> {
        let data = self.node.eth_call(pool, abi::AAVE_RESERVES_LIST).await?;
        Ok(abi::decode_address_array(&data)?)
    }

    /// Every asset this chain's main market lists, underlyings only.
    ///
    /// Never the aTokens or debt tokens: a wallet read over these finds the cbBTC somebody holds
    /// without counting their Aave supply a second time.
    pub async fn reserve_tokens(&self) -> anyhow::Result<Vec<TokenInfo>> {
        let pool = self.contracts().await?.pool;
        let key = self.cache_key(&pool);
        if let Some(cached) = self.reserves.get(&key) {
            return Ok(cached);
        }
        let reserves = self.reserve_addresses(&pool).await?;
        let known = self
            .tokens
            .load(&reserves.iter().cloned().collect())
            .await?;
        let tokens: Vec<TokenInfo> = reserves.iter().map(|r| known[r].clone()).collect();
        self.reserves.put(key, tokens.clone());
        Ok(tokens)
    }

    /// Every aToken and variable-debt token of the main market, by address.
    ///
    /// What lets an activity answer say "supplied 0.02 ETH" for an aToken mint instead of hiding it
    /// as a token nobody listed.
    pub async fn wrappers(&self) -> anyhow::Result<BTreeMap<String, Wrapper>> {
        let pool = self.contracts().await?.pool;
        let key = self.cache_key(&pool);
        if let Some(cached) = self.wrappers.get(&key) {
            return Ok(cached);
        }
        let reserves = self.reserve_tokens().await?;
        let ask = |reserve: &TokenInfo| reserve_data(&pool, &reserve.address);
        let calls: Vec<Call> = reserves.iter().map(ask).collect();
        let results = self.node.multicall(&calls).await?;
        let mut found = BTreeMap::new();
        for (reserve, result) in reserves.into_iter().zip(&results) {
            let words = abi::words(result.as_deref().unwrap_or_default());
            let Some(debt) = words.get(RESERVE_VARIABLE_DEBT_WORD) else {
                continue;
            };
            let wrapper = |kind| Wrapper {
                kind,
                underlying: reserve.clone(),
            };
            let supply = abi::as_address(words[RESERVE_ATOKEN_WORD]);
            found.insert(supply, wrapper(Wrapping::Supply));
            found.insert(abi::as_address(*debt), wrapper(Wrapping::Debt));
        }
        self.wrappers.put(key, found.clone());
        Ok(found)
    }

    fn cache_key(&self, pool: &str) -> String {
        format!("{}:{pool}", self.deployment.chain.key)
    }

    pub async fn lending(&self, user: &str) -> anyhow::Result<ChainLending> {
        let contracts = self.contracts().await?;
        let ask = abi::call(abi::AAVE_ACCOUNT_DATA, &[abi::address(user)]);
        let account = account(&self.node.eth_call(&contracts.pool, &ask).await?)?;
        let reserves = self.reserve_addresses(&contracts.pool).await?;
        let held = self.held(&contracts.data_provider, reserves, user).await?;
        Ok(ChainLending {
            chain: self.deployment.chain,
            collateral_usd: account.collateral_usd,
            debt_usd: account.debt_usd,
            available_usd: account.available_usd,
            health_factor: account.health_factor,
            assets: self.describe(&contracts.data_provider, held).await?,
            unreachable: String::new(),
        })
    }

    async fn held(
        &self,
        data_provider: &str,
        reserves: Vec<String>,
        user: &str,
    ) -> anyhow::Result<Vec<Stake>> {
        let ask = |reserve: &String| {
            let words = [abi::address(reserve), abi::address(user)];
            Call::new(data_provider, abi::call(abi::AAVE_USER_RESERVE, &words))
        };
        let calls: Vec<Call> = reserves.iter().map(ask).collect();
        let results = self.node.multicall(&calls).await?;
        let mut held = Vec::new();
        for (asset, result) in reserves.into_iter().zip(&results) {
            let Some(data) = abi::answered(result) else {
                continue;
            };
            let [supplied, stable, variable, .., collateral] = abi::first_words::<9>(data)?;
            let borrowed = U512::from(stable) + U512::from(variable);
            if !supplied.is_zero() || !borrowed.is_zero() {
                held.push(Stake {
                    asset,
                    supplied: integer(supplied),
                    borrowed: integer(borrowed),
                    collateral: !collateral.is_zero(),
                });
            }
        }
        Ok(held)
    }

    async fn describe(
        &self,
        data_provider: &str,
        held: Vec<Stake>,
    ) -> anyhow::Result<Vec<LendingAsset>> {
        if held.is_empty() {
            return Ok(Vec::new());
        }
        let addresses = held.iter().map(|h| h.asset.clone()).collect();
        let tokens = self.tokens.load(&addresses).await?;
        let prices = self.usd_prices(&addresses).await?;
        let ask = |stake: &Stake| reserve_data(data_provider, &stake.asset);
        let calls: Vec<Call> = held.iter().map(ask).collect();
        let rates = self.node.multicall(&calls).await?;
        let described = |(stake, result): (Stake, &Option<Vec<u8>>)| {
            let token = tokens[&stake.asset].clone();
            let words = abi::words(result.as_deref().unwrap_or_default());
            let (supply_apy, borrow_apy) = match words[..] {
                [_, _, _, _, _, supply, borrow, ..] => (apy_from_ray(supply), apy_from_ray(borrow)),
                _ => Default::default(),
            };
            LendingAsset {
                supplied: whole(&stake.supplied, token.decimals),
                borrowed: whole(&stake.borrowed, token.decimals),
                token,
                supply_apy,
                borrow_apy,
                usd_price: prices.get(&stake.asset).cloned(),
                collateral: stake.collateral,
            }
        };
        Ok(held.into_iter().zip(&rates).map(described).collect())
    }
}

/// `getReserveData`, which the pool and the data provider both have, with different answers.
fn reserve_data(contract: &str, asset: &str) -> Call {
    let data = abi::call(abi::AAVE_RESERVE_DATA, &[abi::address(asset)]);
    Call::new(contract, data)
}
