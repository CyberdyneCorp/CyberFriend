//! Implements [`ErasureStore`], one transaction per step.
use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::privacy::{
        ERASED_NAME, ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, ErasureStore,
    },
};
use sqlx::{FromRow, PgPool, types::Json};

use crate::{erasure_sql, media_sql, postgres::person_id, sql};

#[derive(FromRow)]
struct RequestRow {
    id: i64,
    person_id: i64,
    mode: String,
    step: i16,
    requested_at: DateTime<Utc>,
    counts: Json<ErasureCounts>,
}

impl RequestRow {
    fn into_request(self, person: PersonRef) -> anyhow::Result<ErasureRequest> {
        Ok(ErasureRequest {
            id: self.id,
            person_id: self.person_id,
            person,
            mode: ErasureMode::parse(&self.mode)
                .with_context(|| format!("unknown erasure mode {:?}", self.mode))?,
            step: ErasureStep::from_number(self.step)
                .with_context(|| format!("unknown erasure step {}", self.step))?,
            requested_at: self.requested_at,
            counts: self.counts.0,
        })
    }
}

#[derive(FromRow)]
struct OpenRequestRow {
    #[sqlx(flatten)]
    request: RequestRow,
    platform: String,
    platform_user_id: i64,
}

pub struct PostgresErasureStore {
    pool: PgPool,
}

impl PostgresErasureStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ErasureStore for PostgresErasureStore {
    async fn open(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
        counts: &ErasureCounts,
    ) -> anyhow::Result<ErasureRequest> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        let row: RequestRow = sqlx::query_as(erasure_sql::OPEN_REQUEST)
            .bind(person_id)
            .bind(mode.as_str())
            .bind(serde_json::to_string(counts)?)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        row.into_request(person.clone())
    }

    async fn stop_reimport(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        sqlx::query(erasure_sql::STOP_REIMPORT)
            .bind(request.requested_at)
            .bind(request.person_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_traces(&self, request: &ErasureRequest, traces: i64) -> anyhow::Result<()> {
        sqlx::query(erasure_sql::RECORD_TRACES)
            .bind(traces)
            .bind(request.id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn purge_derived(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        sqlx::query(erasure_sql::PURGE_DERIVED)
            .bind(request.person_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn fold_voice(&self, request: &ErasureRequest) -> anyhow::Result<i64> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(media_sql::LOCK_LEDGER)
            .execute(&mut *tx)
            .await?;
        let moved: i64 = sqlx::query_scalar(erasure_sql::FOLD_VOICE)
            .bind(request.person_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(moved)
    }

    async fn tombstone(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(erasure_sql::TOMBSTONE_PERSON)
            .bind(ERASED_NAME)
            .bind(request.person_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(erasure_sql::RESET_PREFERENCES)
            .bind(request.person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn advance(
        &self,
        request: &ErasureRequest,
        step: ErasureStep,
    ) -> anyhow::Result<ErasureRequest> {
        let row: RequestRow = sqlx::query_as(erasure_sql::ADVANCE)
            .bind(step.number())
            .bind(request.id)
            .fetch_one(&self.pool)
            .await?;
        row.into_request(request.person.clone())
    }

    async fn open_requests(
        &self,
        idle_since: DateTime<Utc>,
        limit: usize,
    ) -> anyhow::Result<Vec<ErasureRequest>> {
        let rows: Vec<OpenRequestRow> = sqlx::query_as(erasure_sql::OPEN_REQUESTS)
            .bind(idle_since)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let person = PersonRef::new(row.platform, row.platform_user_id);
                row.request.into_request(person)
            })
            .collect()
    }
}
