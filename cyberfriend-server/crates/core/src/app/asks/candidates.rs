//! Which messages are worth paying a model to read.
//!
//! Extraction is a standing cost proportional to server traffic rather than to usage, so it runs
//! only over messages carrying a *plausible addressee*: someone was mentioned, someone was replied
//! to, the bot was spoken to directly, the message addresses a person in the second person, or the
//! author is promising something themselves. Most channel traffic is not an obligation and should
//! not be paid for as though it might be.
//!
//! The first-person signal exists because a commitment is addressed to the person making it: "i'll
//! push the fix tonight" mentions nobody, replies to nobody, and is exactly the kind of obligation
//! "what do I need to do today" is asked about.
//!
//! The decision signal is not about an addressee at all. The same model call reads a message for
//! the decision it concludes, and a conclusion is usually addressed to nobody. It is bilingual
//! because the rest of this filter is English-only, and a Portuguese decision would otherwise never
//! be read.
//!
//! This is a cost filter, not a judgement about whether an ask is present. It is deliberately
//! generous within its signals and silent outside them.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use super::model::{AddresseeSignal, AskCandidate};
use crate::{
    domain::{
        identity::{Channels, PersonRef},
        messages::Message,
    },
    ports::store::ExtractionContext,
    pyregex::Pattern,
    pytext,
};

/// Whole words only: "your" must match, but "youth" and "ubuntu" must not. The `u`/`ur` forms are
/// common enough in chat that omitting them loses real asks.
static SECOND_PERSON: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"(?i)\b(you|your|yours|you're|youre|you'd|you'll|u|ur|y'all|yall)\b")
});

/// Address to a room rather than a person. These make a message a candidate, and resolution later
/// records the result as group-directed rather than assigning it to whoever happens to be nearby.
pub static GROUP_ADDRESS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"(?i)\b(everyone|everybody|anyone|anybody|someone|somebody|folks|team|all)\b")
});

/// A promise, in the forms people actually write. Narrow on purpose: widening this to every
/// sentence starting with "I" would put most of a channel's traffic through the extractor for
/// almost no additional obligations.
static FIRST_PERSON_COMMITMENT: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(i'?ll|i will|i'?m going to|i'?m gonna|let me|on it|i got (this|it)|",
        r"i'?ve got (this|it))\b"
    ))
});

/// A conclusion, in the forms people actually write it, in English and in Brazilian Portuguese.
///
/// Generous on purpose: "bora" is as often an invitation as a conclusion, and the model is what
/// tells them apart. Generous is not indiscriminate, though: every match is a model call. Left out
/// are the forms that are mostly something else and add no conclusion the rest do not catch:
/// "fechada" is how a shop or a position is described, "vamos de" is how people travel, and "going
/// with" is company, while "bora de", "let's go with" and "we'll go with" still match.
pub static DECISION_MARKERS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(",
        r"we(?: have|'ve)? decided|decided to|decision is|final call|it'?s settled|",
        r"settled on|agreed|let'?s go with|lets go with|we'?ll go with|",
        r"decidimos|decidido|decidida|fechou|fechado|bora|combinado|combinada|",
        r"vamos com|vamos seguir com|vamos manter|fica assim|ficou assim|",
        r"ficou definido|está definido|tá definido|ta definido",
        r")\b"
    ))
});

/// How much preceding conversation the model is shown. Enough to tell a follow-up from an opener;
/// short enough that the cost stays flat.
pub const CONTEXT_MESSAGES: usize = 6;

/// Selects messages with a plausible addressee.
#[derive(Clone, Debug)]
pub struct CandidateFilter {
    pub bots: BTreeSet<PersonRef>,
    pub dm_channels: Channels,
    pub context_messages: usize,
}

impl Default for CandidateFilter {
    fn default() -> Self {
        Self {
            bots: BTreeSet::new(),
            dm_channels: Channels::new(),
            context_messages: CONTEXT_MESSAGES,
        }
    }
}

impl CandidateFilter {
    /// Candidates from one window's messages, oldest first.
    ///
    /// `around` holds reply parents outside the window, and the conversation before a message as
    /// the corpus holds it, which replaces the batch's for the messages it names. The batch is only
    /// the conversation when it is contiguous: the backlog pass reads back an edited message on its
    /// own, and a conclusion shown without the proposal it settled no longer says what was chosen.
    pub fn candidates(
        &self,
        messages: &[Message],
        around: &ExtractionContext,
    ) -> Vec<AskCandidate> {
        let in_window: BTreeMap<i64, &Message> = messages
            .iter()
            .map(|message| (message.platform_message_id, message))
            .collect();
        let parent = |id: i64| in_window.get(&id).copied().or(around.parents.get(&id));

        let mut found = Vec::new();
        for (index, message) in messages.iter().enumerate() {
            let Some(signal) = self.signal(message) else {
                continue;
            };
            let preceding = around.preceding.get(&message.platform_message_id);
            let before = preceding.map_or(&messages[..index], Vec::as_slice);
            let shown = before.len().saturating_sub(self.context_messages);
            found.push(AskCandidate {
                message: message.clone(),
                signal,
                context: before[shown..].to_vec(),
                reply_parent: message.reply_to_id.and_then(parent).cloned(),
            });
        }
        found
    }

    /// The strongest addressee signal on a message, or `None` to skip it.
    pub fn signal(&self, message: &Message) -> Option<AddresseeSignal> {
        if !self.is_extractable(message) {
            return None;
        }
        if !message.mentions.is_empty() {
            return Some(AddresseeSignal::Mention);
        }
        if message.reply_to_id.is_some() {
            return Some(AddresseeSignal::Reply);
        }
        if self.dm_channels.contains(&message.channel) {
            // A message sent to the bot is addressed to it by construction.
            return Some(AddresseeSignal::BotDm);
        }
        signal_in(&message.content)
    }

    /// Bots, deletions, joins and system notices carry no obligations.
    ///
    /// Joins and system notices are recognised by their empty body: the corpus stores what people
    /// wrote, and a message whose whole content is platform ceremony arrives with nothing in it. A
    /// bot's own text is our output, not somebody's request.
    fn is_extractable(&self, message: &Message) -> bool {
        message.is_visible()
            && !self.bots.contains(&message.author)
            && !pytext::strip(&message.content).is_empty()
    }
}

/// The signal in what a message says.
pub fn signal_in(text: &str) -> Option<AddresseeSignal> {
    // Before the second-person fallback: "we decided you take the deploy" is read either way, and a
    // decision is the rarer, more specific signal.
    if DECISION_MARKERS.is_match(text) {
        Some(AddresseeSignal::Decision)
    } else if SECOND_PERSON.is_match(text) || GROUP_ADDRESS.is_match(text) {
        Some(AddresseeSignal::SecondPerson)
    } else if FIRST_PERSON_COMMITMENT.is_match(text) {
        Some(AddresseeSignal::FirstPerson)
    } else {
        None
    }
}
