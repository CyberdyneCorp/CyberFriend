//! The set of people who will receive an answer.
//!
//! The audience, not the asker, bounds what evidence an answer may contain. An answer delivered
//! publicly in a channel may only draw on channels that *everyone* able to read the destination
//! can also read.
use std::collections::BTreeSet;

use super::identity::{ChannelRef, Channels, PersonRef};

/// Where an answer will be seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeliveryMode {
    PublicChannel,
    DirectMessage,
    Ephemeral,
}

impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublicChannel => "public_channel",
            Self::DirectMessage => "direct_message",
            Self::Ephemeral => "ephemeral",
        }
    }
}

/// Who will see an answer, and what they may collectively read.
///
/// `readable_channels` is the *intersection* over the members: a channel appears only if every
/// member can read it. For one person this is that person's own visibility, which is why direct
/// messages need no special case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Audience {
    pub mode: DeliveryMode,
    pub members: BTreeSet<PersonRef>,
    pub readable_channels: Channels,
    pub destination: Option<ChannelRef>,
}

impl Audience {
    /// An audience of one. Used for direct messages and ephemeral replies.
    pub fn private(person: PersonRef, visible: Channels) -> Self {
        Self {
            mode: DeliveryMode::DirectMessage,
            members: BTreeSet::from([person]),
            readable_channels: visible,
            destination: None,
        }
    }

    /// Fail-closed default. An audience that could not be resolved reads nothing.
    pub fn empty() -> Self {
        Self {
            mode: DeliveryMode::Ephemeral,
            members: BTreeSet::new(),
            readable_channels: Channels::new(),
            destination: None,
        }
    }

    /// Whether evidence from `source` may appear in an answer to this audience.
    pub fn permits(&self, source: &ChannelRef) -> bool {
        self.readable_channels.contains(source)
    }

    pub fn filter_sources(&self, sources: &Channels) -> Channels {
        sources & &self.readable_channels
    }

    pub fn is_private(&self) -> bool {
        matches!(
            self.mode,
            DeliveryMode::DirectMessage | DeliveryMode::Ephemeral
        )
    }

    /// Delivered to the asker's direct messages, not as an ephemeral reply.
    pub fn is_direct(&self) -> bool {
        self.mode == DeliveryMode::DirectMessage
    }
}
