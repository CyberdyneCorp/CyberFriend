//! The asker's own Discord profile, read from the gateway cache.
//!
//! It reads the member the permission resolver reads, through the same guild provider, so the
//! profile a prompt sees and the access a retrieval runs under have one source. Roles appear here
//! only by name, as something the model may use to resolve "my team".
//!
//! The lookup is for one person, and the only person anyone passes is the asker. There is no method
//! that takes a guild and returns many profiles: describing a colleague from their roles is excluded
//! by design rather than left to a prompt to decline.
use async_trait::async_trait;
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::answers::{AskerProfile, AskerProfileResolver},
    pytext,
};

use super::{
    acl::{GuildProvider, PLATFORM},
    cache::Guild,
    model::Member,
};

/// Discord caps nicknames at 32 and role names at 100 characters. A backstop that bounds how much
/// attacker-typed text one profile can put in a prompt.
const MAX_NAME_CHARS: usize = 100;
/// The highest roles are kept, as the most descriptive.
const MAX_ROLES: usize = 20;

fn text(value: &str) -> Option<String> {
    let stripped = pytext::strip(value);
    (!stripped.is_empty()).then(|| pytext::head(stripped, MAX_NAME_CHARS).to_owned())
}

/// Highest first, without @everyone: it is the role whose id is the guild's, every member holds it,
/// and it says nothing about the asker.
fn role_names(guild: &Guild, member: &Member) -> Vec<String> {
    let roles = guild.roles_of(member).into_iter().rev();
    let own = roles.filter(|role| role.id != guild.id);
    own.filter_map(|role| text(&role.name))
        .take(MAX_ROLES)
        .collect()
}

/// Resolves one person's own profile from the cached guild member.
pub struct DiscordProfileResolver {
    guild: GuildProvider,
}

impl DiscordProfileResolver {
    pub fn new(guild: GuildProvider) -> Self {
        Self { guild }
    }
}

#[async_trait]
impl AskerProfileResolver for DiscordProfileResolver {
    async fn resolve_profile(&self, person: &PersonRef) -> Option<AskerProfile> {
        let guild = (self.guild)().filter(|_| person.platform == PLATFORM)?;
        let id = person.platform_user_id;
        // The second check is cheap insurance for the invariant this module exists under: the
        // profile returned is the person asked about.
        let Some(member) = guild.members.get(&id).filter(|member| member.user.id == id) else {
            tracing::info!(user_id = id, "profile.member_unresolved");
            return None;
        };
        let nickname = member.nick.as_deref().and_then(text);
        let global = member.user.global_name.as_deref().and_then(text);
        let display_name = global
            .or_else(|| text(&member.user.name))
            .or_else(|| nickname.clone())?;
        Some(AskerProfile {
            person: person.clone(),
            display_name,
            nickname,
            role_names: role_names(&guild, member),
        })
    }
}
