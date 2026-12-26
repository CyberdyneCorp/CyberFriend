//! A question about what a wallet did. The tests of the answer service, the positions provider and
//! the tool router belong to their own areas.
use cyberfriend_core::app::{
    routing_crypto::{CryptoQuery, CryptoRoute, crypto_route},
    wallet_activity::activity_question,
};

use super::asked;

const ADDRESS: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";
const MY_WEEK: &str = "what did my wallet do this week?";

/// The query, if it is about activity.
fn activity(text: &str, previous: &[String]) -> Option<CryptoQuery> {
    crypto_route(text, previous).filter(|query| query.route == CryptoRoute::WalletActivity)
}

#[test]
fn activity_about_my_wallet_is_recognised_in_both_languages() {
    let cases = [
        "o que essa carteira fez essa semana?",
        "o que minha carteira fez nos últimos 30 dias?",
        "what did this wallet do this week?",
        "show my wallet activity",
        "minhas transações de ontem",
        "my wallet history for the last 7 days",
        "histórico da minha carteira",
        "what has my wallet done this month?",
        "movimentações da minha carteira hoje",
    ];
    for text in cases {
        let found = activity(text, &[]).unwrap_or_else(|| panic!("{text:?}"));
        assert!(found.mine && found.addresses.is_empty(), "{text:?}");
    }
}

#[test]
fn a_typed_address_is_the_one_read() {
    let cases = [
        &format!("what did {ADDRESS} do this week?"),
        &format!("o que {ADDRESS} fez ontem?"),
        &format!("transactions of {ADDRESS}"),
    ];
    for text in cases {
        let found = activity(text, &[]).unwrap_or_else(|| panic!("{text:?}"));
        assert_eq!(found.addresses, [ADDRESS.to_lowercase()], "{text:?}");
        assert!(!found.mine, "{text:?}");
    }
}

#[test]
fn other_questions_are_not_activity() {
    let cases = [
        "what did people say about my wallet",
        "o que o pessoal disse sobre a minha carteira essa semana?",
        &format!("what did people say about {ADDRESS}?"),
        "what did John do this week?",
        "o que o João fez ontem?",
        "my activity this week",
        "what's the history of the deploy?",
    ];
    for text in cases {
        assert_eq!(activity(text, &[]), None, "{text:?}");
    }
}

#[test]
fn activity_takes_nothing_from_the_other_chain_routes() {
    let cases = [
        ("quanto eu tenho no total?", CryptoRoute::Portfolio),
        ("what's my balance?", CryptoRoute::WalletBalance),
        ("show my pools", CryptoRoute::DefiLiquidity),
        (
            "what did my wallet do this week?",
            CryptoRoute::WalletActivity,
        ),
    ];
    for (text, route) in cases {
        let found = crypto_route(text, &[]).map(|query| query.route);
        assert_eq!(found, Some(route), "{text:?}");
    }
}

#[test]
fn what_did_it_do_after_a_balance_question_is_that_address() {
    let previous = [format!("what does {ADDRESS} hold?")];
    let found = activity_question("what did it do this week?", &previous).unwrap();
    assert_eq!(found.address, Some(ADDRESS.to_lowercase()));
    assert!(found.carried);
}

#[test]
fn and_last_month_after_an_activity_question_is_activity_again() {
    let found = activity("and last month?", &asked(&[MY_WEEK])).unwrap();
    assert!(found.mine);
}

#[test]
fn and_last_month_after_anything_else_is_not_activity() {
    let previous = asked(&["when is the deploy?"]);
    assert_eq!(activity_question("and last month?", &previous), None);
}

/// Regression: any short "and ..." naming a period, with an activity question anywhere in the last
/// three turns, was read as activity.
#[test]
fn a_period_follow_up_is_only_a_period_right_after_activity() {
    let cases: [(&str, &[&str]); 3] = [
        (
            "and today?",
            &[
                "what did my wallet do this week?",
                "what did people decide about the deploy yesterday?",
            ],
        ),
        ("and the gas today?", &["what did my wallet do this week?"]),
        (
            "and my alerts this week?",
            &["what did my wallet do this week?"],
        ),
    ];
    for (text, previous) in cases {
        assert_eq!(activity(text, &asked(previous)), None, "{text:?}");
    }
}

#[test]
fn a_period_follow_up_chains_on_the_turn_before() {
    let cases: [(&str, &[&str]); 3] = [
        ("e ontem?", &["o que minha carteira fez essa semana?"]),
        (
            "and the last 3 days?",
            &["what did my wallet do this week?"],
        ),
        (
            "and yesterday?",
            &["what did my wallet do this week?", "and last month?"],
        ),
    ];
    for (text, previous) in cases {
        assert!(activity(text, &asked(previous)).is_some(), "{text:?}");
    }
}

/// Regression: a bare history noun, or "o que ... aconteceu" beside "carteira", captured these,
/// carrying the earlier address with no pronoun.
#[test]
fn fees_throughput_and_alerts_are_not_activity() {
    let balance = format!("what's the balance of {ADDRESS}?");
    let balance_turn: &[&str] = &[&balance];
    let cases = [
        ("what is the tx fee on Base now?", balance_turn),
        (
            "how many transactions per second does Base do?",
            balance_turn,
        ),
        (
            "quanto de gas custa uma transação na base hoje?",
            balance_turn,
        ),
        ("how many transactions does Base process?", balance_turn),
        ("what's the gas fee for my transaction?", &[]),
        ("o que aconteceu com o alerta da minha carteira?", &[]),
        ("what did you do with my wallet alert?", &[]),
        ("alert me when my wallet makes a transaction", &[]),
        ("tell me when my wallet has a transaction", &[]),
    ];
    for (text, previous) in cases {
        assert_eq!(activity(text, &asked(previous)), None, "{text:?}");
    }
}

/// Regression: "this wallet" read the asker's saved wallet, or asked for one, instead of the
/// address just asked about.
#[test]
fn this_wallet_after_a_balance_question_is_that_address() {
    let cases = [
        (
            "what did this wallet do this week?",
            &format!("balance of {ADDRESS}"),
        ),
        (
            "o que essa carteira fez essa semana?",
            &format!("saldo de {ADDRESS}"),
        ),
        (
            "show its transactions",
            &format!("what does {ADDRESS} hold?"),
        ),
    ];
    for (text, earlier) in cases {
        let found = activity(text, &asked(&[earlier])).unwrap_or_else(|| panic!("{text:?}"));
        assert_eq!(found.addresses, [ADDRESS.to_lowercase()], "{text:?}");
        assert!(!found.mine, "{text:?}");
    }
}

#[test]
fn what_happened_to_my_wallet_is_still_activity() {
    let text = "o que aconteceu com minha carteira essa semana?";
    assert!(activity(text, &[]).is_some());
}

/// Verbatim from production: answered with the balance, not the activity.
#[test]
fn joined_o_que_is_an_activity_question() {
    let cases = [
        "oque essa carteira fez nos ultimos dias? 0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0",
        "oq essa carteira fez essa semana? 0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0",
    ];
    for text in cases {
        assert!(activity(text, &[]).is_some(), "{text:?}");
    }
}
