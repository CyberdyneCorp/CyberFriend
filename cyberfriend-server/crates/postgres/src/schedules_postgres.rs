//! Implements [`ScheduleStore`].
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::schedules::{DueTask, ScheduleStore, ScheduledTask, TaskOutcome},
};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{decode::known_or_null, schedules_sql, sql::limit as bound};

pub const PLATFORM: &str = "discord";
pub const DEFAULT_CAP: i64 = 5;

#[derive(FromRow)]
struct TaskRow {
    id: i64,
    question: String,
    interval_hours: i32,
    next_run_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    last_run_at: Option<DateTime<Utc>>,
    last_outcome: Option<String>,
    disabled_at: Option<DateTime<Utc>>,
    disabled_reason: Option<String>,
}

impl TaskRow {
    fn into_task(self) -> anyhow::Result<ScheduledTask> {
        Ok(ScheduledTask {
            id: self.id,
            question: self.question,
            interval_hours: self.interval_hours,
            next_run_at: self.next_run_at,
            created_at: self.created_at,
            last_run_at: self.last_run_at,
            last_outcome: known_or_null(self.last_outcome.as_deref(), TaskOutcome::parse)?,
            disabled_at: self.disabled_at,
            disabled_reason: self.disabled_reason.unwrap_or_default(),
        })
    }
}

#[derive(FromRow)]
struct DueRow {
    id: i64,
    question: String,
    platform_user_id: Option<i64>,
}

pub struct PostgresScheduleStore {
    pool: PgPool,
    cap: i64,
    platform: String,
}

impl PostgresScheduleStore {
    pub fn new(pool: PgPool) -> Self {
        Self::with_cap(pool, DEFAULT_CAP)
    }

    /// `cap` is how many tasks one person may keep. It is enforced inside the insert: two commands
    /// arriving together would each read the same count and both write.
    pub fn with_cap(pool: PgPool, cap: i64) -> Self {
        Self {
            pool,
            cap,
            platform: PLATFORM.to_owned(),
        }
    }

    async fn person_id(
        &self,
        connection: &mut PgConnection,
        person: &PersonRef,
    ) -> anyhow::Result<Option<i64>> {
        let found = sqlx::query_scalar(schedules_sql::RESOLVE_PERSON_ID)
            .bind(&self.platform)
            .bind(person.platform_user_id)
            .fetch_optional(connection)
            .await?;
        Ok(found)
    }
}

#[async_trait]
impl ScheduleStore for PostgresScheduleStore {
    async fn create(
        &self,
        person: &PersonRef,
        question: &str,
        interval_hours: i32,
        first_run_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<ScheduledTask>> {
        let mut tx = self.pool.begin().await?;
        // Nobody the corpus has ever seen is refused rather than created: this is not a path that
        // should be able to invent identities.
        let Some(person_id) = self.person_id(&mut tx, person).await? else {
            return Ok(None);
        };
        let row: Option<TaskRow> = sqlx::query_as(schedules_sql::CREATE_WITHIN_CAP)
            .bind(person_id)
            .bind(question)
            .bind(interval_hours)
            .bind(first_run_at)
            .bind(self.cap)
            .fetch_optional(&mut *tx)
            .await?;
        let task = row.map(TaskRow::into_task).transpose()?;
        tx.commit().await?;
        Ok(task)
    }

    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<ScheduledTask>> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = self.person_id(&mut connection, person).await? else {
            return Ok(Vec::new());
        };
        let rows: Vec<TaskRow> = sqlx::query_as(schedules_sql::FOR_PERSON)
            .bind(person_id)
            .fetch_all(&mut *connection)
            .await?;
        rows.into_iter().map(TaskRow::into_task).collect()
    }

    async fn delete(&self, person: &PersonRef, task_id: i64) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = self.person_id(&mut tx, person).await? else {
            return Ok(false);
        };
        let deleted = sqlx::query(schedules_sql::DELETE_OWN)
            .bind(task_id)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected() > 0)
    }

    async fn claim_due(&self, now: DateTime<Utc>, limit: usize) -> anyhow::Result<Vec<DueTask>> {
        let mut tx = self.pool.begin().await?;
        let rows: Vec<DueRow> = sqlx::query_as(schedules_sql::CLAIM_DUE)
            .bind(now)
            .bind(bound(limit))
            .bind(&self.platform)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| self.due_task(row))
            .collect())
    }

    async fn record_run(
        &self,
        task_id: i64,
        outcome: TaskOutcome,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(schedules_sql::RECORD_RUN)
            .bind(now)
            .bind(outcome.as_str())
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn disable(
        &self,
        person: &PersonRef,
        reason: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = self.person_id(&mut tx, person).await? else {
            return Ok(0);
        };
        let stopped = sqlx::query(schedules_sql::DISABLE_FOR_PERSON)
            .bind(now)
            .bind(reason)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stopped.rows_affected())
    }
}

impl PostgresScheduleStore {
    /// `None` for an owner with no platform identity: there is nowhere to send the answer, and the
    /// run would cost a model call and then be discarded.
    fn due_task(&self, row: DueRow) -> Option<DueTask> {
        let Some(platform_user_id) = row.platform_user_id else {
            tracing::warn!(task_id = row.id, "schedules.owner_unresolvable");
            return None;
        };
        Some(DueTask {
            id: row.id,
            person: PersonRef::new(&self.platform, platform_user_id),
            question: row.question,
        })
    }
}
