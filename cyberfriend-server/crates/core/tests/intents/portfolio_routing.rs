//! A question about everything somebody holds. The tests of the answer service belong to its own
//! area.
use cyberfriend_core::app::{
    routing::{portfolio_question, wallet_question},
    routing_crypto::{CryptoRoute, crypto_route},
};

use super::asked;

const ADDRESS: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";

#[test]
fn totals_about_my_own_money_are_portfolio_questions() {
    let cases = [
        "quanto eu tenho no total?",
        "Quanto tenho?",
        "quanto vale minha carteira?",
        "qual o meu saldo total?",
        "qual o patrimônio total da minha carteira cripto?",
        "meu portfólio vale quanto?",
        "what is my portfolio worth?",
        "what's my net worth on chain?",
        "what's my total balance?",
        "what's my wallet's total balance",
        "how much do I have in total?",
        "what is the total value of my wallets?",
        "show my portfolio",
        "show me my crypto portfolio.",
        "me mostra o meu portfólio?",
    ];
    for text in cases {
        let found = portfolio_question(text, &[]).unwrap_or_else(|| panic!("{text:?}"));
        assert!(found.mine && found.addresses.is_empty(), "{text:?}");
    }
}

#[test]
fn a_typed_address_is_read_for_that_address_only() {
    let cases = [
        &format!("what is {ADDRESS} worth in total?"),
        &format!("portfolio of {ADDRESS}"),
    ];
    for text in cases {
        let found = portfolio_question(text, &[]).unwrap_or_else(|| panic!("{text:?}"));
        assert_eq!(found.addresses, [ADDRESS.to_lowercase()], "{text:?}");
        assert!(!found.mine, "{text:?}");
    }
}

#[test]
fn other_questions_are_not_portfolio_questions() {
    let cases = [
        "quanto eu tenho de férias no total?",
        "what's the team's portfolio strategy",
        "what did we say about the portfolio",
        "o que o pessoal disse sobre o meu portfólio?",
        "what's my portfolio strategy",
        "my net worth plan for 2027 retirement",
        "how much do I have in total in my LP",
        "what is my balance?",
        "total value locked in uniswap",
        "show my portfolio of designs to Ana",
        "show the team's portfolio",
    ];
    for text in cases {
        assert_eq!(portfolio_question(text, &[]), None, "{text:?}");
    }
}

#[test]
fn and_in_total_after_a_chain_question_carries_its_address() {
    let previous = [format!("what does {ADDRESS} hold?")];
    let found = portfolio_question("and in total?", &previous).unwrap();
    assert_eq!(found.addresses, [ADDRESS.to_lowercase()]);
    assert!(found.carried);
}

#[test]
fn e_no_total_after_a_saved_wallet_question_is_about_the_saved_wallet() {
    let previous = asked(&["qual o saldo da minha carteira?"]);
    let found = portfolio_question("e no total?", &previous).unwrap();
    assert!(found.mine && found.addresses.is_empty());
}

#[test]
fn e_no_total_after_anything_else_is_not_a_portfolio_question() {
    let previous = asked(&["quando é o deploy?"]);
    assert_eq!(portfolio_question("e no total?", &previous), None);
    assert_eq!(portfolio_question("e no total?", &[]), None);
}

#[test]
fn each_chain_question_gets_exactly_one_label() {
    let cases = [
        ("quanto eu tenho no total?", CryptoRoute::Portfolio),
        ("what's my wallet's total balance", CryptoRoute::Portfolio),
        (
            &format!("liquidity pools of {ADDRESS}"),
            CryptoRoute::DefiLiquidity,
        ),
        ("what's my health factor?", CryptoRoute::DefiLending),
        ("check my uniswap and aave", CryptoRoute::DefiBoth),
        (
            "how much do I have in total in my LP",
            CryptoRoute::DefiLiquidity,
        ),
        (
            &format!("what does {ADDRESS} hold?"),
            CryptoRoute::WalletBalance,
        ),
        ("what is my wallet balance?", CryptoRoute::WalletBalance),
        ("what is my balance?", CryptoRoute::WalletBalance),
        ("qual o meu saldo?", CryptoRoute::WalletBalance),
    ];
    for (text, route) in cases {
        let found = crypto_route(text, &[]).map(|query| query.route);
        assert_eq!(found, Some(route), "{text:?}");
    }
}

#[test]
fn questions_about_anything_else_get_no_chain_label() {
    let cases = [
        "what did we decide about the pool?",
        "my balance of vacation days",
        "qual o saldo das minhas férias?",
        "quanto eu tenho de férias no total?",
        "qual o saldo?",
        "qual saldo?",
        "qual é o saldo atual?",
        "qual o saldo total?",
        "qual o valor total?",
    ];
    for text in cases {
        assert_eq!(crypto_route(text, &[]), None, "{text:?}");
    }
}

#[test]
fn what_is_my_balance_uses_the_saved_wallet() {
    let found = wallet_question("what's my balance?").unwrap();
    assert_eq!(found.address, None);
}
