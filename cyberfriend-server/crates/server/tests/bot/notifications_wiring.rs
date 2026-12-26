//! What ingest queues is sent by the bot, and a person can always switch it off.
use cyberfriend_server::entrypoints::bot::loops::notification_loop;

use crate::{
    ingesting::job_names,
    running::{assembled, assert_waits_for_the_gateway, paced, running},
    support::edges,
    wire::{APP_ID, DiscordWire},
};

const OFF: (&str, &str) = ("NOTIFICATIONS_ENABLED", "false");

/// Without this job nothing is ever queued by anything.
#[tokio::test]
async fn ingest_starts_the_sweep_that_fills_the_queue() {
    assert!(job_names(&[]).contains(&"notify"));
}

#[tokio::test]
async fn an_operator_can_switch_the_queueing_off() {
    assert!(!job_names(&[OFF]).contains(&"notify"));
}

/// Off stops the sending, and leaves the way to stop it: somebody was sent something before.
#[tokio::test]
async fn an_operator_can_switch_the_sending_off() {
    let process = assembled(edges(), &[OFF]).await;
    assert!(process.sweeps.notifications.is_none());
    assert!(process.features.notifications.is_some());
}

/// The way out of an unsolicited message may not depend on configuration.
#[tokio::test]
async fn the_command_is_registered_unconditionally() {
    let bot = running(edges(), &[OFF]).await;
    let registered = |wire: &DiscordWire| {
        let mut requests = wire.requests().into_iter();
        let global = format!("/applications/{APP_ID}/commands");
        let put = requests.find(|sent| sent.method == "PUT" && sent.path.ends_with(&global))?;
        Some(put.body)
    };
    let commands = bot.wire.until("the commands", registered).await;
    let mut names = commands.as_array().unwrap().iter().map(|c| &c["name"]);
    assert!(names.any(|name| *name == "notifications"));
}

/// Before the gateway has told us about the guild, everybody reads nothing: a notification claimed
/// then would be settled as unreadable.
#[tokio::test]
async fn the_drain_waits_for_the_gateway() {
    let delivery = assembled(edges(), &[]).await.sweeps.notifications.unwrap();
    let (pace, gateway) = paced();
    let drain = notification_loop(delivery, pace);
    assert_waits_for_the_gateway(drain, gateway, "notifications.drain_failed").await;
}
