//! A question about what a wallet did goes to the activity tool, never the corpus.
//!
//! The guard's clearance, the window the explorer is asked for and the tool router are adapters', and
//! are tested there.
use cyberfriend_core::{
    app::reasoning::service::{EXTERNAL_ROUTE, WALLET_ADDRESS_MISSING, WHICH_SAVED_WALLET},
    domain::audience::DeliveryMode,
    ports::answers::Question,
    testing::{reasoning::question, tool_surface::ScriptedSurface},
};
use serde_json::json;

use crate::support::{
    corpus::question_in,
    person,
    routing::{ADDRESS, ALL, SAVED, Stack, asking, calling, decided, remembering},
};

const ACTIVITY: &str = "defi_positions:wallet_activity";
const SECOND: &str = "0x1111111111111111111111111111111111114a2b";
const THIS_WEEK: &str = "what did my wallet do this week?";
const REPORT: &str = "Activity of `0xdd8ac30cb0a219af4963eab5e30ed065b5e63d68` — 17 Sep 2026 00:00 – \
                      24 Sep 2026 14:05 UTC\n\n**Base** — 1 action\n`18 Sep 16:22` swapped 0.004 ETH \
                      → 10.28 USDC (≈ $10.28)";

fn activity(address: &str) -> ScriptedSurface {
    let tools: Vec<_> = ALL.into_iter().chain([ACTIVITY]).collect();
    calling(&tools, ACTIVITY, json!({"address": address}), REPORT)
}

#[tokio::test]
async fn a_dm_question_with_a_saved_wallet_reads_it_and_never_the_corpus() {
    let stack = Stack::over(activity(SAVED));
    let asked = asking("o que minha carteira fez essa semana?", &[SAVED]);
    let outcome = stack.ask(&asked).await;
    assert!(!stack.searched(), "the corpus was searched for a history");
    assert_eq!(stack.offered(), [[ACTIVITY]]);
    let request = &stack.invocations()[0];
    assert!(request.question.contains(SAVED) && request.asker_values.contains(SAVED));
    assert!(request.private, "a DM may name counterparties");
    let text = outcome.answer.text.as_str();
    assert!(text.contains("swapped 0.004 ETH → 10.28 USDC"), "{text}");
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["wallet_activity"]);
}

#[tokio::test]
async fn a_channel_question_is_not_private() {
    let stack = Stack::over(activity(SAVED));
    let asked = Question {
        asker_values: [SAVED.to_owned()].into(),
        ..question_in(DeliveryMode::PublicChannel, &person(1), THIS_WEEK, &[], &[])
    };
    stack.ask(&asked).await;
    assert!(!stack.invocations()[0].private);
}

#[tokio::test]
async fn several_saved_wallets_and_none_named_asks_which() {
    let stack = Stack::over(activity(SAVED));
    let outcome = stack.ask(&asking(THIS_WEEK, &[SAVED, SECOND])).await;
    assert!(stack.invocations().is_empty());
    assert!(outcome.answer.text.starts_with(WHICH_SAVED_WALLET));
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["wallet_choose"]);
}

#[tokio::test]
async fn without_any_wallet_an_address_is_asked_for() {
    let stack = Stack::over(activity(SAVED));
    let outcome = stack.ask(&question("show my wallet activity")).await;
    assert!(stack.invocations().is_empty());
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
}

#[tokio::test]
async fn what_did_it_do_follows_the_address_asked_about_before() {
    let stack = Stack::over(activity(ADDRESS));
    let earlier = format!("what does {ADDRESS} hold?");
    let asked = remembering("what did it do this week?", &[&earlier]);
    stack.ask(&asked).await;
    assert!(!stack.searched());
    let spelled = stack.invocations()[0].question.to_lowercase();
    assert!(spelled.contains(&ADDRESS.to_lowercase()));
}
