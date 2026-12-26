//! Position alerts: the edge trigger, the messages, the bounds and the sweep.
//!
//! `evaluate` is pure, so every transition is stated on its own: confirmation for a range change,
//! hysteresis for a health factor, a closed position told once, and a failed read that neither
//! changes anything nor says anything.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::alerts::{
        AlertRunner, AlertService, DEFAULT_SWEEP_SECONDS, Evaluation, FiringKind, evaluate, number,
        render_alert,
    },
    ports::{
        alerts::{
            AddressSource, AlertKind, AlertLanguage, AlertRefusal, AlertState,
            DIRECT_MESSAGES_CLOSED, HealthObservation, LpObservation, LpProtocol, LpTarget,
            NewAlert, Observation, POSITION_CLOSED, PositionAlert, ReadFailure,
        },
        notifications::DeliveryResult,
    },
};
use rust_decimal::Decimal;

use crate::support::{
    alerts::{FakeMessenger, FakeObserver, MemoryStore, WALLET, dec, now},
    person,
};

const EN: AlertLanguage = AlertLanguage::English;
const PT: AlertLanguage = AlertLanguage::Portuguese;

fn earlier() -> DateTime<Utc> {
    now() - TimeDelta::hours(3)
}

fn lp() -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: "4558452".into(),
        pool_ref: "0xd0b53d9277642d899df5c87a3966a349a798f224".into(),
        token0_symbol: "WETH".into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

fn alert(id: i64, new: NewAlert) -> PositionAlert {
    PositionAlert::created(id, new, earlier(), now())
}

fn on_base(kind: AlertKind, state: AlertState) -> NewAlert {
    NewAlert {
        chain: Some("base".into()),
        address: Some(WALLET.into()),
        state,
        ..NewAlert::new(person(7), kind, EN)
    }
}

fn lp_alert(state: AlertState) -> PositionAlert {
    let new = NewAlert {
        lp: Some(lp()),
        ..on_base(AlertKind::LpRange, state)
    };
    alert(7, new)
}

/// A range alert that has seen `next` once.
fn pending(state: AlertState, next: AlertState) -> PositionAlert {
    PositionAlert {
        pending_state: Some(next),
        pending_count: 1,
        ..lp_alert(state)
    }
}

pub fn health_alert(state: AlertState) -> PositionAlert {
    let new = NewAlert {
        threshold: Some(dec("1.30")),
        ..on_base(AlertKind::AaveHealth, state)
    };
    alert(8, new)
}

fn silent_on_return(alert: PositionAlert) -> PositionAlert {
    PositionAlert {
        notify_return: false,
        ..alert
    }
}

fn in_portuguese(alert: PositionAlert) -> PositionAlert {
    PositionAlert {
        language: PT,
        ..alert
    }
}

fn reading(tick: i32) -> LpObservation {
    LpObservation {
        owned: true,
        liquidity: 10_u128.pow(15),
        tick,
        tick_lower: -199_560,
        tick_upper: -195_770,
        price: dec("3160.2"),
        price_lower: dec("2156.02"),
        price_upper: dec("3149.5"),
        base_symbol: "WETH".into(),
        quote_symbol: "USDC".into(),
    }
}

fn inside() -> Observation {
    Observation::Lp(reading(-197_404))
}

fn outside() -> Observation {
    Observation::Lp(reading(-195_000))
}

pub fn hf(value: Option<&str>) -> Observation {
    Observation::Health(HealthObservation {
        health_factor: value.map(dec),
        collateral_usd: dec("27699.05"),
        debt_usd: dec("15221.12"),
    })
}

fn decide(alert: &PositionAlert, observation: &Observation) -> Evaluation {
    evaluate(alert, observation, now())
}

fn fired(result: &Evaluation) -> Option<FiringKind> {
    result.firing.as_ref().map(|firing| firing.kind)
}

// --- range alerts ---------------------------------------------------------

#[test]
fn one_read_out_of_range_is_pending_and_says_nothing() {
    let result = decide(&lp_alert(AlertState::InRange), &outside());
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::InRange);
    assert_eq!(result.update.pending_state, Some(AlertState::OutOfRange));
    assert_eq!(result.update.pending_count, 1);
    assert_eq!(result.update.state_since, earlier());
}

#[test]
fn the_second_agreeing_read_fires_out_of_range() {
    let result = decide(
        &pending(AlertState::InRange, AlertState::OutOfRange),
        &outside(),
    );
    assert_eq!(fired(&result), Some(FiringKind::OutOfRange));
    assert_eq!(result.update.state, AlertState::OutOfRange);
    assert_eq!(result.update.state_since, now());
    assert_eq!(result.update.pending_state, None);
    assert_eq!(result.update.pending_count, 0);
    assert!(result.update.fired);
}

#[test]
fn a_one_read_wick_is_forgotten_when_the_next_read_is_back_in_range() {
    let result = decide(
        &pending(AlertState::InRange, AlertState::OutOfRange),
        &inside(),
    );
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::InRange);
    assert_eq!(result.update.pending_state, None);
    assert_eq!(result.update.pending_count, 0);
}

#[test]
fn still_out_of_range_says_nothing() {
    let result = decide(&lp_alert(AlertState::OutOfRange), &outside());
    assert_eq!(fired(&result), None);
    assert!(!result.update.fired);
    assert_eq!(result.update.state, AlertState::OutOfRange);
}

#[test]
fn back_in_range_fires_after_confirmation() {
    let first = decide(&lp_alert(AlertState::OutOfRange), &inside());
    assert_eq!(fired(&first), None);
    let second = decide(
        &pending(AlertState::OutOfRange, AlertState::InRange),
        &inside(),
    );
    assert_eq!(fired(&second), Some(FiringKind::BackInRange));
    assert_eq!(second.update.state, AlertState::InRange);
}

#[test]
fn back_in_range_is_silent_when_the_person_turned_it_off() {
    let alert = silent_on_return(pending(AlertState::OutOfRange, AlertState::InRange));
    let result = decide(&alert, &inside());
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::InRange, "it still moves");
}

#[test]
fn a_closed_position_is_told_once_and_the_alert_disabled() {
    let emptied = LpObservation {
        liquidity: 0,
        ..reading(-197_404)
    };
    let sold = LpObservation {
        owned: false,
        ..reading(-197_404)
    };
    for (name, closed) in [("no-liquidity", emptied), ("not-owned", sold)] {
        let closed = Observation::Lp(closed);
        let first = decide(&lp_alert(AlertState::InRange), &closed);
        assert_eq!(fired(&first), None, "{name}: confirmed like any change");
        assert_eq!(first.update.disable_reason, None, "{name}");
        let result = decide(&pending(AlertState::InRange, AlertState::Closed), &closed);
        assert_eq!(fired(&result), Some(FiringKind::Closed), "{name}");
        assert_eq!(result.update.state, AlertState::Closed, "{name}");
        let reason = result.update.disable_reason.as_deref();
        assert_eq!(reason, Some(POSITION_CLOSED), "{name}");
    }
}

#[test]
fn an_alert_with_no_baseline_takes_the_first_reading_silently() {
    let result = decide(&lp_alert(AlertState::Unknown), &outside());
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::OutOfRange);
}

#[test]
fn a_failed_read_changes_nothing_and_says_nothing() {
    let failure = Observation::Failure(ReadFailure {
        reason: "could not be reached".into(),
    });
    for alert in [
        pending(AlertState::InRange, AlertState::OutOfRange),
        health_alert(AlertState::Below),
    ] {
        let kind = alert.kind;
        let result = decide(&alert, &failure);
        assert_eq!(fired(&result), None, "{kind:?}");
        let update = result.update;
        assert!(update.failed, "{kind:?}");
        assert_eq!(update.state, alert.state, "{kind:?}");
        assert_eq!(update.state_since, alert.state_since, "{kind:?}");
        assert_eq!(update.pending_state, alert.pending_state, "{kind:?}");
        assert_eq!(update.pending_count, alert.pending_count, "{kind:?}");
        assert_eq!(update.disable_reason, None, "{kind:?}");
    }
}

#[test]
fn a_reading_of_the_wrong_kind_counts_as_a_failure() {
    let result = decide(&lp_alert(AlertState::InRange), &hf(Some("1.1")));
    assert_eq!(fired(&result), None);
    assert!(result.update.failed);
}

// --- health alerts --------------------------------------------------------

#[test]
fn the_first_read_below_the_limit_fires() {
    let result = decide(&health_alert(AlertState::Ok), &hf(Some("1.28")));
    assert_eq!(fired(&result), Some(FiringKind::HealthBelow));
    assert_eq!(result.update.state, AlertState::Below);
    assert_eq!(result.update.last_value, Some(dec("1.28")));
}

#[test]
fn below_and_still_below_says_nothing() {
    let result = decide(&health_alert(AlertState::Below), &hf(Some("1.25")));
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::Below);
}

#[test]
fn inside_the_rearm_band_it_stays_fired() {
    for value in ["1.30", "1.32", "1.3499"] {
        let result = decide(&health_alert(AlertState::Below), &hf(Some(value)));
        assert_eq!(fired(&result), None, "{value}");
        assert_eq!(result.update.state, AlertState::Below, "{value}");
    }
}

#[test]
fn at_the_limit_plus_the_margin_it_rearms_and_says_so() {
    let result = decide(&health_alert(AlertState::Below), &hf(Some("1.35")));
    assert_eq!(fired(&result), Some(FiringKind::HealthRecovered));
    assert_eq!(result.update.state, AlertState::Ok);
}

#[test]
fn an_armed_alert_just_above_the_limit_is_not_below() {
    let result = decide(&health_alert(AlertState::Ok), &hf(Some("1.31")));
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::Ok);
}

#[test]
fn recovery_is_silent_when_the_person_turned_it_off() {
    let alert = silent_on_return(health_alert(AlertState::Below));
    let result = decide(&alert, &hf(Some("1.5")));
    assert_eq!(fired(&result), None);
    assert_eq!(result.update.state, AlertState::Ok);
}

#[test]
fn repaying_the_debt_recovers_a_fired_alert() {
    let result = decide(&health_alert(AlertState::Below), &hf(None));
    assert_eq!(fired(&result), Some(FiringKind::HealthRecovered));
    assert_eq!(result.update.state, AlertState::NoDebt);
    assert_eq!(result.update.last_value, None);
}

#[test]
fn no_debt_and_ok_are_both_not_below() {
    let to_no_debt = decide(&health_alert(AlertState::Ok), &hf(None));
    let to_ok = decide(&health_alert(AlertState::NoDebt), &hf(Some("2.0")));
    assert_eq!(fired(&to_no_debt), None);
    assert_eq!(to_no_debt.update.state, AlertState::NoDebt);
    assert_eq!(fired(&to_ok), None);
    assert_eq!(to_ok.update.state, AlertState::Ok);
}

#[test]
fn borrowing_from_no_debt_straight_below_the_limit_fires() {
    let result = decide(&health_alert(AlertState::NoDebt), &hf(Some("1.1")));
    assert_eq!(fired(&result), Some(FiringKind::HealthBelow));
}

// --- the messages ---------------------------------------------------------

fn message(alert: &PositionAlert, observation: &Observation) -> String {
    let firing = decide(alert, observation).firing.unwrap();
    render_alert(&firing, DEFAULT_SWEEP_SECONDS, None)
}

/// The message without its last line, which names the commands.
fn body(alert: &PositionAlert, observation: &Observation) -> String {
    let whole = message(alert, observation);
    whole.rsplit_once('\n').unwrap().0.to_owned()
}

#[test]
fn out_of_range_in_english() {
    let alert = pending(AlertState::InRange, AlertState::OutOfRange);
    assert_eq!(
        body(&alert, &outside()),
        "🔔 **Alert** — your Uniswap v3 WETH/USDC 0.05% position #4558452 on Base is **out of \
         range**: price 3,160.20 USDC per WETH, range 2,156.02 – 3,149.50. It earns no fees until \
         the price returns."
    );
}

#[test]
fn out_of_range_in_portuguese() {
    let alert = in_portuguese(pending(AlertState::InRange, AlertState::OutOfRange));
    assert_eq!(
        body(&alert, &outside()),
        "🔔 **Alerta** — sua posição Uniswap v3 WETH/USDC 0,05% #4558452 na Base **saiu da \
         faixa**: preço 3.160,20 USDC por WETH, faixa 2.156,02 – 3.149,50. Ela não rende taxas \
         até o preço voltar."
    );
}

#[test]
fn back_in_range_and_closed_in_both_languages() {
    let back = pending(AlertState::OutOfRange, AlertState::InRange);
    let closed = pending(AlertState::InRange, AlertState::Closed);
    let gone = Observation::Lp(LpObservation {
        liquidity: 0,
        ..reading(0)
    });
    for (alert, observation, expected) in [
        (
            back.clone(),
            inside(),
            "is **back in range** (price 3,160.20 USDC per WETH).",
        ),
        (
            in_portuguese(back),
            inside(),
            "**voltou para a faixa** (preço 3.160,20 USDC por WETH).",
        ),
        (
            closed.clone(),
            gone.clone(),
            "is closed or no longer in this wallet, so I stopped watching it.",
        ),
        (
            in_portuguese(closed),
            gone,
            "foi fechada ou não está mais nesta carteira; parei de acompanhá-la.",
        ),
    ] {
        let said = body(&alert, &observation);
        assert!(said.contains(expected), "{said}");
    }
}

#[test]
fn health_below_in_both_languages() {
    let alert = health_alert(AlertState::Ok);
    assert_eq!(
        body(&alert, &hf(Some("1.28"))),
        "🔔 **Alert** — your Aave health factor on Base dropped to **1.28** (your limit 1.30). \
         Collateral $27,699.05, debt $15,221.12. Below 1.0 the position can be liquidated. I \
         check every 5 minutes, so this is not liquidation protection."
    );
    assert_eq!(
        body(&in_portuguese(alert), &hf(Some("1.28"))),
        "🔔 **Alerta** — seu health factor no Aave na Base caiu para **1,28** (seu limite 1,30). \
         Colateral US$ 27.699,05, dívida US$ 15.221,12. Abaixo de 1,0 a posição pode ser \
         liquidada. Eu verifico a cada 5 minutos, então isso não é proteção contra liquidação."
    );
}

#[test]
fn recovered_in_both_languages() {
    let alert = health_alert(AlertState::Below);
    let english = body(&alert, &hf(Some("1.36")));
    assert!(
        english.ends_with("is back to **1.36** (limit 1.30)."),
        "{english}"
    );
    let portuguese = body(&in_portuguese(alert.clone()), &hf(Some("1.36")));
    assert!(
        portuguese.ends_with("voltou para **1,36** (limite 1,30)."),
        "{portuguese}"
    );
    assert!(body(&alert, &hf(None)).contains("has no debt any more"));
}

#[test]
fn small_prices_keep_their_significant_digits() {
    assert_eq!(number(dec("0.000371234"), EN), "0.000371234");
    assert_eq!(number(dec("0.000371234"), PT), "0,000371234");
}

/// The way out is in the message that might prompt somebody to want it.
#[test]
fn every_message_names_the_commands_that_list_and_stop_it() {
    let lp = pending(AlertState::InRange, AlertState::OutOfRange);
    assert!(message(&lp, &outside()).ends_with("\n-# `/alert list` · `/alert delete 7`"));
    let health = message(&health_alert(AlertState::Ok), &hf(Some("1.28")));
    assert!(health.ends_with("\n-# `/alert list` · `/alert delete 8`"));
}

// --- creating -------------------------------------------------------------

fn new_health(threshold: &str) -> NewAlert {
    NewAlert {
        address: Some(WALLET.to_uppercase().replace("0X", "0x")),
        address_source: Some(AddressSource::Saved),
        threshold: Some(dec(threshold)),
        ..on_base(AlertKind::AaveHealth, AlertState::Unknown)
    }
}

async fn create(alert: NewAlert) -> (Result<PositionAlert, AlertRefusal>, Arc<MemoryStore>) {
    let store = MemoryStore::with(&[]);
    let service = AlertService::new(store.clone(), DEFAULT_SWEEP_SECONDS);
    (service.create(alert, now()).await.unwrap(), store)
}

#[tokio::test]
async fn a_threshold_outside_the_bounds_is_refused() {
    for threshold in ["1.04", "5.01", "0.5"] {
        let (result, store) = create(new_health(threshold)).await;
        let refusal = result.unwrap_err();
        assert_eq!(refusal, AlertRefusal::ThresholdOutOfRange, "{threshold}");
        assert!(store.created.lock().unwrap().is_empty(), "{threshold}");
    }
}

#[tokio::test]
async fn the_bounds_themselves_are_allowed() {
    for threshold in ["1.05", "5.0"] {
        assert!(create(new_health(threshold)).await.0.is_ok(), "{threshold}");
    }
}

#[tokio::test]
async fn a_target_that_does_not_match_its_kind_is_refused() {
    let health = || new_health("1.3");
    for (name, alert) in [
        (
            "chain",
            NewAlert {
                chain: Some("solana".into()),
                ..health()
            },
        ),
        (
            "address",
            NewAlert {
                address: Some("0x123".into()),
                ..health()
            },
        ),
        (
            "health-with-position",
            NewAlert {
                lp: Some(lp()),
                ..health()
            },
        ),
        (
            "lp-with-threshold",
            NewAlert {
                kind: AlertKind::LpRange,
                ..health()
            },
        ),
        (
            "lp-without-target",
            NewAlert {
                kind: AlertKind::LpRange,
                threshold: None,
                ..health()
            },
        ),
    ] {
        let (result, store) = create(alert).await;
        assert_eq!(result.unwrap_err(), AlertRefusal::InvalidTarget, "{name}");
        assert!(store.created.lock().unwrap().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn creation_stores_the_address_lowercase_and_checks_one_sweep_later() {
    let (_, store) = create(new_health("1.3")).await;
    let created = store.created.lock().unwrap();
    let [(stored, first)] = &created[..] else {
        panic!("{created:?}")
    };
    assert_eq!(stored.address.as_deref(), Some(WALLET));
    assert_eq!(*first, now() + TimeDelta::seconds(300));
}

// --- the sweep ------------------------------------------------------------

async fn sweep(
    store: &Arc<MemoryStore>,
    observer: &Arc<FakeObserver>,
    messenger: &Arc<FakeMessenger>,
) -> usize {
    let runner = AlertRunner::new(
        store.clone(),
        observer.clone(),
        messenger.clone(),
        DEFAULT_SWEEP_SECONDS,
    );
    runner.run_due(now()).await.unwrap()
}

#[tokio::test]
async fn the_sweep_reads_everything_due_in_one_batch_and_sends_what_changed() {
    let store = MemoryStore::with(&[health_alert(AlertState::Ok), lp_alert(AlertState::InRange)]);
    let observer = FakeObserver::reads([(8, hf(Some("1.2"))), (7, inside())]);
    let messenger = FakeMessenger::working();
    assert_eq!(sweep(&store, &observer, &messenger).await, 1);
    assert_eq!(observer.seen(), [[8, 7]]);
    let sent: Vec<_> = messenger.sent().into_iter().map(|m| (m.0, m.1)).collect();
    assert_eq!(sent, [(person(7), 8)]);
    assert_eq!(*store.claims.lock().unwrap(), [(now(), 300.0)]);
    let mut recorded: Vec<_> = store.recorded().iter().map(|r| r.0).collect();
    recorded.sort_unstable();
    assert_eq!(recorded, [7, 8]);
}

#[tokio::test]
async fn a_reading_that_is_missing_is_a_failure_not_a_state() {
    let store = MemoryStore::with(&[lp_alert(AlertState::InRange)]);
    let observer = FakeObserver::reads([]);
    sweep(&store, &observer, &FakeMessenger::working()).await;
    let recorded = store.recorded();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].1.failed);
    assert_eq!(recorded[0].1.state, AlertState::InRange);
}

#[tokio::test]
async fn an_observer_that_raises_fails_every_alert_and_sends_nothing() {
    let store = MemoryStore::with(&[health_alert(AlertState::Ok), lp_alert(AlertState::InRange)]);
    let messenger = FakeMessenger::working();
    let sent = sweep(&store, &FakeObserver::broken(), &messenger).await;
    assert_eq!(sent, 0);
    assert!(messenger.sent().is_empty());
    let recorded = store.recorded();
    assert_eq!(recorded.len(), 2);
    assert!(recorded.iter().all(|(_, update)| update.failed));
}

#[tokio::test]
async fn closed_direct_messages_stop_every_alert_of_that_person() {
    let first = health_alert(AlertState::Ok);
    let second = PositionAlert {
        id: 9,
        ..first.clone()
    };
    let store = MemoryStore::with(&[first, second]);
    let observer = FakeObserver::reads([(8, hf(Some("1.1"))), (9, hf(Some("1.1")))]);
    let closed = FakeMessenger::answering(DeliveryResult::Closed);
    assert_eq!(sweep(&store, &observer, &closed).await, 0);
    let disabled = store.disabled.lock().unwrap().clone();
    assert_eq!(
        disabled,
        [(person(7), DIRECT_MESSAGES_CLOSED.into())],
        "disabled once, for the person"
    );
    let recorded = store.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, 8);
    assert!(!recorded[0].1.fired);
}

/// A Discord blip is not a closed door: disabling on it would silence a liquidation warning for
/// good, under a reason that is not true.
#[tokio::test]
async fn a_transient_send_failure_stops_nothing_and_retries_next_sweep() {
    let store = MemoryStore::with(&[health_alert(AlertState::Ok)]);
    let observer = FakeObserver::reads([(8, hf(Some("1.1")))]);
    let failing = FakeMessenger::answering(DeliveryResult::Failed);
    assert_eq!(sweep(&store, &observer, &failing).await, 0);
    assert!(store.disabled.lock().unwrap().is_empty());
    assert!(
        store.recorded().is_empty(),
        "unrecorded, so it is found again"
    );

    let messenger = FakeMessenger::working();
    assert_eq!(sweep(&store, &observer, &messenger).await, 1);
    assert_eq!(messenger.sent()[0].1, 8);
}

#[tokio::test]
async fn nothing_due_reads_nothing() {
    let observer = FakeObserver::reads([]);
    let sent = sweep(
        &MemoryStore::with(&[]),
        &observer,
        &FakeMessenger::working(),
    )
    .await;
    assert_eq!(sent, 0);
    assert!(observer.seen().is_empty());
}

#[test]
fn a_whole_level_has_no_cents_and_a_price_has_two() {
    let value = Decimal::from(100_000);
    assert_eq!(cyberfriend_core::app::alerts::level(value, EN), "$100,000");
    assert_eq!(
        cyberfriend_core::app::alerts::dollars(value, PT),
        "US$ 100.000,00"
    );
}
