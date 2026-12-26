//! What a person may read, over the connection the process opens, to a Discord on this machine.
//!
//! Resolved permissions are kept for some seconds. A change that Discord reports must be in force
//! on the next query, not after those seconds. The tests of the caches themselves and of the bot
//! are with those.
use std::sync::Arc;

use cyberfriend_adapters::discord::{
    client::{Connection, permission_intents},
    gateway::GatewayLiveness,
};
use cyberfriend_core::{
    app::scope::{ScopeProvider, StaticScope},
    domain::identity::{Channels, PersonRef},
};
use cyberfriend_server::entrypoints::mcp::{Permissions, discord_permissions};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::{
    support::{GENERAL, GUILD, LEADERSHIP, alice, channels},
    wire::{self, DiscordWire},
};

pub const LEAD: i64 = 12;

pub fn seen<const N: usize>(ids: [i64; N]) -> Channels {
    channels(ids).into()
}

/// Alice leads, and only leads may read the second channel.
pub fn discord() -> Value {
    let readable = |id| wire::role_overwrite(id, wire::READ, 0);
    let alices = wire::member(alice().platform_user_id, "alice", &[LEAD]);
    let channels = [
        wire::text_channel(GENERAL, "general", &[readable(GUILD)]),
        wire::text_channel(LEADERSHIP, "leadership", &[readable(LEAD)]),
    ];
    let lead = wire::role(LEAD, "lead", 0, 1);
    wire::guild(GUILD, 0, &[lead], &channels, &[alices])
}

pub fn connection(discord: &DiscordWire) -> Connection {
    Connection {
        rest_url: discord.rest_url(),
        gateway_url: Some(discord.gateway_url()),
        ..Connection::new(wire::TOKEN, permission_intents())
    }
}

/// Discord reports that Alice has no roles any more.
pub fn demote_alice(discord: &DiscordWire) {
    let mut demoted = wire::member(alice().platform_user_id, "alice", &[]);
    demoted["guild_id"] = json!(GUILD.to_string());
    discord.dispatch("GUILD_MEMBER_UPDATE", demoted);
}

pub struct Connected {
    discord: DiscordWire,
    permissions: Permissions,
    running: JoinHandle<()>,
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.running.abort();
    }
}

impl Connected {
    pub async fn over(scope: Arc<dyn ScopeProvider>) -> Self {
        let discord = DiscordWire::start(&[self::discord()]).await;
        let permissions = discord_permissions(connection(&discord), GUILD, scope).unwrap();
        let gateway = permissions.gateway.clone();
        let running = tokio::spawn(async move { gateway.run().await.unwrap() });
        let connected = Self {
            discord,
            permissions,
            running,
        };
        connected.until_live(true).await;
        connected
    }

    async fn new() -> Self {
        Self::over(Arc::new(StaticScope::new([GENERAL, LEADERSHIP]))).await
    }

    async fn until_live(&self, live: bool) {
        let liveness = &self.permissions.liveness;
        let look = |_: &DiscordWire| (liveness.live() == live).then_some(());
        self.discord.until("the liveness changes", look).await;
    }

    pub async fn visible_to(&self, person: &PersonRef) -> Channels {
        let viewer = self.permissions.resolver.resolve_viewer(person).await;
        viewer.unwrap().visible_channels
    }

    /// Asks until the answer is this one, which must take far less than the cache lasts.
    async fn until_alice_sees(&self, expected: Channels) {
        let soon = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self.visible_to(&alice()).await != expected {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        soon.await.expect("the change is in force");
    }
}

#[tokio::test]
async fn mcp_revocation_lands_on_the_next_query() {
    let connected = Connected::new().await;
    let before = connected.visible_to(&alice()).await;
    assert_eq!(before, seen([GENERAL, LEADERSHIP]));
    demote_alice(&connected.discord);
    connected.until_alice_sees(seen([GENERAL])).await;
}

/// The change of a channel concerns nobody knows whom, so everything kept goes.
#[tokio::test]
async fn mcp_overwrite_change_lands_on_the_next_query() {
    let connected = Connected::new().await;
    let before = connected.visible_to(&alice()).await;
    assert_eq!(before, seen([GENERAL, LEADERSHIP]));
    let overwrites = [
        wire::role_overwrite(LEAD, wire::READ, 0),
        wire::member_overwrite(alice().platform_user_id, 0, wire::READ),
    ];
    let mut channel = wire::text_channel(LEADERSHIP, "leadership", &overwrites);
    channel["guild_id"] = json!(GUILD.to_string());
    connected.discord.dispatch("CHANNEL_UPDATE", channel);
    connected.until_alice_sees(seen([GENERAL])).await;
}

/// A short interruption ends in a resumed session, which is announced differently from a new one.
/// Missing it once left every person without a channel for eight hours.
#[tokio::test]
async fn a_resumed_session_makes_the_permissions_authoritative_again() {
    let connected = Connected::new().await;
    connected.discord.drop_connection(4000);
    connected.until_live(false).await;
    connected.until_live(true).await;
    assert_eq!(connected.discord.resumed().len(), 1, "it was not resumed");
    let after = connected.visible_to(&alice()).await;
    assert_eq!(after, seen([GENERAL, LEADERSHIP]));
}

#[test]
fn the_liveness_flag_starts_dead() {
    assert!(!GatewayLiveness::default().live());
}

/// The connection must not receive messages it would only throw away, let alone archive twice.
#[tokio::test]
async fn the_connection_asks_for_members_and_not_for_message_content() {
    const GUILD_MEMBERS: u64 = 1 << 1;
    const MESSAGE_CONTENT: u64 = 1 << 15;
    let connected = Connected::new().await;
    let identified = connected.discord.identified();
    let intents = identified[0]["intents"].as_u64().unwrap();
    assert_ne!(intents & GUILD_MEMBERS, 0);
    assert_eq!(intents & MESSAGE_CONTENT, 0);
}

/// Before there is a connection nobody may read anything. That answer too is kept for some seconds,
/// as in the Python release, so whoever asks too early waits a little longer.
#[tokio::test]
async fn without_a_connection_nobody_sees_anything() {
    let discord = DiscordWire::start(&[discord()]).await;
    let scope = Arc::new(StaticScope::new([GENERAL, LEADERSHIP]));
    let permissions = discord_permissions(connection(&discord), GUILD, scope).unwrap();
    let viewer = permissions.resolver.resolve_viewer(&alice()).await;
    assert_eq!(viewer.unwrap().visible_channels, seen([]));
}
