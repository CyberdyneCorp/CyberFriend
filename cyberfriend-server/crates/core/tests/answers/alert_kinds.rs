//! Price alerts and near-edge range alerts: the words, the numbers, the transitions.
//!
//! Both kinds ride on the position-alert engine, so what is pinned here is only what they add: the
//! crossing and the near-edge band with their hysteresis, the confirmation's baseline, the messages,
//! and that a sweep reads prices apart from the chain. The edge distance is tested with the ports, the
//! price source with the market adapter.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        alert_intent::{AlertIntent, alert_intent, parse_amount},
        alert_requests::{AlertReply, AlertRequests, Requester, alert_language},
        alerts::{
            AlertRunner, AlertService, DEFAULT_SWEEP_SECONDS, Evaluation, FiringKind, evaluate,
            render_alert,
        },
        egress::CRYPTO_ASSETS,
    },
    ports::alerts::{
        AlertKind, AlertLanguage, AlertRefusal, AlertState, AlertStore, Edge, LpCandidate,
        LpTarget, NewAlert, Observation, PRICE_ASSETS, PositionAlert, PriceDirection,
        PriceObservation, PriceTarget, TargetsRead, edge_distance,
    },
};
use rust_decimal::Decimal;

use crate::support::{
    alerts::{
        Chain, FakeMessenger, FakeObserver, MemoryStore, Prices, RuledStore, WALLET, arbitrum, dec,
        now, requests_over, v4, watched_arbitrum,
    },
    person,
};

const EN: AlertLanguage = AlertLanguage::English;
const PT: AlertLanguage = AlertLanguage::Portuguese;
const ABOVE: PriceDirection = PriceDirection::Above;
const BELOW: PriceDirection = PriceDirection::Below;

fn earlier() -> DateTime<Utc> {
    now() - TimeDelta::hours(1)
}

fn decide(alert: &PositionAlert, observation: &Observation) -> Evaluation {
    evaluate(alert, observation, now())
}

fn fired(result: &Evaluation) -> Option<FiringKind> {
    result.firing.as_ref().map(|firing| firing.kind)
}

fn message(alert: &PositionAlert, observation: &Observation) -> String {
    let firing = decide(alert, observation).firing.unwrap();
    render_alert(&firing, DEFAULT_SWEEP_SECONDS, None)
}

#[test]
fn price_requests_are_answered_in_portuguese() {
    let portuguese = alert_language("avisa quando o BTC passar de 100k", None);
    assert_eq!(portuguese, PT);
    let english = alert_language("alert me when ETH goes above $3,000", None);
    assert_eq!(english, EN);
}

#[test]
fn the_assets_are_the_market_tools_vocabulary() {
    assert_eq!(PRICE_ASSETS, CRYPTO_ASSETS);
}

// --- recognising the request ------------------------------------------------

/// The asset, the side and the level each message asks to be told about.
type PriceCase = (
    &'static str,
    &'static str,
    Option<PriceDirection>,
    &'static str,
);

fn recognised(text: &str) -> AlertIntent {
    alert_intent(text, &[]).unwrap_or_else(|| panic!("{text}"))
}

fn are_price_requests(cases: &[PriceCase]) {
    for (text, asset, direction, level) in cases {
        let expected = AlertIntent {
            asset: Some(asset),
            direction: *direction,
            level: Some(dec(level)),
            ..AlertIntent::new(AlertKind::Price)
        };
        assert_eq!(recognised(text), expected, "{text}");
    }
}

#[test]
fn price_requests_are_recognised_in_both_languages() {
    are_price_requests(&[
        (
            "avisa quando o BTC passar de 100k",
            "BTC",
            Some(ABOVE),
            "100000",
        ),
        (
            "me avisa se o ETH cair abaixo de 2500",
            "ETH",
            Some(BELOW),
            "2500",
        ),
        (
            "alert me when ETH goes above $3,000",
            "ETH",
            Some(ABOVE),
            "3000",
        ),
        (
            "notify me if bitcoin drops below 90k",
            "BTC",
            Some(BELOW),
            "90000",
        ),
        (
            "ping me if eth falls under 2,750.50",
            "ETH",
            Some(BELOW),
            "2750.50",
        ),
        (
            "me avisa quando o bitcoin ultrapassar 120 mil",
            "BTC",
            Some(ABOVE),
            "120000",
        ),
        (
            "me avise se o ether ficar abaixo de 2.500",
            "ETH",
            Some(BELOW),
            "2500",
        ),
        (
            "can you tell me when ETH rises past 3k?",
            "ETH",
            Some(ABOVE),
            "3000",
        ),
        // A level with no side: the proposal settles it from the price now.
        ("tell me when BTC hits 100k", "BTC", None, "100000"),
        ("me avisa quando o eth chegar a 2.500", "ETH", None, "2500"),
    ]);
}

#[test]
fn a_change_still_to_come_is_a_price_request() {
    are_price_requests(&[
        ("tell me when ETH is above 4000", "ETH", Some(ABOVE), "4000"),
        (
            "me diga quando o BTC passar de 100k",
            "BTC",
            Some(ABOVE),
            "100000",
        ),
        // The direction nearest the level, not the first word that could be one.
        (
            "alert me if ETH over the next week drops below 2500",
            "ETH",
            Some(BELOW),
            "2500",
        ),
        (
            "alert me when ETH goes over 3000",
            "ETH",
            Some(ABOVE),
            "3000",
        ),
        (
            "avisa quando o preço do ethereum passar de 4 mil",
            "ETH",
            Some(ABOVE),
            "4000",
        ),
    ]);
}

#[test]
fn a_price_request_with_no_level_is_still_one() {
    let found = recognised("avisa quando o BTC subir");
    assert_eq!((found.kind, found.level), (AlertKind::Price, None));
}

#[test]
fn near_edge_requests_are_range_alerts_with_a_distance() {
    for (text, edge) in [
        ("avise quando minha posição estiver a 3% da borda", "3"),
        ("warn me when my LP is within 5% of the range edge", "5"),
        (
            "me avisa quando meu LP estiver a 2,5% do limite da faixa",
            "2.5",
        ),
        (
            "alert me when my uniswap position is 10% from the edge",
            "10",
        ),
        ("notify me when my position gets near the edge", "5"),
    ] {
        let found = recognised(text);
        assert_eq!(found.kind, AlertKind::LpRange, "{text}");
        assert_eq!(found.edge_percent, Some(dec(edge)), "{text}");
    }
}

#[test]
fn a_plain_range_request_has_no_edge_distance() {
    let found = recognised("tell me when my LP goes out of range");
    assert_eq!(found.edge_percent, None);
}

#[test]
fn price_and_edge_questions_are_not_requests() {
    for text in [
        // A price asked, not a watch: the market tools answer these.
        "what is the BTC price?",
        "quanto está o ETH?",
        "qual o preço do bitcoin hoje?",
        "tell me the ETH price",
        "tell me if BTC is above 100k",
        "me diga se o BTC está acima de 100k",
        // Questions about alerting.
        "how do I set an alert for BTC above 100k?",
        "can binance notify me when BTC goes above 100k?",
        "qual app consegue me avisar quando o BTC passar de 100k?",
        "does uniswap warn me when my LP is within 5% of the range edge?",
        // About the archive.
        "what did people say about BTC going above 100k?",
        "o que disseram sobre avisar quando o ETH cair abaixo de 2500?",
        // An alert verb, no asset.
        "me avisa quando o deploy passar de 100 testes",
        // History, not a watch, even after "tell me when".
        "tell me when BTC first went above 100k",
        "can you tell me when bitcoin crossed 100k?",
        "tell me if BTC ever hit 100k",
        "tell me when ETH was above 4000 in 2021",
        "tell me when ETH reached 4000",
        "tell me when BTC hit 100k",
        "me diga quando o BTC passou de 100k",
        "me diz quando o ETH chegou a 4 mil pela primeira vez",
        "me fala se o bitcoin alguma vez passar de 100k",
        // A number about a coin that is not its price in dollars.
        "remind me when the gas on ethereum drops below 20 gwei",
        "alert me when the ETH gas price goes over 50",
        "alert me when BTC dominance goes above 60%",
        // Ethereum the chain.
        "alert me when my pool on ethereum goes above 3000",
    ] {
        assert_eq!(alert_intent(text, &[]), None, "{text}");
    }
}

#[test]
fn ethereum_the_chain_keeps_a_range_request_a_range_request() {
    let found = recognised("tell me when my LP on ethereum goes out of range");
    assert_eq!(found.kind, AlertKind::LpRange);
}

#[test]
fn either_notation_reads_the_same() {
    for (written, value) in [
        ("2.500", "2500"),
        ("2,500", "2500"),
        ("3,000", "3000"),
        ("100.000", "100000"),
        ("1.250.000", "1250000"),
        ("1,234.56", "1234.56"),
        ("1.234,56", "1234.56"),
        ("2500", "2500"),
        ("1.5", "1.5"),
        ("2,75", "2.75"),
    ] {
        assert_eq!(parse_amount(written), Some(dec(value)), "{written}");
    }
}

#[test]
fn the_level_is_read_in_dollars() {
    for (text, level) in [
        ("alert me when BTC goes above 100k", "100000"),
        ("alert me when BTC goes above 100K", "100000"),
        ("alert me when ETH goes above 3k", "3000"),
        ("alert me when ETH goes above 1.5k", "1500"),
        ("alert me when ETH goes above $3,000", "3000"),
        ("me avisa quando o ETH passar de US$ 3.000", "3000"),
        ("me avisa quando o BTC passar de 100 mil", "100000"),
        ("alert me when ETH goes above 3000.", "3000"),
    ] {
        assert_eq!(recognised(text).level, Some(dec(level)), "{text}");
    }
}

#[test]
fn a_percentage_is_not_a_level() {
    assert_eq!(recognised("alert me when BTC rises 5%").level, None);
}

// --- the price crossing ---------------------------------------------------

fn price_target(asset: &str, direction: PriceDirection, level: &str) -> PriceTarget {
    PriceTarget {
        asset: asset.into(),
        direction,
        level: dec(level),
    }
}

pub fn price_alert(state: AlertState, direction: PriceDirection, level: &str) -> PositionAlert {
    let new = NewAlert {
        price: Some(price_target("BTC", direction, level)),
        state,
        ..NewAlert::new(person(1), AlertKind::Price, PT)
    };
    PositionAlert::created(21, new, earlier(), now())
}

pub fn above_100k(state: AlertState) -> PositionAlert {
    price_alert(state, ABOVE, "100000")
}

fn quote(asset: &str, price: &str) -> PriceObservation {
    PriceObservation {
        asset: asset.into(),
        price: dec(price),
        as_of: now() - TimeDelta::minutes(1),
        source: "CoinGecko".into(),
    }
}

pub fn btc(price: &str) -> Observation {
    Observation::Price(quote("BTC", price))
}

#[test]
fn crossing_up_fires_once() {
    let crossed = decide(&above_100k(AlertState::Below), &btc("100412.35"));
    assert_eq!(fired(&crossed), Some(FiringKind::PriceCrossed));
    assert_eq!(crossed.update.state, AlertState::Above);
    assert!(crossed.update.fired);
    assert_eq!(crossed.update.last_value, Some(dec("100412.35")));

    let again = decide(&above_100k(AlertState::Above), &btc("101000"));
    assert_eq!(fired(&again), None);
    assert_eq!(again.update.state, AlertState::Above);
}

#[test]
fn reaching_the_level_exactly_counts() {
    let reached = decide(&above_100k(AlertState::Below), &btc("100000"));
    assert!(reached.firing.is_some());
}

#[test]
fn a_fired_alert_holds_inside_the_band() {
    for price in ["99999", "99600", "99500.01"] {
        let held = decide(&above_100k(AlertState::Above), &btc(price));
        assert_eq!(fired(&held), None, "{price}");
        assert_eq!(held.update.state, AlertState::Above, "{price}");
    }
}

#[test]
fn crossing_back_past_the_band_rearms_silently_and_the_next_crossing_fires() {
    let rearmed = decide(&above_100k(AlertState::Above), &btc("99500"));
    assert_eq!(fired(&rearmed), None);
    assert_eq!(rearmed.update.state, AlertState::Below);
    let again = decide(&above_100k(AlertState::Below), &btc("100001"));
    assert!(again.firing.is_some());
}

#[test]
fn a_below_alert_fires_going_down_and_rearms_above_the_band() {
    let down = decide(&price_alert(AlertState::Above, BELOW, "2500"), &btc("2499"));
    assert!(down.firing.is_some());
    assert_eq!(down.update.state, AlertState::Below);

    let below = price_alert(AlertState::Below, BELOW, "2500");
    let held = decide(&below, &btc("2510"));
    assert_eq!(held.update.state, AlertState::Below);
    let rearmed = decide(&below, &btc("2512.50"));
    assert_eq!(fired(&rearmed), None);
    assert_eq!(rearmed.update.state, AlertState::Above);
}

#[test]
fn a_price_for_another_asset_is_a_failure() {
    let eth = Observation::Price(quote("ETH", "3000"));
    let result = decide(&above_100k(AlertState::Below), &eth);
    assert_eq!(fired(&result), None);
    assert!(result.update.failed);
}

#[test]
fn the_price_message_has_the_price_and_its_time_in_the_alerts_language() {
    let portuguese = message(&above_100k(AlertState::Below), &btc("100412.35"));
    assert!(
        portuguese.starts_with(
            "🔔 **Alerta** — o BTC **passou de US$ 100.000**: agora US$ 100.412,35 (CoinGecko, \
             2026-09-01 11:59 UTC)."
        ),
        "{portuguese}"
    );
    let down = PositionAlert {
        language: EN,
        ..price_alert(AlertState::Above, BELOW, "2500")
    };
    let english = message(&down, &btc("2480.5"));
    let expected = "BTC fell **below $2,500**: now $2,480.50 (CoinGecko, 2026-09-01 11:59 UTC).";
    assert!(english.contains(expected), "{english}");
}

// --- near the edge --------------------------------------------------------

/// #210171 at tick -197404 in [-197920, -197070): 334 ticks under the top. The reading holds the
/// chain adapter's own prices for those ticks.
#[test]
fn the_distance_on_the_live_arbitrum_position() {
    let reading = arbitrum(true);
    let near = edge_distance(reading.price, reading.price_lower, reading.price_upper);
    assert_eq!(near.edge, Edge::Upper);
    assert!(dec("3.39") < near.percent && near.percent < dec("3.40"));
    // The same move as the ticks give: 1.0001 ** 334 - 1.
    let mut factor = Decimal::ONE;
    for _ in 0..334 {
        factor *= dec("1.0001");
    }
    let ticks = (factor - Decimal::ONE) * Decimal::from(100);
    assert!((near.percent - ticks).abs() < dec("0.0001"));
}

fn edge_alert(state: AlertState, edge: &str) -> PositionAlert {
    let new = NewAlert {
        edge_percent: Some(dec(edge)),
        state,
        ..watched_arbitrum(&person(1), WALLET)
    };
    PositionAlert::created(31, new, earlier(), now())
}

/// A warning at `edge` that has seen `next` once.
fn pending(state: AlertState, edge: &str, next: AlertState) -> PositionAlert {
    PositionAlert {
        pending_state: Some(next),
        pending_count: 1,
        ..edge_alert(state, edge)
    }
}

fn live() -> Observation {
    Observation::Lp(arbitrum(true))
}

#[test]
fn in_range_to_near_the_edge_fires_once_after_confirmation() {
    let first = decide(&edge_alert(AlertState::InRange, "5"), &live());
    assert_eq!(fired(&first), None);
    assert_eq!(first.update.pending_state, Some(AlertState::NearEdge));

    let confirmed = pending(AlertState::InRange, "5", AlertState::NearEdge);
    let second = decide(&confirmed, &live());
    assert_eq!(fired(&second), Some(FiringKind::NearEdge));
    assert_eq!(second.update.state, AlertState::NearEdge);

    let still = decide(&edge_alert(AlertState::NearEdge, "5"), &live());
    assert_eq!(fired(&still), None);
    assert_eq!(still.update.pending_state, None);
}

/// 3.4% from the top is not within 3%.
#[test]
fn outside_the_distance_it_is_in_range() {
    let result = decide(&edge_alert(AlertState::InRange, "3"), &live());
    assert_eq!(result.update.pending_state, None);
    assert_eq!(result.update.state, AlertState::InRange);
}

#[test]
fn a_fired_warning_rearms_only_a_point_further_away_and_silently() {
    // 3.4% from the edge: out of a 3% warning, but inside its one-point band.
    let held = decide(&edge_alert(AlertState::NearEdge, "3"), &live());
    assert_eq!(held.update.state, AlertState::NearEdge);
    assert_eq!(held.update.pending_state, None);

    let farther = pending(AlertState::NearEdge, "2", AlertState::InRange);
    let rearmed = decide(&farther, &live());
    assert_eq!(fired(&rearmed), None);
    assert_eq!(rearmed.update.state, AlertState::InRange);
}

#[test]
fn leaving_the_range_from_near_the_edge_and_coming_back_are_told() {
    let out = pending(AlertState::NearEdge, "5", AlertState::OutOfRange);
    let left = decide(&out, &Observation::Lp(arbitrum(false)));
    assert_eq!(fired(&left), Some(FiringKind::OutOfRange));

    let back = pending(AlertState::OutOfRange, "5", AlertState::NearEdge);
    let returned = decide(&back, &live());
    assert_eq!(fired(&returned), Some(FiringKind::BackInRange));
    assert_eq!(returned.update.state, AlertState::NearEdge);
}

#[test]
fn the_near_edge_message_names_the_edge_and_the_distance() {
    let confirmed = pending(AlertState::InRange, "5", AlertState::NearEdge);
    let english = message(&confirmed, &live());
    let expected = "#210171 on Arbitrum is **3.4% from the upper edge** of its range";
    assert!(english.contains(expected), "{english}");
    let portuguese = PositionAlert {
        language: PT,
        ..confirmed
    };
    let portuguese = message(&portuguese, &live());
    let expected = "na Arbitrum está **a 3,4% da borda superior** da faixa";
    assert!(portuguese.contains(expected), "{portuguese}");
}

// --- creating -------------------------------------------------------------

fn new_price() -> NewAlert {
    NewAlert {
        price: Some(price_target("BTC", ABOVE, "100000")),
        state: AlertState::Below,
        ..NewAlert::new(person(1), AlertKind::Price, EN)
    }
}

async fn create(alert: NewAlert) -> (Option<AlertRefusal>, Arc<MemoryStore>) {
    let store = MemoryStore::with(&[]);
    let service = AlertService::new(store.clone(), DEFAULT_SWEEP_SECONDS);
    (service.create(alert, now()).await.unwrap().err(), store)
}

#[tokio::test]
async fn a_price_alert_is_created_with_no_wallet() {
    let (refusal, store) = create(new_price()).await;
    assert_eq!(refusal, None);
    let created = store.created.lock().unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!((&created[0].0.address, &created[0].0.chain), (&None, &None));
}

#[tokio::test]
async fn a_price_alert_with_anything_else_is_refused() {
    let priced = |target| NewAlert {
        price: target,
        ..new_price()
    };
    for (name, alert) in [
        ("asset", priced(Some(price_target("SOL", ABOVE, "200")))),
        ("level", priced(Some(price_target("BTC", ABOVE, "0")))),
        ("no-target", priced(None)),
        (
            "address",
            NewAlert {
                address: Some(WALLET.into()),
                ..new_price()
            },
        ),
        (
            "chain",
            NewAlert {
                chain: Some("base".into()),
                ..new_price()
            },
        ),
        (
            "threshold",
            NewAlert {
                threshold: Some(dec("1.3")),
                ..new_price()
            },
        ),
    ] {
        let (refusal, _) = create(alert).await;
        assert_eq!(refusal, Some(AlertRefusal::InvalidTarget), "{name}");
    }
}

#[tokio::test]
async fn the_edge_distance_is_bounded() {
    let out = Some(AlertRefusal::EdgeOutOfRange);
    for (edge, expected) in [("0.5", out), ("1", None), ("50", None), ("51", out)] {
        let alert = NewAlert {
            edge_percent: Some(dec(edge)),
            ..watched_arbitrum(&person(1), WALLET)
        };
        assert_eq!(create(alert).await.0, expected, "{edge}");
    }
}

// --- proposing a price alert ----------------------------------------------

fn price_intent(direction: Option<PriceDirection>, level: Option<&str>) -> AlertIntent {
    AlertIntent {
        asset: Some("BTC"),
        direction,
        level: level.map(dec),
        ..AlertIntent::new(AlertKind::Price)
    }
}

/// The flow with no chain to read, over a store that knows one person.
fn price_flow(prices: Option<Arc<Prices>>) -> AlertRequests {
    let store = RuledStore::new(10, &[person(1)]);
    let requests = requests_over(&store, &Arc::default());
    match prices {
        Some(prices) => requests.with_prices(prices),
        None => requests,
    }
}

async fn propose(
    requests: &AlertRequests,
    intent: &AlertIntent,
    saved: &[String],
    language: AlertLanguage,
) -> AlertReply {
    let requester = Requester {
        person: &person(1),
        saved_wallets: saved,
        language,
        direct: true,
    };
    requests.propose(intent, requester).await.unwrap()
}

fn at_97k() -> Arc<Prices> {
    Prices::new(Some(quote("BTC", "97412.35")))
}

/// The one alert a reply offers.
fn offered(reply: &AlertReply) -> &NewAlert {
    let alerts = &reply.proposal.as_ref().unwrap().alerts;
    assert_eq!(alerts.len(), 1);
    &alerts[0]
}

#[tokio::test]
async fn a_price_proposal_shows_the_price_now_and_needs_no_wallet() {
    let prices = at_97k();
    let flow = price_flow(Some(prices.clone()));
    let intent = price_intent(Some(ABOVE), Some("100000"));
    let reply = propose(&flow, &intent, &[], PT).await;
    assert_eq!(prices.calls(), 1);
    let line = "• **BTC** acima de **US$ 100.000** · agora **US$ 97.412,35** (CoinGecko,";
    assert!(reply.text.contains(line), "{}", reply.text);
    assert!(reply.text.contains("Confirmar"), "{}", reply.text);
    let alert = offered(&reply);
    assert_eq!((&alert.address, &alert.chain), (&None, &None));
    assert_eq!(alert.address_source, None);
    assert_eq!(alert.state, AlertState::Below);
    assert_eq!(alert.last_value, Some(dec("97412.35")));
}

#[tokio::test]
async fn a_level_with_no_side_is_the_side_the_price_is_not_on() {
    for (level, direction) in [("100000", ABOVE), ("90000", BELOW)] {
        let flow = price_flow(Some(at_97k()));
        let reply = propose(&flow, &price_intent(None, Some(level)), &[], EN).await;
        let target = offered(&reply).price.as_ref().unwrap();
        assert_eq!(target.direction, direction, "{level}");
    }
}

#[tokio::test]
async fn a_level_already_passed_says_so() {
    let flow = price_flow(Some(at_97k()));
    let intent = price_intent(Some(ABOVE), Some("90000"));
    let reply = propose(&flow, &intent, &[], EN).await;
    let passed = ", already there: I'll message you the next time it crosses";
    assert!(reply.text.contains(passed), "{}", reply.text);
    assert_eq!(offered(&reply).state, AlertState::Above);
}

#[tokio::test]
async fn no_level_asks_for_one_and_reads_nothing() {
    let prices = at_97k();
    let flow = price_flow(Some(prices.clone()));
    let reply = propose(&flow, &price_intent(None, None), &[], EN).await;
    assert!(reply.proposal.is_none());
    assert!(reply.text.starts_with("At what price?"), "{}", reply.text);
    assert_eq!(prices.calls(), 0);
}

#[tokio::test]
async fn an_unreadable_price_is_said_and_nothing_offered() {
    let flow = price_flow(Some(Prices::new(None)));
    let intent = price_intent(Some(ABOVE), Some("100000"));
    let reply = propose(&flow, &intent, &[], PT).await;
    assert!(reply.proposal.is_none());
    let unread = "Não consegui ler o preço do BTC agora";
    assert!(reply.text.starts_with(unread), "{}", reply.text);
}

#[tokio::test]
async fn without_a_price_source_price_alerts_are_unavailable() {
    let intent = price_intent(Some(ABOVE), Some("100000"));
    let reply = propose(&price_flow(None), &intent, &[], EN).await;
    assert!(reply.proposal.is_none());
    let unavailable = "Price alerts aren't available";
    assert!(reply.text.starts_with(unavailable), "{}", reply.text);
}

/// The Discord listing of the same alert is tested with the Discord adapter.
#[tokio::test]
async fn a_confirmed_price_alert_is_listed_with_its_level() {
    let flow = price_flow(Some(at_97k()));
    let intent = price_intent(Some(ABOVE), Some("100000"));
    let reply = propose(&flow, &intent, &[], EN).await;
    let done = flow.confirm(reply.proposal.as_ref().unwrap()).await;
    let done = done.unwrap();
    assert!(done.contains("• **1** — BTC above $100,000"), "{done}");
    let again = propose(&flow, &intent, &[], EN).await;
    assert!(again.proposal.is_none());
    let watching = "I'm already watching";
    assert!(again.text.starts_with(watching), "{}", again.text);
}

// --- proposing a near-edge warning ----------------------------------------

fn candidate() -> LpCandidate {
    let reading = arbitrum(true);
    LpCandidate {
        chain: "arbitrum".into(),
        target: v4(),
        state: reading.state(),
        tick: reading.tick,
        price: reading.price,
        price_lower: reading.price_lower,
        price_upper: reading.price_upper,
        base_symbol: reading.base_symbol,
        quote_symbol: reading.quote_symbol,
    }
}

fn edge_flow(store: &Arc<RuledStore>, found: LpCandidate) -> AlertRequests {
    let found = TargetsRead {
        lp: vec![found],
        ..TargetsRead::default()
    };
    requests_over(
        store,
        &Arc::new(Chain {
            found,
            ..Chain::default()
        }),
    )
}

fn within(edge: &str) -> AlertIntent {
    AlertIntent {
        edge_percent: Some(dec(edge)),
        ..AlertIntent::new(AlertKind::LpRange)
    }
}

async fn edge_proposal(edge: &str, language: AlertLanguage) -> AlertReply {
    let store = RuledStore::new(10, &[person(1)]);
    let flow = edge_flow(&store, candidate());
    propose(&flow, &within(edge), &[WALLET.into()], language).await
}

async fn watching(store: &Arc<RuledStore>, alert: &NewAlert) {
    store.create(alert, now()).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_edge_confirmation_shows_the_distance_to_the_nearer_edge() {
    let reply = edge_proposal("3", EN).await;
    for expected in [
        "#210171",
        "**Arbitrum**",
        "**3.4% from the upper edge**; I'll warn you within 3%",
    ] {
        assert!(reply.text.contains(expected), "{}", reply.text);
    }
    assert_eq!(offered(&reply).edge_percent, Some(dec("3")));
    assert_eq!(offered(&reply).state, AlertState::InRange);

    let near = edge_proposal("5", PT).await;
    for expected in [
        "**a 3,4% da borda superior**; te aviso a 5%",
        "já está perto assim",
    ] {
        assert!(near.text.contains(expected), "{}", near.text);
    }
    assert_eq!(offered(&near).state, AlertState::NearEdge);
}

#[tokio::test]
async fn an_edge_distance_out_of_bounds_is_refused_with_the_bounds() {
    for edge in ["0.5", "60"] {
        let reply = edge_proposal(edge, EN).await;
        assert!(reply.proposal.is_none(), "{edge}");
        let bounds = "I can warn you between 1% and 50% from a range edge";
        assert!(reply.text.starts_with(bounds), "{}", reply.text);
    }
}

/// The store adds the distance to the existing alert; offering it is this side's part.
#[tokio::test]
async fn an_edge_warning_is_offered_on_a_position_already_watched() {
    let store = RuledStore::new(10, &[person(1)]);
    watching(&store, &watched_arbitrum(&person(1), WALLET)).await;
    let flow = edge_flow(&store, candidate());
    let reply = propose(&flow, &within("3"), &[WALLET.into()], EN).await;
    assert!(reply.proposal.is_some(), "{}", reply.text);
}

#[tokio::test]
async fn a_plain_range_request_is_covered_by_an_edge_warning() {
    let store = RuledStore::new(10, &[person(1)]);
    let warned = NewAlert {
        edge_percent: Some(dec("5")),
        ..watched_arbitrum(&person(1), WALLET)
    };
    watching(&store, &warned).await;
    let flow = edge_flow(&store, candidate());
    let plain = AlertIntent::new(AlertKind::LpRange);
    let reply = propose(&flow, &plain, &[WALLET.into()], EN).await;
    assert!(reply.proposal.is_none());
    assert!(reply.text.starts_with("I'm already watching"));
}

/// It adds to an alert rather than taking a slot; a new position still needs one.
#[tokio::test]
async fn an_edge_warning_on_a_watched_position_is_offered_at_the_cap() {
    let store = RuledStore::new(1, &[person(1)]);
    watching(&store, &watched_arbitrum(&person(1), WALLET)).await;
    let watched = edge_flow(&store, candidate());
    let reply = propose(&watched, &within("3"), &[WALLET.into()], EN).await;
    assert_eq!(offered(&reply).edge_percent, Some(dec("3")));
    assert_eq!(offered(&reply).lp, Some(v4()));

    let other = LpCandidate {
        target: LpTarget {
            token_id: "999".into(),
            ..v4()
        },
        ..candidate()
    };
    let refused = propose(
        &edge_flow(&store, other),
        &within("3"),
        &[WALLET.into()],
        EN,
    )
    .await;
    assert!(refused.proposal.is_none());
    let full = "You already have 1 alerts";
    assert!(refused.text.starts_with(full), "{}", refused.text);
}

// --- the sweep ------------------------------------------------------------

#[tokio::test]
async fn the_sweep_reads_prices_apart_from_the_chain() {
    let priced = above_100k(AlertState::Below);
    let held = edge_alert(AlertState::InRange, "5");
    let store = MemoryStore::with(&[priced, held]);
    let chain = FakeObserver::reads([(31, live())]);
    let prices = FakeObserver::reads([(21, btc("100412.35"))]);
    let messenger = FakeMessenger::working();
    let runner = AlertRunner::new(
        store,
        chain.clone(),
        messenger.clone(),
        DEFAULT_SWEEP_SECONDS,
    );
    let sent = runner.with_prices(prices.clone()).run_due(now()).await;
    assert_eq!(sent.unwrap(), 1);
    assert_eq!(chain.seen(), [[31]], "a price never reaches the chain");
    assert_eq!(prices.seen(), [[21]]);
    let sent = messenger.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, 21);
    assert!(sent[0].2.contains("passou de US$ 100.000"), "{}", sent[0].2);
}

#[tokio::test]
async fn without_a_price_reader_a_price_alert_is_a_failed_read() {
    let store = MemoryStore::with(&[above_100k(AlertState::Below)]);
    let chain = FakeObserver::reads([]);
    let runner = AlertRunner::new(
        store.clone(),
        chain.clone(),
        FakeMessenger::working(),
        DEFAULT_SWEEP_SECONDS,
    );
    assert_eq!(runner.run_due(now()).await.unwrap(), 0);
    assert!(chain.seen().is_empty());
    let recorded = store.recorded();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].1.failed);
}
