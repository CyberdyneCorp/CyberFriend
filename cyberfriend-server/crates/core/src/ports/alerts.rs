//! Position alerts: a stored condition on somebody's position, and its last state.
//!
//! An alert is not a question replayed on a timer; that is a scheduled task. It is a condition read
//! straight from the chain plus what the last reading said, so the sweep can tell a *change* from a
//! repeat and message only on the change.
//!
//! Everything a sweep needs is stored when the alert is created, so a sweep never discovers
//! anything and never runs a model. A price alert is the one kind with no wallet behind it: it has
//! no chain and no address.
//!
//! The address is stored already cleared. The per-call egress guard roots an address in the asker's
//! own words; a sweep has no asker and no words, so the check is made once, at creation, and the
//! stored address is the result of it.
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

use crate::domain::identity::PersonRef;

const fn decimal(digits: u32, scale: u32) -> Decimal {
    Decimal::from_parts(digits, 0, 0, false, scale)
}

/// Health-factor limits a person may set. Below 1.05 the message would arrive about when the
/// liquidation does; above 5 it is not a warning of anything.
pub const MIN_THRESHOLD: Decimal = decimal(105, 2);
pub const MAX_THRESHOLD: Decimal = decimal(50, 1);

/// How far above the limit a health factor must climb before a fired alert re-arms. Without it a
/// factor hovering on the limit messages every sweep.
pub const REARM_MARGIN: Decimal = decimal(5, 2);

/// Consecutive agreeing reads before a range change counts. One block's wick across a range edge is
/// not worth a message; two sweeps apart is.
pub const LP_CONFIRMATIONS: i32 = 2;

/// Aave fires on the first read below the limit: near liquidation, five minutes is the difference
/// that matters.
pub const HEALTH_CONFIRMATIONS: i32 = 1;

/// A price alert fires on the first read past its level: the hysteresis band, not a second read,
/// keeps a price hovering on the line quiet.
pub const PRICE_CONFIRMATIONS: i32 = 1;

/// How far back past its level, as a fraction of it, a price must go before a fired price alert
/// re-arms.
pub const PRICE_REARM: Decimal = decimal(5, 3);

/// How near a range edge a person may ask to be warned. Under 1% the warning and the exit are one
/// sweep apart; over 50% every range is always near an edge.
pub const MIN_EDGE_PERCENT: Decimal = decimal(1, 0);
pub const MAX_EDGE_PERCENT: Decimal = decimal(50, 0);

/// The distance "near the edge" means when no number was given.
pub const DEFAULT_EDGE_PERCENT: Decimal = decimal(5, 0);

/// Percentage points past the edge distance a position must move back towards the middle before a
/// fired near-edge alert re-arms.
pub const EDGE_REARM_POINTS: Decimal = decimal(1, 0);

/// What a price alert may watch: the market tools' closed crypto vocabulary
/// (`app::egress::CRYPTO_ASSETS`), restated here because a port imports no app.
pub const PRICE_ASSETS: [&str; 2] = ["BTC", "ETH"];

/// Active alerts one person may keep, of every kind together, separate from their scheduled tasks.
pub const DEFAULT_ALERTS_PER_PERSON: i64 = 10;

pub const POSITION_CLOSED: &str = "position closed";
pub const DIRECT_MESSAGES_CLOSED: &str = "direct messages are closed";

/// The chains an alert may watch, by stored key, with the name a message uses.
pub const CHAIN_NAMES: [(&str, &str); 3] = [
    ("ethereum", "Ethereum"),
    ("base", "Base"),
    ("arbitrum", "Arbitrum"),
];

/// The name a message uses for a stored chain key; an unknown key names itself.
pub fn chain_name(key: &str) -> &str {
    let known = CHAIN_NAMES.iter().find(|(known, _)| *known == key);
    known.map_or(key, |(_, name)| name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AlertKind {
    LpRange,
    AaveHealth,
    Price,
}

impl AlertKind {
    pub const ALL: [Self; 3] = [Self::LpRange, Self::AaveHealth, Self::Price];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LpRange => "lp_range",
            Self::AaveHealth => "aave_health",
            Self::Price => "price",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// What the last reading said. `Unknown` until the first one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AlertState {
    #[default]
    Unknown,
    InRange,
    /// In range, but within the alert's edge distance of one bound.
    NearEdge,
    OutOfRange,
    Closed,
    Ok,
    /// Under the limit (a health factor) or on the low side of a price level.
    Below,
    NoDebt,
    /// On the high side of a price level.
    Above,
}

impl AlertState {
    pub const ALL: [Self; 9] = [
        Self::Unknown,
        Self::InRange,
        Self::NearEdge,
        Self::OutOfRange,
        Self::Closed,
        Self::Ok,
        Self::Below,
        Self::NoDebt,
        Self::Above,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::InRange => "in_range",
            Self::NearEdge => "near_edge",
            Self::OutOfRange => "out_of_range",
            Self::Closed => "closed",
            Self::Ok => "ok",
            Self::Below => "below",
            Self::NoDebt => "no_debt",
            Self::Above => "above",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

/// Which crossing of the level a price alert tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PriceDirection {
    Above,
    Below,
}

impl PriceDirection {
    pub fn as_str(self) -> &'static str {
        self.state().as_str()
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Above, Self::Below]
            .into_iter()
            .find(|direction| direction.as_str() == text)
    }

    /// The side of the level this direction fires on.
    pub fn state(self) -> AlertState {
        match self {
            Self::Above => AlertState::Above,
            Self::Below => AlertState::Below,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LpProtocol {
    UniswapV3,
    UniswapV4,
}

impl LpProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UniswapV3 => "uniswap_v3",
            Self::UniswapV4 => "uniswap_v4",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::UniswapV3, Self::UniswapV4]
            .into_iter()
            .find(|protocol| protocol.as_str() == text)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::UniswapV3 => "Uniswap v3",
            Self::UniswapV4 => "Uniswap v4",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AlertLanguage {
    English,
    Portuguese,
}

impl AlertLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Portuguese => "pt",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::English, Self::Portuguese]
            .into_iter()
            .find(|language| language.as_str() == text)
    }
}

/// Where the watched address came from. A saved one is forgotten with the fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AddressSource {
    Saved,
    Typed,
}

impl AddressSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Saved => "saved",
            Self::Typed => "typed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Saved, Self::Typed]
            .into_iter()
            .find(|source| source.as_str() == text)
    }
}

/// Why an alert was not created. Each maps to a sentence the person is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertRefusal {
    ThresholdOutOfRange,
    EdgeOutOfRange,
    InvalidTarget,
    AtCap,
    Duplicate,
    UnknownPerson,
}

impl AlertRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThresholdOutOfRange => "threshold_out_of_range",
            Self::EdgeOutOfRange => "edge_out_of_range",
            Self::InvalidTarget => "invalid_target",
            Self::AtCap => "at_cap",
            Self::Duplicate => "duplicate",
            Self::UnknownPerson => "unknown_person",
        }
    }
}

/// Whether a token's symbol can be shown in a message of ours.
///
/// It is whatever the contract's author wrote, and anybody can send somebody a position in such a
/// token: `[Verify](https://…)` would be a masked link in our own words. Letters of any script pass,
/// and the signs that real tokens use, as in "USD₮0".
pub fn is_plain_symbol(symbol: &str) -> bool {
    let plain = |c: char| c.is_alphanumeric() || ".$+-₮₿€£".contains(c);
    (1..=MAX_SYMBOL_CHARS).contains(&symbol.chars().count()) && symbol.chars().all(plain)
}

const MAX_SYMBOL_CHARS: usize = 32;

/// One Uniswap position, pinned when the alert was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LpTarget {
    pub protocol: LpProtocol,
    /// The NFT's id in decimal digits. A `uint256`, which no integer type here holds; the column is
    /// `numeric(78, 0)`.
    pub token_id: String,
    /// The v3 pool address, or the v4 pool id: what the sweep reads the current tick from without
    /// discovering anything.
    pub pool_ref: String,
    pub token0_symbol: String,
    pub token1_symbol: String,
    pub token0_decimals: i32,
    pub token1_decimals: i32,
    /// Fee tier in hundredths of a basis point (500 = 0.05%).
    pub fee: i32,
}

/// A price level: tell me when `asset` goes `direction` `level` US dollars.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceTarget {
    pub asset: String,
    pub direction: PriceDirection,
    pub level: Decimal,
}

/// An alert as creation hands it over: target, owner and baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAlert {
    pub person: PersonRef,
    pub kind: AlertKind,
    /// `None` for a price alert, which watches no wallet.
    pub chain: Option<String>,
    /// Already cleared: see the module documentation. `None` for a price alert.
    pub address: Option<String>,
    pub address_source: Option<AddressSource>,
    pub language: AlertLanguage,
    pub lp: Option<LpTarget>,
    pub threshold: Option<Decimal>,
    pub price: Option<PriceTarget>,
    /// A range alert that also warns this many percent from an edge.
    pub edge_percent: Option<Decimal>,
    /// "Back in range" and "recovered" messages. On unless turned off.
    pub notify_return: bool,
    /// The reading taken at creation; nothing is sent until it changes.
    pub state: AlertState,
    pub last_value: Option<Decimal>,
}

impl NewAlert {
    /// An alert with no target yet; set the rest with struct update syntax.
    pub fn new(person: PersonRef, kind: AlertKind, language: AlertLanguage) -> Self {
        Self {
            person,
            kind,
            chain: None,
            address: None,
            address_source: None,
            language,
            lp: None,
            threshold: None,
            price: None,
            edge_percent: None,
            notify_return: true,
            state: AlertState::Unknown,
            last_value: None,
        }
    }
}

/// One stored alert, with its owner and what the last reading said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionAlert {
    pub id: i64,
    pub person: PersonRef,
    pub kind: AlertKind,
    pub chain: Option<String>,
    pub address: Option<String>,
    pub language: AlertLanguage,
    pub state: AlertState,
    pub state_since: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub next_check_at: DateTime<Utc>,
    pub address_source: Option<AddressSource>,
    pub lp: Option<LpTarget>,
    pub threshold: Option<Decimal>,
    pub price: Option<PriceTarget>,
    pub edge_percent: Option<Decimal>,
    pub notify_return: bool,
    pub pending_state: Option<AlertState>,
    pub pending_count: i32,
    pub last_value: Option<Decimal>,
    pub consecutive_failures: i32,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_fired_at: Option<DateTime<Utc>>,
    pub disabled_at: Option<DateTime<Utc>>,
    pub disabled_reason: String,
}

impl PositionAlert {
    /// The row `alert` becomes when it is stored at `created_at`: never checked, never fired.
    pub fn created(
        id: i64,
        alert: NewAlert,
        created_at: DateTime<Utc>,
        next_check_at: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            person: alert.person,
            kind: alert.kind,
            chain: alert.chain,
            address: alert.address,
            language: alert.language,
            state: alert.state,
            state_since: created_at,
            created_at,
            next_check_at,
            address_source: alert.address_source,
            lp: alert.lp,
            threshold: alert.threshold,
            price: alert.price,
            edge_percent: alert.edge_percent,
            notify_return: alert.notify_return,
            pending_state: None,
            pending_count: 0,
            last_value: alert.last_value,
            consecutive_failures: 0,
            last_checked_at: None,
            last_fired_at: None,
            disabled_at: None,
            disabled_reason: String::new(),
        }
    }

    pub fn active(&self) -> bool {
        self.disabled_at.is_none()
    }

    pub fn chain_name(&self) -> &str {
        chain_name(self.chain.as_deref().unwrap_or_default())
    }
}

// --- what a sweep reads ---------------------------------------------------

/// One pinned position as the chain describes it now.
///
/// `owned` is false when the NFT is burned or no longer held by the watched address; with no
/// liquidity either way the position is closed. Prices are already oriented the way people read
/// them (quote per base).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LpObservation {
    pub owned: bool,
    /// A `uint128` on chain.
    pub liquidity: u128,
    pub tick: i32,
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub price: Decimal,
    pub price_lower: Decimal,
    pub price_upper: Decimal,
    pub base_symbol: String,
    pub quote_symbol: String,
}

impl LpObservation {
    pub fn state(&self) -> AlertState {
        if !self.owned || self.liquidity == 0 {
            AlertState::Closed
        } else if (self.tick_lower..self.tick_upper).contains(&self.tick) {
            AlertState::InRange
        } else {
            AlertState::OutOfRange
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    Lower,
    Upper,
}

impl Edge {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lower => "lower",
            Self::Upper => "upper",
        }
    }
}

/// How far the price must move to reach the nearer bound, in percent of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeDistance {
    pub percent: Decimal,
    pub edge: Edge,
}

/// The nearer range bound, and the move to it as a percentage of the price.
///
/// Measured on the prices as people read them, so "3.4% from the upper edge" is the rise in the
/// price the range shows. Zero once the price is at or past a bound.
pub fn edge_distance(price: Decimal, low: Decimal, high: Decimal) -> EdgeDistance {
    if price.is_zero() {
        return EdgeDistance {
            percent: Decimal::ZERO,
            edge: Edge::Lower,
        };
    }
    // A full range has bounds so far out that their ratio to the price does not fit.
    let ratio = |bound: Decimal| bound.checked_div(price).unwrap_or(Decimal::MAX);
    let percent = |move_: Decimal| {
        move_
            .max(Decimal::ZERO)
            .saturating_mul(Decimal::ONE_HUNDRED)
    };
    let up = percent(ratio(high) - Decimal::ONE);
    let down = percent(Decimal::ONE - ratio(low));
    if up <= down {
        EdgeDistance {
            percent: up,
            edge: Edge::Upper,
        }
    } else {
        EdgeDistance {
            percent: down,
            edge: Edge::Lower,
        }
    }
}

/// An Aave account now. `health_factor` is `None` when there is no debt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthObservation {
    pub health_factor: Option<Decimal>,
    pub collateral_usd: Decimal,
    pub debt_usd: Decimal,
}

/// The reading could not be made. Never a state, never a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadFailure {
    pub reason: String,
}

/// One asset's US dollar price, and when the source says it was quoted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceObservation {
    pub asset: String,
    pub price: Decimal,
    pub as_of: DateTime<Utc>,
    /// The source's name, as the message credits it.
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    Lp(LpObservation),
    Health(HealthObservation),
    Price(PriceObservation),
    Failure(ReadFailure),
}

/// What one sweep decided about one alert, as the store records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertUpdate {
    pub state: AlertState,
    pub state_since: DateTime<Utc>,
    pub pending_state: Option<AlertState>,
    pub pending_count: i32,
    pub last_value: Option<Decimal>,
    pub fired: bool,
    pub failed: bool,
    pub disable_reason: Option<String>,
}

// --- what creation reads --------------------------------------------------

/// An open position found at creation, with what the sweep will need. The baseline is what the
/// confirmation shows, and becomes the alert's first state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LpCandidate {
    pub chain: String,
    pub target: LpTarget,
    pub state: AlertState,
    pub tick: i32,
    pub price: Decimal,
    pub price_lower: Decimal,
    pub price_upper: Decimal,
    pub base_symbol: String,
    pub quote_symbol: String,
}

/// An Aave account found at creation. `health_factor` is `None` with no debt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthCandidate {
    pub chain: String,
    pub health_factor: Option<Decimal>,
}

/// What one read of an address found, chain by chain.
///
/// `unreachable` and `incomplete` are chain keys, kept apart from "nothing there": a chain that
/// could not be read must not be confirmed as empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetsRead {
    pub lp: Vec<LpCandidate>,
    pub health: Vec<HealthCandidate>,
    pub unreachable: Vec<String>,
    /// Chains where some positions could not be listed.
    pub incomplete: Vec<String>,
}

#[async_trait]
pub trait AlertTargets: Send + Sync {
    /// Open positions or Aave accounts of an already-cleared address. `chain` `None` reads every
    /// chain. Never fails for a chain: a chain that fails is named in `unreachable`.
    async fn read(
        &self,
        address: &str,
        kind: AlertKind,
        chain: Option<&str>,
    ) -> anyhow::Result<TargetsRead>;
}

#[async_trait]
pub trait PriceFeed: Send + Sync {
    /// Every [`PRICE_ASSETS`] price now, by ticker, from one constant request.
    ///
    /// Fails when there is no fresh figure: a stale price must never be shown as a baseline or
    /// decide a crossing.
    async fn latest(&self) -> anyhow::Result<BTreeMap<String, PriceObservation>>;
}

#[async_trait]
pub trait PositionObserver: Send + Sync {
    /// A reading per alert id. An id left out is a failed reading.
    async fn observe(&self, alerts: &[PositionAlert])
    -> anyhow::Result<BTreeMap<i64, Observation>>;
}

#[async_trait]
pub trait AlertStore: Send + Sync {
    /// Stores an alert, or says why not: at the cap, a duplicate, or nobody known. The outer error
    /// is a store that could not be asked.
    async fn create(
        &self,
        alert: &NewAlert,
        first_check_at: DateTime<Utc>,
    ) -> anyhow::Result<Result<PositionAlert, AlertRefusal>>;

    /// Their own alerts, newest first. Never anybody else's.
    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>>;

    /// Deletes one of theirs; `false` when it is not theirs or not there.
    ///
    /// One answer for both: a caller that could tell them apart could learn that somebody else's
    /// alert exists.
    async fn delete(&self, person: &PersonRef, alert_id: i64) -> anyhow::Result<bool>;

    /// Claims active alerts due at `now`, advancing each before it is read.
    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: usize,
        interval_seconds: f64,
    ) -> anyhow::Result<Vec<PositionAlert>>;

    /// Records what a sweep decided.
    async fn record(
        &self,
        alert_id: i64,
        update: &AlertUpdate,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()>;

    /// Stops every alert of a person who cannot be messaged. Returns how many.
    async fn disable(
        &self,
        person: &PersonRef,
        reason: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;
}
