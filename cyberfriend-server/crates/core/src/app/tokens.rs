//! Bearer credentials that *determine* the viewer.
//!
//! The MCP endpoint is the one service given a public domain, so anything the caller says about
//! itself is an assertion: a `viewer` request parameter would let an attacker simply name someone
//! with broader access. So a token maps to exactly one person, the mapping lives on the server, and
//! the request has no field capable of selecting a different one. The blast radius of a leaked
//! token is one person's view rather than the whole corpus.
//!
//! Only hashes are stored: a database dump, a log line or a backup yields nothing that can be
//! replayed against the endpoint.
use std::{
    fmt,
    sync::{Mutex, MutexGuard},
};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::clock::{Clock, system_clock};
use crate::domain::identity::PersonRef;

/// Marks our tokens in logs and secret scanners. Carries no entropy.
pub const TOKEN_PREFIX: &str = "cfm_";

pub const TOKEN_ENTROPY_BYTES: usize = 32;

/// A fresh credential. Returned once, at issue, and never recoverable.
pub fn generate_token() -> String {
    let mut entropy = [0; TOKEN_ENTROPY_BYTES];
    OsRng.fill_bytes(&mut entropy);
    format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(entropy))
}

/// The stored form of a token.
///
/// A single SHA-256 rather than a password KDF, deliberately: the token is 256 bits of CSPRNG
/// output, so there is no dictionary to slow down, and a KDF would only add latency to every tool
/// call.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token))
}

/// Constant-time comparison, for stores that scan rather than index.
pub fn hashes_match(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

/// A newly minted credential.
///
/// `token` is plaintext and exists only in the return value of `issue`. It is never persisted, so
/// losing it means rotating rather than recovering, and it is left out of the debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedToken {
    pub person: PersonRef,
    pub token: String,
    pub token_hash: String,
    pub label: String,
}

impl IssuedToken {
    /// Mints a credential. A store persists the hash and returns this.
    pub fn mint(person: PersonRef, label: impl Into<String>) -> Self {
        let token = generate_token();
        Self {
            person,
            token_hash: hash_token(&token),
            token,
            label: label.into(),
        }
    }
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedToken")
            .field("person", &self.person)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// A stored credential, without the credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRecord {
    pub person: PersonRef,
    pub token_hash: String,
    pub label: String,
    pub issued_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl TokenRecord {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// Reviewing and withdrawing credentials, without the power to mint one.
///
/// Minting a credential is a grant of read access to one person's whole view of Discord, so a
/// surface not trusted with the corpus, such as the admin console, is handed this trait only: a
/// route that tried to mint does not compile. `active_tokens` returns hashes and labels, never a
/// credential, and `revoke` can only narrow what exists.
#[async_trait]
pub trait TokenDirectory: Send + Sync {
    /// Revokes every live credential of one person. Returns how many.
    async fn revoke(&self, person: &PersonRef) -> anyhow::Result<u64>;

    /// Live credentials, for an operator audit. Hashes only.
    async fn active_tokens(&self) -> anyhow::Result<Vec<TokenRecord>>;
}

/// The mapping from a token to a person.
///
/// There is no method that takes a person and returns content, and none that takes a token and
/// returns anything but the one person it was issued to: impersonation has no entry point here.
/// Held only by the MCP surface and by the command that issues tokens; see [`TokenDirectory`] for
/// what the console gets instead.
#[async_trait]
pub trait TokenStore: TokenDirectory {
    /// The person this credential acts as, or `None` if it is not valid.
    ///
    /// Identical for an unknown token and a revoked one: the caller learns only that the credential
    /// does not work.
    async fn person_for_token(&self, token: &str) -> anyhow::Result<Option<PersonRef>>;

    /// Mints an additional credential for one person.
    async fn issue(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken>;

    /// Replaces one person's credentials, leaving everyone else's alone.
    ///
    /// Scoped to the person on purpose: rotation is routine, and one that forced everyone else to
    /// re-key would simply not be done.
    async fn rotate(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken>;
}

/// A token store for tests and single-process development. Stores hashes like the real one.
pub struct InMemoryTokenStore {
    records: Mutex<IndexMap<String, TokenRecord>>,
    clock: Clock,
}

impl Default for InMemoryTokenStore {
    fn default() -> Self {
        Self {
            records: Mutex::default(),
            clock: system_clock(),
        }
    }
}

impl InMemoryTokenStore {
    fn records(&self) -> MutexGuard<'_, IndexMap<String, TokenRecord>> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl TokenDirectory for InMemoryTokenStore {
    async fn revoke(&self, person: &PersonRef) -> anyhow::Result<u64> {
        let now = (self.clock)();
        let mut revoked = 0;
        for record in self.records().values_mut() {
            if record.person == *person && record.is_active() {
                record.revoked_at = Some(now);
                revoked += 1;
            }
        }
        Ok(revoked)
    }

    async fn active_tokens(&self) -> anyhow::Result<Vec<TokenRecord>> {
        let records = self.records();
        Ok(records
            .values()
            .filter(|r| r.is_active())
            .cloned()
            .collect())
    }
}

#[async_trait]
impl TokenStore for InMemoryTokenStore {
    async fn person_for_token(&self, token: &str) -> anyhow::Result<Option<PersonRef>> {
        let records = self.records();
        let live = records.get(&hash_token(token)).filter(|r| r.is_active());
        Ok(live.map(|r| r.person.clone()))
    }

    async fn issue(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken> {
        let issued = IssuedToken::mint(person.clone(), label);
        let record = TokenRecord {
            person: person.clone(),
            token_hash: issued.token_hash.clone(),
            label: label.into(),
            issued_at: (self.clock)(),
            revoked_at: None,
        };
        self.records().insert(issued.token_hash.clone(), record);
        Ok(issued)
    }

    async fn rotate(&self, person: &PersonRef, label: &str) -> anyhow::Result<IssuedToken> {
        self.revoke(person).await?;
        self.issue(person, label).await
    }
}
