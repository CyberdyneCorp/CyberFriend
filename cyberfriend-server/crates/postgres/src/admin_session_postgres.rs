//! Stores for console sign-in: `admin_login` and `admin_session`.
//!
//! The rows hold hashes and ciphertext only; the sign-in service encrypts before anything reaches
//! these adapters.
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::admin::oidc::store::{
    LoginRecord, LoginStore, RefreshedTokens, SessionRecord, SessionStore,
};
use sqlx::{FromRow, PgPool};

use crate::admin_sql;

#[derive(FromRow)]
struct LoginRow {
    state_hash: String,
    nonce_hash: String,
    verifier_enc: Vec<u8>,
    binding_hash: String,
    purpose: String,
    link_code_hash: Option<String>,
    max_age: Option<i32>,
    expires_at: DateTime<Utc>,
}

impl From<LoginRow> for LoginRecord {
    fn from(row: LoginRow) -> Self {
        Self {
            state_hash: row.state_hash,
            nonce_hash: row.nonce_hash,
            verifier_enc: row.verifier_enc,
            binding_hash: row.binding_hash,
            expires_at: row.expires_at,
            purpose: row.purpose,
            link_code_hash: row.link_code_hash,
            max_age: row.max_age.map(i64::from),
        }
    }
}

pub struct PostgresLoginStore {
    pool: PgPool,
}

impl PostgresLoginStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl LoginStore for PostgresLoginStore {
    async fn begin(&self, login: LoginRecord, now: DateTime<Utc>) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(admin_sql::FORGET_EXPIRED_ADMIN_LOGINS)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        sqlx::query(admin_sql::INSERT_ADMIN_LOGIN)
            .bind(login.state_hash)
            .bind(login.nonce_hash)
            .bind(login.verifier_enc)
            .bind(login.binding_hash)
            .bind(login.purpose)
            .bind(login.link_code_hash)
            .bind(login.max_age)
            .bind(login.expires_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn consume(
        &self,
        state_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<LoginRecord>> {
        let row: Option<LoginRow> = sqlx::query_as(admin_sql::CONSUME_ADMIN_LOGIN)
            .bind(now)
            .bind(state_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(LoginRecord::from))
    }
}

#[derive(FromRow)]
struct SessionRow {
    id_hash: String,
    sub: String,
    email: Option<String>,
    roles: Option<Vec<String>>,
    access_token_enc: Vec<u8>,
    refresh_token_enc: Option<Vec<u8>>,
    id_token_enc: Vec<u8>,
    access_expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
}

impl From<SessionRow> for SessionRecord {
    fn from(row: SessionRow) -> Self {
        Self {
            id_hash: row.id_hash,
            sub: row.sub,
            email: row.email,
            roles: row.roles.unwrap_or_default(),
            access_token_enc: row.access_token_enc,
            refresh_token_enc: row.refresh_token_enc,
            id_token_enc: row.id_token_enc,
            access_expires_at: row.access_expires_at,
            created_at: row.created_at,
            last_seen_at: row.last_seen_at,
            expires_at: row.expires_at,
            revoked_at: row.revoked_at,
        }
    }
}

pub struct PostgresSessionStore {
    pool: PgPool,
}

impl PostgresSessionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SessionStore for PostgresSessionStore {
    async fn create(&self, session: SessionRecord) -> anyhow::Result<()> {
        sqlx::query(admin_sql::INSERT_ADMIN_SESSION)
            .bind(session.id_hash)
            .bind(session.sub)
            .bind(session.email)
            .bind(session.roles)
            .bind(session.access_token_enc)
            .bind(session.refresh_token_enc)
            .bind(session.id_token_enc)
            .bind(session.access_expires_at)
            .bind(session.created_at)
            .bind(session.last_seen_at)
            .bind(session.expires_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<SessionRecord>> {
        let row: Option<SessionRow> = sqlx::query_as(admin_sql::LIVE_ADMIN_SESSION)
            .bind(id_hash)
            .bind(now)
            .bind(now - idle)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(SessionRecord::from))
    }

    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let updated = sqlx::query(admin_sql::REFRESH_ADMIN_SESSION)
            .bind(tokens.roles)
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
        sqlx::query(admin_sql::TOUCH_ADMIN_SESSION)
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
    ) -> anyhow::Result<Option<SessionRecord>> {
        let row: Option<SessionRow> = sqlx::query_as(admin_sql::REVOKE_ADMIN_SESSION)
            .bind(now)
            .bind(id_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(SessionRecord::from))
    }
}
