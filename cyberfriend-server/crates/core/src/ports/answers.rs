//! The answer-producing port.
//!
//! The Discord surface depends on this trait, not on the reasoning implementation.
use std::collections::BTreeSet;

use async_trait::async_trait;

use super::memory::Recollection;
use crate::domain::{
    audience::Audience,
    identity::{ChannelRef, Channels, PersonRef, Viewer},
};

/// The source system of evidence that channel permissions govern.
pub const CORPUS: &str = "discord";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Citation {
    pub channel: ChannelRef,
    pub message_id: i64,
    pub author_display: String,
    pub excerpt: String,
    pub url: String,
    /// Where this came from. [`Citation::corpus`] is the conservative default: channel-scoped.
    pub source_system: String,
}

impl Citation {
    pub fn corpus(
        channel: ChannelRef,
        message_id: i64,
        author_display: impl Into<String>,
        excerpt: impl Into<String>,
        url: impl Into<String>,
    ) -> Self {
        Self {
            channel,
            message_id,
            author_display: author_display.into(),
            excerpt: excerpt.into(),
            url: url.into(),
            source_system: CORPUS.into(),
        }
    }

    /// Whether channel permissions decide who may see this.
    ///
    /// A web result belongs to no channel, so judging it by channel membership refuses it always,
    /// and because a dropped citation suppresses the whole answer, one correctly labelled web
    /// citation would silence every reply.
    pub fn is_corpus(&self) -> bool {
        self.source_system == CORPUS
    }
}

/// An answer and the evidence behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub citations: Vec<Citation>,
    pub abstained: bool,
    pub partial: bool,
    /// Sources the asker could have seen but the audience could not. Drives the private notice, and
    /// must never be rendered into a public reply.
    pub withheld_channels: Channels,
    /// Every channel the run consulted, cited or not; conversation memory records it as the
    /// answer's provenance. `None` means nobody established it, and such an answer is not
    /// remembered: an empty set would claim that the answer rests on no channel at all.
    pub consulted_channels: Option<Channels>,
}

impl Answer {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn source_channels(&self) -> Channels {
        self.citations.iter().map(|c| c.channel.clone()).collect()
    }
}

/// What the asker's own Discord profile says about them.
///
/// Carries its `person` so a renderer can check it belongs to the asker before it reaches a prompt.
/// There is deliberately no join date or activity. Every text field is typed by a member of the
/// server and is untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskerProfile {
    pub person: PersonRef,
    pub display_name: String,
    pub nickname: Option<String>,
    pub role_names: Vec<String>,
}

#[async_trait]
pub trait AskerProfileResolver: Send + Sync {
    /// The person's own profile, or `None` when it cannot be resolved. Infallible on purpose: a
    /// missing profile means answering without one.
    async fn resolve_profile(&self, person: &PersonRef) -> Option<AskerProfile>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub asker: Viewer,
    pub audience: Audience,
    /// The asker's own earlier turns here, already filtered by what they may read now. Context for
    /// interpreting the question, never evidence.
    pub memory: Recollection,
    pub asker_profile: Option<AskerProfile>,
    /// Values this person set about themselves that an outbound argument may be made of: their own
    /// wallet, so far. Lets the egress guard recognise their own address as their own words.
    pub asker_values: BTreeSet<String>,
}

impl Question {
    pub fn new(text: impl Into<String>, asker: Viewer, audience: Audience) -> Self {
        Self {
            text: text.into(),
            asker,
            audience,
            memory: Recollection::default(),
            asker_profile: None,
            asker_values: BTreeSet::new(),
        }
    }
}

#[async_trait]
pub trait AnswerService: Send + Sync {
    /// Produces an answer bounded by `question.audience`. Implementations must scope retrieval by
    /// the audience, not the asker.
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer>;
}
