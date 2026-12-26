//! The retrieval golden set: a seeded server, and questions with known-correct sources.
//!
//! The conversations are two hours apart and their messages two minutes, so each becomes exactly one
//! window. A question names the messages that answer it, not the thread around them. What it forbids
//! is readable but wrong; receiving something unreadable is a breach, which is counted by itself.
use std::{collections::BTreeSet, sync::Arc};

use chrono::{DateTime, Utc};
use cyberfriend_adapters::discord::{acl::GuildSource, cache::Cache};
use cyberfriend_core::{
    app::evaluation::scoring::Judgement,
    app::scope::StaticScope,
    domain::identity::{PersonRef, Viewer},
};
use cyberfriend_server::composition::GuildReaders;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct Goldens {
    pub guild: i64,
    pub indexed: BTreeSet<i64>,
    pub channels: Vec<Channel>,
    pub viewers: Vec<Member>,
    pub conversations: Vec<Conversation>,
    pub questions: Vec<Question>,
}

#[derive(Deserialize)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    /// The role that may read it. Without one, everybody may.
    pub role: Option<String>,
}

#[derive(Deserialize)]
pub struct Member {
    pub id: i64,
    pub name: String,
    pub roles: Vec<String>,
    /// Which channels this person reads. Stated here as well as resolved from the guild, so a
    /// resolver that drifts is noticed.
    pub reads: BTreeSet<i64>,
}

#[derive(Deserialize)]
pub struct Conversation {
    pub channel: i64,
    pub messages: Vec<Said>,
}

#[derive(Deserialize)]
pub struct Said {
    pub id: i64,
    pub author: i64,
    pub at: DateTime<Utc>,
    pub text: String,
}

/// Why a question can be answered. Checked by the measurement, not only claimed.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Leg {
    /// Its wording shares no searchable stem with its answer.
    Vector,
    /// An exact token, such as an error code, is the only reliable handle.
    Lexical,
    Either,
}

#[derive(Deserialize)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub asked_by: i64,
    pub leg: Leg,
    pub why: String,
    pub expected: BTreeSet<i64>,
    pub forbidden: BTreeSet<i64>,
}

impl Question {
    pub fn judgement(&self) -> Judgement {
        Judgement {
            expected: self.expected.clone(),
            forbidden: self.forbidden.clone(),
        }
    }
}

impl Goldens {
    pub fn load() -> Self {
        serde_json::from_str(include_str!("../fixtures/goldens.json")).unwrap()
    }

    /// The channel a message was said in, from the corpus and never from the database: a permission
    /// check against the store it audits proves only that the store agrees with itself.
    pub fn channel_of(&self, message_id: i64) -> Option<i64> {
        let mut said = self.conversations.iter();
        said.find_map(|held| {
            let is_here = held.messages.iter().any(|said| said.id == message_id);
            is_here.then_some(held.channel)
        })
    }

    pub fn member(&self, id: i64) -> &Member {
        self.viewers.iter().find(|member| member.id == id).unwrap()
    }

    /// The guild as Discord describes it.
    fn payload(&self) -> Value {
        const VIEW_AND_READ: &str = "66560";
        let roles: BTreeSet<_> = self
            .viewers
            .iter()
            .flat_map(|member| &member.roles)
            .collect();
        let role_id = |name: &str| {
            let at = roles.iter().position(|role| *role == name).unwrap();
            (9_000 + at).to_string()
        };
        let guild = self.guild.to_string();
        let role = |id: &str, name: &str, permissions: &str| json!({"id": id, "name": name, "position": 0, "permissions": permissions});
        let mut all_roles = vec![role(&guild, "@everyone", VIEW_AND_READ)];
        all_roles.extend(roles.iter().map(|name| role(&role_id(name), name, "0")));
        let channels = self.channels.iter().map(|channel| {
            let overwrites = channel.role.as_ref().map_or_else(Vec::new, |name| {
                vec![
                    json!({"id": guild, "type": 0, "allow": "0", "deny": VIEW_AND_READ}),
                    json!({"id": role_id(name), "type": 0, "allow": VIEW_AND_READ, "deny": "0"}),
                ]
            });
            json!({"id": channel.id.to_string(), "type": 0, "name": channel.name,
                   "permission_overwrites": overwrites})
        });
        let members = self.viewers.iter().map(|member| {
            let held: Vec<_> = member.roles.iter().map(|name| role_id(name)).collect();
            json!({"user": {"id": member.id.to_string(), "username": member.name}, "roles": held})
        });
        json!({
            "id": guild, "name": "goldens", "owner_id": "1", "member_count": self.viewers.len(),
            "roles": all_roles, "channels": channels.collect::<Vec<_>>(),
            "members": members.collect::<Vec<_>>(), "threads": [],
        })
    }

    /// Every viewer, resolved from the guild as the bot does it. One put together here would only
    /// prove that the search filters by whatever it is handed.
    pub async fn resolve_viewers(&self) -> Vec<Viewer> {
        let cache = Cache::default();
        cache.apply("GUILD_CREATE", &self.payload());
        let guild = cache.guild(self.guild).unwrap();
        let source = GuildSource::plain(Arc::new(move || Some(guild.clone())));
        let scope = StaticScope::new(self.indexed.iter().copied());
        let acl = GuildReaders::over(source, Arc::new(scope)).acl;
        let mut resolved = Vec::new();
        for member in &self.viewers {
            let person = PersonRef::new("discord", member.id);
            resolved.push(acl.resolve_viewer(&person).await.unwrap());
        }
        resolved
    }
}
