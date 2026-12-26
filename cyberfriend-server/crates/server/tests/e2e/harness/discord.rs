//! The guild every scenario happens in, and what Discord offers people there.
use std::{collections::BTreeSet, ops::Deref};

use chrono::{DateTime, Utc};
use cyberfriend_adapters::discord::client::{Connection, full_intents};
use serde_json::{Map, Value, json};

use crate::discord_wire::{
    APP_ID, BOT_ID, DiscordWire, READ, SEND_MESSAGES, TOKEN, guild, member, message, role,
    role_overwrite, text_channel, user,
};

pub const GUILD_ID: i64 = 7;
/// Everybody reads it.
pub const GENERAL: i64 = 100;
/// Only [`LEAD`] reads it.
pub const LEADERSHIP: i64 = 300;
/// The one role there is besides everyone's.
pub const LEAD: i64 = 50;

const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
const IS_VOICE_MESSAGE: u64 = 1 << 13;

// Discord's interaction contexts. A global command that names none can be used in every one, and a
// command of a guild shows up in that guild alone. This model of what Discord lists is written by
// hand, so what is registered is compared with a snapshot too.
const IN_GUILD: u64 = 0;
const IN_BOT_DM: u64 = 1;

/// Somebody in the guild.
#[derive(Clone, Debug)]
pub struct Person {
    pub id: i64,
    pub name: String,
}

pub struct Discord(DiscordWire);

impl Deref for Discord {
    type Target = DiscordWire;

    fn deref(&self) -> &DiscordWire {
        &self.0
    }
}

pub fn layout() -> Value {
    let channels = [
        text_channel(GENERAL, "general", &[]),
        text_channel(
            LEADERSHIP,
            "leadership",
            &[
                role_overwrite(GUILD_ID, 0, READ),
                role_overwrite(LEAD, READ, 0),
            ],
        ),
    ];
    guild(
        GUILD_ID,
        READ | SEND_MESSAGES,
        &[role(LEAD, "lead", 0, 1)],
        &channels,
        &[],
    )
}

/// A snowflake minted at `at`, for a message is dated by its id. `number` tells apart two of one
/// moment.
pub fn snowflake_at(at: DateTime<Utc>, number: i64) -> i64 {
    ((at.timestamp_millis() - DISCORD_EPOCH_MS) << 22) | (number & 0x3f_ffff)
}

/// A recorded voice note or an uploaded audio file.
pub fn attachment(url: &str, duration: Option<f64>) -> Value {
    json!({"id": "1", "filename": "voice-message.ogg", "content_type": "audio/ogg", "size": 48_000,
           "url": url, "proxy_url": url, "duration_secs": duration, "waveform": "AAAA"})
}

impl Discord {
    pub async fn start() -> Self {
        let wire = DiscordWire::start(&[layout()]).await;
        wire.close_connections();
        Self(wire)
    }

    pub fn connection(&self) -> Connection {
        Connection {
            rest_url: self.rest_url(),
            gateway_url: Some(self.gateway_url()),
            ..Connection::new(TOKEN, full_intents())
        }
    }

    // --- people ---------------------------------------------------------------------------

    /// Somebody joins, with these roles.
    pub fn join(&self, name: &str, roles: &[i64]) -> Person {
        let id = self.new_id();
        self.knows_user(id, name);
        let person = Person {
            id,
            name: name.to_owned(),
        };
        self.dispatch("GUILD_MEMBER_ADD", member_event(&person, roles));
        person
    }

    /// Somebody holds exactly these roles from now on.
    pub fn set_roles(&self, person: &Person, roles: &[i64]) {
        self.dispatch("GUILD_MEMBER_UPDATE", member_event(person, roles));
    }

    pub fn is_direct(&self, channel_id: i64) -> bool {
        ![GENERAL, LEADERSHIP].contains(&channel_id)
    }

    // --- messages -------------------------------------------------------------------------

    /// A voice message, or with `recorded` false an audio file somebody uploaded. In a channel it
    /// mentions the bot, as a voice reply to it does.
    pub fn voice_message(&self, by: &Person, place: Option<i64>, files: &[Value], recorded: bool) {
        let channel_id = place.unwrap_or_else(|| self.direct_channel(by.id));
        let content = place.map_or_else(String::new, |_| format!("<@{BOT_ID}>"));
        let mut said = message(self.new_id(), channel_id, &user(by.id, &by.name), &content);
        said["attachments"] = json!(files);
        said["flags"] = json!(if recorded { IS_VOICE_MESSAGE } else { 0 });
        if place.is_some() {
            said["guild_id"] = json!(GUILD_ID.to_string());
            said["mentions"] = json!([user(BOT_ID, "cyberfriend")]);
        }
        self.dispatch("MESSAGE_CREATE", said);
    }

    /// What somebody says in a channel at `at`, not to the bot. The caller sends it.
    pub fn chatter(
        &self,
        by: &Person,
        channel_id: i64,
        content: &str,
        mentions: &[&Person],
        at: DateTime<Utc>,
    ) -> Value {
        let id = snowflake_at(at, self.new_id());
        let mut said = message(id, channel_id, &user(by.id, &by.name), content);
        said["timestamp"] = json!(at.to_rfc3339());
        said["guild_id"] = json!(GUILD_ID.to_string());
        let mentioned = mentions.iter().map(|person| user(person.id, &person.name));
        said["mentions"] = mentioned.collect();
        said
    }

    // --- commands --------------------------------------------------------------------------

    fn registered(&self, path: &str) -> Vec<Value> {
        let mut requests = self.requests().into_iter().rev();
        let last = requests.find(|request| request.method == "PUT" && request.path == path);
        last.map_or_else(Vec::new, |request| request.body.as_array().unwrap().clone())
    }

    /// The commands registered for everywhere, as Discord received them.
    pub fn global_commands(&self) -> Vec<Value> {
        self.registered(&format!("/applications/{APP_ID}/commands"))
    }

    /// The commands registered for the guild.
    pub fn guild_commands(&self) -> Vec<Value> {
        self.registered(&format!(
            "/applications/{APP_ID}/guilds/{GUILD_ID}/commands"
        ))
    }

    fn listed(&self, direct: bool) -> Vec<Value> {
        let context = if direct { IN_BOT_DM } else { IN_GUILD };
        let holds = |list: &Value, wanted: u64| {
            let list = list.as_array().filter(|list| !list.is_empty());
            list.is_none_or(|list| list.contains(&json!(wanted)))
        };
        // Only installed in a guild, as it is by default.
        let mut listed = self.global_commands();
        listed.retain(|c| holds(&c["contexts"], context) && holds(&c["integration_types"], 0));
        if !direct {
            listed.extend(self.guild_commands());
        }
        listed
    }

    /// The names Discord lists in a direct message with the bot, or in the guild.
    pub fn offered(&self, direct: bool) -> BTreeSet<String> {
        names(&self.listed(direct))
    }

    /// What Discord sends for a command typed as `name` ("alert list"), typed as it was registered.
    /// `None` where it is not offered.
    pub fn invocation(&self, name: &str, options: &Value, direct: bool) -> Option<Value> {
        let (top, sub) = name
            .split_once(' ')
            .map_or((name, None), |(top, sub)| (top, Some(sub)));
        let listed = self.listed(direct);
        let definition = listed.iter().find(|command| command["name"] == top)?;
        let options = match sub {
            None => typed(definition, options),
            Some(sub) => {
                let child = option(definition, sub);
                json!([{"name": sub, "type": child["type"], "options": typed(child, options)}])
            }
        };
        let id = self.new_id().to_string();
        Some(json!({"id": id, "name": top, "type": 1, "options": options}))
    }
}

pub fn names(commands: &[Value]) -> BTreeSet<String> {
    let names = commands
        .iter()
        .map(|command| command["name"].as_str().unwrap());
    names.map(str::to_owned).collect()
}

fn member_event(person: &Person, roles: &[i64]) -> Value {
    let mut event = member(person.id, &person.name, roles);
    event["guild_id"] = json!(GUILD_ID.to_string());
    event
}

fn option<'a>(definition: &'a Value, name: &str) -> &'a Value {
    let mut options = definition["options"].as_array().into_iter().flatten();
    let found = options.find(|option| option["name"] == name);
    found.unwrap_or_else(|| panic!("/{} has no option {name:?}", definition["name"]))
}

fn typed(definition: &Value, given: &Value) -> Value {
    let none = Map::new();
    let given = given.as_object().unwrap_or(&none).iter();
    given
        .map(|(name, value)| json!({"name": name, "type": option(definition, name)["type"], "value": value}))
        .collect()
}
