//! The assembled process, connected to a Discord on this machine. Holds no tests.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::discord::{
    bot::Bot,
    client::{Connection, full_intents},
};
use cyberfriend_core::{app::configuration::Environment, domain::identity::Channels};
use cyberfriend_server::{
    composition::{Edges, GuildReaders},
    entrypoints::bot::{Pace, Process, Sweeps, assemble},
    health::HealthState,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::{
    support::{GENERAL, GUILD, LEAD, LEADERSHIP, STAFF, now, person, settings},
    wire::{
        self, BOT_ID, DiscordWire, Sent, guild, member, member_overwrite, role, role_overwrite,
        text_channel,
    },
};

/// Everybody reads it, the lead manages it, and it is not archived.
pub const DESIGN: i64 = 200;
pub const ALICE: i64 = 1001;

const LEAD_ROLE: i64 = 50;
const MANAGE_CHANNELS: u64 = 1 << 4;

/// The guild of the shared fakes, as Discord sends it.
fn server() -> Value {
    let closed = role_overwrite(GUILD, 0, wire::READ);
    let for_leads = role_overwrite(LEAD_ROLE, wire::READ, 0);
    guild(
        GUILD,
        wire::READ | wire::SEND_MESSAGES,
        &[role(LEAD_ROLE, "lead", 0, 1)],
        &[
            text_channel(GENERAL, "general", &[]),
            text_channel(
                DESIGN,
                "design",
                &[member_overwrite(LEAD, MANAGE_CHANNELS, 0)],
            ),
            text_channel(LEADERSHIP, "leadership", &[closed, for_leads]),
        ],
        &[
            member(BOT_ID, "cyberfriend", &[]),
            member(LEAD, "lead", &[LEAD_ROLE]),
            member(STAFF, "staff", &[]),
            member(ALICE, "alice", &[]),
        ],
    )
}

fn connection_to(discord: &DiscordWire) -> Connection {
    Connection {
        rest_url: discord.rest_url(),
        gateway_url: Some(discord.gateway_url()),
        ..Connection::new(wire::TOKEN, full_intents())
    }
}

/// The process over `edges`, which nobody runs and which reaches no Discord.
pub async fn assembled(edges: Edges, changes: &[(&str, &str)]) -> Process {
    assembling(edges, changes).await.unwrap()
}

pub async fn assembling(edges: Edges, changes: &[(&str, &str)]) -> anyhow::Result<Process> {
    let nowhere = Connection {
        rest_url: "http://127.0.0.1:1/api/v10".to_owned(),
        gateway_url: Some("ws://127.0.0.1:1".to_owned()),
        ..Connection::new(wire::TOKEN, full_intents())
    };
    assemble(settings(changes), edges, nowhere, &Environment::new()).await
}

/// A process that runs, but for the sweeps the test took out of it.
pub struct Running {
    pub wire: DiscordWire,
    pub bot: Arc<Bot>,
    pub readers: GuildReaders,
    pub state: HealthState,
}

pub async fn running(edges: Edges, changes: &[(&str, &str)]) -> Running {
    running_without(edges, changes, |_| ()).await.0
}

/// Runs the process after `take` had its sweeps, to sweep by hand what it takes.
pub async fn running_without<T>(
    edges: Edges,
    changes: &[(&str, &str)],
    take: impl FnOnce(&mut Sweeps) -> T,
) -> (Running, T) {
    let wire = DiscordWire::start(&[server()]).await;
    let discord = connection_to(&wire);
    let environ = Environment::new();
    let process = assemble(settings(changes), edges, discord, &environ).await;
    let mut process = process.unwrap();
    let taken = take(&mut process.sweeps);
    let state = HealthState::default();
    let running = Running {
        wire,
        bot: process.bot.clone(),
        readers: process.readers.clone(),
        state: state.clone(),
    };
    tokio::spawn(process.run(state));
    let known = |_: &_| {
        let guild = running.bot.client().guild(GUILD)?;
        guild.members_complete.then_some(())
    };
    running.wire.until("the guild and its members", known).await;
    (running, taken)
}

impl Running {
    /// Somebody mentions the bot in #general.
    pub fn mention(&self, by: i64, text: &str) {
        let text = format!("<@{BOT_ID}> {text}");
        self.wire.channel_message(GUILD, GENERAL, by, &text);
    }

    /// What the bot sends after `act`, counting everything sent before it.
    pub async fn reply_to(&self, act: impl FnOnce(&Self)) -> Sent {
        let before = self.wire.sent().len();
        act(self);
        self.wire.nth(before + 1).await
    }

    pub async fn answer(&self, by: i64, text: &str) -> Sent {
        self.reply_to(|bot| bot.mention(by, text)).await
    }

    /// Uses a command in #general, with its options as Discord gives them.
    pub fn command(&self, by: i64, name: &str, options: &Value) {
        let data = json!({"id": "1", "name": name, "type": 1, "options": options});
        self.wire.command(by, Some(GUILD), GENERAL, data);
    }

    pub async fn readable_by(&self, who: i64) -> Channels {
        let viewer = self.readers.acl.resolve_viewer(&person(who)).await;
        viewer.unwrap().visible_channels
    }
}

/// Waits until `look` finds something.
pub async fn until<T>(mut look: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(found) = look() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never happened");
}

/// A pace that starts when the test says that the gateway is up.
pub fn paced() -> (Pace, watch::Sender<bool>) {
    let (gateway, ready) = watch::channel(false);
    let pace = Pace {
        interval: Duration::from_secs(300),
        ready,
        state: HealthState::default(),
        clock: Arc::new(now),
    };
    (pace, gateway)
}

/// Runs `sweep` before and after the gateway is up, over a database that fails every pass: a pass
/// shows as `failure` in the log.
///
/// Before it is up everybody reads nothing, so a pass would find nothing for anybody and say so with
/// silence.
pub async fn assert_waits_for_the_gateway(
    sweep: impl Future<Output = ()>,
    gateway: watch::Sender<bool>,
    failure: &str,
) {
    use crate::support::{capture_logs, events, logged};
    capture_logs();
    let mut sweep = std::pin::pin!(sweep);
    let _ = tokio::time::timeout(Duration::from_millis(150), &mut sweep).await;
    assert!(events(&logged(), failure).is_empty(), "it did not wait");
    gateway.send_replace(true);
    let _ = tokio::time::timeout(Duration::from_millis(400), &mut sweep).await;
    assert_eq!(events(&logged(), failure).len(), 1, "it did not start");
}
