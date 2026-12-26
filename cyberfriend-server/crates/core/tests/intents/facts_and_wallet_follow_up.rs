//! Four production misses in one Portuguese direct message, pinned by the sentences sent: a
//! currency kept "in memory", "Oque vide sabe sobre mim ?", the currency asked for without "minha",
//! and a wallet the asker had typed two turns before.
use cyberfriend_core::{
    app::{
        alert_intent::alert_intent,
        routing::{FactAction, FactIntent, asker_typed_address, fact_intent, wallet_reference},
        routing_crypto::{CryptoRoute, crypto_route},
    },
    domain::currency::currency_code,
    ports::facts::FactKind,
};

use super::asked;

const WALLET: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";
const OTHER: &str = "0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5";

fn pools() -> String {
    format!("verifique as pools de liquidez nesta wallet {WALLET}")
}

fn intent(text: &str) -> FactIntent {
    fact_intent(text).unwrap_or_else(|| panic!("{text:?} asks nothing"))
}

// --- 1. a currency kept "in memory" ---

#[test]
fn a_currency_behind_a_remember_wrapper_is_saved() {
    let cases = [
        (
            "Guarde na sua memoria que eu quero os meus valores em reais brasileiro",
            "reais brasileiro",
        ),
        (
            "guarde na sua memória que eu quero ver os valores em reais",
            "reais",
        ),
        ("lembre que eu quero os meus preços em euros", "euros"),
        (
            "anote que prefiro ver em real brasileiro",
            "real brasileiro",
        ),
        ("remember that I want to see my prices in euros", "euros"),
        (
            "eu quero os valores em reais brasileiros",
            "reais brasileiros",
        ),
    ];
    for (text, value) in cases {
        let found = intent(text);
        assert_eq!(found.action, FactAction::Set, "{text:?}");
        assert_eq!(found.kind, Some(FactKind::PreferredCurrency), "{text:?}");
        assert_eq!(found.value.as_deref(), Some(value), "{text:?}");
        assert!(currency_code(value).is_some(), "{text:?}");
    }
}

#[test]
fn every_number_and_gender_of_the_real_is_brl() {
    let cases = [
        "reais brasileiro",
        "real brasileiros",
        "reais brasileiros",
        "real brasileiro",
    ];
    for said in cases {
        assert_eq!(currency_code(said), Some("BRL"), "{said:?}");
    }
}

#[test]
fn money_talk_behind_the_same_words_is_not_a_preference() {
    let cases = [
        "quanto é 100 reais em dólar?",
        "quero trocar 100 reais em dólar",
        "guarde 100 reais em dólar",
        "quero os meus valores em reais do mês passado",
        "lembre que eu quero comprar 100 reais em bitcoin",
    ];
    for text in cases {
        let kind = fact_intent(text).and_then(|found| found.kind);
        assert_ne!(kind, Some(FactKind::PreferredCurrency), "{text:?}");
    }
}

// --- 2. "what do you know about me", typed as people type ---

#[test]
fn asking_what_the_assistant_knows_shows_the_facts() {
    let cases = [
        "Oque vide sabe sobre mim ?",
        "o que vc sabe sobre mim?",
        "oq tu sabe sobre mim",
        "o que voce sabe de mim?",
        "what do u know about me?",
        "what do you know about me?",
    ];
    assert_eq!(
        intent("o que você sabe sobre mim?"),
        FactIntent::new(FactAction::Show)
    );
    for text in cases {
        assert_eq!(intent(text), FactIntent::new(FactAction::Show), "{text:?}");
    }
}

#[test]
fn somebody_else_knowing_about_me_is_not_my_facts() {
    let cases = [
        "o que o João sabe sobre mim?",
        "o que João sabe sobre mim?",
        "o que ele sabe sobre mim?",
        "o que a Ana sabe sobre mim?",
        "what does John know about me?",
        "what do they know about me?",
    ];
    for text in cases {
        let action = fact_intent(text).map(|found| found.action);
        assert_ne!(action, Some(FactAction::Show), "{text:?}");
    }
}

// --- 3. the currency, asked for without "minha" ---

#[test]
fn the_currency_asked_for_any_way_is_shown() {
    let cases = [
        "Você sabe qual é a moeda do meu país ?",
        "qual a moeda do meu país?",
        "qual é a minha moeda de base?",
        "qual a minha moeda?",
        "what's my currency?",
        "what is the currency of my country?",
        "which currency do I use?",
    ];
    for text in cases {
        let found = intent(text);
        assert_eq!(found.action, FactAction::Show, "{text:?}");
        assert_eq!(found.kind, Some(FactKind::PreferredCurrency), "{text:?}");
    }
}

// --- 4. the wallet the asker just gave ---

#[test]
fn the_latest_address_the_asker_typed_is_found_in_any_earlier_question() {
    let balance = format!("saldo de {OTHER}?");
    let previous = asked(&[&balance, &pools(), "e o valor em reais?"]);
    assert_eq!(asker_typed_address(&previous), Some(WALLET.to_lowercase()));
    assert_eq!(asker_typed_address(&asked(&["oi", "tudo bem?"])), None);
}

#[test]
fn pointing_back_at_a_wallet_is_recognised() {
    let cases = [
        "A carteira que eu acabei de passar",
        "essa carteira",
        "nessa carteira?",
        "a carteira que eu te mandei antes",
        "use o mesmo endereço",
        "the wallet I just gave you",
        "that address",
    ];
    for text in cases {
        assert!(wallet_reference(text), "{text:?}");
    }
}

#[test]
fn a_question_about_a_wallet_is_not_only_pointing_back() {
    let cases = [
        "qual o saldo dessa carteira",
        "carteira do João",
        "the wallet of Ana",
    ];
    for text in cases {
        assert!(!wallet_reference(text), "{text:?}");
    }
}

#[test]
fn the_bare_follow_up_asks_the_last_chain_question_again_with_that_address() {
    let previous = asked(&[&pools(), "e quanto vale isso nas minhas pools em reais?"]);
    let query = crypto_route("A carteira que eu acabei de passar", &previous).unwrap();
    assert_eq!(query.route, CryptoRoute::DefiLiquidity);
    assert_eq!(query.addresses, [WALLET.to_lowercase()]);
    assert_eq!(query.asked, previous.last().cloned());
    assert!(query.carried && !query.mine);
}

#[test]
fn the_bare_follow_up_with_no_address_typed_asks_for_one() {
    let previous = asked(&["quais as minhas pools de liquidez?"]);
    let query = crypto_route("essa carteira", &previous).unwrap();
    assert!(query.addresses.is_empty());
    assert!(!query.mine, "never the saved wallet");
}

#[test]
fn the_bare_follow_up_after_no_chain_question_is_not_a_chain_question() {
    let previous = [format!("o que disseram sobre {WALLET}?")];
    assert_eq!(crypto_route("essa carteira", &previous), None);
    assert_eq!(crypto_route("essa carteira", &[]), None);
}

/// Further back than a chain follow-up reaches: only the typed-earlier rule.
#[test]
fn an_alert_with_no_address_carries_the_one_the_asker_typed_earlier() {
    let earlier = asked(&[&pools(), "obrigado", "e o bitcoin?", "que dia é hoje?"]);
    let found = alert_intent("me avise quando minha posição sair do range", &earlier).unwrap();
    assert_eq!(found.address, None);
    assert_eq!(found.earlier_address, Some(WALLET.to_lowercase()));
}
