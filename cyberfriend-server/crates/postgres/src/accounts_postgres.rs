//! Implements [`AccountStore`].
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::accounts::{
        AccountCleanup, AccountStore, DiscordProfile, LinkCodeIssue, LinkCodeVerdict, LinkNotice,
        LinkOutcome, NewLink, ProvisioningLimits, RedeemedCode, Reservation, retry_at,
    },
};
use sqlx::{FromRow, PgConnection, PgPool};
use subtle::ConstantTimeEq;

use crate::{
    accounts_sql as sql,
    memory_postgres::{existing_person_id, person_id},
};

/// The window the per-day link-code limit counts over.
pub const CODE_DAY: TimeDelta = TimeDelta::hours(24);

#[derive(FromRow)]
struct ProfileRow {
    platform: String,
    platform_user_id: i64,
    display_name: String,
}

impl From<ProfileRow> for DiscordProfile {
    fn from(row: ProfileRow) -> Self {
        Self {
            person: PersonRef::new(row.platform, row.platform_user_id),
            display_name: row.display_name,
        }
    }
}

#[derive(FromRow)]
struct NoticeRow {
    sub: String,
    email_hint: Option<String>,
    platform: String,
    platform_user_id: i64,
}

impl From<NoticeRow> for LinkNotice {
    fn from(row: NoticeRow) -> Self {
        Self {
            person: PersonRef::new(row.platform, row.platform_user_id),
            sub: row.sub,
            email_hint: row.email_hint.unwrap_or_default(),
        }
    }
}

/// Holds the person's row to the end of the transaction, so that what is counted stays true until
/// it has been acted on.
async fn lock_person(connection: &mut PgConnection, person_id: i64) -> sqlx::Result<()> {
    sqlx::query(sql::LOCK_PERSON)
        .bind(person_id)
        .execute(connection)
        .await?;
    Ok(())
}

async fn requests_since(
    connection: &mut PgConnection,
    person_id: i64,
    since: DateTime<Utc>,
) -> sqlx::Result<Vec<DateTime<Utc>>> {
    sqlx::query_scalar(sql::REQUESTS_SINCE)
        .bind(person_id)
        .bind(since)
        .fetch_all(connection)
        .await
}

async fn end_user_sessions(connection: &mut PgConnection, sub: &str) -> sqlx::Result<()> {
    sqlx::query(sql::END_USER_SESSIONS)
        .bind(sub)
        .execute(connection)
        .await?;
    Ok(())
}

/// Whether a constraint refused the write (SQLSTATE class 23).
fn violates_a_constraint(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|e| e.code());
    code.is_some_and(|code| code.starts_with("23"))
}

pub struct PostgresAccountStore {
    pool: PgPool,
}

impl PostgresAccountStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn try_link(&self, new: &NewLink, now: DateTime<Utc>) -> sqlx::Result<LinkOutcome> {
        let mut tx = self.pool.begin().await?;
        let code: Option<(i64, Vec<u8>)> = sqlx::query_as(sql::LOCK_LIVE_CODE)
            .bind(&new.code_sha256)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((person_id, email_hmac)) = code else {
            return Ok(LinkOutcome::BadCode);
        };
        if !bool::from(email_hmac.ct_eq(&new.email_hmac)) {
            tx.commit().await?;
            return Ok(LinkOutcome::OtherEmail);
        }
        let owner: Option<i64> = sqlx::query_scalar(sql::SUBJECT_OWNER)
            .bind(&new.sub)
            .fetch_optional(&mut *tx)
            .await?;
        if owner.is_some_and(|owner| owner != person_id) {
            tx.commit().await?;
            return Ok(LinkOutcome::SubjectTaken);
        }
        let previous: Option<String> = sqlx::query_scalar(sql::LINKED_SUBJECT)
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?;
        sqlx::query(sql::UPSERT_LINK)
            .bind(person_id)
            .bind(&new.issuer)
            .bind(&new.sub)
            .bind(&new.email_hint)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        if let Some(previous) = previous.filter(|previous| *previous != new.sub) {
            end_user_sessions(&mut tx, &previous).await?;
        }
        sqlx::query(sql::USE_CODE)
            .bind(now)
            .bind(&new.code_sha256)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(LinkOutcome::Linked)
    }
}

#[async_trait]
impl AccountStore for PostgresAccountStore {
    async fn last_requests(
        &self,
        person: &PersonRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Vec<DateTime<Utc>>> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = existing_person_id(&mut connection, person).await? else {
            return Ok(Vec::new());
        };
        Ok(requests_since(&mut connection, person_id, since).await?)
    }

    async fn reserve(
        &self,
        person: &PersonRef,
        email_hmac: &[u8],
        consent_version: i32,
        now: DateTime<Utc>,
        limits: &ProvisioningLimits,
    ) -> anyhow::Result<Reservation> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person).await?;
        lock_person(&mut tx, person_id).await?;
        let earlier = requests_since(&mut tx, person_id, now - limits.month).await?;
        if let Some(wait) = retry_at(&earlier, now, limits) {
            tx.commit().await?;
            return Ok(Reservation {
                request_id: None,
                retry_at: Some(wait),
            });
        }
        sqlx::query(sql::INSERT_CONSENT)
            .bind(person_id)
            .bind(consent_version)
            .bind(email_hmac)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        let request_id = sqlx::query_scalar(sql::INSERT_REQUEST)
            .bind(person_id)
            .bind(email_hmac)
            .bind(now)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Reservation {
            request_id: Some(request_id),
            retry_at: None,
        })
    }

    async fn release(&self, request_id: i64) -> anyhow::Result<()> {
        sqlx::query(sql::DELETE_REQUEST)
            .bind(request_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn issue_link_code(
        &self,
        person: &PersonRef,
        code_sha256: &[u8],
        now: DateTime<Utc>,
        ttl: TimeDelta,
        per_day: usize,
    ) -> anyhow::Result<LinkCodeIssue> {
        let refused = |verdict, retry_at| Ok(LinkCodeIssue { verdict, retry_at });
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = existing_person_id(&mut tx, person).await? else {
            return refused(LinkCodeVerdict::NoConsent, None);
        };
        lock_person(&mut tx, person_id).await?;
        let email_hmac: Option<Vec<u8>> = sqlx::query_scalar(sql::LATEST_CONSENT)
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(email_hmac) = email_hmac else {
            tx.commit().await?;
            return refused(LinkCodeVerdict::NoConsent, None);
        };
        let (issued, oldest): (i64, Option<DateTime<Utc>>) = sqlx::query_as(sql::CODES_SINCE)
            .bind(person_id)
            .bind(now - CODE_DAY)
            .fetch_one(&mut *tx)
            .await?;
        if issued >= crate::sql::limit(per_day) {
            tx.commit().await?;
            return refused(LinkCodeVerdict::Limited, oldest.map(|at| at + CODE_DAY));
        }
        sqlx::query(sql::SUPERSEDE_CODES)
            .bind(now)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(sql::INSERT_CODE)
            .bind(code_sha256)
            .bind(person_id)
            .bind(email_hmac)
            .bind(now)
            .bind(now + ttl)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(LinkCodeIssue {
            verdict: LinkCodeVerdict::Issued,
            retry_at: None,
        })
    }

    async fn redeem_link_code(
        &self,
        code_sha256: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<RedeemedCode>> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(sql::REDEEM_CODE)
            .bind(now)
            .bind(code_sha256)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(person_id, email_hmac)| RedeemedCode {
            person_id,
            email_hmac,
        }))
    }

    async fn cleanup(
        &self,
        now: DateTime<Utc>,
        limits: &ProvisioningLimits,
    ) -> anyhow::Result<AccountCleanup> {
        let mut tx = self.pool.begin().await?;
        let requests = sqlx::query(sql::DELETE_OLD_REQUESTS)
            .bind(now - limits.month)
            .execute(&mut *tx)
            .await?;
        let codes = sqlx::query(sql::DELETE_OLD_CODES)
            .bind(now - CODE_DAY)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(AccountCleanup {
            requests: requests.rows_affected(),
            codes: codes.rows_affected(),
        })
    }

    async fn link(&self, new: &NewLink, now: DateTime<Utc>) -> anyhow::Result<LinkOutcome> {
        match self.try_link(new, now).await {
            // The same subject linked by somebody else in between: the unique `sub` refused the
            // second, and nothing of this one was written.
            Err(error) if violates_a_constraint(&error) => Ok(LinkOutcome::SubjectTaken),
            outcome => Ok(outcome?),
        }
    }

    async fn code_holder(
        &self,
        code_sha256: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<DiscordProfile>> {
        let row: Option<ProfileRow> = sqlx::query_as(sql::CODE_HOLDER)
            .bind(code_sha256)
            .bind(now)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(DiscordProfile::from))
    }

    async fn linked_person(&self, sub: &str) -> anyhow::Result<Option<PersonRef>> {
        let row: Option<(String, i64)> = sqlx::query_as(sql::LINKED_PERSON)
            .bind(sub)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(platform, id)| PersonRef::new(platform, id)))
    }

    async fn linked_profile(&self, sub: &str) -> anyhow::Result<Option<DiscordProfile>> {
        let row: Option<ProfileRow> = sqlx::query_as(sql::LINKED_PROFILE)
            .bind(sub)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(DiscordProfile::from))
    }

    async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = existing_person_id(&mut tx, person).await? else {
            return Ok(false);
        };
        let sub: Option<String> = sqlx::query_scalar(sql::DELETE_LINK)
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(sub) = sub else {
            return Ok(false);
        };
        end_user_sessions(&mut tx, &sub).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn unannounced_links(&self, limit: usize) -> anyhow::Result<Vec<LinkNotice>> {
        let rows: Vec<NoticeRow> = sqlx::query_as(sql::UNANNOUNCED_LINKS)
            .bind(crate::sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(LinkNotice::from).collect())
    }

    async fn mark_announced(&self, notice: &LinkNotice, now: DateTime<Utc>) -> anyhow::Result<()> {
        sqlx::query(sql::MARK_ANNOUNCED)
            .bind(now)
            .bind(&notice.sub)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
