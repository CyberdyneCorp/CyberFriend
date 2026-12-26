//! Store for the web user area's sessions: `user_session`.
//!
//! Hashes and ciphertext only; the user area's service seals the tokens before anything reaches this
//! adapter.
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::admin::user::store::{
    RefreshedUserTokens, UserSessionRecord, UserSessionStore,
};
use sqlx::{FromRow, PgPool};

use crate::admin_sql;

#[derive(FromRow)]
struct SessionRow {
    id_hash: String,
    sub: String,
    email: Option<String>,
    access_token_enc: Vec<u8>,
    refresh_token_enc: Option<Vec<u8>>,
    id_token_enc: Vec<u8>,
    access_expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    fresh_auth_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl From<SessionRow> for UserSessionRecord {
    fn from(row: SessionRow) -> Self {
        Self {
            id_hash: row.id_hash,
            sub: row.sub,
            email: row.email,
            access_token_enc: row.access_token_enc,
            refresh_token_enc: row.refresh_token_enc,
            id_token_enc: row.id_token_enc,
            access_expires_at: row.access_expires_at,
            created_at: row.created_at,
            last_seen_at: row.last_seen_at,
            expires_at: row.expires_at,
            fresh_auth_at: row.fresh_auth_at,
            revoked_at: row.revoked_at,
        }
    }
}

pub struct PostgresUserSessionStore {
    pool: PgPool,
}

impl PostgresUserSessionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UserSessionStore for PostgresUserSessionStore {
    async fn create(&self, session: UserSessionRecord) -> anyhow::Result<()> {
        sqlx::query(admin_sql::INSERT_USER_SESSION)
            .bind(session.id_hash)
            .bind(session.sub)
            .bind(session.email)
            .bind(session.access_token_enc)
            .bind(session.refresh_token_enc)
            .bind(session.id_token_enc)
            .bind(session.access_expires_at)
            .bind(session.created_at)
            .bind(session.last_seen_at)
            .bind(session.expires_at)
            .bind(session.fresh_auth_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<UserSessionRecord>> {
        let row: Option<SessionRow> = sqlx::query_as(admin_sql::LIVE_USER_SESSION)
            .bind(id_hash)
            .bind(now)
            .bind(now - idle)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(UserSessionRecord::from))
    }

    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedUserTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let updated = sqlx::query(admin_sql::REFRESH_USER_SESSION)
            .bind(tokens.access_token_enc)
            .bind(tokens.refresh_token_enc)
            .bind(tokens.id_token_enc)
            .bind(tokens.access_expires_at)
            .bind(tokens.expires_at)
            .bind(now)
            .bind(id_hash)
            .execute(&self.pool)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    async fn touch(&self, id_hash: &str, now: DateTime<Utc>) -> anyhow::Result<()> {
        sqlx::query(admin_sql::TOUCH_USER_SESSION)
            .bind(now)
            .bind(id_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn revoke(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<UserSessionRecord>> {
        let row: Option<SessionRow> = sqlx::query_as(admin_sql::REVOKE_USER_SESSION)
            .bind(now)
            .bind(id_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(UserSessionRecord::from))
    }

    async fn revoke_subject(&self, sub: &str, now: DateTime<Utc>) -> anyhow::Result<u64> {
        let revoked = sqlx::query(admin_sql::REVOKE_USER_SESSIONS_OF)
            .bind(now)
            .bind(sub)
            .execute(&self.pool)
            .await?;
        Ok(revoked.rows_affected())
    }
}
