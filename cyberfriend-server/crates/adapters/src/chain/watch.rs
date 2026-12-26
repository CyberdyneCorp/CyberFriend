//! Reads every due position alert in one `aggregate3` per chain.
//!
//! An alert already knows its position, so after creation it needs only a few words: who owns the NFT
//! now, its ticks and liquidity, and the pool's current tick; or, for Aave, one
//! `getUserAccountData`. Those are folded into a single Multicall3 call per chain however many alerts
//! are due, which is about three requests a sweep for the alerts people actually keep.
//!
//! Per alert, a fixed set of calls:
//!
//! * Uniswap v3: `ownerOf` and `positions` on the position manager, and `slot0` on the pool stored at
//!   creation.
//! * Uniswap v4: `ownerOf`, `getPoolAndPositionInfo` and `getPositionLiquidity` on the position
//!   manager, and `getSlot0` on the StateView for the pool id stored at creation.
//! * Aave v3: `getUserAccountData` on the pool, which is resolved once from the addresses provider and
//!   kept for the life of the process.
//!
//! This is an egress path with no asker behind it. The address it sends was cleared when the alert was
//! made; this module never sees anything but a stored alert. It has its own `RateLimiter`, so a sweep
//! never spends the spacing interactive lookups rely on, and a hard cap on calls per chain per sweep.
//!
//! A chain that cannot be read is a `ReadFailure` for each of its alerts, never an empty reading:
//! "could not see it" must not become "it closed".
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_core::{
    ports::alerts::{
        AlertKind, HealthObservation, LpObservation, LpProtocol, LpTarget, Observation,
        PositionAlert, PositionObserver, ReadFailure,
    },
    pydecimal::PyDecimal,
    pytext,
};
use indexmap::IndexMap;
use ruint::aliases::U256;
use rust_decimal::Decimal;

use super::{
    aave,
    abi::{self, AbiError},
    deployments::{DEPLOYMENTS, Deployment},
    liquidity_math::price_at_tick,
    node::{Call, DEFAULT_CHUNK, Node},
    positions::TokenInfo,
    positions_render::orient,
};
use crate::{
    http::{self, HttpClient},
    web::limits::RateLimiter,
};

/// Per chain. One multicall, so far more than it needs; bounded all the same.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

pub const MAX_CHUNKS_PER_CHAIN: usize = 10;
/// A sweep's hard ceiling per chain. Alerts past it are read next sweep.
pub const MAX_CALLS_PER_CHAIN: usize = MAX_CHUNKS_PER_CHAIN * DEFAULT_CHUNK;

/// Spacing between this watcher's chain reads, on its own limiter.
pub const MIN_INTERVAL: Duration = Duration::from_millis(500);

/// Reads alerts over Infura, one multicall per chain.
pub struct ChainWatcher {
    key: String,
    client: Arc<dyn HttpClient>,
    deployments: Vec<Deployment>,
    limiter: RateLimiter,
    timeout: Duration,
    endpoints: HashMap<String, String>,
    max_calls: usize,
    aave_pools: Mutex<HashMap<&'static str, String>>,
}

impl ChainWatcher {
    pub fn new(infura_key: &str, client: Arc<dyn HttpClient>) -> Self {
        Self {
            key: infura_key.into(),
            client,
            deployments: DEPLOYMENTS.into(),
            limiter: RateLimiter::new(MIN_INTERVAL),
            timeout: DEFAULT_TIMEOUT,
            endpoints: HashMap::new(),
            max_calls: MAX_CALLS_PER_CHAIN,
            aave_pools: Mutex::default(),
        }
    }

    pub fn with_deployments(self, deployments: &[Deployment]) -> Self {
        Self {
            deployments: deployments.into(),
            ..self
        }
    }

    pub fn with_limiter(self, limiter: RateLimiter) -> Self {
        Self { limiter, ..self }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    /// Endpoints to use instead of Infura's, by chain key.
    pub fn with_endpoints(self, endpoints: HashMap<String, String>) -> Self {
        Self { endpoints, ..self }
    }

    pub fn with_max_calls(self, max_calls: usize) -> Self {
        Self { max_calls, ..self }
    }

    async fn observe_chain(
        &self,
        chain: &str,
        alerts: &[&PositionAlert],
    ) -> Vec<(i64, Observation)> {
        let Some(deployment) = self.deployments.iter().find(|d| d.chain.key == chain) else {
            return all_failed(alerts, "chain not configured");
        };
        if !self.limiter.acquire().await {
            return all_failed(alerts, "rate limited");
        }
        match tokio::time::timeout(self.timeout, self.read(deployment, alerts)).await {
            Ok(Ok(readings)) => readings,
            Ok(Err(error)) => {
                let error = http::redact(&error.to_string(), &self.key);
                let error = pytext::head(&error, 300);
                tracing::warn!(chain, error, "alerts.chain_failed");
                all_failed(alerts, "could not be reached")
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(chain, timeout, "alerts.chain_timeout");
                all_failed(alerts, "timed out")
            }
        }
    }

    async fn read(
        &self,
        deployment: &Deployment,
        alerts: &[&PositionAlert],
    ) -> anyhow::Result<Vec<(i64, Observation)>> {
        let endpoint = endpoint(deployment, &self.endpoints, &self.key);
        let node = Node::new(endpoint, self.client.clone(), &self.key);
        let mut pool = String::new();
        if alerts.iter().any(|a| a.kind == AlertKind::AaveHealth) {
            pool = self.aave_pool(&node, deployment).await?;
        }
        let mut planned = Vec::new();
        let mut calls = Vec::new();
        let mut readings = Vec::new();
        for alert in alerts {
            let needed = calls_for(alert, deployment, &pool);
            if needed.is_empty() || calls.len() + needed.len() > self.max_calls {
                readings.push((alert.id, failure("not read this sweep")));
                continue;
            }
            planned.push((alert, needed.len()));
            calls.extend(needed);
        }
        let results = node.multicall(&calls).await?;
        let mut rest = &results[..];
        for (alert, count) in planned {
            let (own, following) = rest.split_at(count);
            readings.push((alert.id, decode(alert, own)?));
            rest = following;
        }
        Ok(readings)
    }

    async fn aave_pool(&self, node: &Node, deployment: &Deployment) -> anyhow::Result<String> {
        let held = || {
            self.aave_pools
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let key = deployment.chain.key;
        if let Some(known) = held().get(key) {
            return Ok(known.clone());
        }
        let pool = aave_pool(node, deployment).await?;
        held().insert(key, pool.clone());
        Ok(pool)
    }
}

#[async_trait]
impl PositionObserver for ChainWatcher {
    async fn observe(
        &self,
        alerts: &[PositionAlert],
    ) -> anyhow::Result<BTreeMap<i64, Observation>> {
        let mut by_chain: IndexMap<&str, Vec<&PositionAlert>> = IndexMap::new();
        for alert in alerts {
            // A price alert has no chain, and is never handed here; if one were, "" is a chain with
            // no deployment, so a failed read.
            let chain = alert.chain.as_deref().unwrap_or_default();
            by_chain.entry(chain).or_default().push(alert);
        }
        let mut readings = BTreeMap::new();
        // One chain after another, as the positions reader does: bursts across chains are what
        // Infura's per-second limit punishes.
        for (chain, group) in by_chain {
            readings.extend(self.observe_chain(chain, &group).await);
        }
        Ok(readings)
    }
}

fn failure(reason: &str) -> Observation {
    Observation::Failure(ReadFailure {
        reason: reason.into(),
    })
}

fn all_failed(alerts: &[&PositionAlert], reason: &str) -> Vec<(i64, Observation)> {
    alerts.iter().map(|a| (a.id, failure(reason))).collect()
}

/// A chain's endpoint: the one configured for it, or Infura's.
pub(super) fn endpoint(
    deployment: &Deployment,
    configured: &HashMap<String, String>,
    key: &str,
) -> String {
    let own = configured.get(deployment.chain.key);
    let own = own.filter(|endpoint| !endpoint.is_empty()).cloned();
    own.unwrap_or_else(|| deployment.chain.endpoint(key))
}

/// The Aave pool, from the addresses provider.
pub(super) async fn aave_pool(node: &Node, deployment: &Deployment) -> anyhow::Result<String> {
    let provider = deployment.aave_addresses_provider;
    let answer = node.eth_call(provider, abi::AAVE_GET_POOL).await?;
    Ok(abi::as_address(abi::first_word(&answer)?))
}

// --- calls --------------------------------------------------------------------

/// The fixed calls one alert needs, in the order [`decode`] reads them. None for an alert that does
/// not say what to read.
pub fn calls_for(alert: &PositionAlert, deployment: &Deployment, aave_pool: &str) -> Vec<Call> {
    let Some(address) = &alert.address else {
        return Vec::new();
    };
    if alert.kind == AlertKind::AaveHealth {
        let data = abi::call(abi::AAVE_ACCOUNT_DATA, &[abi::address(address)]);
        return vec![Call::new(aave_pool, data)];
    }
    let Some(lp) = &alert.lp else {
        return Vec::new();
    };
    let Ok(token_id) = U256::from_str_radix(&lp.token_id, 10) else {
        return Vec::new();
    };
    let about = |manager: &str, selector| {
        let data = abi::call(selector, &[abi::uint(token_id)]);
        Call::new(manager, data)
    };
    match lp.protocol {
        LpProtocol::UniswapV3 => {
            let manager = deployment.v3_position_manager;
            vec![
                about(manager, abi::OWNER_OF),
                about(manager, abi::V3_POSITIONS),
                Call::new(&lp.pool_ref, abi::V3_SLOT0),
            ]
        }
        LpProtocol::UniswapV4 => {
            let manager = deployment.v4_position_manager;
            let pool = lp.pool_ref.strip_prefix("0x").unwrap_or(&lp.pool_ref);
            let slot0 = abi::call(abi::V4_SLOT0, &[pool.to_owned()]);
            vec![
                about(manager, abi::OWNER_OF),
                about(manager, abi::V4_POOL_AND_POSITION),
                about(manager, abi::V4_POSITION_LIQUIDITY),
                Call::new(deployment.v4_state_view, slot0),
            ]
        }
    }
}

// --- decoding -----------------------------------------------------------------

/// What the answers to [`calls_for`] say about the alert.
pub fn decode(alert: &PositionAlert, results: &[Option<Vec<u8>>]) -> Result<Observation, AbiError> {
    let answer = |index: usize| results.get(index).and_then(|r| r.as_deref());
    if alert.kind == AlertKind::AaveHealth {
        return health_reading(answer(0));
    }
    let Some(lp) = &alert.lp else {
        return Ok(failure("no position stored"));
    };
    let closed = Observation::Lp(LpObservation::default());
    if !owned_by(answer(0), alert.address.as_deref())? {
        return Ok(closed);
    }
    let position = match lp.protocol {
        LpProtocol::UniswapV3 => answer(1).map(v3_state).transpose()?,
        LpProtocol::UniswapV4 => match (answer(1), answer(2)) {
            (Some(info), Some(liquidity)) => Some(v4_state(info, liquidity)?),
            _ => None,
        },
    };
    let Some((liquidity, tick_lower, tick_upper)) = position else {
        return Ok(closed);
    };
    let Some(slot0) = results.last().and_then(|r| r.as_deref()) else {
        return Ok(failure("pool did not answer"));
    };
    let [_, tick] = abi::first_words(slot0)?;
    let tick = abi::int24(tick);
    Ok(Observation::Lp(lp_observation(
        lp, liquidity, tick, tick_lower, tick_upper,
    )))
}

/// A reverted `ownerOf` is a burned NFT: not owned by anybody.
fn owned_by(answer: Option<&[u8]>, address: Option<&str>) -> Result<bool, AbiError> {
    let (Some(answer), Some(address)) = (answer, address) else {
        return Ok(false);
    };
    Ok(abi::as_address(abi::first_word(answer)?) == address.to_lowercase())
}

/// Liquidity and range, from `positions`.
fn v3_state(position: &[u8]) -> Result<(U256, i32, i32), AbiError> {
    let [_, _, _, _, _, lower, upper, liquidity] = abi::first_words(position)?;
    Ok((liquidity, abi::int24(lower), abi::int24(upper)))
}

/// Liquidity and range, from the packed position info.
fn v4_state(info: &[u8], liquidity: &[u8]) -> Result<(U256, i32, i32), AbiError> {
    let [_, _, _, _, _, packed] = abi::first_words(info)?;
    let liquidity = abi::first_word(liquidity)?;
    Ok((liquidity, abi::int24(packed >> 8), abi::int24(packed >> 32)))
}

/// A figure as an alert stores it. One too large for that, such as the end of a full range, is the
/// largest there is.
pub(super) fn stored(value: &PyDecimal) -> Decimal {
    value.to_rust_decimal().unwrap_or(Decimal::MAX)
}

/// A reading with its prices, quoted the way the positions answer quotes them.
pub fn lp_observation(
    lp: &LpTarget,
    liquidity: U256,
    tick: i32,
    tick_lower: i32,
    tick_upper: i32,
) -> LpObservation {
    let token0 = TokenInfo::new("", &lp.token0_symbol, lp.token0_decimals);
    let token1 = TokenInfo::new("", &lp.token1_symbol, lp.token1_decimals);
    let price_at = |tick| price_at_tick(tick, token0.decimals, token1.decimals);
    let (price, low, high) = (price_at(tick), price_at(tick_lower), price_at(tick_upper));
    let quote = orient(&token0, &token1, price, low, high);
    LpObservation {
        owned: true,
        liquidity: u128::try_from(liquidity).unwrap_or(u128::MAX),
        tick,
        tick_lower,
        tick_upper,
        price: stored(&quote.price),
        price_lower: stored(&quote.low),
        price_upper: stored(&quote.high),
        base_symbol: quote.base.symbol.clone(),
        quote_symbol: quote.quote.symbol.clone(),
    }
}

pub fn health_reading(answer: Option<&[u8]>) -> Result<Observation, AbiError> {
    let Some(answer) = answer else {
        return Ok(failure("Aave did not answer"));
    };
    let account = aave::account(answer)?;
    Ok(Observation::Health(HealthObservation {
        health_factor: account.health_factor.as_ref().map(stored),
        collateral_usd: stored(&account.collateral_usd),
        debt_usd: stored(&account.debt_usd),
    }))
}
