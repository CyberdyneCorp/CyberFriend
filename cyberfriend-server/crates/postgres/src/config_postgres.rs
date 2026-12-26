//! Implements [`ConfigurationStore`].
//!
//! No parsing, no precedence, no validation: those are decisions of `app::configuration`, and an
//! adapter that dropped a row it could not parse would leave nobody told. A failed read is an error
//! and never an empty result, which would mean that the environment is in charge of every setting.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::ports::configuration::{ConfigurationStore, StoredSetting};
use sqlx::PgPool;

use crate::config_sql;

/// Said in the record rather than left to be inferred from an empty "after": a cleared setting and a
/// setting set to nothing read identically a year later.
const CLEARED: &str = "cleared; the setting falls back to the environment";

/// Each write is one statement that also writes its record, so none needs a transaction of its own.
pub struct PostgresConfigurationStore {
    pool: PgPool,
}

impl PostgresConfigurationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ConfigurationStore for PostgresConfigurationStore {
    async fn load(&self) -> anyhow::Result<Vec<StoredSetting>> {
        let rows: Vec<(String, String, String, DateTime<Utc>)> =
            sqlx::query_as(config_sql::LOAD_SETTINGS)
                .fetch_all(&self.pool)
                .await?;
        let settings = rows
            .into_iter()
            .map(|(key, raw, updated_by, updated_at)| StoredSetting {
                key,
                raw,
                updated_by,
                updated_at,
            });
        Ok(settings.collect())
    }

    async fn put(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query(config_sql::UPSERT_SETTING)
            .bind(key)
            .bind(raw)
            .bind(operator)
            .bind(Utc::now())
            .bind(display)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn clear(&self, key: &str, operator: &str, display: Option<&str>) -> anyhow::Result<()> {
        sqlx::query(config_sql::CLEAR_SETTING)
            .bind(key)
            .bind(operator)
            .bind(display)
            .bind(CLEARED)
            .bind(Utc::now())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_refusal(
        &self,
        key: &str,
        operator: &str,
        reason: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query(config_sql::RECORD_REFUSAL)
            .bind(operator)
            .bind(display)
            .bind(key)
            .bind(reason)
            .bind(Utc::now())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
