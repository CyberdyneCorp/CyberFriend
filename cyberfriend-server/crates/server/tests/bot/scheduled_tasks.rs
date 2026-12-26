//! The commands that schedule a question and the sweep that asks it are switched on together.
use cyberfriend_server::entrypoints::bot::loops::scheduled_task_loop;

use crate::{
    running::{assembled, assert_waits_for_the_gateway, paced},
    support::edges,
};

const ON: (&str, &str) = ("SCHEDULED_TASKS_ENABLED", "true");

/// Commands without a sweep would take in questions that nobody ever asks, in silence.
#[tokio::test]
async fn the_bot_builds_and_attaches_both_halves() {
    let process = assembled(edges(), &[ON]).await;
    assert!(process.features.schedules.is_some());
    assert!(process.sweeps.tasks.is_some());
}

#[tokio::test]
async fn the_sweep_waits_for_the_gateway() {
    let runner = assembled(edges(), &[ON]).await.sweeps.tasks.unwrap();
    let (pace, gateway) = paced();
    let sweep = scheduled_task_loop(runner, pace);
    assert_waits_for_the_gateway(sweep, gateway, "schedules.sweep_failed").await;
}
