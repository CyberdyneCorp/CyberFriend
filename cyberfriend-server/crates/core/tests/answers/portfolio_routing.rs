//! A question about somebody's total goes to the portfolio tool, never the corpus.
//!
//! Regression: "quanto eu tenho no total?" names neither a wallet nor a position, so no chain
//! predicate claimed it, and it was answered from retrieval.
use cyberfriend_core::{
    app::reasoning::service::{EXTERNAL_ROUTE, WALLET_ADDRESS_MISSING},
    testing::{reasoning::question, tool_surface::ScriptedSurface},
};
use serde_json::json;

use crate::support::routing::{
    ADDRESS, ALL, PARAPHRASE, SAVED, Stack, WALLET, WEB, asking, calling, decided, remembering,
};

const PORTFOLIO: &str = "defi_positions:portfolio_summary";
const REPORT: &str = "Portfolio for …75e0\n\n**Base** — $19,686.36\n  Wallet $69.80 · 69.13 USDC\n\n\
                      **Total ≈ $19,756.16**";

fn totals(addresses: &str) -> ScriptedSurface {
    let tools: Vec<_> = ALL.into_iter().chain([PORTFOLIO]).collect();
    calling(&tools, PORTFOLIO, json!({"addresses": addresses}), REPORT)
}

#[tokio::test]
async fn a_portfolio_question_never_reaches_the_corpus() {
    let stack = Stack::over(totals(SAVED));
    let asked = asking("quanto eu tenho no total?", &[SAVED]);
    let outcome = stack.ask(&asked).await;

    assert!(!stack.searched(), "the corpus was searched for a total");
    // Exactly one tool offered: the route decided what is read.
    assert_eq!(stack.offered(), [[PORTFOLIO]]);
    let request = &stack.invocations()[0];
    assert!(request.question.contains(SAVED) && request.asker_values.contains(SAVED));
    let text = outcome.answer.text.as_str();
    assert!(text.contains("**Total ≈ $19,756.16**") && !text.contains(PARAPHRASE));
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["portfolio"]);
}

#[tokio::test]
async fn the_saved_wallet_and_a_typed_one_are_summed_together() {
    let stack = Stack::over(totals(&format!("{SAVED} {ADDRESS}")));
    let asked = format!("what's my portfolio worth with {ADDRESS} too?");
    stack.ask(&asking(&asked, &[SAVED])).await;
    let spelled = &stack.invocations()[0].question;
    assert!(spelled.contains(SAVED) && spelled.contains(ADDRESS));
}

#[tokio::test]
async fn somebody_elses_address_does_not_bring_the_saved_wallet_along() {
    let stack = Stack::over(totals(ADDRESS));
    let asked = format!("what is {ADDRESS} worth in total?");
    stack.ask(&asking(&asked, &[SAVED])).await;
    assert!(!stack.invocations()[0].question.contains(SAVED));
}

#[tokio::test]
async fn without_any_wallet_an_address_is_asked_for() {
    let stack = Stack::over(totals(SAVED));
    let outcome = stack.ask(&question("what's my net worth on chain?")).await;
    assert!(!stack.searched() && stack.invocations().is_empty());
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
    assert_eq!(
        decided(&outcome, EXTERNAL_ROUTE),
        ["wallet_address_missing"]
    );
}

#[tokio::test]
async fn and_in_total_follows_the_address_asked_about_before() {
    let stack = Stack::over(totals(ADDRESS));
    let earlier = format!("what does {ADDRESS} hold?");
    stack.ask(&remembering("and in total?", &[&earlier])).await;
    assert!(!stack.searched());
    let spelled = stack.invocations()[0].question.to_lowercase();
    assert!(spelled.contains(&ADDRESS.to_lowercase()));
}

/// First person and a balance means the saved wallet. It used to stay with the corpus, which holds
/// nobody's balance.
#[tokio::test]
async fn what_is_my_balance_reads_the_saved_wallet_and_not_the_corpus() {
    let surface = calling(&[WALLET, WEB], WALLET, json!({"address": SAVED}), "1.5 ETH");
    let stack = Stack::over(surface);
    let outcome = stack.ask(&asking("what is my balance?", &[SAVED])).await;
    assert!(!stack.searched());
    assert!(stack.invocations()[0].question.contains(SAVED));
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["wallet"]);
}
