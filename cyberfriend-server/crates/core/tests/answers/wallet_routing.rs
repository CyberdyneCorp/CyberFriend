//! A wallet question goes to the chain, never to the corpus.
//!
//! Written from a production failure: asked for a balance, the bot searched its channels, found a
//! colleague describing a *different* project, and answered from that. A channel message about a
//! wallet is a record of what somebody said, so the route is decided before retrieval.
use cyberfriend_core::{
    app::reasoning::{
        contract::RunStatus,
        service::{EXTERNAL_ROUTE, WALLET_ADDRESS_MISSING, WALLET_UNAVAILABLE},
    },
    testing::{reasoning::question, tool_surface::ScriptedSurface},
};
use serde_json::json;

use crate::support::routing::{
    PARAPHRASE, SAVED, Stack, WALLET, WEB, asking, calling, decided, failing,
};

const ADDRESS: &str = "0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5";
const BALANCES: &str = "Balances for `0xd5c95af87f6e1e83507ac96b2ee4484b9afebdd5`\n\n\
                        **Ethereum**\n- 1.500000 ETH (~$3,750.00 at 2026-09-18 13:00Z)\n\
                        - 250.000000 USDC (~$250.00)\n\n\
                        **Base**\n- 0.200000 ETH (~$500.00 at 2026-09-18 13:00Z)";

fn balances() -> ScriptedSurface {
    calling(
        &[WALLET, WEB],
        WALLET,
        json!({"address": ADDRESS}),
        BALANCES,
    )
}

/// The regression. Every assertion here failed in production.
#[tokio::test]
async fn a_wallet_question_never_reaches_the_corpus() {
    let stack = Stack::over(balances());
    let asked = question(&format!("qual o saldo da carteira {ADDRESS}?"));
    let outcome = stack.ask(&asked).await;
    let text = &outcome.answer.text;

    assert!(!stack.searched(), "the corpus was searched for a balance");
    assert_eq!(outcome.record.status, RunStatus::Answered);
    // The adapter's own figures; no model paraphrases them.
    assert!(text.contains("1.500000 ETH"), "{text}");
    assert!(!text.contains("Calcular precos") && !text.contains(PARAPHRASE));
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["wallet"]);
    // Clearance is minted from the asker's own words, which is what carries the address out.
    assert!(stack.invocations()[0].question.contains(ADDRESS));
}

#[tokio::test]
async fn a_bare_address_is_a_wallet_question() {
    let stack = Stack::over(balances());
    let outcome = stack.ask(&question(ADDRESS)).await;
    assert!(!stack.searched());
    assert!(outcome.answer.text.contains("1.500000 ETH"));
}

/// "qual o balanco da carteira?" was answered from whatever a colleague had written about wallets.
#[tokio::test]
async fn a_wallet_question_with_no_address_asks_for_one() {
    let stack = Stack::over(balances());
    let outcome = stack.ask(&question("qual o balanco da carteira?")).await;
    assert!(stack.invocations().is_empty() && !stack.searched());
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
    assert!(outcome.answer.text.contains("0x"), "it says what to give");
}

/// The one wrong answer somebody would act on.
#[tokio::test]
async fn an_unreachable_chain_is_not_reported_as_an_empty_wallet() {
    let stack = Stack::over(failing(&[WALLET, WEB], WALLET, "could not be reached"));
    let asked = question(&format!("what does {ADDRESS} hold?"));
    let outcome = stack.ask(&asked).await;
    assert!(!stack.searched());
    assert_eq!(outcome.answer.text, WALLET_UNAVAILABLE);
    assert!(!outcome.answer.text.contains("holds nothing"));
}

/// An address can be what a question is *about*. That one is the corpus's.
#[tokio::test]
async fn a_question_about_what_people_said_still_reaches_the_corpus() {
    let stack = Stack::over(balances());
    let asked = question(&format!("what did people say about {ADDRESS}"));
    stack.ask(&asked).await;
    assert!(stack.searched());
}

// --- a saved wallet ------------------------------------------------------

/// Without this, somebody who told the assistant their wallet is asked for an address every time.
#[tokio::test]
async fn a_saved_wallet_answers_what_is_my_balance() {
    let stack = Stack::over(balances());
    let asked = asking("qual o saldo da minha carteira?", &[SAVED]);
    let outcome = stack.ask(&asked).await;
    assert!(!stack.searched());
    assert!(outcome.answer.text.contains("1.500000 ETH"));
    let request = &stack.invocations()[0];
    // Spelled out for the tool proposal, which sees the question and nothing else.
    assert!(request.question.contains(SAVED));
    // And it travels as an authorised value, not merely as text in a question.
    assert!(request.asker_values.contains(SAVED));
}

#[tokio::test]
async fn without_a_saved_wallet_an_address_is_still_asked_for() {
    let stack = Stack::over(balances());
    let outcome = stack.ask(&asking("qual o balanco da carteira?", &[])).await;
    assert!(!stack.searched() && stack.invocations().is_empty());
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
}

/// An Ethereum lookup of a Bitcoin address returns a confident zero.
#[tokio::test]
async fn a_saved_bitcoin_wallet_is_not_sent_to_an_evm_node() {
    let stack = Stack::over(balances());
    let bitcoin = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
    let asked = asking("what is my wallet balance?", &[bitcoin]);
    let outcome = stack.ask(&asked).await;
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
    assert!(stack.invocations().is_empty());
}

#[tokio::test]
async fn an_address_in_the_question_still_wins_over_a_saved_one() {
    let stack = Stack::over(balances());
    let asked = asking(&format!("what does {ADDRESS} hold?"), &[SAVED]);
    stack.ask(&asked).await;
    assert!(stack.invocations()[0].question.contains(ADDRESS));
}

/// In production the question went to retrieval, found nothing, and abstained.
#[tokio::test]
async fn asking_the_date_never_reaches_the_corpus() {
    let stack = Stack::over(balances());
    let outcome = stack.ask(&question("what's today's date ?")).await;
    assert!(!stack.searched(), "the corpus was searched for the date");
    assert!(outcome.answer.text.contains("UTC"));
    assert!(!outcome.answer.text.contains("couldn't find"));
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["time"]);
    // The date is a fact this process holds; a model asked to repeat it could only get it wrong.
    assert!(stack.invocations().is_empty());
}
