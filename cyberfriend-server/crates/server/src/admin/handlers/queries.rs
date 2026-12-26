//! Everything the console reads from the corpus. Counts and timings only.
//!
//! The rule here is a negative one: **no statement selects a content column.** Not a message's, a
//! window's, an ask's or a document's. An operator asking "is ingestion keeping up" is answered with
//! numbers; a console that could quote one line of a private channel would be a second way into it.
//! `tests/admin/admin_api_queries.rs` fails on a statement that names a content column.
//!
//! A database that is down reports itself as down: a status page that renders zeros then says
//! "nothing has been ingested", which is the one answer an operator must not be given.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::domain::identity::PersonRef;
use cyberfriend_postgres::retention_sql::OPTED_OUT_PEOPLE;
use sqlx::{PgPool, Row, postgres::PgRow};

/// How much has been archived, and how recently.
///
/// `newest_message_at` catches a silently dead gateway: a process can be up and connected while
/// ingesting nothing, and the only symptom is that this stops moving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestionProgress {
    pub messages: i64,
    pub windows: i64,
    pub newest_message_at: Option<DateTime<Utc>>,
    pub channels_with_cursor: i64,
    pub channels_backfilled: i64,
    pub channels_pending_rebuild: i64,
}

/// The console's read-only view of the system's work.
///
/// Every count is `None`, never zero, when the database could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub database_reachable: bool,
    pub ingestion: Option<IngestionProgress>,
    pub embedding_backlog: Option<i64>,
    pub indexed_channels: Option<i64>,
}

/// What the corpus records about one channel.
///
/// Evidence, not a permission check: the console holds no platform credential and cannot ask Discord
/// whether the bot can read a channel. It can say whether the bot ever *has*.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelEvidence {
    pub channel_id: i64,
    pub name: String,
    pub is_indexed: bool,
    pub messages: i64,
    pub last_message_at: Option<DateTime<Utc>>,
}

impl ChannelEvidence {
    pub fn read_by_bot(&self) -> bool {
        self.messages > 0
    }
}

/// One person who has withdrawn, and when.
///
/// `person` is `None` when no platform account is linked. The reason stored beside the exclusion is
/// left out on purpose: it is free text an operator wrote about a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptOutEntry {
    pub person: Option<PersonRef>,
    pub person_id: i64,
    pub since: DateTime<Utc>,
}

impl std::fmt::Display for OptOutEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.person {
            Some(person) => person.fmt(f),
            None => write!(f, "person#{}", self.person_id),
        }
    }
}

#[async_trait]
pub trait CorpusStatus: Send + Sync {
    /// Counts and timings. Never fails: a failure is part of the answer.
    async fn snapshot(&self) -> StatusSnapshot;
}

#[async_trait]
pub trait ChannelDirectory: Send + Sync {
    async fn channels(&self) -> anyhow::Result<Vec<ChannelEvidence>>;

    async fn channel(&self, channel_id: i64) -> anyhow::Result<Option<ChannelEvidence>> {
        let channels = self.channels().await?;
        Ok(channels.into_iter().find(|c| c.channel_id == channel_id))
    }
}

#[async_trait]
pub trait OptOutDirectory: Send + Sync {
    async fn opted_out(&self) -> anyhow::Result<Vec<OptOutEntry>>;
}

/// One round trip: the console polls this, and statements a few hundred milliseconds apart make a
/// backlog look like it is moving when it is not.
pub const STATUS_COUNTS: &str = "
SELECT
    (SELECT count(*) FROM message WHERE deleted_at IS NULL) AS messages,
    (SELECT max(created_at) FROM message WHERE deleted_at IS NULL) AS newest_message_at,
    (SELECT count(*) FROM conversation_window WHERE deleted_at IS NULL) AS windows,
    (SELECT count(*) FROM conversation_window
      WHERE deleted_at IS NULL AND embedding IS NULL) AS embedding_backlog,
    (SELECT count(*) FROM channel WHERE is_indexed) AS indexed_channels,
    (SELECT count(*) FROM ingest_cursor) AS channels_with_cursor,
    (SELECT count(*) FROM ingest_cursor WHERE backfill_complete) AS channels_backfilled,
    (SELECT count(*) FROM ingest_cursor
      WHERE windows_dirty_from IS NOT NULL) AS channels_pending_rebuild
";

/// `name` is platform metadata, not conversation: without it an operator picks from bare ids and
/// removes the wrong channel.
pub const CHANNEL_EVIDENCE: &str = "
SELECT c.id, c.name, c.is_indexed,
       (SELECT count(*) FROM message m
         WHERE m.channel_id = c.id AND m.deleted_at IS NULL) AS messages,
       (SELECT max(m.created_at) FROM message m
         WHERE m.channel_id = c.id AND m.deleted_at IS NULL) AS last_message_at
FROM channel c
ORDER BY c.id
";

pub struct PostgresCorpusStatus(pub PgPool);

#[async_trait]
impl CorpusStatus for PostgresCorpusStatus {
    async fn snapshot(&self) -> StatusSnapshot {
        let row = sqlx::query(STATUS_COUNTS).fetch_one(&self.0).await;
        row.and_then(|row| snapshot(&row)).unwrap_or_else(|error| {
            // This page has to survive the failure it reports on.
            tracing::warn!(%error, "admin.status_unavailable");
            StatusSnapshot::default()
        })
    }
}

fn snapshot(row: &PgRow) -> sqlx::Result<StatusSnapshot> {
    Ok(StatusSnapshot {
        database_reachable: true,
        ingestion: Some(IngestionProgress {
            messages: row.try_get("messages")?,
            windows: row.try_get("windows")?,
            newest_message_at: row.try_get("newest_message_at")?,
            channels_with_cursor: row.try_get("channels_with_cursor")?,
            channels_backfilled: row.try_get("channels_backfilled")?,
            channels_pending_rebuild: row.try_get("channels_pending_rebuild")?,
        }),
        embedding_backlog: row.try_get("embedding_backlog")?,
        indexed_channels: row.try_get("indexed_channels")?,
    })
}

pub struct PostgresChannelDirectory(pub PgPool);

#[async_trait]
impl ChannelDirectory for PostgresChannelDirectory {
    async fn channels(&self) -> anyhow::Result<Vec<ChannelEvidence>> {
        let rows = sqlx::query(CHANNEL_EVIDENCE).fetch_all(&self.0).await?;
        let channels = rows.iter().map(channel).collect::<sqlx::Result<_>>()?;
        Ok(channels)
    }
}

fn channel(row: &PgRow) -> sqlx::Result<ChannelEvidence> {
    Ok(ChannelEvidence {
        channel_id: row.try_get("id")?,
        name: row
            .try_get::<Option<String>, _>("name")?
            .unwrap_or_default(),
        is_indexed: row.try_get("is_indexed")?,
        messages: row.try_get("messages")?,
        last_message_at: row.try_get("last_message_at")?,
    })
}

pub struct PostgresOptOutDirectory(pub PgPool);

#[async_trait]
impl OptOutDirectory for PostgresOptOutDirectory {
    async fn opted_out(&self) -> anyhow::Result<Vec<OptOutEntry>> {
        let rows = sqlx::query(OPTED_OUT_PEOPLE).fetch_all(&self.0).await?;
        let entries = rows.iter().map(opt_out).collect::<sqlx::Result<_>>()?;
        Ok(entries)
    }
}

fn opt_out(row: &PgRow) -> sqlx::Result<OptOutEntry> {
    let platform: Option<String> = row.try_get("platform")?;
    let user_id: Option<i64> = row.try_get("platform_user_id")?;
    Ok(OptOutEntry {
        person: platform
            .zip(user_id)
            .map(|(platform, id)| PersonRef::new(platform, id)),
        person_id: row.try_get("person_id")?,
        since: row.try_get("opted_out_at")?,
    })
}
