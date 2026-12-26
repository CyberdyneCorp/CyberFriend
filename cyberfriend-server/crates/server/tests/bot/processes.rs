//! What the running process does besides answering, and what refuses to run.
use std::time::Duration;

use cyberfriend_server::health::HealthState;
use serde_json::json;

use crate::{
    running::{assembling, running, until},
    support::{GENERAL, GUILD, LEAD, STAFF, channel, edges, load},
    wire::{READ, role_overwrite, text_channel},
};

const SCHEDULES: (&str, &str) = ("SCHEDULED_TASKS_ENABLED", "true");
const ALERTS: (&str, &str) = ("ALERTS_ENABLED", "true");
const KEY: (&str, &str) = ("INFURA_KEY", "k");

/// Refused with a name: `Duration` would panic on these.
#[tokio::test]
async fn an_interval_that_is_no_length_of_time_is_refused_and_named() {
    for (name, value) in [
        ("SCHEDULED_SWEEP_SECONDS", "nan"),
        ("SCHEDULED_SWEEP_SECONDS", "inf"),
        ("SCHEDULED_SWEEP_SECONDS", "-1"),
        ("SCHEDULED_SWEEP_SECONDS", "1e300"),
        ("ALERT_SWEEP_SECONDS", "nan"),
        ("ALERT_SWEEP_SECONDS", "inf"),
    ] {
        let changes = [SCHEDULES, ALERTS, KEY, (name, value)];
        let refused = match load(&changes) {
            Err(refused) => refused.to_string(),
            Ok(_) => match assembling(edges(), &changes).await {
                Err(refused) => refused.to_string(),
                Ok(process) => {
                    let ended = process.run(HealthState::default()).await;
                    ended.expect_err(name).to_string()
                }
            },
        };
        assert!(
            refused.to_uppercase().contains(name),
            "{name}={value}: {refused}"
        );
    }
}

/// The gateway shows once it is up, and the scope from the start.
#[tokio::test]
async fn health_reports_the_gateway_and_the_scope() {
    let bot = running(edges(), &[]).await;
    until(|| bot.state.report().gateway_connected.then_some(())).await;
    assert_eq!(bot.state.report().details["indexing_scope"]["channels"], 2);
}

/// The caches of the process are cleared by the events of its own client.
#[tokio::test]
async fn a_revoked_channel_is_gone_from_the_next_question() {
    let bot = running(edges(), &[]).await;
    assert!(bot.readable_by(STAFF).await.contains(&channel(GENERAL)));
    let mut closed = text_channel(GENERAL, "general", &[role_overwrite(GUILD, 0, READ)]);
    closed["guild_id"] = json!(GUILD.to_string());
    bot.wire.dispatch("CHANNEL_UPDATE", closed);
    for _ in 0..200 {
        if bot.readable_by(STAFF).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("still readable");
}

/// The database fails every sweep and every question here. None of it ends the process or shows
/// anybody why.
#[tokio::test]
async fn a_failing_question_or_sweep_does_not_end_the_process() {
    let bot = running(edges(), &[SCHEDULES, ALERTS, KEY]).await;
    for _ in 0..2 {
        let reply = bot.answer(LEAD, "what happened with the deploy?").await;
        let said = reply.text();
        assert_eq!(reply.channel_id, GENERAL);
        for internal in ["127.0.0.1", "sqlx", "pool", "Error"] {
            assert!(!said.contains(internal), "{said}");
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    bot.command(LEAD, "channels", &json!([]));
    let listed = bot.wire.nth(3).await;
    assert!(listed.ephemeral);
    assert!(listed.text().contains("<#100>"), "{}", listed.text());
}
