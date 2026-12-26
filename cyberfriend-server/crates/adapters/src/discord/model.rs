//! What Discord sends, cut down to what is read.
//!
//! These are our own types and not a library's. One field of an unexpected shape would make a strict
//! model refuse a whole `GUILD_CREATE`, and the guild with every permission in it would then be
//! missing. Only what a decision rests on is read here, and only that can fail; a guild whose roles,
//! members or channels cannot be read is then treated as unavailable, and denies everything.
use std::collections::BTreeSet;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::Value;

use super::permissions::Permissions;

pub const PLATFORM: &str = "discord";

pub const TEXT_CHANNEL: u8 = 0;
pub const DIRECT_CHANNEL: u8 = 1;
pub const NEWS_CHANNEL: u8 = 5;
/// A private thread is readable only by the members added to it, whoever can read its parent.
pub const PRIVATE_THREAD: u8 = 12;

/// The flag Discord sets on a voice message recorded in the client.
const IS_VOICE_MESSAGE: i64 = 1 << 13;

const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;

/// When a snowflake was minted. Messages are dated by it, as discord.py dates them.
pub fn snowflake_time(id: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt((id >> 22) + DISCORD_EPOCH_MS)
        .single()
        .unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Snowflake {
    Text(String),
    Number(i64),
}

impl Snowflake {
    fn id<E: serde::de::Error>(self) -> Result<i64, E> {
        match self {
            Self::Text(text) => text.parse().map_err(|_| E::custom("not a snowflake")),
            Self::Number(number) => Ok(number),
        }
    }
}

pub(super) fn snowflake<'de, D: Deserializer<'de>>(from: D) -> Result<i64, D::Error> {
    Snowflake::deserialize(from)?.id()
}

pub(super) fn maybe_snowflake<'de, D: Deserializer<'de>>(from: D) -> Result<Option<i64>, D::Error> {
    Option::<Snowflake>::deserialize(from)?
        .map(Snowflake::id)
        .transpose()
}

pub(super) fn snowflakes<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<i64>, D::Error> {
    Vec::<Snowflake>::deserialize(from)?
        .into_iter()
        .map(Snowflake::id)
        .collect()
}

/// A bit set, sent as text because it outgrew what JavaScript can count to.
fn bits<'de, D: Deserializer<'de>>(from: D) -> Result<Permissions, D::Error> {
    match Value::deserialize(from)? {
        Value::String(text) => text.parse().map_err(|_| D::Error::custom("not a bit set")),
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| D::Error::custom("not a bit set")),
        _ => Err(D::Error::custom("not a bit set")),
    }
    .map(Permissions)
}

fn null_is_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    from: D,
) -> Result<T, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct User {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(rename = "username", default)]
    pub name: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default, deserialize_with = "null_is_default")]
    pub bot: bool,
    #[serde(default)]
    pub discriminator: Option<String>,
}

impl User {
    pub fn display_name(&self) -> &str {
        nonempty(self.global_name.as_deref()).unwrap_or(&self.name)
    }

    /// The account as a log names it: the bare name, or `name#1234` for a bot.
    pub fn tag(&self) -> String {
        match self.discriminator.as_deref() {
            None | Some("0") => self.name.clone(),
            Some(discriminator) => format!("{}#{discriminator}", self.name),
        }
    }
}

fn nonempty(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

/// A user as a member of one guild.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub user: User,
    pub nick: Option<String>,
    pub roles: BTreeSet<i64>,
    pub timed_out_until: Option<DateTime<Utc>>,
}

impl Member {
    pub fn display_name(&self) -> &str {
        nonempty(self.nick.as_deref()).unwrap_or_else(|| self.user.display_name())
    }

    pub fn is_timed_out(&self, now: DateTime<Utc>) -> bool {
        self.timed_out_until.is_some_and(|until| now < until)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct MemberData {
    #[serde(default)]
    pub user: Option<User>,
    /// Absent from an update that leaves the nickname as it was; `null` once it is removed.
    #[serde(default, deserialize_with = "present")]
    pub nick: Option<Option<String>>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub roles: Vec<i64>,
    #[serde(default)]
    pub communication_disabled_until: Option<DateTime<Utc>>,
}

fn present<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(from).map(Some)
}

impl MemberData {
    /// The member, where the payload says who it is about.
    pub fn member(self) -> Option<Member> {
        let user = self.user.clone()?;
        Some(self.member_for(user))
    }

    /// A message and an interaction carry the member and the user side by side.
    pub fn member_for(self, user: User) -> Member {
        Member {
            user,
            nick: self.nick.flatten(),
            roles: self.roles.into_iter().collect(),
            timed_out_until: self.communication_disabled_until,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Role {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(deserialize_with = "bits")]
    pub permissions: Permissions,
    #[serde(default)]
    pub position: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverwriteKind {
    Role,
    Member,
    /// Neither: discord.py compares the number and applies such an overwrite to nobody.
    Other,
}

impl<'de> Deserialize<'de> for OverwriteKind {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        Ok(match u64::deserialize(from)? {
            0 => Self::Role,
            1 => Self::Member,
            _ => Self::Other,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Overwrite {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: OverwriteKind,
    #[serde(default, deserialize_with = "bits")]
    pub allow: Permissions,
    #[serde(default, deserialize_with = "bits")]
    pub deny: Permissions,
}

/// A guild channel, a category or a thread.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Channel {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: u8,
    #[serde(default, deserialize_with = "null_is_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_is_default")]
    pub position: i64,
    /// The category of a channel, the channel of a thread.
    #[serde(default, deserialize_with = "maybe_snowflake")]
    pub parent_id: Option<i64>,
    #[serde(default, rename = "permission_overwrites")]
    pub overwrites: Vec<Overwrite>,
}

impl Channel {
    /// Whether permissions can be computed for it here: a text or an announcement channel.
    pub fn is_text(&self) -> bool {
        matches!(self.kind, TEXT_CHANNEL | NEWS_CHANNEL)
    }
}

/// Where a message sits: a channel, a direct message, or a thread with its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub id: i64,
    /// `None` for a channel the cache does not hold.
    pub kind: Option<u8>,
    /// The channel a thread belongs to; `None` for anything else.
    pub thread_of: Option<i64>,
}

impl Place {
    pub fn channel(id: i64) -> Self {
        Self {
            id,
            kind: Some(TEXT_CHANNEL),
            thread_of: None,
        }
    }

    pub fn unknown(id: i64) -> Self {
        Self {
            id,
            kind: None,
            thread_of: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Attachment {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub content_type: Option<String>,
    /// Set on voice messages only.
    #[serde(default, rename = "duration_secs")]
    pub duration: Option<f64>,
}

/// Who wrote a message: the account, and the nickname where it was said, when that is known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Author {
    pub user: User,
    pub nick: Option<String>,
}

impl Author {
    pub fn display_name(&self) -> &str {
        nonempty(self.nick.as_deref()).unwrap_or_else(|| self.user.display_name())
    }
}

/// A message, as the gateway or the history of a channel gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub id: i64,
    pub place: Place,
    pub guild_id: Option<i64>,
    pub author: Author,
    pub content: String,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub mentions: Vec<User>,
    /// The message this one replies to.
    pub reply_to: Option<i64>,
    pub voice: bool,
    pub attachments: Vec<Attachment>,
}

impl ChatMessage {
    /// Whether it names `user_id` with a mention, which a reply to them can do as well.
    pub fn mentions(&self, user_id: i64) -> bool {
        self.mentions.iter().any(|user| user.id == user_id)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Reference {
    #[serde(default, deserialize_with = "maybe_snowflake")]
    message_id: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct MessageData {
    #[serde(deserialize_with = "snowflake")]
    pub id: i64,
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: i64,
    #[serde(default, deserialize_with = "maybe_snowflake")]
    pub guild_id: Option<i64>,
    pub author: User,
    #[serde(default)]
    pub member: Option<MemberData>,
    #[serde(default, deserialize_with = "null_is_default")]
    content: String,
    #[serde(default)]
    edited_timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    mentions: Vec<User>,
    #[serde(default)]
    message_reference: Option<Reference>,
    #[serde(default, deserialize_with = "null_is_default")]
    flags: i64,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

impl MessageData {
    pub fn message(self, place: Place, guild_id: Option<i64>, nick: Option<String>) -> ChatMessage {
        ChatMessage {
            id: self.id,
            place,
            guild_id,
            author: Author {
                user: self.author,
                nick,
            },
            content: self.content,
            created_at: snowflake_time(self.id),
            edited_at: self.edited_timestamp,
            mentions: self.mentions,
            reply_to: self
                .message_reference
                .and_then(|reference| reference.message_id),
            voice: self.flags & IS_VOICE_MESSAGE != 0,
            attachments: self.attachments,
        }
    }
}
