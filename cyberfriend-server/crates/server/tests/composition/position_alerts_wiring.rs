//! Alerts exist only where they are switched on and there is a chain to read.
use std::{fs, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{clock::fixed_clock, schedules::TaskMessenger, self_description::ALERTS},
    domain::identity::PersonRef,
    ports::notifications::DeliveryResult,
};
use cyberfriend_server::composition::{
    available_commands, build_alert_requests, build_alert_runner,
};

use crate::support::{load, no_database, now, sealed, settings};

const ON: (&str, &str) = ("ALERTS_ENABLED", "true");
const KEY: (&str, &str) = ("INFURA_KEY", "k");

pub struct Silent;

#[async_trait]
impl TaskMessenger for Silent {
    async fn deliver(&self, _: &PersonRef, _: i64, _: &str) -> anyhow::Result<DeliveryResult> {
        Ok(DeliveryResult::Sent)
    }
}

fn sweeps(changes: &[(&str, &str)]) -> bool {
    let clock = fixed_clock(now());
    let (settings, pool) = (settings(changes), no_database());
    let runner = build_alert_runner(&settings, &pool, Arc::new(Silent), &sealed(), &clock);
    runner.unwrap().is_some()
}

fn creates(changes: &[(&str, &str)]) -> bool {
    let clock = fixed_clock(now());
    let requests = build_alert_requests(&settings(changes), &no_database(), &sealed(), &clock);
    requests.unwrap().is_some()
}

#[test]
fn the_defaults_are_off_and_every_five_minutes() {
    let defaults = settings(&[]);
    assert!(!defaults.alerts_enabled);
    assert!((defaults.alert_sweep_seconds - 300.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn nothing_is_built_unless_switched_on() {
    assert!(!sweeps(&[KEY]));
}

#[tokio::test]
async fn nothing_is_built_without_an_infura_key() {
    assert!(!sweeps(&[ON]));
}

#[tokio::test]
async fn switched_on_with_a_key_the_sweep_is_built() {
    assert!(sweeps(&[ON, KEY]));
}

#[test]
fn a_sweep_under_a_minute_is_refused_at_boot() {
    let refused = load(&[("ALERT_SWEEP_SECONDS", "30")]).unwrap_err();
    let refused = refused.to_string().to_uppercase();
    assert!(refused.contains("ALERT_SWEEP_SECONDS"), "{refused}");
}

/// Declared, or the platform refuses them; defaulted, so that an unset one is the documented default
/// and not an empty string.
#[test]
fn both_settings_reach_the_bot_with_their_defaults() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docker-compose.yml");
    let compose = fs::read_to_string(root).unwrap();
    let bot = compose.split("\n  bot:\n").nth(1).unwrap();
    let is_next_service = |line: &&str| line.starts_with("  ") && !line.starts_with("   ");
    let bot: Vec<_> = bot
        .lines()
        .take_while(|line| !is_next_service(line))
        .collect();
    let bot = bot.join("\n");
    for line in [
        "ALERTS_ENABLED=${ALERTS_ENABLED:-false}",
        "ALERT_SWEEP_SECONDS=${ALERT_SWEEP_SECONDS:-300}",
    ] {
        assert!(bot.contains(line), "{line}");
    }
}

/// An alert nothing would check must not be creatable.
#[tokio::test]
async fn creation_is_built_on_the_same_condition_as_the_sweep() {
    assert!(!creates(&[KEY]));
    assert!(!creates(&[ON]));
    assert!(creates(&[ON, KEY]));
}

#[test]
fn the_alert_commands_are_described_only_where_alerts_are_on() {
    let off = available_commands(&settings(&[KEY]));
    assert!(ALERTS.iter().all(|command| !off.contains(command)));
    let on = available_commands(&settings(&[ON, KEY]));
    assert!(ALERTS.iter().all(|command| on.contains(command)));
}
