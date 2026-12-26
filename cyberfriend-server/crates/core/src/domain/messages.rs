//! Conversation as stored.
//!
//! [`Message`] is the canonical record; [`Window`] is a rebuildable projection used as the unit of
//! semantic retrieval. Single chat messages are too short to carry embedding signal, so similarity
//! is computed over windows and citations resolve back to the messages inside them.
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use super::{
    identity::{ChannelRef, PersonRef},
    media::MediaRef,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub platform_message_id: i64,
    pub channel: ChannelRef,
    pub author: PersonRef,
    pub content: String,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub reply_to_id: Option<i64>,
    pub thread_id: Option<i64>,
    pub mentions: BTreeSet<PersonRef>,
    /// How the author is shown to a reader, as the platform said at the time.
    pub author_display: String,
    /// The voice notes and images it carries. Empty on a message read back from the store.
    pub media: Vec<MediaRef>,
}

impl Message {
    /// A message with only its required fields; set the others with struct update syntax.
    pub fn new(
        platform_message_id: i64,
        channel: ChannelRef,
        author: PersonRef,
        content: impl Into<String>,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            platform_message_id,
            channel,
            author,
            content: content.into(),
            created_at,
            edited_at: None,
            deleted_at: None,
            reply_to_id: None,
            thread_id: None,
            mentions: BTreeSet::new(),
            author_display: String::new(),
            media: Vec::new(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.deleted_at.is_none()
    }

    /// The value deduplication keys on, alongside the message id.
    ///
    /// A timestamp and never a content hash: a hash of parsed text never matches one computed over
    /// raw text, so every sync would reprocess everything while appearing to work.
    pub fn revision(&self) -> DateTime<Utc> {
        self.edited_at.unwrap_or(self.created_at)
    }
}

/// A group of messages treated as one retrieval unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub channel: ChannelRef,
    pub message_ids: Vec<i64>,
    pub text: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub thread_id: Option<i64>,
    pub window_id: Option<i64>,
}

impl Window {
    pub fn is_empty(&self) -> bool {
        self.message_ids.is_empty()
    }
}

/// A channel whose windows need re-forming, and the mark's generation.
///
/// The generation lets the rebuild clear the mark only if nothing was marked while it ran. Marks
/// fold in with LEAST, so a later change does not move the watermark and would otherwise be
/// cleared without ever being applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyChannel {
    pub channel: ChannelRef,
    pub since: DateTime<Utc>,
    pub generation: i64,
}
