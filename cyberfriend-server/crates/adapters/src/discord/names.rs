//! Names the people the corpus only knows by account id.
//!
//! Messages imported before the author's name was stored with them left people called
//! "907306713009492040": a citation shows the number, and a question by name finds nobody. Their
//! messages are never captured again, so nothing else would fix the row.
//!
//! Run once, when the gateway first connects. The member cache answers for anyone still in the
//! server, Discord's user lookup for people who left. A person neither can name keeps the id, and is
//! tried again at the next start.
use async_trait::async_trait;
use cyberfriend_core::{domain::identity::PersonRef, ports::store::Store};
use cyberfriend_postgres::postgres::PostgresStore;

use super::{
    client::Client,
    model::{Author, User},
    rest::Rest,
    source::display_name,
};

/// A bound on one run's user lookups, which Discord rate-limits.
pub const MAX_NAMED_PER_RUN: usize = 500;

/// The two store methods naming needs.
#[async_trait]
pub trait PeopleNames: Send + Sync {
    async fn unnamed_people(&self, limit: usize) -> anyhow::Result<Vec<PersonRef>>;

    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64>;
}

#[async_trait]
impl PeopleNames for PostgresStore {
    async fn unnamed_people(&self, limit: usize) -> anyhow::Result<Vec<PersonRef>> {
        Self::unnamed_people(self, limit).await
    }

    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64> {
        Store::resolve_person(self, person, display_name).await
    }
}

/// The slice of the connection naming reads.
#[async_trait]
pub trait UserDirectory: Send + Sync {
    /// Somebody still in the guild.
    fn member(&self, guild_id: i64, user_id: i64) -> Option<Author>;

    async fn fetch_user(&self, user_id: i64) -> Rest<User>;
}

#[async_trait]
impl UserDirectory for Client {
    fn member(&self, guild_id: i64, user_id: i64) -> Option<Author> {
        let guild = self.guild(guild_id)?;
        let member = guild.members.get(&user_id)?;
        Some(Author {
            user: member.user.clone(),
            nick: member.nick.clone(),
        })
    }

    async fn fetch_user(&self, user_id: i64) -> Rest<User> {
        self.outbox().fetch_user(user_id).await
    }
}

async fn name_of(client: &dyn UserDirectory, guild_id: i64, user_id: i64) -> Rest<String> {
    if let Some(member) = client.member(guild_id, user_id) {
        return Ok(display_name(&member));
    }
    match client.fetch_user(user_id).await {
        Ok(user) => Ok(display_name(&Author { user, nick: None })),
        // Not found for a deleted account included.
        Err(error) if error.is_refusal() => Ok(String::new()),
        Err(error) => Err(error),
    }
}

async fn name_each(
    client: &dyn UserDirectory,
    store: &dyn PeopleNames,
    guild_id: i64,
    limit: usize,
    named: &mut usize,
) -> anyhow::Result<()> {
    for person in store.unnamed_people(limit).await? {
        let name = name_of(client, guild_id, person.platform_user_id).await?;
        if !name.is_empty() {
            store.resolve_person(&person, &name).await?;
            *named += 1;
        }
    }
    Ok(())
}

/// Gives every person stored under their account id a name; how many got one.
///
/// Never fails: a failure here leaves citations showing ids, which is how they were before, and is
/// no reason to stop ingesting.
pub async fn name_people(
    client: &dyn UserDirectory,
    store: &dyn PeopleNames,
    guild_id: i64,
    limit: usize,
) -> usize {
    let mut named = 0;
    if let Err(error) = name_each(client, store, guild_id, limit, &mut named).await {
        tracing::warn!(named, ?error, "ingest.naming_failed");
    }
    tracing::info!(named, "ingest.people_named");
    named
}
