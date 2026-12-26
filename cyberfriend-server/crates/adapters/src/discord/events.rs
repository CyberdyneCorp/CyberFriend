//! What happened on Discord, once the cache has taken it in.
use super::{interactions::Interaction, model::ChatMessage};

/// The emoji of a reaction. One with an id is a custom emoji of some server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Emoji {
    pub id: Option<i64>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub message_id: i64,
    pub user_id: i64,
    pub emoji: Emoji,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// A new session, once the guilds and their members have arrived.
    Ready {
        user: String,
        guilds: usize,
    },
    /// The session went on where it had stopped. Discord replays what was missed.
    Resumed,
    /// The connection is gone, or another attempt at it failed.
    Disconnected,
    Message(ChatMessage),
    /// An edit of one of the last thousand messages.
    MessageEdited(ChatMessage),
    /// Every edit. `before` is what the message said, when it is one of the last thousand.
    AnyMessageEdited {
        after: ChatMessage,
        before: Option<String>,
    },
    /// A deletion of one of the last thousand messages.
    MessageDeleted(ChatMessage),
    /// Every deletion, and the only one for a message that is not cached.
    AnyMessageDeleted {
        message_id: i64,
        channel_id: i64,
    },
    BulkDeleted {
        message_ids: Vec<i64>,
        channel_id: i64,
    },
    ReactionAdded(Reaction),
    ReactionRemoved(Reaction),
    MemberJoined(i64),
    MemberLeft(i64),
    MemberUpdated(i64),
    RoleUpdated,
    RoleDeleted,
    ChannelUpdated,
    /// A slash command, or a request to complete one of its options. Buttons and forms go to the view
    /// that owns them instead.
    Command(Interaction),
}

/// Told about every event, in order, before the next one is read.
///
/// So nothing here may wait: a listener that has work to do hands it to a task of its own.
pub trait Listener: Send + Sync {
    fn on_event(&self, event: &Event);
}

impl<F: Fn(&Event) + Send + Sync> Listener for F {
    fn on_event(&self, event: &Event) {
        self(event);
    }
}
