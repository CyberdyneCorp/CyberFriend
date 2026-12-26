//! Implements [`UsageDirectory`] over our own tables.
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Utc};
use cyberfriend_core::ports::usage::{
    UsageDirectory, UsageExclusions, UsageWindow, ViewedPerson, VoiceUsage,
};
use sqlx::PgPool;

use crate::usage_sql as sql;

/// How long after the trace store accepted a deletion its trace is still treated as present.
pub const DELETION_LAG: TimeDelta = TimeDelta::days(1);

pub struct PostgresUsageDirectory {
    pool: PgPool,
}

impl PostgresUsageDirectory {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

/// `raw` as a platform account id: ASCII digits that fit a bigint. `str::parse` alone would also
/// take a sign.
fn account_id(raw: &str) -> Option<i64> {
    let digits = (1..=19).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit());
    raw.parse().ok().filter(|_| digits)
}

fn month_of(moment: DateTime<Utc>) -> NaiveDate {
    let day = moment.date_naive();
    day.with_day(1).unwrap_or(day)
}

#[async_trait]
impl UsageDirectory for PostgresUsageDirectory {
    async fn exclusions(&self, _window: &UsageWindow) -> anyhow::Result<UsageExclusions> {
        let mut connection = self.pool.acquire().await?;
        let people: Vec<String> = sqlx::query_scalar(sql::EXCLUDED_PEOPLE)
            .fetch_all(&mut *connection)
            .await?;
        let erased: Vec<(String, DateTime<Utc>)> = sqlx::query_as(sql::ERASED_PEOPLE)
            .fetch_all(&mut *connection)
            .await?;
        let pending: Vec<String> = sqlx::query_scalar(sql::PENDING_TRACES)
            .bind(Utc::now() - DELETION_LAG)
            .fetch_all(&mut *connection)
            .await?;
        Ok(UsageExclusions {
            people: people.into_iter().collect(),
            erased_before: erased.into_iter().collect(),
            trace_ids: pending.into_iter().collect(),
        })
    }

    async fn names(&self, user_ids: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
        let ids: BTreeSet<i64> = user_ids.iter().filter_map(|id| account_id(id)).collect();
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let ids: Vec<i64> = ids.into_iter().collect();
        let rows: Vec<(String, String)> = sqlx::query_as(sql::NAMES)
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().collect())
    }

    async fn person(&self, user_id: &str) -> anyhow::Result<Option<ViewedPerson>> {
        let Some(account) = account_id(user_id) else {
            return Ok(None);
        };
        let row: Option<(i64, String, Option<DateTime<Utc>>)> = sqlx::query_as(sql::PERSON)
            .bind(account)
            .fetch_optional(&self.pool)
            .await?;
        Ok(
            row.map(|(person_id, display_name, notice_at)| ViewedPerson {
                person_id,
                display_name,
                notice_at,
            }),
        )
    }

    async fn voice(&self, window: &UsageWindow) -> anyhow::Result<VoiceUsage> {
        let (first_month, until) = (month_of(window.start), window.end.date_naive());
        let mut connection = self.pool.acquire().await?;
        let rows: Vec<(Option<String>, i64)> = sqlx::query_as(sql::VOICE_BY_PERSON)
            .bind(first_month)
            .bind(until)
            .fetch_all(&mut *connection)
            .await?;
        let anonymous = sqlx::query_scalar(sql::VOICE_ANONYMOUS)
            .bind(first_month)
            .bind(until)
            .fetch_one(&mut *connection)
            .await?;
        let by_user = rows
            .into_iter()
            .filter_map(|(user_id, seconds)| Some((user_id?, seconds)));
        Ok(VoiceUsage {
            by_user: by_user.collect(),
            anonymous,
        })
    }
}
