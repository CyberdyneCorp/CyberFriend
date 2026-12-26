//! A question about somebody's pools or loans goes to the chain, never the corpus. The tests of the
//! answer service belong to its own area.
use cyberfriend_core::app::routing::{PositionKind, defi_question, wallet_question};

use super::asked;

const ADDRESS: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";

#[test]
fn positions_questions_are_recognised() {
    let cases: [(&str, PositionKind, bool); 10] = [
        (
            &format!("what are the liquidity pools of {ADDRESS}?"),
            PositionKind::Liquidity,
            true,
        ),
        ("show my LP positions", PositionKind::Liquidity, false),
        (
            "quais são minhas posições de liquidez?",
            PositionKind::Liquidity,
            false,
        ),
        (
            "are my uniswap v3 ranges in range?",
            PositionKind::Liquidity,
            false,
        ),
        (
            &format!("aave positions for {ADDRESS}"),
            PositionKind::Lending,
            true,
        ),
        ("what's my health factor?", PositionKind::Lending, false),
        (
            "how much did I borrow on aave?",
            PositionKind::Lending,
            false,
        ),
        ("minhas posições no aave", PositionKind::Lending, false),
        (
            &format!("defi positions {ADDRESS}"),
            PositionKind::Both,
            true,
        ),
        ("check my uniswap and aave", PositionKind::Both, false),
    ];
    for (text, kind, address) in cases {
        let found = defi_question(text, &[]).unwrap_or_else(|| panic!("{text:?}"));
        assert_eq!(found.kind, kind, "{text:?}");
        assert_eq!(found.address.is_some(), address, "{text:?}");
    }
}

#[test]
fn other_questions_are_not_positions_questions() {
    let cases = [
        "what did we decide about the pool?",
        "what did people say about aave?",
        "my loan from the bank",
        "my health insurance renewal",
        "should I join the pool party",
        "I think the pool is broken",
        "what is my wallet balance?",
    ];
    for text in cases {
        assert_eq!(defi_question(text, &[]), None, "{text:?}");
    }
}

/// Which is why the positions route must be checked first.
#[test]
fn a_positions_question_with_an_address_is_also_a_wallet_question() {
    let text = format!("liquidity pools of {ADDRESS}");
    assert!(wallet_question(&text).is_some());
    assert!(defi_question(&text, &[]).is_some());
}

// Regression, from production: this follow-up named no address and no "my", went to the corpus, and
// was answered from a colleague's message linking a *different* position.
const FOLLOW_UP: &str = "Show me details of the Uniswap v4 open position";

fn asked_first() -> String {
    format!("Que posicoes no Uniswap temos nesse endereco : {ADDRESS}")
}

#[test]
fn a_follow_up_carries_the_address_from_the_previous_question() {
    let found = defi_question(FOLLOW_UP, &[asked_first()]).unwrap();
    assert_eq!(found.address, Some(ADDRESS.to_lowercase()));
    assert!(found.carried);
}

#[test]
fn a_follow_up_needs_a_protocol_word_and_no_conversation_verb() {
    let cases = [
        "what position did the team take on the roadmap?",
        "what did people say about the uniswap pool?",
    ];
    for text in cases {
        assert_eq!(defi_question(text, &[asked_first()]), None, "{text:?}");
    }
}

#[test]
fn without_an_earlier_address_a_follow_up_is_not_a_positions_question() {
    let about_the_deploy = asked(&["what did we decide about the deploy?"]);
    assert_eq!(defi_question(FOLLOW_UP, &[]), None);
    assert_eq!(defi_question(FOLLOW_UP, &about_the_deploy), None);
}

#[test]
fn a_follow_up_only_reaches_back_a_few_turns() {
    let moved_on = asked(&[&asked_first(), "q1", "q2", "q3"]);
    assert_eq!(defi_question(FOLLOW_UP, &moved_on), None);
}
