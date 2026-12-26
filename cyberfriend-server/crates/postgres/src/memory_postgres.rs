//! Implements [`MemoryStore`].
//!
//! The one decision made here is how a set of [`ChannelRef`]s becomes the array the permission
//! predicate compares, and it fails closed: a channel of a platform other than the conversation's
//! cannot be compared with a readable set of platform channel ids, so a turn claiming one is
//! refused rather than stored with a provenance that would mean something else.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::{ChannelRef, Channels, PersonRef, Viewer},
    ports::memory::{
        ConversationLocation, MemoryPurge, MemoryStore, Recollection, RememberedSummary,
        RememberedTurn,
    },
};
use sqlx::{FromRow, PgConnection, PgPool, Postgres, postgres::PgArguments, query::Query};

use crate::{
    memory_sql,
    retention_sql::{CREATE_PERSON, LINK_PLATFORM_ID, PERSON_BY_PLATFORM_ID},
};

/// A turn's source channels cannot be checked against a readable set.
#[derive(Debug, thiserror::Error)]
#[error(
    "source channels {channels:?} are not on {platform:?}; their readability cannot be \
     re-checked, so the turn is not stored"
)]
pub struct UnverifiableProvenance {
    pub channels: Vec<String>,
    pub platform: String,
}

/// Provenance as the ids a viewer's readable set is bound as, with the platform implied.
///
/// A foreign-platform channel id could coincide with a readable one and pass a check it has nothing
/// to do with.
fn source_channel_ids(
    location: &ConversationLocation,
    channels: &Channels,
) -> Result<Vec<i64>, UnverifiableProvenance> {
    let foreign = channels.iter().filter(|c| c.platform != location.platform);
    let mut foreign: Vec<_> = foreign.map(ToString::to_string).collect();
    if foreign.is_empty() {
        return Ok(channels.iter().map(|c| c.platform_channel_id).collect());
    }
    foreign.sort();
    Err(UnverifiableProvenance {
        channels: foreign,
        platform: location.platform.clone(),
    })
}

/// The inverse of [`source_channel_ids`]: stored ids are the location's platform's.
fn recalled_channels(location: &ConversationLocation, ids: Vec<i64>) -> Channels {
    ids.into_iter()
        .map(|id| ChannelRef::new(&location.platform, id))
        .collect()
}

/// The person's row id, creating the person if unseen: the asker may never have posted a message.
///
/// Re-reads after linking. A concurrent first write can leave the row created here unlinked; the id
/// that counts is whichever one the mapping holds.
pub async fn person_id(connection: &mut PgConnection, person: &PersonRef) -> sqlx::Result<i64> {
    if let Some(id) = existing_person_id(connection, person).await? {
        return Ok(id);
    }
    let created: i64 = sqlx::query_scalar(CREATE_PERSON)
        .bind(person.platform_user_id.to_string())
        .fetch_one(&mut *connection)
        .await?;
    sqlx::query(LINK_PLATFORM_ID)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .bind(created)
        .execute(&mut *connection)
        .await?;
    existing_person_id(connection, person)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// The person's row id, if anything has seen them yet. Never writes.
pub async fn existing_person_id(
    connection: &mut PgConnection,
    person: &PersonRef,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(PERSON_BY_PLATFORM_ID)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .fetch_optional(connection)
        .await
}

#[derive(FromRow)]
struct TurnRow {
    id: i64,
    question: String,
    answer: String,
    created_at: DateTime<Utc>,
    channel_ids: Vec<i64>,
}

#[derive(FromRow)]
struct SummaryRow {
    text: String,
    through_turn_id: i64,
    created_at: DateTime<Utc>,
    covered_channel_ids: Vec<i64>,
}

type Statement<'q> = Query<'q, Postgres, PgArguments>;

/// A `/forget` statement with the person bound, and the location when it is limited to one.
fn forget_statement<'q>(
    statement: Statement<'q>,
    person: &'q PersonRef,
    location: Option<&'q ConversationLocation>,
) -> Statement<'q> {
    let statement = statement
        .bind(&person.platform)
        .bind(person.platform_user_id);
    match location {
        None => statement,
        Some(location) => statement
            .bind(location.direct)
            .bind(&location.platform)
            .bind(location.platform_location_id),
    }
}

pub struct PostgresMemoryStore {
    pool: PgPool,
}

impl PostgresMemoryStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl MemoryStore for PostgresMemoryStore {
    async fn record_turn(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        question: &str,
        answer: &str,
        source_channels: &Channels,
    ) -> anyhow::Result<bool> {
        let channel_ids = source_channel_ids(location, source_channels)?;
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person).await?;
        let stored: Option<i64> = sqlx::query_scalar(memory_sql::INSERT_TURN)
            .bind(person_id)
            .bind(&location.platform)
            .bind(location.platform_location_id)
            .bind(location.direct)
            .bind(question)
            .bind(answer)
            .bind(channel_ids)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        if stored.is_none() {
            // Not an error: the question was answered, it is just not remembered.
            tracing::info!(person = %person, reason = "opted_out", "memory.turn_not_stored");
        }
        Ok(stored.is_some())
    }

    async fn recall(
        &self,
        viewer: &Viewer,
        location: &ConversationLocation,
        turn_limit: usize,
    ) -> anyhow::Result<Recollection> {
        if turn_limit == 0 {
            return Ok(Recollection::default());
        }
        let channel_ids = crate::sql::channel_ids(viewer);
        // One transaction, as both reads describe one conversation.
        let mut tx = self.pool.begin().await?;
        let summaries: Vec<SummaryRow> = sqlx::query_as(memory_sql::RECALL_SUMMARIES)
            .bind(&viewer.person.platform)
            .bind(viewer.person.platform_user_id)
            .bind(location.direct)
            .bind(&location.platform)
            .bind(location.platform_location_id)
            .bind(&channel_ids)
            .fetch_all(&mut *tx)
            .await?;
        let turns: Vec<TurnRow> = sqlx::query_as(memory_sql::RECALL_TURNS)
            .bind(&viewer.person.platform)
            .bind(viewer.person.platform_user_id)
            .bind(location.direct)
            .bind(&location.platform)
            .bind(location.platform_location_id)
            .bind(&channel_ids)
            .bind(crate::sql::limit(turn_limit))
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        let summaries = summaries.into_iter().map(|row| RememberedSummary {
            text: row.text,
            through_turn_id: row.through_turn_id,
            created_at: row.created_at,
            covered_channels: recalled_channels(location, row.covered_channel_ids),
        });
        let turns = turns.into_iter().map(|row| RememberedTurn {
            turn_id: row.id,
            question: row.question,
            answer: row.answer,
            asked_at: row.created_at,
            source_channels: recalled_channels(location, row.channel_ids),
        });
        Ok(Recollection {
            summaries: summaries.collect(),
            turns: turns.collect(),
        })
    }

    async fn record_summary(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        text: &str,
        through_turn_id: i64,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person).await?;
        sqlx::query(memory_sql::LOCK_PERSON_MEMORY)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        let written: Option<i64> = sqlx::query_scalar(memory_sql::REPLACE_WITH_SUMMARY)
            .bind(person_id)
            .bind(through_turn_id)
            .bind(location.direct)
            .bind(&location.platform)
            .bind(location.platform_location_id)
            .bind(text)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(written.is_some())
    }

    async fn forget(
        &self,
        person: &PersonRef,
        location: Option<&ConversationLocation>,
    ) -> anyhow::Result<MemoryPurge> {
        let (turns, summaries) = match location {
            None => (
                sqlx::query(memory_sql::FORGET_TURNS_EVERYWHERE),
                sqlx::query(memory_sql::FORGET_SUMMARIES_EVERYWHERE),
            ),
            Some(_) => (
                sqlx::query(memory_sql::FORGET_TURNS_AT),
                sqlx::query(memory_sql::FORGET_SUMMARIES_AT),
            ),
        };
        let mut tx = self.pool.begin().await?;
        let turns = forget_statement(turns, person, location)
            .execute(&mut *tx)
            .await?;
        let summaries = forget_statement(summaries, person, location)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let purge = MemoryPurge {
            turns: turns.rows_affected(),
            summaries: summaries.rows_affected(),
        };
        let place = location.map_or_else(|| "everywhere".to_owned(), ToString::to_string);
        tracing::info!(
            person = %person,
            location = place,
            turns = purge.turns,
            summaries = purge.summaries,
            "memory.forgotten"
        );
        Ok(purge)
    }

    async fn purge_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<MemoryPurge> {
        let mut tx = self.pool.begin().await?;
        let turns = sqlx::query(memory_sql::PURGE_TURNS_BEFORE)
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        let summaries = sqlx::query(memory_sql::PURGE_SUMMARIES_BEFORE)
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(MemoryPurge {
            turns: turns.rows_affected(),
            summaries: summaries.rows_affected(),
        })
    }
}
