//! `/index` and `/unindex`, and `/channels`, which lists what they archived.
//!
//! The permissions that decide a request come from the server as it is now, never from what the
//! interaction says about the channel or the caller.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        clock::Clock,
        indexing::{
            ChannelAccess, ChannelAccessResolver, IndexAction, IndexNotifier, IndexRequest,
        },
    },
    domain::identity::{ChannelRef, PersonRef},
};

use super::{
    super::{
        client::Client,
        interactions::Interaction,
        model::PLATFORM,
        outbound::Body,
        permissions::{Permissions, permissions_for},
        rendering::channels_message,
    },
    Bot, tell,
};

const MANAGE_CHANNELS: Permissions = Permissions(1 << 4);

pub const CHANNELS_UNAVAILABLE: &str =
    "I can't list archived channels here - indexing isn't wired up on this deployment.";
pub const INDEXING_UNAVAILABLE: &str = "Indexing can't be changed from Discord on this \
    deployment. Ask an operator to use the admin console.";

/// The permissions `/index` needs, read from the guild at that moment.
///
/// A channel that is no text channel of the guild resolves to nothing, and somebody who is no member
/// may manage nothing.
pub struct DiscordChannelAccess {
    client: Arc<Client>,
    guild_id: i64,
    clock: Clock,
}

impl DiscordChannelAccess {
    pub fn new(client: Arc<Client>, guild_id: i64, clock: Clock) -> Self {
        Self {
            client,
            guild_id,
            clock,
        }
    }
}

#[async_trait]
impl ChannelAccessResolver for DiscordChannelAccess {
    async fn resolve(
        &self,
        requester: &PersonRef,
        channel_id: i64,
    ) -> anyhow::Result<Option<ChannelAccess>> {
        let Some(guild) = self.client.guild(self.guild_id) else {
            return Ok(None);
        };
        if requester.platform != PLATFORM {
            return Ok(None);
        }
        let channels = guild.text_channels();
        let Some(channel) = channels.into_iter().find(|c| c.id == channel_id) else {
            return Ok(None);
        };
        let self_id = self.client.user_id();
        let held_by = |user_id: Option<i64>| {
            let member = user_id.and_then(|id| guild.members.get(&id));
            member.map_or(Permissions::NONE, |member| {
                permissions_for(&guild, channel, member, self_id, (self.clock)())
            })
        };
        let assistant = held_by(self_id);
        Ok(Some(ChannelAccess {
            channel: ChannelRef::new(PLATFORM, channel.id),
            name: channel.name.clone(),
            requester_can_manage: held_by(Some(requester.platform_user_id))
                .contains(MANAGE_CHANNELS),
            assistant_can_view: assistant.contains(Permissions::VIEW_CHANNEL),
            assistant_can_read_history: assistant.contains(Permissions::READ_MESSAGE_HISTORY),
            assistant_can_send: assistant.contains(Permissions::SEND_MESSAGES),
        }))
    }
}

/// Posts the notice in the channel itself, where every member sees it.
pub struct DiscordIndexNotifier {
    client: Arc<Client>,
}

impl DiscordIndexNotifier {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl IndexNotifier for DiscordIndexNotifier {
    async fn announce(&self, channel: &ChannelRef, text: &str) -> anyhow::Result<bool> {
        let id = channel.platform_channel_id;
        if !self.client.cache().holds_channel(id) {
            tracing::warn!(%channel, "indexing.notice_no_channel");
            return Ok(false);
        }
        match self.client.outbox().send(id, Body::text(text), None).await {
            Err(error) if error.is_refusal() => {
                tracing::warn!(%channel, "indexing.notice_not_posted");
                Ok(false)
            }
            sent => sent.map(|_| true).map_err(Into::into),
        }
    }
}

impl Bot {
    pub(super) async fn index(
        &self,
        interaction: &Interaction,
        channel_id: i64,
        action: IndexAction,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let Some(indexing) = &self.features.indexing else {
            return tell(interaction, INDEXING_UNAVAILABLE).await;
        };
        let request = IndexRequest {
            requester: interaction.person(),
            channel_id,
            action,
        };
        tell(interaction, indexing.handle(&request).await?.message).await
    }

    /// Only what is archived and the caller can read. Nothing is said about the rest: "and 4 you
    /// cannot see" would tell them that four private channels are archived.
    pub(super) async fn list_channels(&self, interaction: &Interaction) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let Some(channels) = &self.features.channels else {
            return tell(interaction, CHANNELS_UNAVAILABLE).await;
        };
        let listing = channels.for_person(&interaction.person()).await?;
        tell(interaction, channels_message(&listing)).await
    }
}
