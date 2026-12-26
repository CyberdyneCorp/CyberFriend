//! From a recognised request to a proposal, and from a Confirm to stored alerts.
//!
//! Driven over an in-memory store with the Postgres store's rules and a scripted chain read, so each
//! rule of the proposal is pinned on its own: where the address comes from, the bounds, the cap,
//! duplicates, chains that could not be read, the baseline shown, the wallet shown only in a direct
//! message, and the language.
use std::sync::Arc;

use chrono::TimeDelta;
use cyberfriend_core::{
    app::{
        alert_intent::AlertIntent,
        alert_requests::{
            AlertProposal, AlertReply, AlertRequests, Requester, alert_label, alert_language,
        },
        ask::{AskOptions, AskOutcome},
    },
    ports::{
        alerts::{
            AddressSource, AlertKind, AlertLanguage, AlertState, HealthCandidate, LpCandidate,
            LpProtocol, LpTarget, NewAlert, PositionAlert, TargetsRead,
        },
        facts::{FactKind, PersonalFact},
    },
};
use rust_decimal::Decimal;

use crate::support::{
    alerts::{Chain, RuledStore, WALLET as SAVED, dec, now, requests_over},
    facts::{Desk, LEO},
    front::{ask, in_dm, in_general},
    person,
};

const TYPED: &str = "0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0";
const EN: AlertLanguage = AlertLanguage::English;
const PT: AlertLanguage = AlertLanguage::Portuguese;

fn target(token_id: &str) -> LpTarget {
    LpTarget {
        protocol: LpProtocol::UniswapV3,
        token_id: token_id.into(),
        pool_ref: "0xpool".into(),
        token0_symbol: "WETH".into(),
        token1_symbol: "USDC".into(),
        token0_decimals: 18,
        token1_decimals: 6,
        fee: 500,
    }
}

fn debt(chain: &str, health: Option<&str>) -> HealthCandidate {
    HealthCandidate {
        chain: chain.into(),
        health_factor: health.map(dec),
    }
}

fn lp(token_id: &str) -> LpCandidate {
    LpCandidate {
        chain: "base".into(),
        target: target(token_id),
        state: AlertState::InRange,
        tick: -197_404,
        price: dec("2674.99"),
        price_lower: dec("2156.02"),
        price_upper: dec("3149.50"),
        base_symbol: "WETH".into(),
        quote_symbol: "USDC".into(),
    }
}

fn debts(health: &[HealthCandidate]) -> TargetsRead {
    TargetsRead {
        health: health.to_vec(),
        ..TargetsRead::default()
    }
}

fn one_debt() -> TargetsRead {
    debts(&[debt("base", Some("1.43"))])
}

fn positions(ids: &[&str]) -> TargetsRead {
    TargetsRead {
        lp: ids.iter().map(|id| lp(id)).collect(),
        ..TargetsRead::default()
    }
}

fn health(threshold: Option<&str>) -> AlertIntent {
    AlertIntent {
        threshold: threshold.map(dec),
        ..AlertIntent::new(AlertKind::AaveHealth)
    }
}

fn range(token_id: Option<&str>) -> AlertIntent {
    AlertIntent {
        token_id: token_id.map(str::to_owned),
        ..AlertIntent::new(AlertKind::LpRange)
    }
}

/// The flow over one scripted read, and what it touched.
struct Flow {
    requests: AlertRequests,
    store: Arc<RuledStore>,
    chain: Arc<Chain>,
}

impl Flow {
    fn over(found: TargetsRead, store: Arc<RuledStore>) -> Self {
        let chain = Arc::new(Chain {
            found,
            ..Chain::default()
        });
        Self {
            requests: requests_over(&store, &chain),
            store,
            chain,
        }
    }

    fn new(found: TargetsRead) -> Self {
        Self::over(found, RuledStore::new(10, &[person(1)]))
    }

    async fn ask(
        &self,
        intent: &AlertIntent,
        saved_wallets: &[&str],
        language: AlertLanguage,
        direct: bool,
    ) -> AlertReply {
        let saved: Vec<_> = saved_wallets.iter().map(|w| (*w).to_owned()).collect();
        let requester = Requester {
            person: &person(1),
            saved_wallets: &saved,
            language,
            direct,
        };
        self.requests.propose(intent, requester).await.unwrap()
    }

    async fn propose(&self, intent: &AlertIntent) -> AlertReply {
        self.ask(intent, &[SAVED], EN, true).await
    }

    async fn confirm(&self, reply: &AlertReply) -> String {
        self.requests.confirm(proposal(reply)).await.unwrap()
    }

    fn asked(&self) -> Vec<(String, AlertKind, Option<String>)> {
        self.chain.asked()
    }
}

fn proposal(reply: &AlertReply) -> &AlertProposal {
    reply.proposal.as_ref().unwrap()
}

fn token_ids(reply: &AlertReply) -> Vec<&str> {
    let positions = proposal(reply).alerts.iter().flat_map(|a| &a.lp);
    positions.map(|lp| &*lp.token_id).collect()
}

// --- the address ----------------------------------------------------------

#[tokio::test]
async fn the_saved_wallet_is_used_when_none_was_typed() {
    let flow = Flow::new(one_debt());
    let reply = flow.propose(&health(Some("1.3"))).await;
    assert_eq!(flow.asked(), [(SAVED.into(), AlertKind::AaveHealth, None)]);
    let source = proposal(&reply).alerts[0].address_source;
    assert_eq!(source, Some(AddressSource::Saved));
}

#[tokio::test]
async fn a_typed_address_wins_and_is_marked_typed() {
    let flow = Flow::new(one_debt());
    let intent = AlertIntent {
        address: Some(TYPED.into()),
        chain: Some("base"),
        ..health(Some("1.3"))
    };
    let reply = flow.propose(&intent).await;
    let asked = (TYPED.into(), AlertKind::AaveHealth, Some("base".into()));
    assert_eq!(flow.asked(), [asked]);
    let source = proposal(&reply).alerts[0].address_source;
    assert_eq!(source, Some(AddressSource::Typed));
}

#[tokio::test]
async fn no_address_at_all_asks_for_one_and_reads_nothing() {
    let flow = Flow::new(one_debt());
    let reply = flow.ask(&health(Some("1.3")), &[], EN, true).await;
    assert!(reply.proposal.is_none() && flow.asked().is_empty());
    assert!(reply.text.starts_with("Which wallet?"), "{}", reply.text);
}

// --- bounds and the cap ---------------------------------------------------

#[tokio::test]
async fn a_limit_out_of_bounds_or_missing_is_refused_with_the_bounds() {
    for (threshold, language, expected) in [
        (
            Some("0.9"),
            EN,
            "between 1.05 and 5.00, and 0.9 is outside that",
        ),
        (
            Some("10"),
            EN,
            "between 1.05 and 5.00, and 10.00 is outside that",
        ),
        (Some("0.9"), PT, "entre 1,05 e 5,00, e 0,9 está fora disso"),
        (None, EN, "Below what health factor?"),
        (None, PT, "Abaixo de qual health factor?"),
    ] {
        let flow = Flow::new(one_debt());
        let reply = flow.ask(&health(threshold), &[SAVED], language, true).await;
        assert!(reply.proposal.is_none(), "{expected}");
        assert!(flow.asked().is_empty(), "{expected}");
        assert!(reply.text.contains(expected), "{}", reply.text);
    }
}

#[tokio::test]
async fn at_the_cap_nothing_is_read_or_offered() {
    let flow = Flow::over(one_debt(), RuledStore::new(1, &[person(1)]));
    let first = flow.propose(&health(Some("1.3"))).await;
    flow.confirm(&first).await;
    let reply = flow.propose(&health(Some("1.5"))).await;
    assert!(reply.proposal.is_none());
    assert_eq!(flow.asked().len(), 1);
    assert!(
        reply.text.contains("You already have 1 alerts"),
        "{}",
        reply.text
    );
}

#[tokio::test]
async fn more_positions_than_room_are_cut_and_say_so() {
    let store = RuledStore::new(2, &[person(1)]);
    let flow = Flow::over(positions(&["1", "2", "3"]), store);
    let reply = flow.propose(&range(None)).await;
    assert_eq!(token_ids(&reply), ["1", "2"]);
    let cut = "Only 2 fit under your limit of 2 alerts";
    assert!(reply.text.contains(cut), "{}", reply.text);
}

#[tokio::test]
async fn a_watch_that_exists_is_left_out_and_said_to_be() {
    let flow = Flow::new(positions(&["1", "2"]));
    let first = flow.propose(&range(Some("1"))).await;
    flow.confirm(&first).await;

    let again = flow.propose(&range(None)).await;
    let everything = flow.propose(&range(Some("1"))).await;
    assert_eq!(token_ids(&again), ["2"]);
    let left_out = "1 of these are already being watched";
    assert!(again.text.contains(left_out), "{}", again.text);
    assert!(everything.proposal.is_none());
    let watching = "I'm already watching all of that.";
    assert!(everything.text.starts_with(watching), "{}", everything.text);
}

// --- what the read found --------------------------------------------------

#[tokio::test]
async fn the_confirmation_lists_each_target_with_its_baseline() {
    let flow = Flow::new(debts(&[
        debt("base", Some("1.43")),
        debt("arbitrum", Some("1.20")),
    ]));
    let reply = flow.propose(&health(Some("1.3"))).await;
    let lines: Vec<_> = reply.text.lines().collect();
    for expected in [
        "• **Base** — Aave health factor below **1.30** · now **1.43**",
        "• **Arbitrum** — Aave health factor below **1.30** · now **1.20**, already below: I'll \
         message you when it recovers",
    ] {
        assert!(lines.contains(&expected), "{}", reply.text);
    }
    let alerts = proposal(&reply).alerts.iter();
    let states: Vec<_> = alerts
        .map(|a| (a.chain.as_deref().unwrap(), a.state, a.last_value))
        .collect();
    assert_eq!(
        states,
        [
            ("base", AlertState::Ok, Some(dec("1.43"))),
            ("arbitrum", AlertState::Below, Some(dec("1.20"))),
        ]
    );
    assert!(reply.text.contains("not liquidation protection"));
}

#[tokio::test]
async fn a_chain_with_no_debt_is_not_offered_and_none_at_all_is_said() {
    let some = Flow::new(debts(&[debt("ethereum", None), debt("base", Some("1.43"))]));
    let none = Flow::new(debts(&[debt("base", None)]));
    let reply = some.propose(&health(Some("1.3"))).await;
    let on_base = AlertIntent {
        chain: Some("base"),
        ..health(Some("1.3"))
    };
    let nothing = none.propose(&on_base).await;
    let alerts = &proposal(&reply).alerts;
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].chain.as_deref(), Some("base"));
    assert!(nothing.proposal.is_none());
    assert_eq!(
        nothing.text,
        "There's no Aave debt on Base, so there's no health factor to watch."
    );
}

#[tokio::test]
async fn a_range_proposal_shows_the_range_and_says_later_positions_are_not_covered() {
    let out = LpCandidate {
        state: AlertState::OutOfRange,
        ..lp("4558452")
    };
    let flow = Flow::new(TargetsRead {
        lp: vec![out],
        ..TargetsRead::default()
    });
    let reply = flow.ask(&range(None), &[SAVED], PT, true).await;
    for expected in [
        "• **Base** — Uniswap v3 WETH/USDC 0,05% #4558452, faixa 2.156,02 – 3.149,50 USDC por \
         WETH · agora fora da faixa em 2.674,99: te aviso quando voltar para a faixa",
        "Posições que você abrir depois não entram",
    ] {
        assert!(reply.text.contains(expected), "{}", reply.text);
    }
    let [alert] = &proposal(&reply).alerts[..] else {
        panic!("{reply:?}")
    };
    assert_eq!(alert.lp, Some(target("4558452")));
    assert_eq!(alert.state, AlertState::OutOfRange);
    assert_eq!(alert.last_value, Some(Decimal::from(-197_404)));
}

#[tokio::test]
async fn a_numbered_position_that_is_not_there_is_said_to_be_missing() {
    let reply = Flow::new(positions(&["1"]))
        .propose(&range(Some("7")))
        .await;
    assert!(reply.proposal.is_none());
    assert_eq!(reply.text, "I don't see an open position #7.");
}

#[tokio::test]
async fn chains_that_could_not_be_read_are_named_not_reported_empty() {
    let unreachable = |chains: &[&str]| chains.iter().map(|c| (*c).to_owned()).collect();
    let partial = Flow::new(TargetsRead {
        unreachable: unreachable(&["arbitrum"]),
        ..one_debt()
    });
    let failed = Flow::new(TargetsRead {
        unreachable: unreachable(&["ethereum", "base", "arbitrum"]),
        ..TargetsRead::default()
    });
    let some = partial.propose(&health(Some("1.3"))).await;
    let none = failed.propose(&health(Some("1.3"))).await;
    let named = "I couldn't read Arbitrum just now, so nothing there is included.";
    assert!(some.text.contains(named), "{}", some.text);
    assert!(none.proposal.is_none());
    let unread = "I couldn't read the chain just now";
    assert!(none.text.starts_with(unread), "{}", none.text);
}

#[tokio::test]
async fn the_wallet_is_named_only_in_a_direct_message() {
    for direct in [true, false] {
        let flow = Flow::new(one_debt());
        let reply = flow.ask(&health(Some("1.3")), &[SAVED], EN, direct).await;
        assert_eq!(reply.text.contains(SAVED), direct, "direct: {direct}");
    }
}

// --- confirming -----------------------------------------------------------

#[tokio::test]
async fn confirm_creates_what_was_listed_one_sweep_out() {
    let flow = Flow::new(one_debt());
    let reply = flow.ask(&health(Some("1.3")), &[SAVED], PT, true).await;
    let said = flow.confirm(&reply).await;
    let rows = flow.store.stored();
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!(row.kind, AlertKind::AaveHealth);
    assert_eq!(row.threshold, Some(dec("1.3")));
    assert_eq!(row.language, PT);
    assert_eq!(row.state, AlertState::Ok);
    assert_eq!(row.next_check_at, now() + TimeDelta::seconds(300));
    let expected = "Pronto. Estou acompanhando:\n• **1** — health factor no Aave";
    assert!(said.starts_with(expected), "{said}");
}

#[tokio::test]
async fn confirm_twice_creates_once_and_says_why() {
    let flow = Flow::new(one_debt());
    let reply = flow.propose(&health(Some("1.3"))).await;
    flow.confirm(&reply).await;
    let again = flow.confirm(&reply).await;
    assert_eq!(flow.store.stored().len(), 1);
    assert!(again.starts_with("Nothing new was set up."), "{again}");
    assert!(again.contains("1 were already being watched."), "{again}");
}

#[tokio::test]
async fn somebody_with_no_record_is_told_rather_than_invented() {
    let flow = Flow::over(one_debt(), RuledStore::new(10, &[]));
    let reply = flow.propose(&health(Some("1.3"))).await;
    let said = flow.confirm(&reply).await;
    assert!(flow.store.stored().is_empty());
    let unknown = "I couldn't set that up: I have no record of you yet.";
    assert!(said.starts_with(unknown), "{said}");
}

// --- language and labels --------------------------------------------------

#[test]
fn the_language_is_the_messages_then_the_preferred_one() {
    for (text, preferred, language) in [
        ("alert me if my health factor drops below 1.3", None, EN),
        ("me avisa se o health factor cair abaixo de 1,3", None, PT),
        ("hf < 1.2 ping me if", Some("Portuguese"), PT),
        ("hf < 1.2 ping me if", None, EN),
    ] {
        assert_eq!(alert_language(text, preferred), language, "{text}");
    }
}

#[test]
fn labels_read_the_same_in_the_listing_and_the_confirmation() {
    let stored = |new| PositionAlert::created(1, new, now(), now());
    let position = stored(NewAlert {
        chain: Some("base".into()),
        lp: Some(target("4558452")),
        ..NewAlert::new(person(1), AlertKind::LpRange, EN)
    });
    assert_eq!(
        alert_label(&position, EN),
        "Uniswap v3 WETH/USDC 0.05% #4558452 on Base"
    );
    let limit = stored(NewAlert {
        chain: Some("arbitrum".into()),
        threshold: Some(dec("1.3")),
        ..NewAlert::new(person(1), AlertKind::AaveHealth, PT)
    });
    assert_eq!(
        alert_label(&limit, PT),
        "health factor no Aave na Arbitrum abaixo de 1,30"
    );
}

// --- several saved wallets ------------------------------------------------

#[tokio::test]
async fn several_saved_wallets_and_none_typed_asks_which_and_reads_nothing() {
    let flow = Flow::new(one_debt());
    let both = [SAVED, TYPED];
    let reply = flow.ask(&health(Some("1.3")), &both, EN, true).await;
    assert!(reply.proposal.is_none() && flow.asked().is_empty());
    let which = "You have several wallets saved (`…63d6`, `…75e0`)";
    assert!(reply.text.starts_with(which), "{}", reply.text);
}

#[tokio::test]
async fn several_saved_wallets_ask_which_in_portuguese() {
    let flow = Flow::new(one_debt());
    let both = [SAVED, TYPED];
    let reply = flow.ask(&health(Some("1.3")), &both, PT, true).await;
    let which = "Você tem várias carteiras salvas (`…63d6`, `…75e0`)";
    assert!(reply.text.starts_with(which), "{}", reply.text);
}

/// In a channel others read the reply.
#[tokio::test]
async fn the_ends_of_saved_wallets_are_not_listed_in_a_channel() {
    let flow = Flow::new(one_debt());
    let both = [SAVED, TYPED];
    let reply = flow.ask(&health(Some("1.3")), &both, EN, false).await;
    assert!(
        reply
            .text
            .starts_with("You have several wallets saved. Which one?")
    );
    assert!(!reply.text.contains("63d6"), "{}", reply.text);
}

/// The store fails after the first of two was created: "nothing was saved" would be false.
#[tokio::test]
async fn what_was_created_before_a_failure_is_reported() {
    let flow = Flow::new(debts(&[
        debt("base", Some("1.43")),
        debt("arbitrum", Some("1.50")),
    ]));
    let reply = flow.propose(&health(Some("1.3"))).await;
    *flow.store.fails_from.lock().unwrap() = Some(1);
    let said = flow.confirm(&reply).await;
    assert!(said.contains("Done. I'm watching:"), "{said}");
    assert!(said.contains("1 could not be saved."), "{said}");
    *flow.store.fails_from.lock().unwrap() = Some(0);
    assert!(flow.requests.confirm(proposal(&reply)).await.is_err());
}

// --- through the front door ------------------------------------------------

const LIMIT: &str = "alert me if my health factor drops below 1.3";

/// The front door as the bot builds it, over the flow's own store and chain, or with alerts off.
fn door(flow: Option<&Flow>, wallets: &[&str]) -> Desk {
    let mut desk = Desk::new();
    let facts = wallets
        .iter()
        .map(|wallet| PersonalFact::new(FactKind::EthWallet, wallet).unwrap());
    let theirs = (person(LEO), FactKind::EthWallet);
    desk.store.rows.lock().insert(theirs, facts.collect());
    if let Some(flow) = flow {
        let requests = requests_over(&flow.store, &flow.chain);
        desk.asks = desk.asks.with_alerts(Arc::new(requests));
    }
    desk
}

fn text_of(outcome: &AskOutcome) -> &str {
    &outcome.scoped.as_ref().unwrap().answer.text
}

#[tokio::test]
async fn a_request_is_proposed_before_any_answer_path_runs() {
    let flow = Flow::new(one_debt());
    let desk = door(Some(&flow), &[SAVED]);
    let request = in_dm(LEO, "me avisa se o health factor cair abaixo de 1,3");
    let outcome = ask(&desk.asks, request).await;
    // An alert request never reaches the answer services.
    assert!(desk.answers.seen().is_empty());
    let proposal = outcome.alert.as_ref().unwrap();
    assert_eq!(proposal.language, PT);
    assert_eq!(text_of(&outcome), proposal.text);
    let read = (SAVED.to_owned(), AlertKind::AaveHealth, None);
    assert_eq!(flow.asked(), [read]);
    assert!(flow.store.stored().is_empty(), "stored before Confirm");
}

#[tokio::test]
async fn in_a_channel_the_saved_wallet_is_used_but_not_shown() {
    let flow = Flow::new(one_debt());
    let desk = door(Some(&flow), &[SAVED]);
    let outcome = ask(&desk.asks, in_general(LEO, LIMIT)).await;
    assert!(outcome.alert.is_some());
    assert!(!text_of(&outcome).contains(SAVED));
}

#[tokio::test]
async fn with_alerts_off_a_request_is_told_so_and_not_answered() {
    let desk = door(None, &[]);
    let request = in_dm(LEO, "tell me when my LP goes out of range");
    let outcome = ask(&desk.asks, request).await;
    assert!(desk.answers.seen().is_empty() && outcome.alert.is_none());
    assert!(text_of(&outcome).starts_with("Alerts aren't available"));
}

/// Nobody is present to press Confirm on a scheduled run, so an alert-shaped task question is
/// answered as before: no chain read, no proposal, and no refusal sent on every interval.
#[tokio::test]
async fn a_scheduled_run_of_an_alert_request_is_answered_as_a_question() {
    let question = "tell me when my LP goes out of range";
    for alerts_on in [true, false] {
        let flow = Flow::new(TargetsRead::default());
        let desk = door(alerts_on.then_some(&flow), &[]);
        let options = AskOptions::unattended();
        let outcome = desk.asks.ask(&in_dm(LEO, question), options).await;
        assert!(outcome.unwrap().alert.is_none());
        assert_eq!(desk.answers.asked(), [question]);
        assert!(flow.asked().is_empty() && flow.store.stored().is_empty());
    }
}

#[tokio::test]
async fn a_question_about_alerts_still_reaches_the_answers() {
    let desk = door(None, &[]);
    let question = "what did people say about alerts?";
    desk.dm(question).await;
    assert_eq!(desk.answers.asked(), [question]);
}

#[tokio::test]
async fn the_ask_path_asks_which_of_several_saved_wallets() {
    let flow = Flow::new(one_debt());
    let desk = door(Some(&flow), &[SAVED, TYPED]);
    let outcome = ask(&desk.asks, in_dm(LEO, LIMIT)).await;
    assert!(outcome.alert.is_none() && flow.asked().is_empty());
    let text = text_of(&outcome);
    assert!(text.contains("`…63d6`") && text.contains("`…75e0`"));
}

#[tokio::test]
async fn the_ask_path_uses_the_saved_wallet_named_by_its_last_characters() {
    let flow = Flow::new(one_debt());
    let desk = door(Some(&flow), &[SAVED, TYPED]);
    let request = in_dm(LEO, &format!("{LIMIT} on …75e0"));
    let outcome = ask(&desk.asks, request).await;
    let read = (TYPED.to_owned(), AlertKind::AaveHealth, None);
    assert_eq!(flow.asked(), [read]);
    let alerts = outcome.alert.unwrap().alerts;
    assert_eq!(alerts[0].address_source, Some(AddressSource::Saved));
}
