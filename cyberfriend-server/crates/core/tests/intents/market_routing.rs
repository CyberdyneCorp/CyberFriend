//! Questions for a current market figure. The tests of the answer service and of the capability
//! description belong to their own areas.
use cyberfriend_core::{
    app::routing::{MarketFollowUp, MarketKind, market_follow_up, market_question},
    domain::currency::supported_codes,
};

use super::asked;

fn kind(text: &str) -> Option<MarketKind> {
    market_question(text, &supported_codes()).map(|found| found.kind)
}

#[test]
fn price_questions_are_recognised_and_questions_about_the_record_are_not() {
    let cases = [
        ("what is BTC at", Some(MarketKind::Crypto)),
        ("ETH price", Some(MarketKind::Crypto)),
        ("where is the S&P 500 today", Some(MarketKind::Index)),
        ("how much is 100 USD in BRL", Some(MarketKind::Conversion)),
        ("convert 50 euros to reais", Some(MarketKind::Conversion)),
        // What somebody said about a price is a question for the corpus.
        ("what did Ana say BTC would hit", None),
        ("what was BTC at last month", None),
        (
            "tell me about ethereum smart contracts in our project",
            None,
        ),
        // A present-tense claim on the figure outranks an incidental past tense.
        (
            "What is the current bitcoin price? I was away",
            Some(MarketKind::Crypto),
        ),
        (
            "current ETH price in this channel?",
            Some(MarketKind::Crypto),
        ),
        (
            "how much is 100 USD in BRL now? last week it was 5",
            Some(MarketKind::Conversion),
        ),
        (
            "qual a cotação atual do bitcoin? semana passada estava 60k",
            Some(MarketKind::Crypto),
        ),
        // ...but a date on a message is not a claim on the present.
        ("what did Ana say about BTC today", None),
    ];
    for (text, expected) in cases {
        assert_eq!(kind(text), expected, "{text:?}");
    }
}

/// Regression: recognition needed a word from a short list or a question of four words or fewer, so
/// these went to the corpus and came back with a stale price.
#[test]
fn ordinary_price_phrasings_are_recognised() {
    let cases = [
        "how many dollars is one bitcoin",
        "What's 1 BTC in BRL?",
        "How much is an ether worth these days?",
        "How much is an ether worth these days? someone in the channel said 2k",
        "quanto está o bitcoin essa semana?",
    ];
    for text in cases {
        assert_eq!(kind(text), Some(MarketKind::Crypto), "{text:?}");
    }
    // Still questions about the record, not the figure.
    let about_the_record = [
        "o que a Ana disse sobre bitcoin essa semana",
        "quanto foi o bitcoin semana passada",
        "we accept BTC and USD payments",
    ];
    for text in about_the_record {
        assert_eq!(kind(text), None, "{text:?}");
    }
}

fn continued(text: &str, previous: &[&str]) -> Option<MarketFollowUp> {
    market_follow_up(text, &asked(previous), &supported_codes())
}

/// The proposal is told the instrument, as a closed-vocabulary term and never as the remembered
/// text itself.
#[test]
fn a_follow_up_names_only_the_instrument_asked_about_before() {
    for text in ["and now?", "ok but what is it trading at", "e agora?"] {
        let found = continued(text, &["what is BTC at?"]).unwrap();
        assert_eq!(found.question.kind, MarketKind::Crypto, "{text:?}");
        let proposed = found.text_for(text);
        assert_eq!(proposed, format!("{text} (following up on: BTC price)"));
    }
}

#[test]
fn a_chain_of_follow_ups_reaches_the_price_question() {
    let found = continued("and now?", &["what is ETH at?", "and now?"]).unwrap();
    let proposed = found.text_for("and now?");
    assert_eq!(proposed, "and now? (following up on: ETH price)");
}

#[test]
fn a_follow_up_to_anything_else_is_not_about_a_price() {
    let previous = ["what is BTC at?", "what did Ana decide about the deploy"];
    assert_eq!(continued("and now?", &previous), None);
}
