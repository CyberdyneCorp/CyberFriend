//! Position alerts: the bounds on creating one, and what a sweep does with it.
//!
//! [`AlertService`] is the policy a person meets when an alert is made. The store enforces the cap
//! and the bounds again; this is where a refusal becomes a reason.
//!
//! [`evaluate`] is the whole decision, as a pure function of the stored alert, one reading and the
//! time. It is edge-triggered: a message goes out when the state *changes*, never because it is
//! still what it was. Three rules keep that from turning into noise:
//!
//! - **Confirmation.** A range change counts only after [`LP_CONFIRMATIONS`] consecutive agreeing
//!   reads, so one block's wick across a range edge sends nothing. Aave counts on the first read
//!   below the limit, because that is the one that is urgent.
//! - **Hysteresis.** A health factor that fell below the limit re-arms only at the limit plus
//!   [`REARM_MARGIN`], so a factor hovering on the line is one message, not one per sweep. A price
//!   alert and a near-edge warning have a band for the same reason.
//! - **A failed read is not a reading.** It never changes the state and never sends anything; it is
//!   counted, so a listing can show that an alert has stopped being able to see its position.
//!
//! A range alert with an edge distance has one more state between in range and out of range, and
//! says so once on the way in. A price alert fires when the price crosses its level in the
//! direction asked, and re-arms, silently, when it crosses back. A closed position is told once and
//! the alert disabled, rather than watched in silence for ever.
//!
//! [`AlertRunner`] claims due alerts, reads them all in one batch, evaluates each, and sends what
//! fired through the same direct-message path scheduled tasks use. No model is called anywhere on
//! this path, and neither is the ask service.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use chrono::{DateTime, TimeDelta, Utc};
use rust_decimal::Decimal;

use crate::{
    app::{
        currency::{Conversion, PreferredCurrencies, beside},
        language::Language,
        schedules::TaskMessenger,
        wording::say,
    },
    domain::{
        chain::{is_address, normalise},
        identity::PersonRef,
    },
    ports::{
        alerts::{
            AlertKind, AlertLanguage, AlertRefusal, AlertState, AlertStore, AlertUpdate,
            CHAIN_NAMES, DIRECT_MESSAGES_CLOSED, EDGE_REARM_POINTS, Edge, HEALTH_CONFIRMATIONS,
            HealthObservation, LP_CONFIRMATIONS, LpObservation, MAX_EDGE_PERCENT, MAX_THRESHOLD,
            MIN_EDGE_PERCENT, MIN_THRESHOLD, NewAlert, Observation, POSITION_CLOSED, PRICE_ASSETS,
            PRICE_CONFIRMATIONS, PRICE_REARM, PositionAlert, PositionObserver, PriceDirection,
            PriceObservation, PriceTarget, REARM_MARGIN, ReadFailure, edge_distance,
        },
        notifications::DeliveryResult,
    },
    pydecimal::PyDecimal,
    pytext,
};

/// Alerts claimed per sweep. Twenty people at their cap; the watcher's own per-chain call cap is the
/// real bound on a sweep's cost.
pub const DEFAULT_BATCH: usize = 200;

pub const DEFAULT_SWEEP_SECONDS: f64 = 300.0;

// --- creating -------------------------------------------------------------

/// Why this alert may not be stored, or `None`. Checked before the store is asked.
pub fn refusal_for(alert: &NewAlert) -> Option<AlertRefusal> {
    if alert.kind == AlertKind::Price {
        return price_refusal(alert);
    }
    let known_chain = |key: &str| CHAIN_NAMES.iter().any(|(known, _)| *known == key);
    let chain = alert.chain.as_deref().is_some_and(known_chain);
    let wallet = alert.address.as_deref().is_some_and(is_address);
    if !chain || !wallet || alert.price.is_some() {
        return Some(AlertRefusal::InvalidTarget);
    }
    if alert.kind == AlertKind::LpRange {
        return lp_refusal(alert);
    }
    match alert.threshold {
        Some(threshold) if alert.lp.is_none() && alert.edge_percent.is_none() => {
            let allowed = (MIN_THRESHOLD..=MAX_THRESHOLD).contains(&threshold);
            (!allowed).then_some(AlertRefusal::ThresholdOutOfRange)
        }
        _ => Some(AlertRefusal::InvalidTarget),
    }
}

fn lp_refusal(alert: &NewAlert) -> Option<AlertRefusal> {
    if alert.lp.is_none() || alert.threshold.is_some() {
        return Some(AlertRefusal::InvalidTarget);
    }
    let edge = alert.edge_percent?;
    let allowed = (MIN_EDGE_PERCENT..=MAX_EDGE_PERCENT).contains(&edge);
    (!allowed).then_some(AlertRefusal::EdgeOutOfRange)
}

/// A price level on a known asset, and nothing of a wallet at all.
fn price_refusal(alert: &NewAlert) -> Option<AlertRefusal> {
    let watchable =
        |p: &PriceTarget| PRICE_ASSETS.contains(&p.asset.as_str()) && p.level > Decimal::ZERO;
    let wallet = alert.chain.is_some()
        || alert.address.is_some()
        || alert.address_source.is_some()
        || alert.lp.is_some();
    let extras = alert.threshold.is_some() || alert.edge_percent.is_some();
    let valid = alert.price.as_ref().is_some_and(watchable) && !wallet && !extras;
    (!valid).then_some(AlertRefusal::InvalidTarget)
}

/// Creating, listing and deleting a person's own alerts.
pub struct AlertService {
    store: Arc<dyn AlertStore>,
    sweep: TimeDelta,
}

impl AlertService {
    pub fn new(store: Arc<dyn AlertStore>, sweep_seconds: f64) -> Self {
        let sweep = TimeDelta::microseconds((sweep_seconds * 1e6).round() as i64);
        Self { store, sweep }
    }

    /// The outer error is a store that could not be asked.
    pub async fn create(
        &self,
        mut alert: NewAlert,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Result<PositionAlert, AlertRefusal>> {
        if let Some(refused) = refusal_for(&alert) {
            return Ok(Err(refused));
        }
        alert.address = alert.address.as_deref().map(normalise);
        // The first check is one sweep away: the baseline was read at creation, and reading it
        // again at once would only repeat it.
        self.store.create(&alert, now + self.sweep).await
    }

    pub async fn list_for(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        self.store.for_person(person).await
    }

    pub async fn delete(&self, person: &PersonRef, alert_id: i64) -> anyhow::Result<bool> {
        self.store.delete(person, alert_id).await
    }
}

// --- deciding -------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FiringKind {
    NearEdge,
    OutOfRange,
    BackInRange,
    Closed,
    HealthBelow,
    HealthRecovered,
    PriceCrossed,
}

impl FiringKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NearEdge => "near_edge",
            Self::OutOfRange => "out_of_range",
            Self::BackInRange => "back_in_range",
            Self::Closed => "closed",
            Self::HealthBelow => "health_below",
            Self::HealthRecovered => "health_recovered",
            Self::PriceCrossed => "price_crossed",
        }
    }
}

/// What was read when an alert fired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Lp(LpObservation),
    Health(HealthObservation),
    Price(PriceObservation),
}

/// One message's worth: what happened, to which alert, and what was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firing {
    pub kind: FiringKind,
    pub alert: PositionAlert,
    pub reading: Reading,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    pub update: AlertUpdate,
    pub firing: Option<Firing>,
}

impl Evaluation {
    fn quiet(update: AlertUpdate) -> Self {
        Self {
            update,
            firing: None,
        }
    }

    fn fired(
        update: AlertUpdate,
        kind: FiringKind,
        alert: &PositionAlert,
        reading: Reading,
    ) -> Self {
        let firing = Firing {
            kind,
            alert: alert.clone(),
            reading,
        };
        Self {
            update: AlertUpdate {
                fired: true,
                ..update
            },
            firing: Some(firing),
        }
    }

    /// Nothing is known, so nothing changes.
    fn failed(alert: &PositionAlert) -> Self {
        Self::quiet(AlertUpdate {
            state: alert.state,
            state_since: alert.state_since,
            pending_state: alert.pending_state,
            pending_count: alert.pending_count,
            last_value: alert.last_value,
            fired: false,
            failed: true,
            disable_reason: None,
        })
    }
}

/// The next state of `alert` given one reading, and the message it earns.
pub fn evaluate(
    alert: &PositionAlert,
    observation: &Observation,
    now: DateTime<Utc>,
) -> Evaluation {
    match (observation, alert.kind, &alert.price) {
        (Observation::Lp(reading), AlertKind::LpRange, _) => evaluate_lp(alert, reading, now),
        (Observation::Health(reading), AlertKind::AaveHealth, _) => {
            evaluate_health(alert, reading, now)
        }
        (Observation::Price(reading), _, Some(target)) => {
            evaluate_price(alert, target, reading, now)
        }
        // A failure, or a reading of the wrong shape for this alert.
        _ => Evaluation::failed(alert),
    }
}

/// The state machine every kind shares. Returns the update and whether the state just changed (as
/// opposed to being set for the first time).
fn advance(
    alert: &PositionAlert,
    observed: AlertState,
    value: Option<Decimal>,
    now: DateTime<Utc>,
    confirmations: i32,
) -> (AlertUpdate, bool) {
    let settled = |state, state_since| AlertUpdate {
        state,
        state_since,
        pending_state: None,
        pending_count: 0,
        last_value: value,
        fired: false,
        failed: false,
        disable_reason: None,
    };
    if alert.state == AlertState::Unknown {
        // No baseline was taken at creation: this reading is it, silently.
        return (settled(observed, now), false);
    }
    if observed == alert.state {
        return (settled(alert.state, alert.state_since), false);
    }
    let count = if alert.pending_state == Some(observed) {
        alert.pending_count + 1
    } else {
        1
    };
    if count < confirmations {
        let pending = AlertUpdate {
            pending_state: Some(observed),
            pending_count: count,
            ..settled(alert.state, alert.state_since)
        };
        return (pending, false);
    }
    (settled(observed, now), true)
}

/// The range state, with the near-edge band when the alert has one.
///
/// A fired near-edge warning stays fired until the position is [`EDGE_REARM_POINTS`] further from
/// the edge than asked, so a price wobbling on the line is one warning.
pub fn lp_state(alert: &PositionAlert, reading: &LpObservation) -> AlertState {
    let observed = reading.state();
    let Some(edge) = alert
        .edge_percent
        .filter(|_| observed == AlertState::InRange)
    else {
        return observed;
    };
    let distance = edge_distance(reading.price, reading.price_lower, reading.price_upper).percent;
    let warned = alert.state == AlertState::NearEdge;
    if distance <= edge || (warned && distance < edge + EDGE_REARM_POINTS) {
        AlertState::NearEdge
    } else {
        AlertState::InRange
    }
}

fn evaluate_lp(alert: &PositionAlert, reading: &LpObservation, now: DateTime<Utc>) -> Evaluation {
    let observed = lp_state(alert, reading);
    let value = if observed == AlertState::Closed {
        alert.last_value
    } else {
        Some(reading.tick.into())
    };
    let (update, changed) = advance(alert, observed, value, now, LP_CONFIRMATIONS);
    let read = Reading::Lp(reading.clone());
    if observed == AlertState::Closed && update.state == AlertState::Closed {
        // Told once, then stopped: a closed position has nothing left to watch.
        let closing = AlertUpdate {
            disable_reason: Some(POSITION_CLOSED.into()),
            ..update
        };
        return Evaluation::fired(closing, FiringKind::Closed, alert, read);
    }
    match lp_firing(alert, observed).filter(|_| changed) {
        Some(kind) => Evaluation::fired(update, kind, alert, read),
        None => Evaluation::quiet(update),
    }
}

/// What a confirmed change of range state is worth saying, if anything.
fn lp_firing(alert: &PositionAlert, observed: AlertState) -> Option<FiringKind> {
    if observed == AlertState::OutOfRange {
        return Some(FiringKind::OutOfRange);
    }
    if alert.state == AlertState::OutOfRange {
        // Back in, near an edge or not: the news is that it earns again.
        return alert.notify_return.then_some(FiringKind::BackInRange);
    }
    // Near the edge back to comfortably in range is re-armed, silently.
    (observed == AlertState::NearEdge).then_some(FiringKind::NearEdge)
}

/// Ok, below or no debt, with the re-arm band applied to a fired alert.
pub fn health_state(alert: &PositionAlert, health: Option<Decimal>) -> AlertState {
    let Some(health) = health else {
        return AlertState::NoDebt;
    };
    let threshold = limit_of(alert.threshold);
    // Back above the limit but inside the band: still fired, not re-armed.
    let holding = alert.state == AlertState::Below && health < threshold + REARM_MARGIN;
    if health < threshold || holding {
        AlertState::Below
    } else {
        AlertState::Ok
    }
}

/// The limit a health alert watches; a missing or zero one is the lowest allowed.
pub(crate) fn limit_of(threshold: Option<Decimal>) -> Decimal {
    threshold
        .filter(|limit| !limit.is_zero())
        .unwrap_or(MIN_THRESHOLD)
}

fn evaluate_health(
    alert: &PositionAlert,
    reading: &HealthObservation,
    now: DateTime<Utc>,
) -> Evaluation {
    let health = reading.health_factor;
    let observed = health_state(alert, health);
    let (update, changed) = advance(alert, observed, health, now, HEALTH_CONFIRMATIONS);
    let kind = if observed == AlertState::Below {
        FiringKind::HealthBelow
    } else if alert.state == AlertState::Below && alert.notify_return {
        FiringKind::HealthRecovered
    } else {
        // Ok and no debt are both "not below": moving between them is not news.
        return Evaluation::quiet(update);
    };
    if !changed {
        return Evaluation::quiet(update);
    }
    Evaluation::fired(update, kind, alert, Reading::Health(reading.clone()))
}

/// Which side of the level the price is on, with the re-arm band applied.
///
/// Reaching the level counts at once; leaving the side the alert fires on takes [`PRICE_REARM`] of
/// the level more, so a fired alert stays fired while the price wobbles on the line.
pub fn price_state(alert: &PositionAlert, target: &PriceTarget, price: Decimal) -> AlertState {
    let fired = target.direction.state();
    let band = target.level * PRICE_REARM;
    let (crossed, inside_band, other) = match target.direction {
        PriceDirection::Above => (
            price >= target.level,
            price > target.level - band,
            AlertState::Below,
        ),
        PriceDirection::Below => (
            price <= target.level,
            price < target.level + band,
            AlertState::Above,
        ),
    };
    if crossed || (alert.state == fired && inside_band) {
        fired
    } else {
        other
    }
}

fn evaluate_price(
    alert: &PositionAlert,
    target: &PriceTarget,
    reading: &PriceObservation,
    now: DateTime<Utc>,
) -> Evaluation {
    if reading.asset != target.asset {
        return Evaluation::failed(alert);
    }
    let observed = price_state(alert, target, reading.price);
    let price = Some(reading.price);
    let (update, changed) = advance(alert, observed, price, now, PRICE_CONFIRMATIONS);
    if changed && observed == target.direction.state() {
        let read = Reading::Price(reading.clone());
        return Evaluation::fired(update, FiringKind::PriceCrossed, alert, read);
    }
    // Crossing back is the re-arm, and not news.
    Evaluation::quiet(update)
}

// --- saying ---------------------------------------------------------------

pub fn edge_name(edge: Edge, language: AlertLanguage) -> &'static str {
    match (edge, language) {
        (Edge::Lower, AlertLanguage::English) => "lower",
        (Edge::Upper, AlertLanguage::English) => "upper",
        (Edge::Lower, AlertLanguage::Portuguese) => "inferior",
        (Edge::Upper, AlertLanguage::Portuguese) => "superior",
    }
}

/// A figure in the reader's notation: 3,160.20 or 3.160,20.
pub fn number(value: Decimal, language: AlertLanguage) -> String {
    number_to(value, language, 2)
}

fn number_to(value: Decimal, language: AlertLanguage, places: u32) -> String {
    let small = !value.is_zero() && value.abs() < Decimal::ONE;
    let figure = PyDecimal::from(value);
    let text = if small {
        figure.significant(6)
    } else {
        figure.grouped(places)
    };
    match language {
        AlertLanguage::English => text,
        AlertLanguage::Portuguese => crate::app::currency::portuguese_digits(&text),
    }
}

fn dollar_sign(language: AlertLanguage) -> &'static str {
    match language {
        AlertLanguage::English => "$",
        AlertLanguage::Portuguese => "US$ ",
    }
}

pub fn dollars(value: Decimal, language: AlertLanguage) -> String {
    format!("{}{}", dollar_sign(language), number(value, language))
}

/// A price level as it was asked for: $100,000, not $100,000.00.
pub fn level(value: Decimal, language: AlertLanguage) -> String {
    let places = if value.is_integer() { 0 } else { 2 };
    let figure = number_to(value, language, places);
    format!("{}{figure}", dollar_sign(language))
}

/// 3.4%, or 3,4% for a Portuguese reader; 5% rather than 5.0%.
pub fn percent(value: Decimal, language: AlertLanguage) -> String {
    let text = number_to(value.round_dp(1), language, 1);
    let whole = text.strip_suffix(".0").unwrap_or(&text);
    let whole = whole.strip_suffix(",0").unwrap_or(whole);
    format!("{whole}%")
}

pub fn quoted_at(moment: DateTime<Utc>) -> String {
    moment.format("%Y-%m-%d %H:%M UTC").to_string()
}

pub fn fee_tier(fee: i32, language: AlertLanguage) -> String {
    if fee & 0x0080_0000 != 0 {
        return say!(language, "dynamic fee", "taxa dinâmica");
    }
    let tier = Decimal::new(fee.into(), 4).normalize().to_string();
    let tier = tier.trim_end_matches('0').trim_end_matches('.');
    match language {
        AlertLanguage::English => format!("{tier}%"),
        AlertLanguage::Portuguese => format!("{}%", tier.replace('.', ",")),
    }
}

fn position(alert: &PositionAlert, language: AlertLanguage) -> String {
    let Some(lp) = &alert.lp else {
        return format!("#{}", alert.id);
    };
    let (label, token0, token1) = (lp.protocol.label(), &lp.token0_symbol, &lp.token1_symbol);
    let (fee, token_id) = (fee_tier(lp.fee, language), &lp.token_id);
    say!(
        language,
        "{label} {token0}/{token1} {fee} position #{token_id}",
        "{label} {token0}/{token1} {fee} #{token_id}",
    )
}

fn lp_body(kind: FiringKind, alert: &PositionAlert, reading: &LpObservation) -> String {
    let lang = alert.language;
    let near = edge_distance(reading.price, reading.price_lower, reading.price_upper);
    let (position, chain) = (position(alert, lang), alert.chain_name());
    let (base, quote) = (&reading.base_symbol, &reading.quote_symbol);
    let price = number(reading.price, lang);
    let (low, high) = (
        number(reading.price_lower, lang),
        number(reading.price_upper, lang),
    );
    match kind {
        FiringKind::NearEdge => {
            let (distance, edge) = (percent(near.percent, lang), edge_name(near.edge, lang));
            say!(
                lang,
                "your {position} on {chain} is **{distance} from the {edge} edge** of its range: \
                 price {price} {quote} per {base}, range {low} – {high}.",
                "sua posição {position} na {chain} está **a {distance} da borda {edge}** da \
                 faixa: preço {price} {quote} por {base}, faixa {low} – {high}.",
            )
        }
        FiringKind::OutOfRange => say!(
            lang,
            "your {position} on {chain} is **out of range**: price {price} {quote} per {base}, \
             range {low} – {high}. It earns no fees until the price returns.",
            "sua posição {position} na {chain} **saiu da faixa**: preço {price} {quote} por \
             {base}, faixa {low} – {high}. Ela não rende taxas até o preço voltar.",
        ),
        FiringKind::BackInRange => say!(
            lang,
            "your {position} on {chain} is **back in range** (price {price} {quote} per {base}).",
            "sua posição {position} na {chain} **voltou para a faixa** (preço {price} {quote} por \
             {base}).",
        ),
        // The only other thing a range alert fires for.
        _ => say!(
            lang,
            "your {position} on {chain} is closed or no longer in this wallet, so I stopped \
             watching it.",
            "sua posição {position} na {chain} foi fechada ou não está mais nesta carteira; parei \
             de acompanhá-la.",
        ),
    }
}

fn health_body(
    kind: FiringKind,
    alert: &PositionAlert,
    reading: &HealthObservation,
    minutes: i64,
    conversion: Option<&Conversion>,
) -> String {
    let lang = alert.language;
    let chain = alert.chain_name();
    let limit = number(alert.threshold.unwrap_or_default(), lang);
    let Some(health) = reading.health_factor else {
        return say!(
            lang,
            "your Aave position on {chain} has no debt any more (limit {limit}).",
            "sua posição no Aave na {chain} não tem mais dívida (limite {limit}).",
        );
    };
    let health = number(health, lang);
    if kind != FiringKind::HealthBelow {
        return say!(
            lang,
            "your Aave health factor on {chain} is back to **{health}** (limit {limit}).",
            "seu health factor no Aave na {chain} voltou para **{health}** (limite {limit}).",
        );
    }
    let collateral = with_conversion(reading.collateral_usd, lang, conversion);
    let debt = with_conversion(reading.debt_usd, lang, conversion);
    say!(
        lang,
        "your Aave health factor on {chain} dropped to **{health}** (your limit {limit}). \
         Collateral {collateral}, debt {debt}. Below 1.0 the position can be liquidated. I check \
         every {minutes} minutes, so this is not liquidation protection.",
        "seu health factor no Aave na {chain} caiu para **{health}** (seu limite {limit}). \
         Colateral {collateral}, dívida {debt}. Abaixo de 1,0 a posição pode ser liquidada. Eu \
         verifico a cada {minutes} minutos, então isso não é proteção contra liquidação.",
    )
}

/// The dollar figure, followed by the same one in the owner's preferred currency.
fn with_conversion(
    usd: Decimal,
    language: AlertLanguage,
    conversion: Option<&Conversion>,
) -> String {
    dollars(usd, language) + &beside(conversion, &usd.into())
}

fn price_body(
    alert: &PositionAlert,
    reading: &PriceObservation,
    conversion: Option<&Conversion>,
) -> String {
    let lang = alert.language;
    // A price firing is only ever made from a price alert.
    let Some(target) = &alert.price else {
        return String::new();
    };
    let (asset, level) = (&target.asset, level(target.level, lang));
    let price = with_conversion(reading.price, lang, conversion);
    let (source, time) = (&reading.source, quoted_at(reading.as_of));
    match target.direction {
        PriceDirection::Above => say!(
            lang,
            "{asset} went **above {level}**: now {price} ({source}, {time}).",
            "o {asset} **passou de {level}**: agora {price} ({source}, {time}).",
        ),
        PriceDirection::Below => say!(
            lang,
            "{asset} fell **below {level}**: now {price} ({source}, {time}).",
            "o {asset} **caiu abaixo de {level}**: agora {price} ({source}, {time}).",
        ),
    }
}

/// Whole minutes between sweeps, as a message says them: never less than one.
pub(crate) fn sweep_minutes(sweep_seconds: f64) -> i64 {
    (pytext::round_half_even(sweep_seconds / 60.0) as i64).max(1)
}

/// The direct message, in the language fixed when the alert was made.
///
/// The last line names the commands that list and stop it, with this alert's number, so the way out
/// is in the message that might prompt it. With a `conversion`, every dollar figure read now is
/// followed by the same figure in the owner's preferred currency; the level they set stays as they
/// set it.
pub fn render_alert(
    firing: &Firing,
    sweep_seconds: f64,
    conversion: Option<&Conversion>,
) -> String {
    let alert = &firing.alert;
    let body = match &firing.reading {
        Reading::Lp(reading) => lp_body(firing.kind, alert, reading),
        Reading::Price(reading) => price_body(alert, reading, conversion),
        Reading::Health(reading) => {
            let minutes = sweep_minutes(sweep_seconds);
            health_body(firing.kind, alert, reading, minutes, conversion)
        }
    };
    let prefix = say!(alert.language, "🔔 **Alert**", "🔔 **Alerta**");
    let id = alert.id;
    format!("{prefix} — {body}\n-# `/alert list` · `/alert delete {id}`")
}

// --- running --------------------------------------------------------------

/// Claims due alerts, reads them in one batch, and sends what changed.
pub struct AlertRunner {
    store: Arc<dyn AlertStore>,
    observer: Arc<dyn PositionObserver>,
    messenger: Arc<dyn TaskMessenger>,
    prices: Option<Arc<dyn PositionObserver>>,
    currencies: Option<PreferredCurrencies>,
    sweep_seconds: f64,
    batch: usize,
}

impl AlertRunner {
    /// `observer` reads positions from the chain.
    pub fn new(
        store: Arc<dyn AlertStore>,
        observer: Arc<dyn PositionObserver>,
        messenger: Arc<dyn TaskMessenger>,
        sweep_seconds: f64,
    ) -> Self {
        Self {
            store,
            observer,
            messenger,
            prices: None,
            currencies: None,
            sweep_seconds,
            batch: DEFAULT_BATCH,
        }
    }

    /// Reads every due price alert from one price request. Without it a price alert is a failed
    /// read, never a state.
    pub fn with_prices(mut self, prices: Arc<dyn PositionObserver>) -> Self {
        self.prices = Some(prices);
        self
    }

    /// Adds the owner's preferred currency beside the dollar figures.
    pub fn with_currencies(mut self, currencies: PreferredCurrencies) -> Self {
        self.currencies = Some(currencies);
        self
    }

    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = batch;
        self
    }

    /// Checks every alert due now. Returns how many messages were sent.
    pub async fn run_due(&self, now: DateTime<Utc>) -> anyhow::Result<usize> {
        let claimed = self.store.claim_due(now, self.batch, self.sweep_seconds);
        let due = claimed.await?;
        if due.is_empty() {
            return Ok(0);
        }
        let mut readings = self.read(&due).await;
        let mut closed = BTreeSet::new();
        let mut sent = 0;
        for alert in due {
            if closed.contains(&alert.person) {
                // Their direct messages closed earlier in this sweep, and every alert of theirs
                // was disabled with it.
                continue;
            }
            let reading = readings.remove(&alert.id).unwrap_or_else(no_reading);
            match self.check_one(&alert, &reading, now).await? {
                Some(DeliveryResult::Sent) => sent += 1,
                Some(DeliveryResult::Closed) => {
                    closed.insert(alert.person);
                }
                Some(DeliveryResult::Failed) | None => {}
            }
        }
        Ok(sent)
    }

    async fn read(&self, due: &[PositionAlert]) -> BTreeMap<i64, Observation> {
        let (priced, held): (Vec<_>, Vec<_>) = due
            .iter()
            .cloned()
            .partition(|alert| alert.kind == AlertKind::Price);
        let mut readings = BTreeMap::new();
        if !held.is_empty() {
            readings.extend(observe(self.observer.as_ref(), &held).await);
        }
        if let Some(prices) = self.prices.as_deref().filter(|_| !priced.is_empty()) {
            readings.extend(observe(prices, &priced).await);
        }
        readings
    }

    /// How the message went, or `None` when there was none to send.
    async fn check_one(
        &self,
        alert: &PositionAlert,
        reading: &Observation,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<DeliveryResult>> {
        let Evaluation { update, firing } = evaluate(alert, reading, now);
        let Some(firing) = firing else {
            self.store.record(alert.id, &update, now).await?;
            return Ok(None);
        };
        let conversion = self.conversion(&firing).await;
        let text = render_alert(&firing, self.sweep_seconds, conversion.as_ref());
        let delivery = self.messenger.deliver(&alert.person, alert.id, &text);
        let result = delivery.await?;
        match result {
            DeliveryResult::Sent => {
                self.store.record(alert.id, &update, now).await?;
                tracing::info!(
                    alert_id = alert.id,
                    kind = firing.kind.as_str(),
                    "alerts.fired"
                );
            }
            // A Discord blip, not a refusal. Nothing is recorded, so the stored state still
            // predates the change and the next sweep finds it again and retries the message.
            DeliveryResult::Failed => {
                tracing::warn!(alert_id = alert.id, "alerts.not_delivered");
            }
            DeliveryResult::Closed => self.stop_all(alert, update, now).await?,
        }
        Ok(Some(result))
    }

    /// Their direct messages are closed. Every alert of theirs stops, as scheduled tasks do: the
    /// obstacle is the person's settings, not this alert. The reading is still recorded: it was
    /// true whether or not it could be told.
    async fn stop_all(
        &self,
        alert: &PositionAlert,
        update: AlertUpdate,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let untold = AlertUpdate {
            fired: false,
            disable_reason: None,
            ..update
        };
        self.store.record(alert.id, &untold, now).await?;
        let stopping = self
            .store
            .disable(&alert.person, DIRECT_MESSAGES_CLOSED, now);
        let stopped = stopping.await?;
        tracing::info!(person = %alert.person, alerts = stopped, "alerts.disabled");
        Ok(())
    }

    /// Only for a firing with dollar figures: a range alert has none.
    async fn conversion(&self, firing: &Firing) -> Option<Conversion> {
        let currencies = self.currencies.as_ref()?;
        if matches!(firing.reading, Reading::Lp(_)) {
            return None;
        }
        let language = match firing.alert.language {
            AlertLanguage::Portuguese => Language::Portuguese,
            AlertLanguage::English => Language::English,
        };
        currencies
            .conversion_for(&firing.alert.person, language)
            .await
    }
}

fn no_reading() -> Observation {
    Observation::Failure(ReadFailure {
        reason: "no reading".into(),
    })
}

/// A read that fails is a failure for each of its alerts.
async fn observe(
    observer: &dyn PositionObserver,
    alerts: &[PositionAlert],
) -> BTreeMap<i64, Observation> {
    observer.observe(alerts).await.unwrap_or_else(|error| {
        let text = error.to_string();
        tracing::warn!(
            alerts = alerts.len(),
            error = pytext::head(&text, 200),
            "alerts.read_failed"
        );
        BTreeMap::new()
    })
}
