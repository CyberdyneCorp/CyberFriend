//! The personal commands are offered in a direct message, as Discord sees them.
//!
//! In production `/forget` and the other personal commands were registered on the guild only, and
//! Discord never lists the commands of a guild in a DM, so somebody told to pick /forget from the menu
//! had no such entry.
//!
//! What is asserted is what Discord received. Every `/name` the bot says is checked against what is
//! offered where it said it, after each turn of each scenario.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use cyberfriend_core::app::self_description::{
    ALERTS, ALWAYS_AVAILABLE, Command, NOTIFICATIONS, Offered, SCHEDULED,
};
use regex::Regex;
use serde_json::{Value, json};

use crate::{
    discord_wire::Via,
    harness::{E2EBot, Edge, GENERAL, Violation, discord::names},
};

/// Taken from the Python release, and never written from here.
const SNAPSHOT: &str = include_str!("snapshots/commands.json");

const PERSONAL: [&str; 10] = [
    "ask",
    "resolve",
    "forget",
    "notifications",
    "channels",
    "schedule",
    "alert",
    "suggest",
    "suggestions",
    "privacy",
];
const GUILD_ONLY: [&str; 2] = ["index", "unindex"];
/// Takes a secret, so Discord lists it in a direct message with the bot and nowhere else.
const DM_ONLY: &str = "connect";

static LISTED: LazyLock<Regex> = LazyLock::new(|| Regex::new("`/([a-z]+)").unwrap());

fn set<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    names.into_iter().map(str::to_owned).collect()
}

#[tokio::test]
async fn personal_commands_are_global_and_offered_in_a_dm() {
    let bot = E2EBot::start().await;
    let global = bot.discord.global_commands();

    let personal = set(PERSONAL.into_iter().chain([DM_ONLY]));
    assert_eq!(names(&global), personal);
    for command in &global {
        let contexts = if command["name"] == DM_ONLY {
            json!([1])
        } else {
            json!([0, 1])
        };
        assert_eq!(command["contexts"], contexts, "/{}", command["name"]);
        assert_eq!(
            command["integration_types"],
            json!([0]),
            "/{}",
            command["name"]
        );
    }
    assert_eq!(bot.discord.offered(true), personal);
}

#[tokio::test]
async fn channel_commands_are_offered_in_the_guild_only() {
    let bot = E2EBot::start().await;

    assert_eq!(names(&bot.discord.guild_commands()), set(GUILD_ONLY));
    let in_guild = bot.discord.offered(false);
    assert_eq!(in_guild, set(PERSONAL.into_iter().chain(GUILD_ONLY)));
    assert!(!in_guild.contains(DM_ONLY));
    assert!(bot.discord.offered(true).is_disjoint(&set(GUILD_ONLY)));
}

#[tokio::test]
async fn a_guild_only_command_cannot_be_run_from_a_dm() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;

    let refused = bot.dm(&leo).try_slash("index", json!({})).await;

    let Err(Violation::CommandNotOffered { name, .. }) = refused else {
        panic!("{refused:?}")
    };
    assert_eq!(name, "index");
}

/// The payload with the fields of each object in one order, which says nothing to Discord.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let fields: BTreeMap<_, _> = fields
                .iter()
                .map(|(name, field)| (name, sorted(field)))
                .collect();
            json!(fields)
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        other => other.clone(),
    }
}

/// The exact payload, so that a change of what Discord is sent is a change somebody reads.
#[tokio::test]
async fn the_registration_matches_the_snapshot() {
    let bot = E2EBot::start().await;
    let registered =
        json!({"global": bot.discord.global_commands(), "guild": bot.discord.guild_commands()});
    let snapshot: Value = serde_json::from_str(SNAPSHOT).unwrap();
    let registered = format!("{:#}", sorted(&registered));
    let expected = format!("{:#}", sorted(&snapshot));
    // Line by line first, or the difference is somewhere in a hundred kilobytes.
    for (at, (is, should_be)) in registered.lines().zip(expected.lines()).enumerate() {
        assert_eq!(is, should_be, "line {} of the snapshot", at + 1);
    }
    assert_eq!(registered, expected);
}

/// Asked in a DM, the reply once named `/index`, which Discord lists only in the server. Every turn
/// checks that. This shows as well that the reply lists commands at all, so that there is something to
/// check.
#[tokio::test]
async fn every_command_self_description_advertises_is_offered() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;
    for (direct, talk) in [(true, bot.dm(&ana)), (false, bot.channel(GENERAL, &ana))] {
        let turn = talk.say("what can you do?").await;

        assert!(!turn.searched);
        let text = turn.text();
        let advertised = set(LISTED
            .captures_iter(&text)
            .map(|found| found.extract::<1>().1[0]));
        assert!(
            advertised.is_superset(&set(["ask", "forget"])),
            "{advertised:?}"
        );
        assert!(
            advertised.is_subset(&bot.discord.offered(direct)),
            "{advertised:?}"
        );
    }
}

#[tokio::test]
async fn the_guild_only_commands_described_are_the_ones_synced_to_the_guild() {
    let bot = E2EBot::start().await;
    let every: Vec<Command> =
        [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS].concat();
    let described = every
        .iter()
        .filter(|command| command.offered == Offered::GuildOnly);
    let described = set(described.map(|command| command.name));
    assert_eq!(described, names(&bot.discord.guild_commands()));
}

#[tokio::test]
async fn forget_typed_in_a_dm_points_at_a_command_that_is_there() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say("call me Leo").await;
    dm.say("when will the coffee maker be fixed?").await;
    let facts = bot.fact_rows(&leo).await;
    assert_eq!(facts, [("preferred_name".to_owned(), "Leo".to_owned())]);
    assert_eq!(dm.memory_turns().await.len(), 1);

    let typed = dm.say("/forget").await;

    assert_eq!(typed.edge(), Edge::None);
    typed.assert_says(&["/forget"]);

    // Fails if /forget were only in the guild.
    let before = bot.discord.requests().len();
    let forgot = dm.slash("forget", json!({"scope": "everywhere"})).await;

    let reply = forgot.only();
    assert!(reply.via == Via::FollowUp && reply.ephemeral);
    let requests = bot.discord.requests().split_off(before);
    let answers: Vec<&str> = requests
        .iter()
        .filter_map(|request| request.path.trim_start_matches('/').split('/').next())
        .filter(|route| ["interactions", "webhooks"].contains(route))
        .collect();
    assert_eq!(
        answers,
        ["interactions", "webhooks"],
        "it must defer before it follows up"
    );
    assert!(dm.memory_turns().await.is_empty());
    assert!(bot.fact_rows(&leo).await.is_empty());
}
