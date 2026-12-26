//! How a typed question is understood. One file per Python test file.
#![allow(clippy::unwrap_used)]

mod alert_intent;
mod decision_routing;
mod defi_routing;
mod external_routing;
mod facts_and_wallet_follow_up;
mod market_routing;
mod ogg_opus;
mod portfolio_routing;
mod python_answers;
mod retention;
mod routing;
mod routing_eval;
mod timespan;
mod wallet_activity_routing;

/// The asker's earlier questions, oldest first.
fn asked(questions: &[&str]) -> Vec<String> {
    questions.iter().map(|q| (*q).to_owned()).collect()
}
