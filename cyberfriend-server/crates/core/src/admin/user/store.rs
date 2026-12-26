//! The `user_session` record, its port, and an in-memory store for tests.
//!
//! The same shape as the console's session without roles (a plain user has none that matter here)
//! and with `fresh_auth_at`, the verified `auth_time` of the last sign-in made with `max_age`. Hashes
//! and ciphertext only: the id as SHA-256, the tokens as AES-GCM under the session key, sealed by the
//! service.
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use tokio::sync::Mutex;

/// The server half of a `__Host-cf_user` cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSessionRecord {
    pub id_hash: String,
    pub sub: String,
    pub email: Option<String>,
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Option<Vec<u8>>,
    pub id_token_enc: Vec<u8>,
    pub access_expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub fresh_auth_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshedUserTokens {
    pub access_token_enc: Vec<u8>,
    pub refresh_token_enc: Option<Vec<u8>>,
    pub id_token_enc: Vec<u8>,
    pub access_expires_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[async_trait]
pub trait UserSessionStore: Send + Sync {
    async fn create(&self, session: UserSessionRecord) -> anyhow::Result<()>;

    /// The session, if not revoked, not expired and seen within `idle`.
    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<UserSessionRecord>>;

    /// Replaces the tokens after a refresh; `false` if the session was revoked meanwhile.
    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedUserTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool>;

    async fn touch(&self, id_hash: &str, now: DateTime<Utc>) -> anyhow::Result<()>;

    /// Revokes a live session and returns it, or `None`.
    async fn revoke(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<UserSessionRecord>>;

    /// Revokes every live session of one account. Returns how many.
    async fn revoke_subject(&self, sub: &str, now: DateTime<Utc>) -> anyhow::Result<u64>;
}

#[derive(Debug, Default)]
pub struct InMemoryUserSessionStore {
    pub records: Mutex<BTreeMap<String, UserSessionRecord>>,
}

impl InMemoryUserSessionStore {
    /// What unlinking and the purge do to a subject's sessions, for tests.
    pub async fn end_subject(&self, sub: &str) {
        self.records
            .lock()
            .await
            .retain(|_, session| session.sub != sub);
    }
}

#[async_trait]
impl UserSessionStore for InMemoryUserSessionStore {
    async fn create(&self, session: UserSessionRecord) -> anyhow::Result<()> {
        let mut records = self.records.lock().await;
        records.insert(session.id_hash.clone(), session);
        Ok(())
    }

    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<UserSessionRecord>> {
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
        tokens: RefreshedUserTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let mut records = self.records.lock().await;
        let Some(session) = records.get_mut(id_hash).filter(|s| s.revoked_at.is_none()) else {
            return Ok(false);
        };
        *session = UserSessionRecord {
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
    ) -> anyhow::Result<Option<UserSessionRecord>> {
        let mut records = self.records.lock().await;
        let live = records.get_mut(id_hash).filter(|s| s.revoked_at.is_none());
        Ok(live.map(|session| {
            let before = session.clone();
            session.revoked_at = Some(now);
            before
        }))
    }

    async fn revoke_subject(&self, sub: &str, now: DateTime<Utc>) -> anyhow::Result<u64> {
        let mut revoked = 0;
        for session in self.records.lock().await.values_mut() {
            if session.sub == sub && session.revoked_at.is_none() {
                session.revoked_at = Some(now);
                revoked += 1;
            }
        }
        Ok(revoked)
    }
}
