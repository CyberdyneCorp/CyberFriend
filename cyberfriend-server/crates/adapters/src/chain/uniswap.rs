//! Uniswap v3 and v4 liquidity positions for one address on one chain.
//!
//! v3 positions are listed by the chain itself. v4's position manager cannot list an owner's tokens,
//! so their IDs come from a Blockscout explorer -- and only the IDs: each is confirmed with
//! `ownerOf`, and every figure is read from the chain. An explorer that is down or wrong can hide a
//! v4 position (and the answer then says how many could not be listed); it cannot add one.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use cyberfriend_core::{pydecimal::PyDecimal, pytext};
use ruint::aliases::U256;
use serde_json::{Map, Value};

use super::{
    aave::AaveReader,
    abi::{self, AbiError},
    activity_explorer::next_cursor,
    deployments::Deployment,
    liquidity_math::{amounts, fees_owed, integer, price_at_tick, price_from_sqrt, whole},
    node::{Call, Node, NodeError},
    positions::{ChainLiquidity, LiquidityPosition, TokenDirectory, TokenInfo},
};
use crate::http::{HttpClient, Request};

/// Position NFTs read per protocol per chain. A wallet past this is a vault or a bot, and the answer
/// says the list was cut rather than pretending it is all.
pub const MAX_POSITIONS: usize = 400;

pub const EXPLORER_PAGES: usize = 4;

/// v4 positions the explorer missed that are looked for on-chain, per lookup. Each costs a binary
/// search over the chain's history (about 30 archive `eth_call`s) and one `eth_getLogs`.
pub const MAX_ARRIVALS: usize = 5;

pub const UNISWAP_V3: &str = "Uniswap v3";
pub const UNISWAP_V4: &str = "Uniswap v4";

/// The largest uint128: "everything", to `collect`.
const EVERYTHING: u128 = u128::MAX;

/// A pool as the v3 factory knows it: both tokens and the fee.
type PoolKey = (String, String, u32);

/// A position as the contracts describe it, before tokens and prices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawPosition {
    pub protocol: &'static str,
    pub token_id: U256,
    pub token0: String,
    pub token1: String,
    pub fee: u32,
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub liquidity: U256,
    pub sqrt_price_x96: U256,
    pub tick: i32,
    pub owed0: PyDecimal,
    pub owed1: PyDecimal,
    /// The v3 pool address or the v4 pool id, which is what an alert pins.
    pub pool_ref: String,
}

impl RawPosition {
    fn pool_key(&self) -> PoolKey {
        (self.token0.clone(), self.token1.clone(), self.fee)
    }
}

/// An open v4 position: its pool key and packed range, as words, and its liquidity.
struct LiveV4 {
    token_id: U256,
    key: [U256; 6],
    liquidity: U256,
    pool_id: String,
}

impl LiveV4 {
    fn range(&self) -> (i32, i32) {
        (abi::int24(self.key[5] >> 8), abi::int24(self.key[5] >> 32))
    }
}

pub struct UniswapReader {
    node: Arc<Node>,
    deployment: Deployment,
    tokens: Arc<TokenDirectory>,
    prices: Arc<AaveReader>,
    explorer: Arc<dyn HttpClient>,
}

impl UniswapReader {
    pub fn new(
        node: Arc<Node>,
        deployment: Deployment,
        tokens: Arc<TokenDirectory>,
        prices: Arc<AaveReader>,
        explorer: Arc<dyn HttpClient>,
    ) -> Self {
        Self {
            node,
            deployment,
            tokens,
            prices,
            explorer,
        }
    }

    pub async fn liquidity(&self, owner: &str) -> anyhow::Result<ChainLiquidity> {
        let mut found = ChainLiquidity::new(self.deployment.chain);
        let mut raw = self.v3(owner, &mut found.notes).await?;
        raw.extend(self.v4(owner, &mut found.notes).await?);
        if !raw.is_empty() {
            found.positions = self.present(raw).await?;
        }
        Ok(found)
    }

    // --- v3 ---------------------------------------------------------------

    async fn v3(&self, owner: &str, notes: &mut Vec<String>) -> anyhow::Result<Vec<RawPosition>> {
        let manager = self.deployment.v3_position_manager;
        let count = self.count(manager, owner, UNISWAP_V3, notes).await?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let index = |i| {
            let words = [abi::address(owner), abi::uint(U256::from(i))];
            Call::new(manager, abi::call(abi::TOKEN_OF_OWNER_BY_INDEX, &words))
        };
        let calls: Vec<Call> = (0..count).map(index).collect();
        let mut ids = Vec::new();
        for result in &self.node.multicall(&calls).await? {
            if let Some(data) = abi::answered(result) {
                ids.push(abi::first_word(data)?);
            }
        }
        let details = self
            .node
            .multicall(&about_each(manager, abi::V3_POSITIONS, &ids))
            .await?;
        let mut positions = Vec::new();
        for (token_id, result) in ids.into_iter().zip(&details) {
            let Some(data) = abi::answered(result) else {
                continue;
            };
            let position = v3_position(token_id, data)?;
            // Open positions only. A wallet that has LP'd for a while holds dozens of withdrawn
            // NFTs, and listing or counting them buried the ones that are earning.
            if !position.liquidity.is_zero() {
                positions.push(position);
            }
        }
        self.read_v3_pools(&mut positions).await?;
        self.read_v3_fees(owner, &mut positions).await;
        Ok(positions)
    }

    /// Fills in each position's pool address and that pool's current price.
    async fn read_v3_pools(&self, positions: &mut [RawPosition]) -> anyhow::Result<()> {
        if positions.is_empty() {
            return Ok(());
        }
        let keys: BTreeSet<PoolKey> = positions.iter().map(RawPosition::pool_key).collect();
        let get_pool = |(token0, token1, fee): &PoolKey| {
            let fee = abi::uint(U256::from(*fee));
            let words = [abi::address(token0), abi::address(token1), fee];
            let data = abi::call(abi::V3_GET_POOL, &words);
            Call::new(self.deployment.v3_factory, data)
        };
        let calls: Vec<Call> = keys.iter().map(get_pool).collect();
        let mut pools: Vec<(PoolKey, String)> = Vec::new();
        for (key, result) in keys.into_iter().zip(&self.node.multicall(&calls).await?) {
            if let Some(data) = abi::answered(result) {
                pools.push((key, abi::as_address(abi::first_word(data)?)));
            }
        }
        let slot0 = |(_, pool): &(PoolKey, String)| Call::new(pool, abi::V3_SLOT0);
        let calls: Vec<Call> = pools.iter().map(slot0).collect();
        let slots = self.node.multicall(&calls).await?;
        let mut state = BTreeMap::new();
        for ((key, pool), result) in pools.into_iter().zip(&slots) {
            let (sqrt_price, tick) = slot0_price(abi::answered(result))?;
            state.insert(key, (pool, sqrt_price, tick));
        }
        for position in positions {
            if let Some((pool, sqrt_price, tick)) = state.get(&position.pool_key()) {
                position.pool_ref.clone_from(pool);
                position.sqrt_price_x96 = *sqrt_price;
                position.tick = *tick;
            }
        }
        Ok(())
    }

    /// Uncollected fees, by simulating `collect` as the owner.
    ///
    /// One `eth_call` each: the manager only lets the owner collect, and a multicall's sender is the
    /// multicall contract. Where it fails, the fees last written to the position are kept.
    async fn read_v3_fees(&self, owner: &str, positions: &mut [RawPosition]) {
        for position in positions {
            match self.collectable(owner, position.token_id).await {
                Ok([owed0, owed1]) => {
                    position.owed0 = integer(owed0);
                    position.owed1 = integer(owed1);
                }
                Err(error) => {
                    let error = self.node.redact(&error.to_string());
                    tracing::warn!(error, "chain.v3_collect_failed");
                }
            }
        }
    }

    async fn collectable(&self, owner: &str, token_id: U256) -> anyhow::Result<[U256; 2]> {
        let everything = abi::uint(U256::from(EVERYTHING));
        let words = [
            abi::uint(token_id),
            abi::address(owner),
            everything.clone(),
            everything,
        ];
        let data = abi::call(abi::V3_COLLECT, &words);
        let manager = self.deployment.v3_position_manager;
        let answer = self.node.eth_call_from(owner, manager, &data).await?;
        Ok(abi::first_words(&answer)?)
    }

    // --- v4 ---------------------------------------------------------------

    async fn v4(&self, owner: &str, notes: &mut Vec<String>) -> anyhow::Result<Vec<RawPosition>> {
        let manager = self.deployment.v4_position_manager;
        let count = self.count(manager, owner, UNISWAP_V4, notes).await?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let listed = self.v4_ids(owner).await.unwrap_or_else(|error| {
            let error = pytext::head(&error.to_string(), 200).to_owned();
            let chain = self.deployment.chain.key;
            tracing::warn!(chain, error, "chain.v4_explorer_failed");
            Vec::new()
        });
        let mut ids = self.owned(owner, listed).await?;
        if ids.len() < count {
            // The explorer is behind, down, or does not index this manager at all (Arbitrum returned
            // nothing for a day-old position). Find where each missing position arrived, and still
            // confirm it.
            let arrived = self.arrivals(owner, &ids, count).await?;
            ids.extend(self.owned(owner, arrived).await?);
        }
        if ids.len() < count {
            let missing = count - ids.len();
            notes.push(format!(
                "{missing} Uniswap v4 position(s) could not be listed"
            ));
        }
        self.v4_positions(&ids).await
    }

    /// The candidates the chain says `owner` holds now. Nothing else counts.
    async fn owned(&self, owner: &str, candidates: Vec<U256>) -> anyhow::Result<Vec<U256>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let manager = self.deployment.v4_position_manager;
        let calls = about_each(manager, abi::OWNER_OF, &candidates);
        let owners = self.node.multicall(&calls).await?;
        let me = owner.to_lowercase();
        let mut owned = Vec::new();
        for (token_id, result) in candidates.into_iter().zip(&owners) {
            let Some(data) = abi::answered(result) else {
                continue;
            };
            if abi::as_address(abi::first_word(data)?) == me {
                owned.push(token_id);
            }
        }
        Ok(owned)
    }

    /// Token IDs of v4 positions that arrived at `owner`, found by history.
    ///
    /// Scanning the logs of recent blocks covered about 17 hours on Arbitrum. Instead the owner's
    /// balance is binary-searched over archive state for the last block where it was below `count`;
    /// the position arrived in the next block, whose `Transfer` log names it. Then one lower, for
    /// the next.
    async fn arrivals(
        &self,
        owner: &str,
        known: &[U256],
        count: usize,
    ) -> anyhow::Result<Vec<U256>> {
        let manager = self.deployment.v4_position_manager;
        let recipient = format!("0x{}", abi::address(owner));
        let topics = [Some(abi::TRANSFER_TOPIC.into()), None, Some(recipient)];
        let mut found = Vec::new();
        let mut high = self.node.block_number().await?;
        let missing = count - known.len();
        for target in (0..=count).rev().take(missing.min(MAX_ARRIVALS)) {
            let Some(below) = self.last_block_below(owner, target, high).await? else {
                break;
            };
            let arrival = below + 1;
            let entries = self.node.logs(manager, &topics, arrival, arrival).await?;
            for entry in &entries {
                match token_id(entry)? {
                    Some(id) if !known.contains(&id) && !found.contains(&id) => found.push(id),
                    _ => {}
                }
            }
            high = below;
        }
        Ok(found)
    }

    /// The last block at or before `high` where `owner` held fewer than `target`.
    async fn last_block_below(
        &self,
        owner: &str,
        target: usize,
        mut high: u64,
    ) -> anyhow::Result<Option<u64>> {
        let target = U256::from(target);
        if self.balance_at(owner, high).await? < target {
            return Ok(Some(high));
        }
        let mut low = 0;
        if self.balance_at(owner, low).await? >= target {
            return Ok(None);
        }
        // Invariant: balance(low) < target <= balance(high).
        while high - low > 1 {
            let middle = low.midpoint(high);
            if self.balance_at(owner, middle).await? >= target {
                high = middle;
            } else {
                low = middle;
            }
        }
        Ok(Some(low))
    }

    /// The balance then, or 0 where that state cannot be read.
    ///
    /// Arbitrum refuses state from before its 2022 upgrade, long before v4 existed, so 0 is the true
    /// answer there. A transient failure read as 0 can only make the search miss a position, never
    /// invent one: every candidate is still confirmed with `ownerOf`.
    async fn balance_at(&self, owner: &str, block: u64) -> anyhow::Result<U256> {
        let manager = self.deployment.v4_position_manager;
        let data = abi::call(abi::BALANCE_OF, &[abi::address(owner)]);
        match self.node.eth_call_at(block, manager, &data).await {
            Ok(answer) => Ok(abi::first_word(&answer).unwrap_or_default()),
            Err(error) if error.is::<NodeError>() => Ok(U256::ZERO),
            Err(error) => Err(error),
        }
    }

    /// Candidate token IDs from the explorer.
    async fn v4_ids(&self, owner: &str) -> anyhow::Result<Vec<U256>> {
        let url = format!(
            "{}/api/v2/tokens/{}/instances",
            self.deployment.blockscout, self.deployment.v4_position_manager
        );
        let mut cursor = Vec::new();
        let mut ids = Vec::new();
        for _ in 0..EXPLORER_PAGES {
            let request = Request::get(&url)?
                .query([("holder_address_hash", owner)])
                .query(cursor);
            let body: Value = self.explorer.send(request).await?.successful()?.parse()?;
            for item in body["items"].as_array().into_iter().flatten() {
                ids.push(listed_id(&item["id"])?);
            }
            match body["next_page_params"].as_object() {
                Some(following) if !following.is_empty() => cursor = next_cursor(following),
                _ => break,
            }
        }
        ids.truncate(MAX_POSITIONS);
        Ok(ids)
    }

    /// Open positions only: an ID with no liquidity is dropped.
    async fn v4_positions(&self, ids: &[U256]) -> anyhow::Result<Vec<RawPosition>> {
        let live = self.live_v4(ids).await?;
        if live.is_empty() {
            return Ok(Vec::new());
        }
        let calls: Vec<Call> = live.iter().flat_map(|p| self.v4_state_calls(p)).collect();
        let state = self.node.multicall(&calls).await?;
        let positions = live.iter().zip(state.as_chunks().0);
        Ok(positions
            .map(|(live, state)| v4_position(live, state))
            .collect::<Result<_, _>>()?)
    }

    async fn live_v4(&self, ids: &[U256]) -> anyhow::Result<Vec<LiveV4>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let manager = self.deployment.v4_position_manager;
        let mut calls = about_each(manager, abi::V4_POOL_AND_POSITION, ids);
        calls.extend(about_each(manager, abi::V4_POSITION_LIQUIDITY, ids));
        let results = self.node.multicall(&calls).await?;
        let (infos, liquidities) = results.split_at(ids.len());
        let mut live = Vec::new();
        for ((token_id, info), liquidity) in ids.iter().zip(infos).zip(liquidities) {
            let liquidity = abi::answered(liquidity).map(abi::first_word).transpose()?;
            let liquidity = liquidity.unwrap_or_default();
            let Some(info) = abi::answered(info).filter(|_| !liquidity.is_zero()) else {
                continue;
            };
            let key = abi::first_words(info)?;
            live.push(LiveV4 {
                token_id: *token_id,
                key,
                liquidity,
                // The pool id is the hash of the pool key, the first five words.
                pool_id: hex::encode(abi::keccak256(&info[..5 * abi::WORD])),
            });
        }
        Ok(live)
    }

    /// The three answers [`v4_position`] reads, in its order.
    fn v4_state_calls(&self, position: &LiveV4) -> [Call; 3] {
        let (lower, upper) = position.range();
        let (lower, upper) = (abi::int(lower), abi::int(upper));
        let pool = position.pool_id.clone();
        let manager = abi::address(self.deployment.v4_position_manager);
        let token_id = abi::uint(position.token_id);
        let growth = [pool.clone(), lower.clone(), upper.clone()];
        let info = [pool.clone(), manager, lower, upper, token_id];
        let view = |data| Call::new(self.deployment.v4_state_view, data);
        [
            view(abi::call(abi::V4_SLOT0, &[pool])),
            view(abi::call(abi::V4_FEE_GROWTH_INSIDE, &growth)),
            view(abi::call(abi::V4_POSITION_INFO, &info)),
        ]
    }

    // --- shared -----------------------------------------------------------

    async fn count(
        &self,
        manager: &str,
        owner: &str,
        name: &str,
        notes: &mut Vec<String>,
    ) -> anyhow::Result<usize> {
        let data = abi::call(abi::BALANCE_OF, &[abi::address(owner)]);
        let count = abi::first_word(&self.node.eth_call(manager, &data).await?)?;
        if count > U256::from(MAX_POSITIONS) {
            notes.push(format!(
                "only the first {MAX_POSITIONS} of {count} {name} NFTs were read"
            ));
        }
        Ok(usize::try_from(count).map_or(MAX_POSITIONS, |count| count.min(MAX_POSITIONS)))
    }

    async fn present(&self, mut raw: Vec<RawPosition>) -> anyhow::Result<Vec<LiquidityPosition>> {
        let sides = |p: &RawPosition| [p.token0.clone(), p.token1.clone()];
        let addresses: BTreeSet<String> = raw.iter().flat_map(sides).collect();
        let tokens = self.tokens.load(&addresses).await?;
        // Shown without USD rather than not at all.
        let prices = self.prices.usd_prices(&addresses).await;
        let prices = prices.unwrap_or_else(|error| {
            let error = self.node.redact(&error.to_string());
            tracing::warn!(error, "chain.lp_prices_failed");
            BTreeMap::new()
        });
        raw.sort_by_key(|p| (p.protocol, p.token_id));
        let token = |address: &String| tokens[address].clone();
        let present = |p: &RawPosition| {
            let (token0, token1) = (token(&p.token0), token(&p.token1));
            present_one(p, token0, token1, &prices)
        };
        Ok(raw.iter().map(present).collect())
    }
}

/// One call per token ID, with it as the only argument.
fn about_each(manager: &str, selector: &str, ids: &[U256]) -> Vec<Call> {
    let ask = |id: &U256| Call::new(manager, abi::call(selector, &[abi::uint(*id)]));
    ids.iter().map(ask).collect()
}

/// An ID as the explorer writes it, in decimal.
fn listed_id(id: &Value) -> anyhow::Result<U256> {
    let digits = match id {
        Value::String(text) => pytext::strip(text).to_owned(),
        other => other.to_string(),
    };
    let decimal = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    anyhow::ensure!(
        decimal,
        "the explorer listed something that is not a token ID"
    );
    Ok(U256::from_str_radix(&digits, 10)?)
}

/// The token a `Transfer` log is about.
fn token_id(entry: &Map<String, Value>) -> Result<Option<U256>, AbiError> {
    let topic = entry.get("topics").and_then(|topics| topics.get(3));
    topic
        .map(|topic| abi::quantity(topic.as_str().unwrap_or_default()))
        .transpose()
}

/// A pool's square-root price and tick, or zeros when it did not answer.
fn slot0_price(slot0: Option<&[u8]>) -> Result<(U256, i32), AbiError> {
    let Some(data) = slot0 else {
        return Ok((U256::ZERO, 0));
    };
    let [sqrt_price, tick] = abi::first_words(data)?;
    Ok((sqrt_price, abi::int24(tick)))
}

fn v3_position(token_id: U256, data: &[u8]) -> Result<RawPosition, AbiError> {
    let words = abi::first_words::<12>(data)?;
    let [
        _,
        _,
        token0,
        token1,
        fee,
        lower,
        upper,
        liquidity,
        _,
        _,
        owed0,
        owed1,
    ] = words;
    Ok(RawPosition {
        protocol: UNISWAP_V3,
        token_id,
        token0: abi::as_address(token0),
        token1: abi::as_address(token1),
        fee: abi::uint24(fee),
        tick_lower: abi::int24(lower),
        tick_upper: abi::int24(upper),
        liquidity,
        owed0: integer(owed0),
        owed1: integer(owed1),
        ..RawPosition::default()
    })
}

fn v4_position(live: &LiveV4, state: &[Option<Vec<u8>>; 3]) -> Result<RawPosition, AbiError> {
    let [slot0, growth, info] = state.each_ref().map(abi::answered);
    let (tick_lower, tick_upper) = live.range();
    let (sqrt_price_x96, tick) = slot0_price(slot0)?;
    let (mut owed0, mut owed1) = (PyDecimal::zero(), PyDecimal::zero());
    if let (Some(growth), Some(info)) = (growth, info) {
        let [inside0, inside1] = abi::first_words(growth)?;
        let [_, last0, last1] = abi::first_words(info)?;
        owed0 = integer(fees_owed(inside0, last0, live.liquidity));
        owed1 = integer(fees_owed(inside1, last1, live.liquidity));
    }
    Ok(RawPosition {
        protocol: UNISWAP_V4,
        token_id: live.token_id,
        token0: abi::as_address(live.key[0]),
        token1: abi::as_address(live.key[1]),
        fee: abi::uint24(live.key[2]),
        tick_lower,
        tick_upper,
        liquidity: live.liquidity,
        sqrt_price_x96,
        tick,
        owed0,
        owed1,
        pool_ref: format!("0x{}", live.pool_id),
    })
}

fn present_one(
    p: &RawPosition,
    token0: TokenInfo,
    token1: TokenInfo,
    prices: &BTreeMap<String, PyDecimal>,
) -> LiquidityPosition {
    let (decimals0, decimals1) = (token0.decimals, token1.decimals);
    let priced = !p.sqrt_price_x96.is_zero();
    let (raw0, raw1) = if priced && !p.liquidity.is_zero() {
        amounts(p.liquidity, p.sqrt_price_x96, p.tick_lower, p.tick_upper)
    } else {
        Default::default()
    };
    let price = if priced {
        price_from_sqrt(p.sqrt_price_x96, decimals0, decimals1)
    } else {
        PyDecimal::zero()
    };
    let known0 = prices.get(&token0.address).cloned();
    let known1 = prices.get(&token1.address).cloned();
    // One side priced and the pool's own price for the other. Flagged, because a thin pool's price
    // is a mark, not what the tokens would sell for.
    let pool_priced = priced && known0.is_some() != known1.is_some();
    let (usd0, usd1) = match (known0, known1) {
        (None, Some(usd1)) if priced => (Some(&price * &usd1), Some(usd1)),
        (Some(usd0), None) if priced => {
            let usd1 = &usd0 / &price;
            (Some(usd0), Some(usd1))
        }
        known => known,
    };
    LiquidityPosition {
        protocol: p.protocol,
        token_id: p.token_id,
        fee: p.fee,
        liquidity: p.liquidity,
        tick: p.tick,
        tick_lower: p.tick_lower,
        tick_upper: p.tick_upper,
        price,
        price_lower: price_at_tick(p.tick_lower, decimals0, decimals1),
        price_upper: price_at_tick(p.tick_upper, decimals0, decimals1),
        amount0: whole(&raw0, decimals0),
        amount1: whole(&raw1, decimals1),
        fees0: whole(&p.owed0, decimals0),
        fees1: whole(&p.owed1, decimals1),
        usd0,
        usd1,
        token0,
        token1,
        pool_priced,
        pool_ref: p.pool_ref.clone(),
    }
}
