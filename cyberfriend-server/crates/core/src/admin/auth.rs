//! Who a console credential names, and the port it is looked up through.
//!
//! A token is issued to one named operator and stored as a hash, so the change record can say "Ana
//! enabled this" rather than "the token did it". Every write is keyed on one operator, so withdrawing
//! one person's access leaves everybody else working, which is what decides whether revocation
//! happens when someone leaves.
use std::{
    fmt,
    sync::{LazyLock, Mutex, MutexGuard},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use regex::Regex;

use super::oidc::crypto::random_value;
use crate::app::{
    clock::{Clock, system_clock},
    tokens::hash_token,
};

/// Distinct from the MCP prefix, so a credential pasted into the wrong surface, or found in a log, is
/// identifiable as the console's. Carries no entropy.
pub const ADMIN_TOKEN_PREFIX: &str = "cfa_";

/// The change record's actor for a signed-in person is `oidc:<sub>`.
///
/// Operator names cannot contain ':', so no token holder can be recorded as one.
pub const OIDC_ACTOR_PREFIX: &str = "oidc:";

/// Names appear verbatim in the change record and in log lines, so nothing in one needs escaping. In
/// particular no ':', which the record reserves for actors that are not operators (see
/// [`SHELL_ACTOR`](super::audit::SHELL_ACTOR)).
pub const OPERATOR_NAME: &str = r"\A[a-z0-9][a-z0-9._-]{0,63}\z";

static OPERATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(OPERATOR_NAME).expect("a constant pattern"));

/// The name given cannot be an operator's.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("operator name {0:?} must match {OPERATOR_NAME}")]
pub struct InvalidOperatorName(pub String);

/// The named holder of a console token, and the actor the change record names.
///
/// A name, and nothing else: what the holder may do depends on how the console is configured, not on
/// the name. Constructing one checks it, so the field is private.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Operator {
    name: String,
}

impl Operator {
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidOperatorName> {
        let name = name.into();
        if OPERATOR.is_match(&name) {
            Ok(Self { name })
        } else {
            Err(InvalidOperatorName(name))
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for Operator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// Who the change record names for a request, and what to show beside it.
///
/// `name` is an operator name for a token and `oidc:<sub>` for a signed-in person; `display` is the
/// person's email, kept in its own column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub name: String,
    pub display: Option<String>,
}

/// A console role. Admin implies operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Operator,
    Admin,
}

impl Role {
    pub const ALL: [Self; 2] = [Self::Operator, Self::Admin];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }
}

/// A newly minted console credential.
///
/// `token` is plaintext and exists only in the return value of `issue`. It is never persisted, so a
/// lost credential is rotated rather than recovered, and it is left out of the debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedOperatorToken {
    pub operator: Operator,
    pub token: String,
    pub token_hash: String,
    pub label: String,
}

impl IssuedOperatorToken {
    /// Mints a credential. A store persists the hash and returns this.
    pub fn mint(operator: Operator, label: impl Into<String>) -> Self {
        let token = generate_admin_token();
        Self {
            operator,
            token_hash: hash_token(&token),
            token,
            label: label.into(),
        }
    }
}

impl fmt::Debug for IssuedOperatorToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedOperatorToken")
            .field("operator", &self.operator)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// A stored credential, without the credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorTokenRecord {
    pub operator: Operator,
    pub token_hash: String,
    pub label: String,
    pub issued_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl OperatorTokenRecord {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// A fresh console credential. Returned once, at issue, never recoverable.
pub fn generate_admin_token() -> String {
    format!("{ADMIN_TOKEN_PREFIX}{}", random_value())
}

/// The mapping from a credential to an operator.
///
/// No method takes a name and returns a credential already issued, and none takes a credential and
/// returns anything but the one operator it was issued to: impersonation has no entry point here.
#[async_trait]
pub trait OperatorTokens: Send + Sync {
    /// The operator this credential acts as, or `None` if it does not work.
    ///
    /// Identical for an unknown credential and a revoked one: the caller learns nothing else.
    async fn operator_for_token(&self, token: &str) -> anyhow::Result<Option<Operator>>;

    /// Mints a credential for one named operator.
    async fn issue(&self, operator: &Operator, label: &str) -> anyhow::Result<IssuedOperatorToken>;

    /// Revokes every live credential of one operator. Returns how many.
    async fn revoke(&self, operator: &Operator) -> anyhow::Result<u64>;

    /// How many working credentials one operator holds, so the change record can carry a before and
    /// an after for a grant or a withdrawal.
    async fn live_credentials(&self, operator: &Operator) -> anyhow::Result<u64>;

    /// Live credentials, for an operator review. Hashes only.
    async fn active_tokens(&self) -> anyhow::Result<Vec<OperatorTokenRecord>>;
}

/// An operator token store for tests and single-process development. Stores hashes like the real one.
pub struct InMemoryOperatorTokens {
    records: Mutex<IndexMap<String, OperatorTokenRecord>>,
    clock: Clock,
}

impl Default for InMemoryOperatorTokens {
    fn default() -> Self {
        Self {
            records: Mutex::default(),
            clock: system_clock(),
        }
    }
}

impl InMemoryOperatorTokens {
    fn records(&self) -> MutexGuard<'_, IndexMap<String, OperatorTokenRecord>> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl OperatorTokens for InMemoryOperatorTokens {
    async fn operator_for_token(&self, token: &str) -> anyhow::Result<Option<Operator>> {
        let records = self.records();
        let live = records.get(&hash_token(token)).filter(|r| r.is_active());
        Ok(live.map(|r| r.operator.clone()))
    }

    async fn issue(&self, operator: &Operator, label: &str) -> anyhow::Result<IssuedOperatorToken> {
        let issued = IssuedOperatorToken::mint(operator.clone(), label);
        let record = OperatorTokenRecord {
            operator: operator.clone(),
            token_hash: issued.token_hash.clone(),
            label: label.to_owned(),
            issued_at: (self.clock)(),
            revoked_at: None,
        };
        self.records().insert(issued.token_hash.clone(), record);
        Ok(issued)
    }

    async fn revoke(&self, operator: &Operator) -> anyhow::Result<u64> {
        let now = (self.clock)();
        let mut revoked = 0;
        for record in self.records().values_mut() {
            if record.operator == *operator && record.is_active() {
                record.revoked_at = Some(now);
                revoked += 1;
            }
        }
        Ok(revoked)
    }

    async fn live_credentials(&self, operator: &Operator) -> anyhow::Result<u64> {
        let records = self.records();
        let live = records
            .values()
            .filter(|r| r.operator == *operator && r.is_active());
        Ok(live.count() as u64)
    }

    async fn active_tokens(&self) -> anyhow::Result<Vec<OperatorTokenRecord>> {
        let records = self.records();
        Ok(records
            .values()
            .filter(|r| r.is_active())
            .cloned()
            .collect())
    }
}
