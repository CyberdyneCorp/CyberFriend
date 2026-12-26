//! The preferred currency: how it is said, stored, and shown beside dollars in facts and alerts.
//!
//! The names, formats and rate notes are compared with the Python release in `renderings`; the
//! figures the chain and market tools render are tested in their own areas.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        alerts::{AlertRunner, DEFAULT_SWEEP_SECONDS, evaluate, render_alert},
        asker::{AskerFacts, answering_with_facts},
        currency::{Conversion, PreferredCurrencies, UsdRates, asker_conversion},
        egress::ISO_4217_CODES,
        fact_replies::{fact_set_reply, facts_shown_reply},
        facts::{FactResult, PersonalFactsService, visible_facts},
        language::Language::{self, English, Portuguese},
        routing::{FactAction, fact_intent},
    },
    domain::{
        currency::{supported, supported_codes},
        identity::{Channels, Viewer},
    },
    ports::{
        alerts::{AlertState, Observation, PositionAlert},
        facts::{FactKind, FactRejection, FactStore, InvalidFact},
    },
    pydecimal::PyDecimal,
    testing::{Shared, fact_store::FakeFactStore},
};

use crate::{
    alert_kinds::{above_100k, btc},
    position_alerts::{health_alert, hf},
    support::{
        alerts::{FakeMessenger, FakeObserver, MemoryStore, now},
        facts::{Desk, LEO, sets},
        front::in_general,
        person,
    },
};

const CURRENCY: FactKind = FactKind::PreferredCurrency;

fn brl_rate() -> PyDecimal {
    "5.46".parse().unwrap()
}

fn reais(language: Language) -> Conversion {
    Conversion {
        currency: supported("BRL").unwrap(),
        rate: brl_rate(),
        language,
    }
}

/// Answers the BRL rate, and keeps what was asked.
#[derive(Default)]
struct FixedRates(Shared<Vec<String>>);

#[async_trait]
impl UsdRates for FixedRates {
    async fn usd_to(&self, code: &str) -> Option<PyDecimal> {
        self.0.lock().push(code.into());
        Some(brl_rate())
    }
}

fn viewer(id: i64) -> Viewer {
    Viewer {
        person: person(id),
        visible_channels: Channels::new(),
    }
}

/// The one kind and value a message sets.
fn setting(text: &str) -> Option<(FactKind, String)> {
    let intent = fact_intent(text)?;
    (intent.action == FactAction::Set).then(|| (intent.kind.unwrap(), intent.value.unwrap()))
}

fn sets_a_currency(text: &str) -> bool {
    fact_intent(text).is_some_and(|intent| {
        intent.kind == Some(CURRENCY) || intent.sets.iter().any(|(kind, _)| *kind == CURRENCY)
    })
}

// --- saying it -------------------------------------------------------------------

#[test]
fn every_supported_code_is_an_iso_code_the_fx_tool_accepts() {
    for code in supported_codes() {
        assert!(ISO_4217_CODES.contains(code), "{code}");
    }
}

#[test]
fn a_preferred_currency_is_recognised() {
    for (text, value) in [
        ("prefiro ver em reais", "reais"),
        ("minha moeda é o real brasileiro", "o real brasileiro"),
        ("my currency is euro", "euro"),
        ("moeda preferida: BRL", "BRL"),
        ("I prefer to see prices in euros", "euros"),
        ("change my currency to yen", "yen"),
        ("minha moeda preferida é euro, por favor", "euro"),
    ] {
        assert_eq!(setting(text), Some((CURRENCY, value.into())), "{text}");
    }
}

#[test]
fn a_currency_inside_an_introduction_is_one_of_its_facts() {
    let stated = sets("Oi, me chamo Leo, moro no Brasil e uso reais");
    assert!(stated.contains(&(CURRENCY, "reais".into())));
    assert!(stated.contains(&(FactKind::PreferredName, "Leo".into())));
}

#[test]
fn words_near_a_currency_are_not_a_preference() {
    for text in [
        "uso o discord",
        "prefiro ver em português",
        "quanto é 100 dólares em reais?",
        "qual o preço do bitcoin?",
    ] {
        assert!(!sets_a_currency(text), "{text}");
    }
}

#[test]
fn the_currency_can_be_asked_for_and_forgotten() {
    for (text, action) in [
        ("esqueça minha moeda", FactAction::Forget),
        ("forget my currency", FactAction::Forget),
        ("qual a minha moeda?", FactAction::Show),
        ("what's my currency?", FactAction::Show),
    ] {
        let intent = fact_intent(text).unwrap();
        assert_eq!(
            (intent.action, intent.kind),
            (action, Some(CURRENCY)),
            "{text}"
        );
    }
}

/// "I use PHP" was once stored as the Philippine peso, and "eu uso bitcoin" answered with the refusal
/// meant for a currency.
#[test]
fn use_with_a_code_or_a_coin_is_not_a_currency_preference() {
    for text in [
        "I use PHP",
        "eu uso PHP",
        "i use CAD",
        "uso CAD",
        "I use TRY",
        "eu uso bitcoin",
        "i use ethereum",
        "uso ether",
    ] {
        assert!(!sets_a_currency(text), "{text}");
    }
}

#[test]
fn an_introduction_that_uses_a_code_or_a_coin_saves_no_currency() {
    for text in [
        "Hi, my name is Leo and I use PHP",
        "Oi, me chamo Leo e uso ethereum",
    ] {
        assert!(fact_intent(text).is_some(), "{text}");
        assert!(!sets_a_currency(text), "{text}");
    }
}

#[test]
fn codes_and_coins_are_still_read_where_only_money_is_meant() {
    for (text, value) in [
        ("prefiro ver em BRL", "BRL"),
        ("show me prices in EUR", "EUR"),
        ("minha moeda é bitcoin", "bitcoin"),
    ] {
        assert_eq!(setting(text), Some((CURRENCY, value.into())), "{text}");
    }
}

/// The currency was once dropped silently when anything followed it, while the other facts were
/// saved and confirmed.
#[test]
fn a_loose_currency_clause_may_run_on_inside_an_introduction() {
    let name = (FactKind::PreferredName, "Leo".to_owned());
    let home = (FactKind::HomeAddress, "Brasil".to_owned());
    let money = (CURRENCY, "reais".to_owned());
    for (text, expected) in [
        (
            "Oi, me chamo Leo, moro no Brasil e uso reais. Qual o preço do bitcoin?",
            BTreeSet::from([name.clone(), home, money.clone()]),
        ),
        (
            "Oi, me chamo Leo e uso reais no dia a dia",
            BTreeSet::from([name, money]),
        ),
    ] {
        let stated: BTreeSet<_> = sets(text).into_iter().collect();
        assert_eq!(stated, expected, "{text}");
    }
}

#[test]
fn moeda_preferida_starts_a_clause_of_its_own() {
    let stated = sets("Oi, me chamo Leo, moeda preferida: BRL");
    let expected = [
        (FactKind::PreferredName, "Leo".into()),
        (CURRENCY, "BRL".into()),
    ];
    assert_eq!(stated, expected);
}

#[test]
fn alone_a_loose_statement_must_end_at_the_currency() {
    assert_eq!(fact_intent("uso reais para pagar o aluguel"), None);
}

// --- storing and showing it ---------------------------------------------------------

#[tokio::test]
async fn an_unsupported_currency_is_refused_with_the_supported_list() {
    let store = Arc::new(FakeFactStore::default());
    let facts = PersonalFactsService::new(store.clone());
    let result = facts
        .remember(&viewer(LEO), CURRENCY, "peso argentino")
        .await;
    let result = result.unwrap();

    let malformed = InvalidFact {
        kind: CURRENCY,
        reason: FactRejection::Malformed,
    };
    assert_eq!(result, FactResult::Rejected(malformed));
    assert!(store.held().is_empty());
    let reply = fact_set_reply(&result, true, Portuguese);
    assert!(reply.starts_with("Não salvei isso como sua moeda preferida"));
    for code in ["BRL", "EUR", "USD"] {
        assert!(reply.contains(code), "{code}");
    }
    assert!(!reply.contains("peso argentino"));
}

#[tokio::test]
async fn the_confirmation_names_the_currency_in_the_askers_language() {
    let facts = PersonalFactsService::new(Arc::new(FakeFactStore::default()));
    for (typed, language, reply) in [
        (
            "reais",
            Portuguese,
            "Certo, vou mostrar os valores em dólar e também em **real brasileiro (BRL)**.",
        ),
        (
            "dollars",
            English,
            "Got it, I'll show amounts in US dollars only.",
        ),
    ] {
        let result = facts.remember(&viewer(LEO), CURRENCY, typed).await.unwrap();
        assert_eq!(fact_set_reply(&result, false, language), reply);
    }
}

#[tokio::test]
async fn the_currency_is_shown_in_a_channel_like_the_language() {
    let desk = Desk::new();
    desk.keep(LEO, CURRENCY, "euros").await;
    let stored = desk.store.facts_of(&viewer(LEO)).await.unwrap();
    let facts = visible_facts(stored, &in_general(LEO, "").location());
    assert_eq!(facts.get(CURRENCY), Some("EUR"));
    let shown = facts_shown_reply(&facts, false, Portuguese, None);
    assert!(shown.contains("Moeda preferida: **euro (EUR)**"), "{shown}");
}

// --- whose preference it is -----------------------------------------------------------

#[tokio::test]
async fn the_askers_preference_comes_from_their_facts_for_this_answer() {
    let rates = FixedRates::default();
    let question = "qual o preço do bitcoin?";
    assert_eq!(asker_conversion(Some(&rates), question, None).await, None);
    let facts = AskerFacts {
        preferred_currency: Some("BRL".into()),
        ..AskerFacts::new(person(LEO))
    };
    let conversion = asker_conversion(Some(&rates), question, None);
    let conversion = answering_with_facts(Some(facts), conversion).await;
    assert_eq!(conversion, Some(reais(Portuguese)));
    assert_eq!(rates.0.get(), ["BRL"]);
}

/// One person's figures in reais; nobody else saved a preference.
async fn reais_for(owner: i64) -> PreferredCurrencies {
    let desk = Desk::new();
    desk.keep(owner, CURRENCY, "BRL").await;
    PreferredCurrencies::new(desk.store, Arc::new(FixedRates::default()))
}

#[tokio::test]
async fn an_alert_owner_is_priced_from_their_stored_preference() {
    let currencies = reais_for(LEO).await;
    let theirs = currencies.conversion_for(&person(LEO), Portuguese).await;
    assert_eq!(theirs, Some(reais(Portuguese)));
    assert_eq!(
        currencies.conversion_for(&person(8), Portuguese).await,
        None
    );
}

// --- alerts -----------------------------------------------------------------------------

fn alerted(alert: &PositionAlert, reading: &Observation, conversion: &Conversion) -> String {
    let firing = evaluate(alert, reading, now()).firing.unwrap();
    render_alert(&firing, DEFAULT_SWEEP_SECONDS, Some(conversion))
}

#[test]
fn a_price_alert_shows_the_price_in_the_preferred_currency_too() {
    let alert = above_100k(AlertState::Below);
    let text = alerted(&alert, &btc("100000"), &reais(Portuguese));
    assert!(
        text.contains("agora US$ 100.000,00 (R$ 546.000,00)"),
        "{text}"
    );
    // The level stays as it was asked.
    assert!(text.contains("passou de US$ 100.000**"), "{text}");
}

#[test]
fn a_health_alert_shows_collateral_and_debt_in_both() {
    let alert = health_alert(AlertState::Ok);
    let text = alerted(&alert, &hf(Some("1.2")), &reais(English));
    let both = "Collateral $27,699.05 (R$151,236.81), debt $15,221.12 (R$83,107.32)";
    assert!(text.contains(both), "{text}");
}

/// What the owner of `alert` is sent when it reads `reading`, with reais saved.
async fn swept(alert: PositionAlert, reading: Observation) -> String {
    let messenger = FakeMessenger::working();
    let currencies = reais_for(alert.person.platform_user_id).await;
    let observer = FakeObserver::reads([(alert.id, reading)]);
    let store = MemoryStore::with(&[alert]);
    let runner = AlertRunner::new(
        store,
        observer.clone(),
        messenger.clone(),
        DEFAULT_SWEEP_SECONDS,
    )
    .with_prices(observer)
    .with_currencies(currencies);
    assert_eq!(runner.run_due(now()).await.unwrap(), 1);
    messenger.sent().remove(0).2
}

/// A Portuguese alert, a Portuguese figure.
#[tokio::test]
async fn the_sweep_prices_a_price_alert_for_its_owner_in_the_alerts_language() {
    let text = swept(above_100k(AlertState::Below), btc("100000")).await;
    assert!(
        text.contains("agora US$ 100.000,00 (R$ 546.000,00)"),
        "{text}"
    );
}

#[tokio::test]
async fn the_sweep_prices_an_english_health_alert_in_english() {
    let text = swept(health_alert(AlertState::Ok), hf(Some("1.2"))).await;
    assert!(text.contains("(R$151,236.81)"), "{text}");
}
