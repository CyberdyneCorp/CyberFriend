//! The login and session records, their ports, and in-memory stores for tests.
//!
//! Both records hold hashes and ciphertext only: the session id, the state, the nonce and the
//! browser binding as SHA-256, the verifier and the tokens as AES-GCM under the session key.
//! Encryption is the service's job, so an in-memory store keeps exactly what PostgreSQL would, and
//! a test that looks for a stored plaintext fails here as it would there.
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use tokio::sync::Mutex;

pub const ADMIN_PURPOSE: &str = "admin";

/// One sign-in in flight. Used once, within ten minutes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginRecord {
    pub state_hash: String,
    pub nonce_hash: String,
    pub verifier_enc: Vec<u8>,
    pub binding_hash: String,
    pub expires_at: DateTime<Utc>,
    /// [`ADMIN_PURPOSE`] for the console.
    pub purpose: String,
    pub link_code_hash: Option<String>,
    /// Seconds.
    pub max_age: Option<i64>,
}

/// The server half of a `__Host-cf_admin` cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub id_hash: String,
    pub sub: String,
    pub email: Option<String>,
    /// For display and review. Requests take roles from the verified token.
    pub roles: Vec<String>,
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Option<Vec<u8>>,
    pub id_token_enc: Vec<u8>,
    pub access_expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshedTokens {
    pub roles: Vec<String>,
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Option<Vec<u8>>,
    pub id_token_enc: Vec<u8>,
    pub access_expires_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[async_trait]
pub trait LoginStore: Send + Sync {
    /// Stores a new login, dropping those that were used or expired.
    async fn begin(&self, login: LoginRecord, now: DateTime<Utc>) -> anyhow::Result<()>;

    /// The unexpired, unused login for this state, marked used in the same step.
    async fn consume(
        &self,
        state_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<LoginRecord>>;
}

#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn create(&self, session: SessionRecord) -> anyhow::Result<()>;

    /// The session, if not revoked, not expired and seen within `idle`.
    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<SessionRecord>>;

    /// Replaces the tokens after a refresh, and marks the session seen.
    ///
    /// False when the session was revoked meanwhile (a sign-out racing the refresh): nothing is
    /// written, and the caller must not serve it.
    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool>;

    async fn touch(&self, id_hash: &str, now: DateTime<Utc>) -> anyhow::Result<()>;

    /// Revokes a live session and returns it as it was, for sign-out.
    async fn revoke(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<SessionRecord>>;
}

type UsedAt = Option<DateTime<Utc>>;

/// Each login by its state hash, with when it was used.
#[derive(Debug, Default)]
pub struct InMemoryLoginStore {
    pub records: Mutex<BTreeMap<String, (LoginRecord, UsedAt)>>,
}

#[async_trait]
impl LoginStore for InMemoryLoginStore {
    async fn begin(&self, login: LoginRecord, now: DateTime<Utc>) -> anyhow::Result<()> {
        let mut records = self.records.lock().await;
        records.retain(|_, (kept, used_at)| used_at.is_none() && kept.expires_at > now);
        records.insert(login.state_hash.clone(), (login, None));
        Ok(())
    }

    async fn consume(
        &self,
        state_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<LoginRecord>> {
        let mut records = self.records.lock().await;
        let live = records
            .get_mut(state_hash)
            .filter(|(login, used_at)| used_at.is_none() && login.expires_at > now);
        Ok(live.map(|(login, used_at)| {
            *used_at = Some(now);
            login.clone()
        }))
    }
}

#[derive(Debug, Default)]
pub struct InMemorySessionStore {
    pub records: Mutex<BTreeMap<String, SessionRecord>>,
}

#[async_trait]
impl SessionStore for InMemorySessionStore {
    async fn create(&self, session: SessionRecord) -> anyhow::Result<()> {
        let mut records = self.records.lock().await;
        records.insert(session.id_hash.clone(), session);
        Ok(())
    }

    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<SessionRecord>> {
        let records = self.records.lock().await;
        let live = records.get(id_hash).filter(|session| {
            session.revoked_at.is_none()
                && session.expires_at > now
                && session.last_seen_at > now - idle
        });
        Ok(live.cloned())
    }

    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let mut records = self.records.lock().await;
        let Some(session) = records.get_mut(id_hash).filter(|s| s.revoked_at.is_none()) else {
            return Ok(false);
        };
        *session = SessionRecord {
            roles: tokens.roles,
            access_token_enc: tokens.access_token_enc,
            refresh_token_enc: tokens.refresh_token_enc,
            id_token_enc: tokens.id_token_enc,
            access_expires_at: tokens.access_expires_at,
            expires_at: tokens.expires_at,
            last_seen_at: now,
            ..session.clone()
        };
        Ok(true)
    }

    async fn touch(&self, id_hash: &str, now: DateTime<Utc>) -> anyhow::Result<()> {
        if let Some(session) = self.records.lock().await.get_mut(id_hash) {
            session.last_seen_at = now;
        }
        Ok(())
    }

    async fn revoke(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<SessionRecord>> {
        let mut records = self.records.lock().await;
        let live = records.get_mut(id_hash).filter(|s| s.revoked_at.is_none());
        Ok(live.map(|session| {
            let before = session.clone();
            session.revoked_at = Some(now);
            before
        }))
    }
}
