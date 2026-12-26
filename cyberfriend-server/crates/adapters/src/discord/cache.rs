//! The guild as the gateway last described it, and the events that follow from each change.
//!
//! What discord.py keeps in its connection state, with its rules: a new session empties everything,
//! an update of a role or a channel that is not cached is dropped, an update of an unknown member
//! adds them without an event, and an archived thread is forgotten.
//!
//! In two places this denies where discord.py would go on with what it has. A guild that Discord
//! calls unavailable, or that sent something that cannot be read, is not handed out at all; and a
//! guild says whether its list of members is complete, because an audience computed without some of
//! its readers would permit too much.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use super::{
    events::{Emoji, Event, Reaction},
    model::{
        Channel, ChatMessage, DIRECT_CHANNEL, Member, MemberData, MessageData, Place, Role, User,
        maybe_snowflake, snowflake, snowflakes,
    },
};

/// How many messages are kept to tell what an edit changed.
const MESSAGES_KEPT: usize = 1000;

#[derive(Clone, Debug, Default)]
pub struct Guild {
    pub id: i64,
    pub name: String,
    pub owner_id: Option<i64>,
    pub unavailable: bool,
    /// Whether every member has arrived.
    pub members_complete: bool,
    pub member_count: Option<usize>,
    pub roles: BTreeMap<i64, Role>,
    pub members: HashMap<i64, Member>,
    pub channels: BTreeMap<i64, Channel>,
    pub threads: BTreeMap<i64, Channel>,
}

impl Guild {
    /// Text and announcement channels, as the client lists them.
    pub fn text_channels(&self) -> Vec<&Channel> {
        let mut channels: Vec<_> = self.channels.values().filter(|c| c.is_text()).collect();
        channels.sort_by_key(|c| (c.position, c.id));
        channels
    }

    /// The roles of a member, lowest first, without the ones the guild does not have.
    pub fn roles_of(&self, member: &Member) -> Vec<&Role> {
        let mut roles: Vec<_> = member
            .roles
            .iter()
            .filter_map(|id| self.roles.get(id))
            .collect();
        roles.sort_by_key(|role| (role.position, role.id));
        roles
    }

    fn place(&self, channel_id: i64) -> Place {
        if let Some(channel) = self.channels.get(&channel_id) {
            return Place {
                id: channel_id,
                kind: Some(channel.kind),
                thread_of: None,
            };
        }
        match self.threads.get(&channel_id) {
            Some(thread) => Place {
                id: channel_id,
                kind: Some(thread.kind),
                thread_of: thread.parent_id,
            },
            None => Place::unknown(channel_id),
        }
    }

    fn settle_members(&mut self) {
        let expected = self.member_count.unwrap_or(usize::MAX);
        self.members_complete |= self.members.len() >= expected;
    }
}

// --- payloads ------------------------------------------------------------------

#[derive(Deserialize)]
struct GuildData {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default, deserialize_with = "maybe_snowflake")]
    owner_id: Option<i64>,
    #[serde(default)]
    unavailable: Option<bool>,
    #[serde(default)]
    member_count: Option<usize>,
    #[serde(default)]
    roles: Vec<Role>,
    #[serde(default)]
    channels: Vec<Channel>,
    #[serde(default)]
    threads: Vec<Channel>,
    #[serde(default)]
    members: Vec<MemberData>,
}

#[derive(Deserialize)]
struct Id {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
}

#[derive(Deserialize)]
struct InGuild {
    #[serde(default, deserialize_with = "maybe_snowflake")]
    guild_id: Option<i64>,
}

#[derive(Deserialize)]
struct RoleData {
    role: Role,
}

#[derive(Deserialize)]
struct RoleId {
    #[serde(deserialize_with = "snowflake")]
    role_id: i64,
}

#[derive(Deserialize)]
struct MemberGone {
    user: User,
}

#[derive(Deserialize)]
struct MembersChunk {
    members: Vec<MemberData>,
    #[serde(default)]
    chunk_index: u64,
    #[serde(default)]
    chunk_count: Option<u64>,
}

#[derive(Deserialize)]
struct ThreadData {
    #[serde(flatten)]
    thread: Channel,
    #[serde(default)]
    thread_metadata: ThreadMetadata,
}

#[derive(Default, Deserialize)]
struct ThreadMetadata {
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize)]
struct ThreadsData {
    /// Absent when every thread of the guild follows.
    #[serde(default, deserialize_with = "maybe_ids")]
    channel_ids: Option<BTreeSet<i64>>,
    #[serde(default)]
    threads: Vec<Channel>,
}

fn maybe_ids<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<BTreeSet<i64>>, D::Error> {
    snowflakes(from).map(|ids| Some(ids.into_iter().collect()))
}

#[derive(Deserialize)]
struct Deleted {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: i64,
}

#[derive(Deserialize)]
struct BulkDeleted {
    #[serde(deserialize_with = "snowflakes")]
    ids: Vec<i64>,
    #[serde(deserialize_with = "snowflake")]
    channel_id: i64,
}

#[derive(Deserialize)]
struct ReactionData {
    #[serde(deserialize_with = "snowflake")]
    user_id: i64,
    #[serde(deserialize_with = "snowflake")]
    message_id: i64,
    emoji: EmojiData,
}

#[derive(Deserialize)]
struct EmojiData {
    #[serde(default, deserialize_with = "maybe_snowflake")]
    id: Option<i64>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ReadyData {
    user: User,
    #[serde(default)]
    guilds: Vec<Id>,
}

#[derive(Deserialize)]
struct DirectChannel {
    #[serde(deserialize_with = "snowflake")]
    id: i64,
    #[serde(default)]
    recipients: Vec<User>,
}

fn read<T: DeserializeOwned>(data: &Value) -> Result<T, serde_json::Error> {
    T::deserialize(data)
}

type Applied = Result<Vec<Event>, serde_json::Error>;

// --- the cache -------------------------------------------------------------------

#[derive(Default)]
struct State {
    me: Option<User>,
    guilds: HashMap<i64, Arc<Guild>>,
    /// The direct message channel with each person, by their id.
    direct: HashMap<i64, i64>,
    messages: VecDeque<ChatMessage>,
}

#[derive(Default)]
pub struct Cache(RwLock<State>);

impl Cache {
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Our own account, known from the login on.
    pub fn me(&self) -> Option<User> {
        self.read().me.clone()
    }

    pub fn set_me(&self, me: User) {
        self.write().me = Some(me);
    }

    /// The guild as it is now, or `None` while its permissions cannot be told.
    pub fn guild(&self, id: i64) -> Option<Arc<Guild>> {
        self.known_guild(id).filter(|guild| !guild.unavailable)
    }

    pub(super) fn known_guild(&self, id: i64) -> Option<Arc<Guild>> {
        self.read().guilds.get(&id).cloned()
    }

    pub fn guild_count(&self) -> usize {
        self.read().guilds.len()
    }

    pub(super) fn guild_ids(&self) -> Vec<i64> {
        self.read().guilds.keys().copied().collect()
    }

    /// Whether a channel is one we could read the history of: cached, in any guild.
    pub fn holds_channel(&self, id: i64) -> bool {
        let state = self.read();
        let known = |guild: &Arc<Guild>| {
            guild.channels.contains_key(&id) || guild.threads.contains_key(&id)
        };
        state.guilds.values().any(known) || state.direct.values().any(|channel| *channel == id)
    }

    /// The name of a channel or thread, without the `#`.
    pub fn channel_name(&self, id: i64) -> Option<String> {
        let state = self.read();
        let named = |guild: &Arc<Guild>| {
            let found = guild.channels.get(&id).or_else(|| guild.threads.get(&id));
            found.map(|channel| channel.name.clone())
        };
        state.guilds.values().find_map(named)
    }

    pub fn direct_channel(&self, user_id: i64) -> Option<i64> {
        self.read().direct.get(&user_id).copied()
    }

    pub fn remember_direct_channel(&self, user_id: i64, channel_id: i64) {
        self.write().direct.insert(user_id, channel_id);
    }

    /// A message of a channel's history, placed as a live one would be.
    pub(super) fn place_message(&self, data: MessageData) -> ChatMessage {
        self.read().message(data)
    }

    /// Takes one dispatch in and says what happened.
    pub fn apply(&self, kind: &str, data: &Value) -> Vec<Event> {
        let mut state = self.write();
        match state.apply(kind, data) {
            Ok(events) => events,
            Err(error) => {
                state.distrust(kind, data, &error);
                Vec::new()
            }
        }
    }
}

impl State {
    fn apply(&mut self, kind: &str, data: &Value) -> Applied {
        match kind {
            "READY" => self.ready(data),
            "GUILD_CREATE" => self.guild_create(data),
            "GUILD_UPDATE" => self.guild_update(data),
            "GUILD_DELETE" => self.guild_delete(data),
            _ if kind.starts_with("GUILD_") => self.apply_to_guild(kind, data),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "CHANNEL_DELETE" => self.channel(kind, data),
            _ if kind.starts_with("THREAD_") => self.apply_to_guild(kind, data),
            _ if kind.starts_with("MESSAGE_") => self.apply_message(kind, data),
            _ => Ok(Vec::new()),
        }
    }

    /// Something that decides permissions could not be read, so the guild it was about has none.
    fn distrust(&mut self, kind: &str, data: &Value, error: &serde_json::Error) {
        // serde_json's message names the field and what was expected, never a value longer than a
        // number or a short text; the payload itself is not logged.
        tracing::error!(kind, category = ?error.classify(), "discord.event_unreadable");
        if kind.starts_with("MESSAGE_") || kind == "READY" {
            return;
        }
        let named = if matches!(kind, "GUILD_CREATE" | "GUILD_UPDATE") {
            read::<Id>(data).ok().map(|guild| guild.id)
        } else {
            read::<InGuild>(data).ok().and_then(|event| event.guild_id)
        };
        for (id, guild) in &mut self.guilds {
            if named.is_none_or(|named| named == *id) {
                Arc::make_mut(guild).unavailable = true;
            }
        }
    }

    // --- the session and its guilds -----------------------------------------------

    fn ready(&mut self, data: &Value) -> Applied {
        *self = Self::default();
        let ready: ReadyData = read(data)?;
        self.me = Some(ready.user);
        self.guilds = ready
            .guilds
            .into_iter()
            .map(|Id { id }| {
                let guild = Guild {
                    id,
                    unavailable: true,
                    ..Guild::default()
                };
                (id, Arc::new(guild))
            })
            .collect();
        Ok(Vec::new())
    }

    fn guild_create(&mut self, data: &Value) -> Applied {
        let payload: GuildData = read(data)?;
        if payload.unavailable == Some(true) {
            return Ok(Vec::new());
        }
        let members = payload.members.into_iter().filter_map(MemberData::member);
        let mut guild = Guild {
            id: payload.id,
            name: payload.name,
            owner_id: payload.owner_id,
            unavailable: false,
            members_complete: false,
            member_count: payload.member_count,
            roles: by_id(payload.roles, |role| role.id),
            channels: by_id(payload.channels, |channel| channel.id),
            threads: by_id(payload.threads, |thread| thread.id),
            members: members.map(|member| (member.user.id, member)).collect(),
        };
        guild.settle_members();
        self.guilds.insert(guild.id, Arc::new(guild));
        Ok(Vec::new())
    }

    fn guild_update(&mut self, data: &Value) -> Applied {
        let payload: GuildData = read(data)?;
        if let Some(guild) = self.guilds.get_mut(&payload.id) {
            let guild = Arc::make_mut(guild);
            guild.name = payload.name;
            guild.owner_id = payload.owner_id;
            // Only a whole new guild ends it: after an event that could not be read, the channels may
            // still be out of date.
            guild.unavailable |= payload.unavailable.unwrap_or_default();
            guild.member_count = payload.member_count.or(guild.member_count);
            guild.roles = by_id(payload.roles, |role| role.id);
        }
        Ok(Vec::new())
    }

    fn guild_delete(&mut self, data: &Value) -> Applied {
        let payload: GuildData = read(data)?;
        if payload.unavailable == Some(true) {
            if let Some(guild) = self.guilds.get_mut(&payload.id) {
                Arc::make_mut(guild).unavailable = true;
            }
            return Ok(Vec::new());
        }
        self.guilds.remove(&payload.id);
        self.messages
            .retain(|message| message.guild_id != Some(payload.id));
        Ok(Vec::new())
    }

    fn apply_to_guild(&mut self, kind: &str, data: &Value) -> Applied {
        let InGuild { guild_id } = read(data)?;
        let Some(guild) = guild_id.and_then(|id| self.guilds.get_mut(&id)) else {
            return Ok(Vec::new());
        };
        let guild = Arc::make_mut(guild);
        let event = match kind {
            "GUILD_MEMBER_ADD" => guild.member_added(data)?,
            "GUILD_MEMBER_REMOVE" => guild.member_removed(data)?,
            "GUILD_MEMBER_UPDATE" => guild.member_updated(data)?,
            "GUILD_MEMBERS_CHUNK" => guild.members_arrived(data)?,
            "GUILD_ROLE_CREATE" => guild.role_created(data)?,
            "GUILD_ROLE_UPDATE" => guild.role_updated(data)?,
            "GUILD_ROLE_DELETE" => guild.role_deleted(data)?,
            "THREAD_CREATE" => guild.thread_created(data)?,
            "THREAD_UPDATE" => guild.thread_updated(data)?,
            "THREAD_DELETE" => guild.thread_deleted(data)?,
            "THREAD_LIST_SYNC" => guild.threads_listed(data)?,
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn channel(&mut self, kind: &str, data: &Value) -> Applied {
        let channel: Channel = read(data)?;
        if channel.kind == DIRECT_CHANNEL {
            let direct: DirectChannel = read(data)?;
            if let ([person], "CHANNEL_CREATE") = (direct.recipients.as_slice(), kind) {
                self.direct.insert(person.id, direct.id);
            }
            return Ok(Vec::new());
        }
        let InGuild { guild_id } = read(data)?;
        let Some(guild) = guild_id.and_then(|id| self.guilds.get_mut(&id)) else {
            return Ok(Vec::new());
        };
        let guild = Arc::make_mut(guild);
        let known = guild.channels.contains_key(&channel.id);
        match kind {
            "CHANNEL_CREATE" => {
                guild.channels.insert(channel.id, channel);
            }
            "CHANNEL_UPDATE" if known => {
                guild.channels.insert(channel.id, channel);
                return Ok(vec![Event::ChannelUpdated]);
            }
            "CHANNEL_DELETE" => {
                guild.channels.remove(&channel.id);
                guild
                    .threads
                    .retain(|_, thread| thread.parent_id != Some(channel.id));
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    // --- messages ------------------------------------------------------------------

    fn apply_message(&mut self, kind: &str, data: &Value) -> Applied {
        Ok(match kind {
            "MESSAGE_CREATE" => vec![self.message_created(read(data)?)],
            "MESSAGE_UPDATE" => self.message_updated(read(data)?),
            "MESSAGE_DELETE" => self.message_deleted(&read(data)?),
            "MESSAGE_DELETE_BULK" => {
                let bulk: BulkDeleted = read(data)?;
                self.messages
                    .retain(|message| !bulk.ids.contains(&message.id));
                vec![Event::BulkDeleted {
                    message_ids: bulk.ids,
                    channel_id: bulk.channel_id,
                }]
            }
            "MESSAGE_REACTION_ADD" => vec![Event::ReactionAdded(reaction(data)?)],
            "MESSAGE_REACTION_REMOVE" => vec![Event::ReactionRemoved(reaction(data)?)],
            _ => Vec::new(),
        })
    }

    fn message(&self, data: MessageData) -> ChatMessage {
        let holds = |guild: &&Arc<Guild>| {
            let id = data.channel_id;
            guild.channels.contains_key(&id) || guild.threads.contains_key(&id)
        };
        // History does not say which guild it is from.
        let guild = match data.guild_id {
            Some(id) => self.guilds.get(&id),
            None => self.guilds.values().find(holds),
        };
        let place = guild.map_or_else(
            || Place::unknown(data.channel_id),
            |guild| guild.place(data.channel_id),
        );
        let said_as = data
            .member
            .as_ref()
            .map(|member| member.nick.clone().flatten());
        let nick = said_as.unwrap_or_else(|| {
            let member = guild.and_then(|guild| guild.members.get(&data.author.id));
            member.and_then(|member| member.nick.clone())
        });
        let guild_id = data.guild_id.or(guild.map(|guild| guild.id));
        data.message(place, guild_id, nick)
    }

    fn message_created(&mut self, data: MessageData) -> Event {
        let message = self.message(data);
        self.messages.push_back(message.clone());
        if self.messages.len() > MESSAGES_KEPT {
            self.messages.pop_front();
        }
        Event::Message(message)
    }

    fn message_updated(&mut self, data: MessageData) -> Vec<Event> {
        let after = self.message(data);
        let cached = self
            .messages
            .iter_mut()
            .find(|message| message.id == after.id);
        let before = cached.map(|message| std::mem::replace(message, after.clone()).content);
        let mut events = vec![Event::AnyMessageEdited {
            after: after.clone(),
            before: before.clone(),
        }];
        events.extend(before.map(|_| Event::MessageEdited(after)));
        events
    }

    fn message_deleted(&mut self, deleted: &Deleted) -> Vec<Event> {
        let cached = self
            .messages
            .iter()
            .position(|message| message.id == deleted.id);
        let mut events = vec![Event::AnyMessageDeleted {
            message_id: deleted.id,
            channel_id: deleted.channel_id,
        }];
        let cached = cached.and_then(|at| self.messages.remove(at));
        events.extend(cached.map(Event::MessageDeleted));
        events
    }
}

impl Guild {
    fn member_added(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let Some(member) = read::<MemberData>(data)?.member() else {
            return Ok(None);
        };
        let id = member.user.id;
        if self.members.contains_key(&id) {
            return Ok(None);
        }
        self.members.insert(id, member);
        self.member_count = self.member_count.map(|count| count + 1);
        Ok(Some(Event::MemberJoined(id)))
    }

    fn member_removed(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let MemberGone { user } = read(data)?;
        self.member_count = self.member_count.map(|count| count.saturating_sub(1));
        Ok(self
            .members
            .remove(&user.id)
            .map(|_| Event::MemberLeft(user.id)))
    }

    fn member_updated(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let payload: MemberData = read(data)?;
        let same_nick = payload.nick.is_none();
        let Some(mut member) = payload.member() else {
            return Ok(None);
        };
        let id = member.user.id;
        let known = self.members.get(&id);
        if let (Some(known), true) = (known, same_nick) {
            member.nick.clone_from(&known.nick);
        }
        let event = known.map(|_| Event::MemberUpdated(id));
        self.members.insert(id, member);
        Ok(event)
    }

    fn members_arrived(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let chunk: MembersChunk = read(data)?;
        for member in chunk.members.into_iter().filter_map(MemberData::member) {
            self.members.insert(member.user.id, member);
        }
        self.members_complete |= chunk.chunk_count == Some(chunk.chunk_index + 1);
        Ok(None)
    }

    fn role_created(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let RoleData { role } = read(data)?;
        self.roles.insert(role.id, role);
        Ok(None)
    }

    fn role_updated(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let RoleData { role } = read(data)?;
        let Some(known) = self.roles.get_mut(&role.id) else {
            return Ok(None);
        };
        *known = role;
        Ok(Some(Event::RoleUpdated))
    }

    fn role_deleted(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let RoleId { role_id } = read(data)?;
        Ok(self.roles.remove(&role_id).map(|_| Event::RoleDeleted))
    }

    fn thread_created(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let thread: Channel = read(data)?;
        self.threads.insert(thread.id, thread);
        Ok(None)
    }

    fn thread_updated(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let payload: ThreadData = read(data)?;
        if payload.thread_metadata.archived {
            self.threads.remove(&payload.thread.id);
        } else {
            self.threads.insert(payload.thread.id, payload.thread);
        }
        Ok(None)
    }

    fn thread_deleted(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let Id { id } = read(data)?;
        self.threads.remove(&id);
        Ok(None)
    }

    fn threads_listed(&mut self, data: &Value) -> Result<Option<Event>, serde_json::Error> {
        let listed: ThreadsData = read(data)?;
        self.threads.retain(|_, thread| {
            let of = |channels: &BTreeSet<i64>| {
                thread.parent_id.is_some_and(|id| channels.contains(&id))
            };
            listed
                .channel_ids
                .as_ref()
                .is_some_and(|channels| !of(channels))
        });
        self.threads
            .extend(listed.threads.into_iter().map(|thread| (thread.id, thread)));
        Ok(None)
    }
}

fn by_id<T>(items: Vec<T>, id: impl Fn(&T) -> i64) -> BTreeMap<i64, T> {
    items.into_iter().map(|item| (id(&item), item)).collect()
}

fn reaction(data: &Value) -> Result<Reaction, serde_json::Error> {
    let payload: ReactionData = read(data)?;
    Ok(Reaction {
        message_id: payload.message_id,
        user_id: payload.user_id,
        emoji: Emoji {
            id: payload.emoji.id,
            name: payload.emoji.name,
        },
    })
}
