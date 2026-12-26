//! The conversation-memory port.
//!
//! A person's conversation with the assistant, kept so a follow-up can be interpreted. The shape of
//! this interface fixes these properties:
//!
//! - **Reads take a [`Viewer`], and the viewer is the key.** Reading somebody else's conversation,
//!   or one's own without a permission check, cannot be expressed.
//! - **A conversation is (person, location), and a location says whether it is a direct message**,
//!   so DM memory cannot reach a channel answer.
//! - **Every item carries the channels it drew on, and is dropped whole if any is no longer
//!   readable.** Replaying an answer after access is revoked would bypass the revocation.
//! - **Provenance travels with what is recalled.** A follow-up can restate the turns it was shown,
//!   so its own turn inherits their channels; otherwise one follow-up would launder a revoked
//!   channel's content.
//!
//! Remembered text is DATA. It interprets a follow-up; it is never cited and never the source of a
//! claim.
use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::identity::{Channels, PersonRef, Viewer};

/// Where a conversation is happening. `direct` is part of the identity, not a label on it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConversationLocation {
    pub platform: String,
    pub platform_location_id: i64,
    pub direct: bool,
}

impl fmt::Display for ConversationLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.direct { "dm" } else { "channel" };
        write!(f, "{}:{kind}:{}", self.platform, self.platform_location_id)
    }
}

/// One question and the answer given to it.
///
/// `source_channels` was already checked by the time a turn is returned. It is there to be
/// *inherited*: a turn answered with this one in the prompt drew on these channels too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedTurn {
    pub turn_id: i64,
    pub question: String,
    pub answer: String,
    pub asked_at: DateTime<Utc>,
    pub source_channels: Channels,
}

/// A model-written digest of older turns. Context, never evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedSummary {
    pub text: String,
    pub through_turn_id: i64,
    pub created_at: DateTime<Utc>,
    pub covered_channels: Channels,
}

/// What a person may be reminded of right now, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recollection {
    pub summaries: Vec<RememberedSummary>,
    pub turns: Vec<RememberedTurn>,
}

impl Recollection {
    pub fn is_empty(&self) -> bool {
        self.summaries.is_empty() && self.turns.is_empty()
    }

    /// Every channel behind anything in here: what showing it to a model costs.
    pub fn source_channels(&self) -> Channels {
        let summaries = self.summaries.iter().flat_map(|s| &s.covered_channels);
        summaries
            .chain(self.turns.iter().flat_map(|t| &t.source_channels))
            .cloned()
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPurge {
    pub turns: u64,
    pub summaries: u64,
}

impl MemoryPurge {
    pub fn total(&self) -> u64 {
        self.turns + self.summaries
    }
}

#[async_trait]
pub trait MemoryStore: Send + Sync {
    /// Stores one turn with the channels it drew on. `false` when nothing was stored because the
    /// person has opted out. An empty `source_channels` claims "drew on no channel".
    async fn record_turn(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        question: &str,
        answer: &str,
        source_channels: &Channels,
    ) -> anyhow::Result<bool>;

    /// The viewer's own conversation here, filtered in the statement by what they read now, so the
    /// limit counts only turns that survive the filter.
    async fn recall(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
        turn_limit: usize,
    ) -> anyhow::Result<Recollection>;

    /// Replaces turns up to `through_turn_id`, and earlier summaries, with `text`.
    ///
    /// The store computes the covered channels from the rows it replaces: a summariser that
    /// under-reported them would launder a revoked channel's content. `false` when nothing was
    /// written.
    async fn record_summary(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        text: &str,
        through_turn_id: i64,
    ) -> anyhow::Result<bool>;

    /// Deletes this person's history here, or everywhere when `location` is `None`.
    async fn forget(
        &self,
        person: &PersonRef,
        location: Option<&ConversationLocation>,
    ) -> anyhow::Result<MemoryPurge>;

    /// Retention: deletes every turn, and every summary with content, older than `cutoff`.
    async fn purge_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<MemoryPurge>;
}
