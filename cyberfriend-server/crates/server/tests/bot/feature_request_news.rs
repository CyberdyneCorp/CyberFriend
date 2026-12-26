//! The sweep that tells an author what became of their suggestion.
use cyberfriend_server::entrypoints::bot::loops::suggestion_news_loop;

use crate::{
    running::{assembled, assert_waits_for_the_gateway, paced},
    support::edges,
};

#[tokio::test]
async fn the_sweep_waits_for_the_gateway() {
    let runner = assembled(edges(), &[]).await.sweeps.suggestion_news;
    let (pace, gateway) = paced();
    let sweep = suggestion_news_loop(runner, pace);
    assert_waits_for_the_gateway(sweep, gateway, "suggestions.status_sweep_failed").await;
}
