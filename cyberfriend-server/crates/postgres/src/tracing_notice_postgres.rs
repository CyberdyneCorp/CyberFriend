//! Implements [`TracingNoticeStore`] over the `person` row.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{domain::identity::PersonRef, ports::tracing::TracingNoticeStore};
use sqlx::PgPool;

use crate::{memory_postgres::person_id, tracing_notice_sql as sql};

pub struct PostgresTracingNoticeStore {
    pool: PgPool,
}

impl PostgresTracingNoticeStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl TracingNoticeStore for PostgresTracingNoticeStore {
    async fn claim_notice(
        &self,
        person: &PersonRef,
        version: i32,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person).await?;
        let claimed: Option<i64> = sqlx::query_scalar(sql::CLAIM_NOTICE)
            .bind(version)
            .bind(now)
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(claimed.is_some())
    }
}
