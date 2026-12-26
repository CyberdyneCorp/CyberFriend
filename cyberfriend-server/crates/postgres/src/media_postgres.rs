//! The voice-question ledger.
//!
//! The opt-out check, both caps and the charge run in one transaction under one advisory lock, so
//! what is checked is what is charged.
use async_trait::async_trait;
use chrono::NaiveDate;
use cyberfriend_core::{
    app::voice::{Reservation, VoiceLedger, VoiceLimits},
    domain::identity::PersonRef,
};
use sqlx::{PgConnection, PgPool};

use crate::{
    media_sql,
    retention_sql::{CREATE_PERSON, LINK_PLATFORM_ID},
};

pub struct PostgresVoiceLedger {
    pool: PgPool,
}

impl PostgresVoiceLedger {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl VoiceLedger for PostgresVoiceLedger {
    async fn reserve(
        &self,
        person: &PersonRef,
        seconds: i64,
        month: NaiveDate,
        limits: &VoiceLimits,
    ) -> anyhow::Result<Reservation> {
        let mut tx = self.pool.begin().await?;
        let reservation = charge(&mut tx, person, seconds, month, limits).await?;
        // Also when refused: a person seen here for the first time is kept.
        tx.commit().await?;
        Ok(reservation)
    }
}

async fn charge(
    connection: &mut PgConnection,
    person: &PersonRef,
    seconds: i64,
    month: NaiveDate,
    limits: &VoiceLimits,
) -> sqlx::Result<Reservation> {
    sqlx::query(media_sql::LOCK_LEDGER)
        .execute(&mut *connection)
        .await?;
    let (person_id, opted_out) = person_of(connection, person).await?;
    if opted_out {
        return Ok(Reservation::OptedOut);
    }
    let (mine, everyone): (i64, i64) = sqlx::query_as(media_sql::MONTH_USAGE)
        .bind(person_id)
        .bind(month)
        .fetch_one(&mut *connection)
        .await?;
    if mine + seconds > limits.person_monthly_seconds {
        return Ok(Reservation::PersonCap);
    }
    if everyone + seconds > limits.overall_monthly_seconds {
        return Ok(Reservation::MonthlyCap);
    }
    sqlx::query(media_sql::CHARGE)
        .bind(person_id)
        .bind(month)
        .bind(seconds)
        .execute(connection)
        .await?;
    Ok(Reservation::Granted)
}

/// The person's row id and whether they opted out, creating the person if unseen: somebody who has
/// never spoken in an indexed channel can still DM the bot, and their minutes need a row to be
/// charged to.
async fn person_of(connection: &mut PgConnection, person: &PersonRef) -> sqlx::Result<(i64, bool)> {
    let found = sqlx::query_as(media_sql::PERSON_OF)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .fetch_optional(&mut *connection)
        .await?;
    if let Some(found) = found {
        return Ok(found);
    }
    let created: i64 = sqlx::query_scalar(CREATE_PERSON)
        .bind(person.platform_user_id.to_string())
        .fetch_one(&mut *connection)
        .await?;
    sqlx::query(LINK_PLATFORM_ID)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .bind(created)
        .execute(connection)
        .await?;
    Ok((created, false))
}
