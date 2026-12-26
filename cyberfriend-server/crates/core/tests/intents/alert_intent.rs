//! Recognising an alert request, in both languages, and nothing else.
//!
//! A false positive answers a question with a Confirm button, and a false negative sends an alert
//! request to the corpus. Both directions are tested.
use cyberfriend_core::{
    app::alert_intent::{AlertIntent, alert_intent},
    ports::alerts::AlertKind,
};
use rust_decimal::Decimal;

use super::asked;

const RANGE: AlertKind = AlertKind::LpRange;
const HEALTH: AlertKind = AlertKind::AaveHealth;
const ADDRESS: &str = "0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";

fn requested(text: &str) -> AlertIntent {
    alert_intent(text, &[]).unwrap_or_else(|| panic!("{text:?} is not a request"))
}

#[test]
fn requests_are_recognised() {
    let cases = [
        ("tell me when my LP goes out of range", RANGE),
        ("notify me when my uniswap position is out of range", RANGE),
        ("ping me once my v4 position leaves its range", RANGE),
        ("let me know when my pool goes outside the range", RANGE),
        (
            "alert me if my liquidity position falls out of range",
            RANGE,
        ),
        ("tel me wen my lp goes out of rnage", RANGE),
        ("avise quando minha posição sair da faixa", RANGE),
        ("avise quando minha posicao sair da faixa", RANGE),
        ("me avisa quando meu LP ficar fora do range", RANGE),
        ("me notifica se a minha pool sair do intervalo", RANGE),
        (
            "quero ser avisado quando minha posição na uniswap sair da faixa",
            RANGE,
        ),
        (
            "alert me if my health factor drops below 1.25 on base",
            HEALTH,
        ),
        ("let me know if my HF falls under 1.4", HEALTH),
        (
            "set up an alert for my aave health factor below 1.5",
            HEALTH,
        ),
        ("notfy me if hf < 1.2", HEALTH),
        (
            "me avisa se o health factor do aave cair abaixo de 1.3",
            HEALTH,
        ),
        ("me avisa se o health factor cair abaixo de 1,3", HEALTH),
        ("me aviza se o hf cair abaixo de 1,15", HEALTH),
        ("quero um alerta se o fator de saúde cair para 1,2", HEALTH),
        ("crie um alerta pro meu health factor abaixo de 1,4", HEALTH),
        ("can you alert me when my LP goes out of range?", RANGE),
        ("hey, could you tell me when my hf drops below 1.2", HEALTH),
        (
            "você pode me avisar quando minha posição sair da faixa?",
            RANGE,
        ),
        (
            "pode me avisar se o health factor cair abaixo de 1,3?",
            HEALTH,
        ),
        (
            "what does hf mean? tell me when my hf drops below 1.2",
            HEALTH,
        ),
    ];
    for (text, kind) in cases {
        assert_eq!(requested(text).kind, kind, "{text:?}");
    }
}

#[test]
fn everything_else_is_not() {
    let cases = [
        "what did people say about alerts",
        "what did people say about alerting when the LP goes out of range",
        "o que disseram sobre avisar quando a posição sair da faixa?",
        "tell me when the meeting starts",
        "me avisa quando o deploy terminar",
        "alert me when the build is out of range",
        "what is my health factor",
        "tell me if my health factor is ok",
        "tell me if my LP is in range",
        "is my LP out of range?",
        "qual é o meu health factor?",
        "how do alerts work?",
        "does uniswap notify me when my position goes out of range?",
        "is there a bot that can alert me when my LP goes out of range?",
        "which app can warn me when my aave health factor gets low?",
        "what is the best tool to create an alert for health factor?",
        "can revert finance notify me if my health factor drops below 1.2?",
        "revert finance can notify me if my health factor drops below 1.2",
        "como criar um alerta quando a posição sair da faixa no revert?",
        "qual app consegue me avisar quando o health factor cair?",
        "what does hf mean? tell me when you know",
        "",
    ];
    for text in cases {
        assert_eq!(alert_intent(text, &[]), None, "{text:?}");
    }
}

#[test]
fn the_limit_is_read_as_written() {
    let cases = [
        (
            "alert me if my health factor drops below 1.25",
            Some("1.25"),
        ),
        (
            "me avisa se o health factor cair abaixo de 1,3",
            Some("1.3"),
        ),
        ("notify me when my HF gets to 1.1", Some("1.1")),
        ("me avisa se o hf chegar a 1,5", Some("1.5")),
        ("alert me if my health factor drops below 0.9", Some("0.9")),
        ("alert me if my health factor drops below 10", Some("10")),
        ("set an alert on my health factor", None),
    ];
    for (text, threshold) in cases {
        let threshold = threshold.map(|limit| limit.parse::<Decimal>().unwrap());
        assert_eq!(requested(text).threshold, threshold, "{text:?}");
    }
}

#[test]
fn an_address_and_a_version_are_not_the_limit() {
    let text = format!("alert me if the v3 health factor of {ADDRESS} drops below 1.3");
    let expected = AlertIntent {
        threshold: Some("1.3".parse().unwrap()),
        address: Some(ADDRESS.to_lowercase()),
        ..AlertIntent::new(HEALTH)
    };
    assert_eq!(requested(&text), expected);
}

#[test]
fn a_named_chain_narrows_the_read() {
    let cases = [
        (
            "alert me if my health factor drops below 1.3 on base",
            "base",
        ),
        (
            "me avisa se o health factor do aave na arbitrum cair abaixo de 1,3",
            "arbitrum",
        ),
        (
            "tell me when my LP on ethereum goes out of range",
            "ethereum",
        ),
        (
            "tell me when my LP on mainnet goes out of range",
            "ethereum",
        ),
        ("tell me when my LP goes out of range", ""),
    ];
    for (text, chain) in cases {
        assert_eq!(requested(text).chain.unwrap_or_default(), chain, "{text:?}");
    }
}

#[test]
fn one_position_can_be_named_by_its_number() {
    let found = requested("tell me when position #4558452 goes out of range");
    assert_eq!(found.token_id.as_deref(), Some("4558452"));
}

/// Their own earlier question, as typed: an address rooted in their words.
#[test]
fn an_address_the_asker_typed_before_is_carried() {
    let previous = [format!("what positions does {ADDRESS} have?")];
    let found = alert_intent("tell me when that position goes out of range", &previous).unwrap();
    assert_eq!(found.address, Some(ADDRESS.to_lowercase()));
}

#[test]
fn without_an_address_the_caller_decides() {
    let previous = asked(&["what's the weather?"]);
    let found = alert_intent("tell me when my LP goes out of range", &previous).unwrap();
    assert_eq!(found.address, None);
}
