//! People, channels, messages and asks as the ask tests use them.
use chrono::{DateTime, TimeZone, Utc};

use crate::{
    app::asks::model::{
        Addressee, AddresseeSignal, Ask, AskCandidate, AskKind, AskStatus, ExtractedAsk, ask_key,
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
    },
};

pub const PLATFORM: &str = "discord";

fn person(id: i64) -> PersonRef {
    PersonRef::new(PLATFORM, id)
}

pub fn alice() -> PersonRef {
    person(1)
}

pub fn bob() -> PersonRef {
    person(2)
}

pub fn cara() -> PersonRef {
    person(3)
}

pub fn bot() -> PersonRef {
    person(99)
}

pub fn open_channel() -> ChannelRef {
    ChannelRef::new(PLATFORM, 100)
}

pub fn private_channel() -> ChannelRef {
    ChannelRef::new(PLATFORM, 200)
}

pub fn dm_channel() -> ChannelRef {
    ChannelRef::new(PLATFORM, 300)
}

/// The moment things are said at unless a test says otherwise.
pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 10, 9, 0, 0)
        .single()
        .expect("a valid moment")
}

pub fn viewer(person: PersonRef, channels: impl IntoIterator<Item = ChannelRef>) -> Viewer {
    Viewer {
        person,
        visible_channels: channels.into_iter().collect(),
    }
}

/// A message in the open channel at [`t0`].
pub fn message(id: i64, author: PersonRef, content: &str) -> Message {
    Message::new(id, open_channel(), author, content, t0())
}

pub fn reply(id: i64, author: PersonRef, content: &str, to: i64) -> Message {
    Message {
        reply_to_id: Some(to),
        ..message(id, author, content)
    }
}

pub fn mentioning(
    id: i64,
    author: PersonRef,
    content: &str,
    mentions: impl IntoIterator<Item = PersonRef>,
) -> Message {
    Message {
        mentions: mentions.into_iter().collect(),
        ..message(id, author, content)
    }
}

pub fn candidate(source: Message) -> AskCandidate {
    AskCandidate::new(source, AddresseeSignal::Mention)
}

/// A request a model is sure of, with no addressee named.
pub fn extracted() -> ExtractedAsk {
    ExtractedAsk {
        kind: AskKind::Request,
        text: "review the migration".into(),
        confidence: 0.9,
        addressee_hint: None,
        addressee_is_group: false,
    }
}

/// Alice's open request to Bob, in the open channel.
pub fn ask(source_message_id: i64) -> Ask {
    ask_of(
        source_message_id,
        AskKind::Request,
        Addressee::Person(bob()),
    )
}

/// Alice's open ask of the given kind and addressee, which its key is made of.
pub fn ask_of(source_message_id: i64, kind: AskKind, addressee: Addressee) -> Ask {
    Ask {
        key: ask_key(source_message_id, kind, &addressee),
        source_message_id,
        channel: open_channel(),
        requester: alice(),
        addressee,
        kind,
        text: "review the migration".into(),
        confidence: 0.9,
        asked_at: t0(),
        status: AskStatus::Open,
        thread_id: None,
        closed_at: None,
        closed_by: None,
        ask_id: None,
    }
}
