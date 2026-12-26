//! Stores, readers and readings for the alert tests.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        alert_requests::AlertRequests,
        alerts::{AlertService, DEFAULT_SWEEP_SECONDS},
        clock::fixed_clock,
        schedules::TaskMessenger,
    },
    domain::identity::PersonRef,
    ports::{
        alerts::{
            AlertKind, AlertRefusal, AlertState, AlertStore, AlertTargets, AlertUpdate,
            LpObservation, LpProtocol, LpTarget, NewAlert, Observation, PositionAlert,
            PositionObserver, PriceFeed, PriceObservation, TargetsRead,
        },
        notifications::DeliveryResult,
    },
};
use rust_decimal::Decimal;

use super::utc;

pub const WALLET: &str = "0xdd8a0000000000000000000000000000000063d6";

pub fn now() -> DateTime<Utc> {
    utc("2026-09-01T12:00:00Z")
}

pub fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

/// The live Arbitrum position the near-edge design was read against.
pub fn v4() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV4,
        token_id: "210171".into(),
        pool_ref: "0xpoolid".into(),
        token0_symbol: "ETH".into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

/// [`v4`] as the chain adapter reads it, at the live tick or past the top of its range. The prices
/// are the adapter's own answers for those ticks.
pub fn arbitrum(in_range: bool) -> LpObservation {
    let (tick, price) = if in_range {
        (-197_404, "2674.741636373232720861757360")
    } else {
        (-197_000, "2785.008070678293602273688602")
    };
    LpObservation {
        owned: true,
        liquidity: 10_u128.pow(14),
        tick,
        tick_lower: -197_920,
        tick_upper: -197_070,
        price: dec(price),
        price_lower: dec("2540.231887051171070208511868"),
        price_upper: dec("2765.582055838901130639411696"),
        base_symbol: "ETH".into(),
        quote_symbol: "USDC".into(),
    }
}

// --- stores ---------------------------------------------------------------

/// Enough of `AlertStore` for the service and the runner. It enforces nothing and records.
#[derive(Default)]
pub struct MemoryStore {
    pub alerts: Vec<PositionAlert>,
    pub created: Mutex<Vec<(NewAlert, DateTime<Utc>)>>,
    pub records: Mutex<Vec<(i64, AlertUpdate)>>,
    pub disabled: Mutex<Vec<(PersonRef, String)>>,
    pub claims: Mutex<Vec<(DateTime<Utc>, f64)>>,
}

impl MemoryStore {
    pub fn with(alerts: &[PositionAlert]) -> Arc<Self> {
        Arc::new(Self {
            alerts: alerts.to_vec(),
            ..Self::default()
        })
    }

    pub fn recorded(&self) -> Vec<(i64, AlertUpdate)> {
        self.records.lock().unwrap().clone()
    }
}

#[async_trait]
impl AlertStore for MemoryStore {
    async fn create(
        &self,
        alert: &NewAlert,
        first_check_at: DateTime<Utc>,
    ) -> anyhow::Result<Result<PositionAlert, AlertRefusal>> {
        let mut created = self.created.lock().unwrap();
        created.push((alert.clone(), first_check_at));
        let row = PositionAlert::created(7, alert.clone(), now(), first_check_at);
        Ok(Ok(row))
    }

    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        let mine = self.alerts.iter().filter(|a| a.person == *person);
        Ok(mine.cloned().collect())
    }

    async fn delete(&self, _: &PersonRef, _: i64) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        _: usize,
        interval_seconds: f64,
    ) -> anyhow::Result<Vec<PositionAlert>> {
        self.claims.lock().unwrap().push((now, interval_seconds));
        Ok(self.alerts.clone())
    }

    async fn record(&self, id: i64, update: &AlertUpdate, _: DateTime<Utc>) -> anyhow::Result<()> {
        self.records.lock().unwrap().push((id, update.clone()));
        Ok(())
    }

    async fn disable(
        &self,
        person: &PersonRef,
        reason: &str,
        _: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let stopped = (person.clone(), reason.to_owned());
        self.disabled.lock().unwrap().push(stopped);
        Ok(1)
    }
}

/// `AlertStore` with the rules the Postgres one enforces: cap, one watch per target, known people.
pub struct RuledStore {
    pub rows: Mutex<Vec<PositionAlert>>,
    pub cap: usize,
    pub known: BTreeSet<PersonRef>,
    /// Breaks once it holds this many.
    pub fails_from: Mutex<Option<usize>>,
}

impl RuledStore {
    pub fn new(cap: usize, known: &[PersonRef]) -> Arc<Self> {
        Arc::new(Self {
            rows: Mutex::default(),
            cap,
            known: known.iter().cloned().collect(),
            fails_from: Mutex::default(),
        })
    }

    pub fn stored(&self) -> Vec<PositionAlert> {
        self.rows.lock().unwrap().clone()
    }
}

fn same(row: &PositionAlert, alert: &NewAlert) -> bool {
    let token = |lp: &Option<LpTarget>| lp.as_ref().map(|lp| lp.token_id.clone());
    row.kind == alert.kind
        && row.chain == alert.chain
        && row.address == alert.address
        && row.threshold == alert.threshold
        && row.price == alert.price
        && token(&row.lp) == token(&alert.lp)
}

#[async_trait]
impl AlertStore for RuledStore {
    async fn create(
        &self,
        alert: &NewAlert,
        first_check_at: DateTime<Utc>,
    ) -> anyhow::Result<Result<PositionAlert, AlertRefusal>> {
        if !self.known.contains(&alert.person) {
            return Ok(Err(AlertRefusal::UnknownPerson));
        }
        let mut rows = self.rows.lock().unwrap();
        let fails_from = *self.fails_from.lock().unwrap();
        anyhow::ensure!(fails_from.is_none_or(|count| rows.len() < count), "gone");
        let mine = || {
            rows.iter()
                .filter(|r| r.person == alert.person && r.active())
        };
        if mine().count() >= self.cap {
            return Ok(Err(AlertRefusal::AtCap));
        }
        if mine().any(|row| same(row, alert)) {
            return Ok(Err(AlertRefusal::Duplicate));
        }
        let id = rows.len() as i64 + 1;
        let row = PositionAlert::created(id, alert.clone(), now(), first_check_at);
        rows.push(row.clone());
        Ok(Ok(row))
    }

    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        let mut mine = self.stored();
        mine.retain(|row| row.person == *person);
        Ok(mine)
    }

    async fn delete(&self, person: &PersonRef, alert_id: i64) -> anyhow::Result<bool> {
        let mut rows = self.rows.lock().unwrap();
        let before = rows.len();
        rows.retain(|row| row.id != alert_id || row.person != *person);
        Ok(rows.len() < before)
    }

    async fn claim_due(
        &self,
        _: DateTime<Utc>,
        _: usize,
        _: f64,
    ) -> anyhow::Result<Vec<PositionAlert>> {
        Ok(Vec::new())
    }

    async fn record(&self, _: i64, _: &AlertUpdate, _: DateTime<Utc>) -> anyhow::Result<()> {
        Ok(())
    }

    async fn disable(&self, _: &PersonRef, _: &str, _: DateTime<Utc>) -> anyhow::Result<u64> {
        Ok(0)
    }
}

// --- readers --------------------------------------------------------------

/// `AlertTargets`, scripted: what the read finds, and what it was asked.
#[derive(Default)]
pub struct Chain {
    pub found: TargetsRead,
    pub asked: Mutex<Vec<(String, AlertKind, Option<String>)>>,
}

impl Chain {
    pub fn asked(&self) -> Vec<(String, AlertKind, Option<String>)> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl AlertTargets for Chain {
    async fn read(
        &self,
        address: &str,
        kind: AlertKind,
        chain: Option<&str>,
    ) -> anyhow::Result<TargetsRead> {
        let asked = (address.to_owned(), kind, chain.map(str::to_owned));
        self.asked.lock().unwrap().push(asked);
        Ok(self.found.clone())
    }
}

/// `PriceFeed`, scripted. `None` is a source with no fresh price.
pub struct Prices {
    pub found: Option<PriceObservation>,
    pub calls: AtomicUsize,
}

impl Prices {
    pub fn new(found: Option<PriceObservation>) -> Arc<Self> {
        Arc::new(Self {
            found,
            calls: AtomicUsize::new(0),
        })
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PriceFeed for Prices {
    async fn latest(&self) -> anyhow::Result<BTreeMap<String, PriceObservation>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let found = self.found.clone().ok_or_else(|| anyhow::anyhow!("down"))?;
        Ok([(found.asset.clone(), found)].into())
    }
}

/// Readings by alert id, or a watcher that breaks when there are none to give.
#[derive(Default)]
pub struct FakeObserver {
    pub readings: Option<BTreeMap<i64, Observation>>,
    pub seen: Mutex<Vec<Vec<i64>>>,
}

impl FakeObserver {
    pub fn reads<const N: usize>(readings: [(i64, Observation); N]) -> Arc<Self> {
        Arc::new(Self {
            readings: Some(readings.into()),
            seen: Mutex::default(),
        })
    }

    pub fn broken() -> Arc<Self> {
        Arc::default()
    }

    /// The alerts of each batch asked for.
    pub fn seen(&self) -> Vec<Vec<i64>> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl PositionObserver for FakeObserver {
    async fn observe(
        &self,
        alerts: &[PositionAlert],
    ) -> anyhow::Result<BTreeMap<i64, Observation>> {
        let batch = alerts.iter().map(|a| a.id).collect();
        self.seen.lock().unwrap().push(batch);
        self.readings.clone().ok_or_else(|| anyhow::anyhow!("boom"))
    }
}

pub struct FakeMessenger {
    pub result: DeliveryResult,
    pub sent: Mutex<Vec<(PersonRef, i64, String)>>,
}

impl FakeMessenger {
    pub fn answering(result: DeliveryResult) -> Arc<Self> {
        Arc::new(Self {
            result,
            sent: Mutex::default(),
        })
    }

    pub fn working() -> Arc<Self> {
        Self::answering(DeliveryResult::Sent)
    }

    pub fn sent(&self) -> Vec<(PersonRef, i64, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl TaskMessenger for FakeMessenger {
    async fn deliver(
        &self,
        person: &PersonRef,
        id: i64,
        text: &str,
    ) -> anyhow::Result<DeliveryResult> {
        if self.result == DeliveryResult::Sent {
            let message = (person.clone(), id, text.to_owned());
            self.sent.lock().unwrap().push(message);
        }
        Ok(self.result)
    }
}

// --- the request flow -----------------------------------------------------

pub fn requests_over(store: &Arc<RuledStore>, chain: &Arc<Chain>) -> AlertRequests {
    let service = AlertService::new(store.clone(), DEFAULT_SWEEP_SECONDS);
    AlertRequests::new(service, chain.clone(), DEFAULT_SWEEP_SECONDS)
        .with_cap(store.cap)
        .with_clock(fixed_clock(now()))
}

/// A watched range position of `person`, as [`v4`] on Arbitrum.
pub fn watched_arbitrum(person: &PersonRef, address: &str) -> NewAlert {
    use cyberfriend_core::ports::alerts::AlertLanguage;
    NewAlert {
        chain: Some("arbitrum".into()),
        address: Some(address.into()),
        lp: Some(v4()),
        state: AlertState::InRange,
        ..NewAlert::new(person.clone(), AlertKind::LpRange, AlertLanguage::English)
    }
}
