//! Whether an ask is still outstanding, decided by events that happened.
//!
//! Nothing here asks for an opinion. "Does this look resolved?" is more expensive than looking, less
//! consistent between runs, and unauditable, and when it is wrong it either hides an obligation or
//! invents one. The two signals used here either occurred or did not: the addressee replied
//! in-thread after the ask, or they marked it with an acknowledging reaction.
//!
//! Ageing is a third state rather than closure. An ask nobody answered in three weeks is stale;
//! closing it silently would hide exactly what the person asking "what do I need to do" wanted to
//! see.
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
};

use chrono::{DateTime, Utc};

use super::{
    model::{Ask, AskPolicy, AskStatus, ClosedBy, StateRefresh},
    ports::AskStore,
};
use crate::{
    domain::{identity::PersonRef, messages::Message},
    pytext,
};

/// Reactions that mean "received, I have it".
///
/// Eyes is excluded on purpose: it means someone is looking, which is the opposite of finished, and
/// treating it as acknowledgement closes asks that are actively being worked on. Both unicode and
/// platform shortcodes appear, because which one arrives depends on how the event was captured.
const ACKNOWLEDGING: [&str; 15] = [
    "✅",
    "☑\u{fe0f}",
    "✔\u{fe0f}",
    "👍",
    "👌",
    "🫡",
    "🆗",
    "white_check_mark",
    "heavy_check_mark",
    "ballot_box_with_check",
    "thumbsup",
    "+1",
    "ok_hand",
    "saluting_face",
    "ok",
];

/// The same set, as the store takes it.
pub static ACKNOWLEDGING_REACTIONS: LazyLock<BTreeSet<String>> =
    LazyLock::new(|| ACKNOWLEDGING.map(str::to_owned).into());

/// An observed reaction on the message an ask came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub person: PersonRef,
    pub emoji: String,
    pub at: DateTime<Utc>,
}

/// `emoji` without the selectors that only choose how it is drawn.
///
/// U+FE0F and U+FE0E ask for the emoji or the text presentation of the same character. Which one
/// arrives depends on the client that sent it.
fn bare(emoji: &str) -> String {
    pytext::strip(emoji).replace(['\u{fe0f}', '\u{fe0e}'], "")
}

/// The set member `emoji` denotes, or `None` when it acknowledges nothing.
///
/// Callers record the *canonical* form rather than what arrived, because the statement that closes
/// an ask compares the stored emoji against exactly this set. A reaction kept in the other spelling
/// would sit in the table for ever and close nothing.
pub fn canonical_reaction(emoji: &str) -> Option<&'static str> {
    let sent = bare(emoji);
    ACKNOWLEDGING.into_iter().find(|known| bare(known) == sent)
}

pub fn is_acknowledging(emoji: &str) -> bool {
    canonical_reaction(emoji).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub status: AskStatus,
    pub at: Option<DateTime<Utc>>,
    pub by: Option<ClosedBy>,
}

impl Transition {
    fn to(status: AskStatus) -> Self {
        Self {
            status,
            at: None,
            by: None,
        }
    }

    fn answered(at: DateTime<Utc>, by: ClosedBy) -> Self {
        Self {
            status: AskStatus::Answered,
            at: Some(at),
            by: Some(by),
        }
    }
}

/// The state an ask is in, given what has been observed since it was made.
///
/// Pure, so the rules can be read and tested without a database, and so the SQL that applies them at
/// scale has something to be checked against.
pub fn next_state(
    ask: &Ask,
    replies: &[Message],
    reactions: &[Reaction],
    now: DateTime<Utc>,
    policy: &AskPolicy,
) -> Transition {
    let Some(addressee) = ask.addressee.person() else {
        // Nobody is on the hook, so nothing anybody does can answer it.
        return age(ask, now, policy);
    };
    if let Some(at) = first_reply(ask, addressee, replies) {
        return Transition::answered(at, ClosedBy::Reply);
    }
    if let Some(at) = first_acknowledgement(addressee, reactions) {
        return Transition::answered(at, ClosedBy::Reaction);
    }
    age(ask, now, policy)
}

/// The addressee's first message in the same thread after the ask, or their first direct reply to
/// it.
///
/// A later message from them elsewhere in the channel is not an answer: people talk about other
/// things in the same room, and treating that as closure loses real asks.
fn first_reply(ask: &Ask, addressee: &PersonRef, replies: &[Message]) -> Option<DateTime<Utc>> {
    let answers = |message: &&Message| {
        let in_thread = ask.thread_id.is_some() && message.thread_id == ask.thread_id;
        message.is_visible()
            && message.author == *addressee
            && message.created_at > ask.asked_at
            && message.channel == ask.channel
            && (message.reply_to_id == Some(ask.source_message_id) || in_thread)
    };
    let found = replies.iter().filter(answers);
    found.map(|message| message.created_at).min()
}

fn first_acknowledgement(addressee: &PersonRef, reactions: &[Reaction]) -> Option<DateTime<Utc>> {
    let theirs = reactions
        .iter()
        .filter(|reaction| reaction.person == *addressee && is_acknowledging(&reaction.emoji));
    theirs.map(|reaction| reaction.at).min()
}

fn age(ask: &Ask, now: DateTime<Utc>, policy: &AskPolicy) -> Transition {
    if ask.status == AskStatus::Answered {
        return Transition {
            status: AskStatus::Answered,
            at: ask.closed_at,
            by: ask.closed_by,
        };
    }
    let is_old = now - ask.asked_at >= policy.stale_after;
    Transition::to(if is_old { AskStatus::Stale } else { ask.status })
}

/// Applies the observable transitions across the whole corpus.
pub struct AskStateService {
    store: Arc<dyn AskStore>,
    policy: AskPolicy,
}

impl AskStateService {
    pub fn new(store: Arc<dyn AskStore>, policy: AskPolicy) -> Self {
        Self { store, policy }
    }

    /// Keeps a reaction that could close an ask, and ignores the rest. Whether it was kept.
    ///
    /// Storing only acknowledging reactions keeps this from becoming a general record of who reacted
    /// to what, which is not what anyone consented to.
    ///
    /// Whose reaction it was is not checked here, and must not be: the addressee of an ask is a
    /// property of a row, and the statement that closes it binds the reacting person to it, so a
    /// reaction from anybody else is stored and closes nothing. The same reaction arriving twice is
    /// one row and one transition.
    pub async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let Some(emoji) = canonical_reaction(emoji) else {
            return Ok(false);
        };
        let acknowledging = &ACKNOWLEDGING_REACTIONS;
        let closed = self
            .store
            .record_reaction(source_message_id, person, emoji, at, acknowledging)
            .await?;
        if closed > 0 {
            tracing::info!(source_message_id, closed, "asks.closed_by_reaction");
        }
        Ok(true)
    }

    /// Withdraws an acknowledgement, reopening whatever it closed.
    ///
    /// Closing on a tick and then ignoring its removal would leave people unable to correct a
    /// mistake they made in one keystroke.
    pub async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
    ) -> anyhow::Result<bool> {
        let Some(emoji) = canonical_reaction(emoji) else {
            return Ok(false);
        };
        let reopened = self
            .store
            .remove_reaction(source_message_id, person, emoji, &ACKNOWLEDGING_REACTIONS)
            .await?;
        if reopened > 0 {
            tracing::info!(
                source_message_id,
                reopened,
                "asks.reopened_by_reaction_removal"
            );
        }
        Ok(true)
    }

    pub async fn refresh(&self, now: DateTime<Utc>) -> anyhow::Result<StateRefresh> {
        let refreshed = self
            .store
            .refresh_state(now, self.policy.stale_after, &ACKNOWLEDGING_REACTIONS)
            .await?;
        if refreshed.total() > 0 {
            tracing::info!(
                answered_by_reply = refreshed.answered_by_reply,
                answered_by_reaction = refreshed.answered_by_reaction,
                marked_stale = refreshed.marked_stale,
                "asks.state_refreshed"
            );
        }
        Ok(refreshed)
    }
}
