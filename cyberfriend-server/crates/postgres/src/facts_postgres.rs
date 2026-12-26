//! Implements [`FactStore`].
//!
//! Rows are rebuilt through [`PersonalFact`], so a value written into the table by some path that
//! skipped validation fails loudly on read instead of reaching a prompt.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::{PersonRef, Viewer},
    ports::facts::{
        FactKind, FactStore, PersonFactEraser, PersonalFact, PersonalFacts, StoredFact,
    },
};
use sqlx::PgPool;

use crate::{decode::known, facts_sql, memory_postgres::person_id};

pub struct PostgresFactStore {
    pool: PgPool,
}

impl PostgresFactStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PersonFactEraser for PostgresFactStore {
    async fn forget_all_facts(&self, person: &PersonRef) -> anyhow::Result<u64> {
        let deleted = sqlx::query(facts_sql::FORGET_ALL_FACTS)
            .bind(&person.platform)
            .bind(person.platform_user_id)
            .execute(&self.pool)
            .await?;
        Ok(deleted.rows_affected())
    }
}

#[async_trait]
impl FactStore for PostgresFactStore {
    async fn set_fact(&self, person: &PersonRef, fact: &PersonalFact) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // The same resolution memory uses, so a fact and a remembered turn for one account land on
        // one person, and are purged together.
        let person_id = person_id(&mut tx, person).await?;
        let statement = if fact.kind().is_multi_valued() {
            sqlx::query_scalar(facts_sql::ADD_WALLET)
        } else {
            sqlx::query_scalar(facts_sql::UPSERT_FACT)
        };
        let stored: Option<i64> = statement
            .bind(person_id)
            .bind(fact.kind().as_str())
            .bind(fact.value())
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stored.is_some())
    }

    async fn facts_of(&self, viewer: &Viewer) -> anyhow::Result<PersonalFacts> {
        let rows: Vec<(String, String, DateTime<Utc>)> =
            sqlx::query_as(facts_sql::FACTS_OF_REQUESTER)
                .bind(&viewer.person.platform)
                .bind(viewer.person.platform_user_id)
                .fetch_all(&self.pool)
                .await?;
        let facts = rows.into_iter().map(|(kind, value, updated_at)| {
            let fact = PersonalFact::new(known(&kind, FactKind::parse)?, &value)?;
            Ok(StoredFact { fact, updated_at })
        });
        Ok(PersonalFacts {
            facts: facts.collect::<anyhow::Result<_>>()?,
        })
    }

    async fn forget_fact(
        &self,
        person: &PersonRef,
        kind: FactKind,
        value: Option<&str>,
    ) -> anyhow::Result<bool> {
        let statement = match value {
            Some(_) => sqlx::query(facts_sql::FORGET_FACT_VALUE),
            None => sqlx::query(facts_sql::FORGET_FACT),
        };
        let mut query = statement
            .bind(&person.platform)
            .bind(person.platform_user_id)
            .bind(kind.as_str());
        if let Some(value) = value {
            query = query.bind(value);
        }
        Ok(query.execute(&self.pool).await?.rows_affected() > 0)
    }
}
