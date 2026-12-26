//! Alerts can be asked for exactly where something checks them.
use cyberfriend_server::entrypoints::bot::loops::alert_loop;

use crate::{
    running::{assembled, assert_waits_for_the_gateway, paced},
    support::edges,
};

const ON: [(&str, &str); 2] = [("ALERTS_ENABLED", "true"), ("INFURA_KEY", "k")];

#[tokio::test]
async fn the_commands_and_the_sweep_are_built_together() {
    let process = assembled(edges(), &ON).await;
    assert!(process.features.alerts.is_some());
    assert!(process.sweeps.alerts.is_some());
    let process = assembled(edges(), &ON[1..]).await;
    assert!(process.features.alerts.is_none());
    assert!(process.sweeps.alerts.is_none());
}

#[tokio::test]
async fn the_sweep_waits_for_the_gateway() {
    let runner = assembled(edges(), &ON).await.sweeps.alerts.unwrap();
    let (pace, gateway) = paced();
    let sweep = alert_loop(runner, pace);
    assert_waits_for_the_gateway(sweep, gateway, "alerts.sweep_failed").await;
}
