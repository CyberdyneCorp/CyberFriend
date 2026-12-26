//! Configuration an operator may change while the system is running.
//!
//! The vocabulary, not the policy: precedence rules and the setting registry live in
//! `app::configuration`. Two properties of this port are load-bearing:
//!
//! - `load` returns what is stored, and nothing else. "Absent" is how the environment stays in
//!   charge of a setting nobody has overridden; a store that filled the gap would make that
//!   indistinguishable from an override.
//! - Every write records who made it and what it replaced, in the same transaction as the write. An
//!   audit row written afterwards is an audit row a crash can lose.
use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

/// Where a resolved value came from.
///
/// Reported rather than inferred: a setting edited in the console but overridden somewhere else is
/// otherwise indistinguishable from one that did not save.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingSource {
    Database,
    Environment,
    Default,
}

impl SettingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Environment => "environment",
            Self::Default => "default",
        }
    }
}

/// One row of stored configuration, exactly as it was written.
///
/// `raw` is the operator's unparsed text. Parsing belongs to the resolver, which can keep the
/// previous value when the text does not parse; a store that parsed would have to choose between
/// failing over one bad row and silently dropping it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSetting {
    pub key: String,
    pub raw: String,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
}

/// The value of a setting, of one of the types a setting may have.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    ChannelIds(BTreeSet<i64>),
    /// In the operator's order.
    Words(Vec<String>),
    Flag(bool),
    Integer(i64),
    Number(f64),
}

/// A value in force, and the provenance that explains it.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedValue {
    pub value: SettingValue,
    pub source: SettingSource,
    /// Who wrote it, and when. Set only for a value that came from the database: the environment
    /// cannot say who exported a variable.
    pub updated_by: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl ResolvedValue {
    /// A value nobody is on record for.
    pub fn new(value: SettingValue, source: SettingSource) -> Self {
        Self {
            value,
            source,
            updated_by: None,
            updated_at: None,
        }
    }
}

/// Stored configuration and the record of how it got that way.
///
/// `display` is shown beside the operator in the record (a signed-in person's email); it never
/// identifies anyone.
#[async_trait]
pub trait ConfigurationStore: Send + Sync {
    /// Every stored setting.
    ///
    /// Fails rather than returning nothing when the database cannot be reached: "nothing is stored"
    /// means the environment is in charge, and a failed read reported that way would silently undo
    /// every override an operator has made, including the narrowing ones.
    async fn load(&self) -> anyhow::Result<Vec<StoredSetting>>;

    /// Stores `raw` under `key`, recording the operator and what it replaced, in one transaction.
    async fn put(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()>;

    /// Removes a stored setting, so the environment takes it back.
    ///
    /// Records the removal with the value that was removed. Clearing a key that is not stored
    /// changes nothing and records nothing.
    async fn clear(&self, key: &str, operator: &str, display: Option<&str>) -> anyhow::Result<()>;

    /// Records a change that was refused, and why.
    ///
    /// The attempted value is deliberately not part of this call. The most likely refusal is
    /// somebody pasting a credential into the console, and an audit trail that preserved the
    /// rejected text would turn every such mistake into a stored secret.
    async fn record_refusal(
        &self,
        key: &str,
        operator: &str,
        reason: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()>;
}
