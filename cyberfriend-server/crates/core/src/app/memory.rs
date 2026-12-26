//! Conversation memory: what is remembered, and on what provenance.
//!
//! The store decides what a person may be reminded of. This module decides what may be *written*:
//! which channels an answer drew on is the only thing that later stops a remembered answer from
//! replaying a channel the person has since lost. Provenance is the union of:
//!
//! - the answer's citations as produced, before any audience guard drops some for delivery;
//! - every channel the run consulted, cited or not, because an answer can paraphrase a window
//!   without citing it;
//! - every channel behind the memory the run was shown, because a follow-up can restate it.
//!
//! It fails closed: a turn that drew on a source whose readability nobody here can re-check is not
//! remembered at all. Remembered text is DATA; nothing here renders it into a prompt.
use std::sync::Arc;

use super::{
    egress::{
        CHAIN_BALANCES_PROVIDER, DEFI_POSITIONS_PROVIDER, MARKET_CRYPTO_PROVIDER,
        MARKET_FX_PROVIDER, MARKET_INDEX_PROVIDER,
    },
    reasoning::evidence::{SOURCE_WEB, is_corpus_source},
};
use crate::{
    domain::identity::{Channels, PersonRef, Viewer},
    ports::{
        answers::Answer,
        facts::PersonFactEraser,
        memory::{ConversationLocation, MemoryPurge, MemoryStore, Recollection},
    },
};

/// How many permitted turns a recollection carries verbatim.
pub const DEFAULT_RECENT_TURNS: usize = 6;

/// Sources with no access rule of their own: public chain state and prices, like the web. A turn
/// resting on them may be remembered, so a follow-up has an earlier question to take its address
/// from. Anything else external still is not.
pub const PUBLIC_SOURCE_SYSTEMS: [&str; 6] = [
    SOURCE_WEB,
    CHAIN_BALANCES_PROVIDER,
    DEFI_POSITIONS_PROVIDER,
    MARKET_CRYPTO_PROVIDER,
    MARKET_FX_PROVIDER,
    MARKET_INDEX_PROVIDER,
];

fn is_public(source_system: &str) -> bool {
    PUBLIC_SOURCE_SYSTEMS.contains(&source_system)
}

/// The channels a turn drew on, or `None` when that cannot be established.
///
/// `None` is not "no channels": an empty set is a positive claim that the answer rests on nothing
/// channel-scoped, and it passes every later check.
pub fn answer_provenance(
    location: &ConversationLocation,
    answer: &Answer,
    consulted: &Channels,
    informed_by: &Recollection,
) -> Option<Channels> {
    let mut channels = informed_by.source_channels();
    if channels.iter().any(|c| c.platform != location.platform) {
        // The store only ever returns this location's platform.
        return None;
    }
    for citation in &answer.citations {
        if is_corpus_source(&citation.source_system) {
            channels.insert(citation.channel.clone());
        } else if !is_public(&citation.source_system) {
            return None;
        }
    }
    for channel in consulted {
        // External evidence is filed under `ChannelRef(source_system, 0)`.
        if channel.platform == location.platform {
            channels.insert(channel.clone());
        } else if !is_public(&channel.platform) {
            return None;
        }
    }
    Some(channels)
}

/// A memory setting that would remember nothing, or condense nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidMemoryBound(pub &'static str);

pub(super) const NO_RECENT_TURNS: InvalidMemoryBound =
    InvalidMemoryBound("recent_turns must be positive");

/// What an answering run read, required with every turn that is stored.
#[derive(Clone, Copy, Debug)]
pub struct Provenance<'a> {
    /// Every channel the run consulted, cited or not.
    pub consulted: &'a Channels,
    /// The memory the run was shown.
    pub informed_by: &'a Recollection,
}

/// Records a person's turns and recalls them under their current access.
pub struct ConversationMemory {
    store: Arc<dyn MemoryStore>,
    recent_turns: usize,
    /// Personal facts share "forget everywhere" with conversation history.
    facts: Option<Arc<dyn PersonFactEraser>>,
}

impl ConversationMemory {
    pub fn new(
        store: Arc<dyn MemoryStore>,
        recent_turns: usize,
        facts: Option<Arc<dyn PersonFactEraser>>,
    ) -> Result<Self, InvalidMemoryBound> {
        if recent_turns == 0 {
            return Err(NO_RECENT_TURNS);
        }
        Ok(Self {
            store,
            recent_turns,
            facts,
        })
    }

    /// The viewer's own conversation here, with anything no longer readable removed.
    pub async fn recall(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
    ) -> anyhow::Result<Recollection> {
        self.store.recall(viewer, location, self.recent_turns).await
    }

    /// Stores a turn. Returns whether it was stored.
    pub async fn remember(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
        question: &str,
        answer: &Answer,
        read: Provenance<'_>,
    ) -> anyhow::Result<bool> {
        let provenance = answer_provenance(location, answer, read.consulted, read.informed_by);
        let Some(channels) = provenance else {
            tracing::info!(
                person = %viewer.person,
                %location,
                reason = "unverifiable_provenance",
                "memory.turn_not_stored"
            );
            return Ok(false);
        };
        self.store
            .record_turn(&viewer.person, location, question, &answer.text, &channels)
            .await
    }

    /// Forgets history here, or everywhere when `location` is `None`, which also deletes the
    /// person's facts.
    ///
    /// Facts go first: they are the longer-lived personal data, and a failure between the two
    /// deletes should leave history, not an email.
    pub async fn forget(
        &self,
        person: &PersonRef,
        location: Option<&ConversationLocation>,
    ) -> anyhow::Result<MemoryPurge> {
        if location.is_none() {
            self.forget_facts(person).await?;
        }
        self.store.forget(person, location).await
    }

    async fn forget_facts(&self, person: &PersonRef) -> anyhow::Result<()> {
        let Some(facts) = &self.facts else {
            // Loud: "forgot everything" that kept an email address is the failure an operator has
            // no other way to see.
            tracing::error!(
                %person,
                hint = "no fact store wired; /forget everywhere left personal facts",
                "memory.facts_not_covered"
            );
            return Ok(());
        };
        let count = facts.forget_all_facts(person).await?;
        tracing::info!(%person, facts = count, "memory.facts_forgotten");
        Ok(())
    }
}
