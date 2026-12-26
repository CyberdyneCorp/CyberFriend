//! Identities, and the scope an answer is computed under.
//!
//! [`Viewer`] and [`Audience`](super::audience::Audience) are deliberately distinct types. A
//! viewer is one person and answers "what may this person read". An audience is the set of people
//! who will *receive* an answer, and answers the narrower "what may all of them read". Conflating
//! them is how a public reply becomes a disclosure: see the answer-disclosure spec.
use std::{collections::BTreeSet, fmt};

/// A set of channels. Ordered, so nothing derived from it depends on hashing.
pub type Channels = BTreeSet<ChannelRef>;

/// A person, identified by their account on a platform.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PersonRef {
    pub platform: String,
    pub platform_user_id: i64,
}

impl PersonRef {
    pub fn new(platform: impl Into<String>, platform_user_id: i64) -> Self {
        Self {
            platform: platform.into(),
            platform_user_id,
        }
    }
}

impl fmt::Display for PersonRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.platform, self.platform_user_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelRef {
    pub platform: String,
    pub platform_channel_id: i64,
}

impl ChannelRef {
    pub fn new(platform: impl Into<String>, platform_channel_id: i64) -> Self {
        Self {
            platform: platform.into(),
            platform_channel_id,
        }
    }
}

impl fmt::Display for ChannelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.platform, self.platform_channel_id)
    }
}

/// The person on whose behalf retrieval happens.
///
/// No `Default`: a retrieval context that can be built without a viewer is the exfiltration bug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewer {
    pub person: PersonRef,
    pub visible_channels: Channels,
}

impl Viewer {
    pub fn may_read(&self, channel: &ChannelRef) -> bool {
        self.visible_channels.contains(channel)
    }
}
