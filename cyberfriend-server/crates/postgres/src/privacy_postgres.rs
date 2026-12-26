//! Implements [`PrivacyStore`].
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use cyberfriend_core::{
    domain::identity::{ChannelRef, PersonRef},
    ports::{
        facts::FactKind,
        privacy::{
            ArchivedChannel, HeldAlert, HeldFact, HeldKey, HeldSuggestion, HeldTask, HeldToken,
            Inventory, MediaCounts, MemoryCounts, NotificationSetting, PrivacyStore,
            RECENT_QUESTIONS,
        },
    },
};
use sqlx::{
    FromRow, PgConnection, PgPool, Postgres,
    postgres::{PgArguments, PgRow},
    query::QueryAs,
};

use crate::{memory_postgres::existing_person_id, privacy_sql as sql, sql::limit};

pub struct PostgresPrivacyStore {
    pool: PgPool,
}

impl PostgresPrivacyStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PrivacyStore for PostgresPrivacyStore {
    async fn inventory(
        &self,
        person: &PersonRef,
        readable_channel_ids: &[i64],
        month: NaiveDate,
    ) -> anyhow::Result<Inventory> {
        // One transaction, which only reads and is never committed.
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = existing_person_id(&mut tx, person).await? else {
            return Ok(Inventory::default());
        };
        let mut reader = Reader {
            connection: &mut tx,
            person_id,
        };
        Ok(Inventory {
            known: true,
            platforms: reader.platforms().await?,
            archiving: !reader.opted_out().await?,
            facts: reader.facts().await?,
            memory: reader.memory().await?,
            recent_questions: reader.recent_questions().await?,
            tasks: reader.tasks().await?,
            alerts: reader.alerts().await?,
            notifications: reader.notifications().await?,
            voice_seconds_this_month: reader.voice_seconds(month).await?,
            media: reader.media(readable_channel_ids).await?,
            suggestions: reader.suggestions().await?,
            tokens: reader.tokens().await?,
            keys: reader.keys().await?,
            archived: reader
                .archived(&person.platform, readable_channel_ids)
                .await?,
            traces: reader.traces().await?,
        })
    }
}

#[derive(FromRow)]
struct MemoryRow {
    direct: bool,
    turns: i64,
    summaries: i64,
}

#[derive(FromRow)]
struct TaskRow {
    id: i64,
    question: String,
    interval_hours: i32,
    last_outcome: Option<String>,
    disabled: bool,
}

#[derive(FromRow)]
struct AlertRow {
    id: i64,
    kind: String,
    chain: Option<String>,
    address: Option<String>,
    asset: Option<String>,
}

/// One person's rows, one store at a time, over one connection.
struct Reader<'c> {
    connection: &'c mut PgConnection,
    person_id: i64,
}

impl Reader<'_> {
    /// The rows of a statement whose only parameter is the person.
    async fn rows<T>(
        &mut self,
        statement: QueryAs<'static, Postgres, T, PgArguments>,
    ) -> sqlx::Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, PgRow> + Send + Unpin,
    {
        statement
            .bind(self.person_id)
            .fetch_all(&mut *self.connection)
            .await
    }

    async fn platforms(&mut self) -> sqlx::Result<Vec<String>> {
        sqlx::query_scalar(sql::PLATFORMS)
            .bind(self.person_id)
            .fetch_all(&mut *self.connection)
            .await
    }

    async fn opted_out(&mut self) -> sqlx::Result<bool> {
        sqlx::query_scalar(sql::IS_OPTED_OUT)
            .bind(self.person_id)
            .fetch_one(&mut *self.connection)
            .await
    }

    async fn facts(&mut self) -> sqlx::Result<Vec<HeldFact>> {
        let rows: Vec<(String, String)> = self.rows(sqlx::query_as(sql::FACTS)).await?;
        // A kind a later release dropped is skipped rather than failing the whole view.
        let facts = rows.into_iter().filter_map(|(kind, value)| {
            let kind = FactKind::parse(&kind)?;
            Some(HeldFact { kind, value })
        });
        Ok(facts.collect())
    }

    async fn memory(&mut self) -> sqlx::Result<MemoryCounts> {
        let mut counts = MemoryCounts::default();
        for row in self
            .rows::<MemoryRow>(sqlx::query_as(sql::MEMORY_COUNTS))
            .await?
        {
            if row.direct {
                counts.direct_turns = row.turns;
                counts.direct_summaries = row.summaries;
            } else {
                counts.channel_turns = row.turns;
                counts.channel_summaries = row.summaries;
            }
        }
        Ok(counts)
    }

    async fn recent_questions(&mut self) -> sqlx::Result<Vec<String>> {
        sqlx::query_scalar(sql::RECENT_QUESTIONS)
            .bind(self.person_id)
            .bind(limit(RECENT_QUESTIONS))
            .fetch_all(&mut *self.connection)
            .await
    }

    async fn tasks(&mut self) -> sqlx::Result<Vec<HeldTask>> {
        let rows: Vec<TaskRow> = self.rows(sqlx::query_as(sql::TASKS)).await?;
        let tasks = rows.into_iter().map(|row| HeldTask {
            id: row.id,
            question: row.question,
            interval_hours: row.interval_hours,
            last_outcome: row.last_outcome,
            disabled: row.disabled,
        });
        Ok(tasks.collect())
    }

    async fn alerts(&mut self) -> sqlx::Result<Vec<HeldAlert>> {
        let rows: Vec<AlertRow> = self.rows(sqlx::query_as(sql::ALERTS)).await?;
        let alerts = rows.into_iter().map(|row| HeldAlert {
            id: row.id,
            kind: row.kind,
            chain: row.chain,
            address: row.address,
            asset: row.asset,
        });
        Ok(alerts.collect())
    }

    async fn notifications(&mut self) -> sqlx::Result<NotificationSetting> {
        let (enabled, queued) = sqlx::query_as(sql::NOTIFICATIONS)
            .bind(self.person_id)
            .fetch_one(&mut *self.connection)
            .await?;
        Ok(NotificationSetting { enabled, queued })
    }

    async fn voice_seconds(&mut self, month: NaiveDate) -> sqlx::Result<i64> {
        sqlx::query_scalar(sql::VOICE_SECONDS)
            .bind(self.person_id)
            .bind(month)
            .fetch_one(&mut *self.connection)
            .await
    }

    async fn media(&mut self, channel_ids: &[i64]) -> sqlx::Result<MediaCounts> {
        if channel_ids.is_empty() {
            return Ok(MediaCounts::default());
        }
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(sql::MEDIA)
            .bind(self.person_id)
            .bind(channel_ids)
            .fetch_all(&mut *self.connection)
            .await?;
        Ok(MediaCounts {
            with_text: rows.iter().map(|(_, _, with_text)| with_text).sum(),
            by_kind: rows.into_iter().map(|(kind, n, _)| (kind, n)).collect(),
        })
    }

    async fn suggestions(&mut self) -> sqlx::Result<Vec<HeldSuggestion>> {
        let rows: Vec<(i64, String, String)> = self.rows(sqlx::query_as(sql::SUGGESTIONS)).await?;
        let suggestions =
            rows.into_iter()
                .map(|(id, text, status)| HeldSuggestion { id, text, status });
        Ok(suggestions.collect())
    }

    async fn tokens(&mut self) -> sqlx::Result<Vec<HeldToken>> {
        let rows: Vec<(Option<String>, DateTime<Utc>)> =
            self.rows(sqlx::query_as(sql::TOKENS)).await?;
        let tokens = rows
            .into_iter()
            .map(|(label, issued_at)| HeldToken { label, issued_at });
        Ok(tokens.collect())
    }

    async fn keys(&mut self) -> sqlx::Result<Vec<HeldKey>> {
        let rows: Vec<(String, String, DateTime<Utc>)> =
            self.rows(sqlx::query_as(sql::KEYS)).await?;
        let keys = rows
            .into_iter()
            .map(|(service, last4, connected_at)| HeldKey {
                service,
                last4,
                connected_at,
            });
        Ok(keys.collect())
    }

    async fn archived(
        &mut self,
        platform: &str,
        channel_ids: &[i64],
    ) -> sqlx::Result<Vec<ArchivedChannel>> {
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(i64, i64)> = sqlx::query_as(sql::ARCHIVED_BY_CHANNEL)
            .bind(self.person_id)
            .bind(channel_ids)
            .fetch_all(&mut *self.connection)
            .await?;
        let archived = rows.into_iter().map(|(id, messages)| ArchivedChannel {
            channel: ChannelRef::new(platform, id),
            messages,
        });
        Ok(archived.collect())
    }

    async fn traces(&mut self) -> sqlx::Result<i64> {
        sqlx::query_scalar(sql::TRACES)
            .bind(self.person_id)
            .fetch_one(&mut *self.connection)
            .await
    }
}
