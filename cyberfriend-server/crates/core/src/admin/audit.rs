//! The change record: who changed which setting, from what, to what, and when.
//!
//! Configuration that changes without a deploy changes without review, so this record is the only
//! review that remains. Three properties decide whether it is worth having:
//!
//! - **Attributable.** The operator comes from the credential, never from the request.
//! - **Append-only.** The port has one write method, and a trigger in the database refuses UPDATE and
//!   DELETE, because a trait only binds the code that went through it.
//! - **Refusals included.** After an incident the interesting question is usually "what did it decline
//!   to do".
//!
//! Enabling a state-changing federated tool is an [`ChangeKind::Escalation`] and not an ordinary edit:
//! it widens what the agent may do to the world.
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{
    auth::{Actor, Operator},
    oidc::config::SECRET_VARS,
};
use crate::{
    app::clock::{Clock, system_clock},
    pytext,
};

/// The actor for a change made from the operator CLI rather than the console.
///
/// The first console credential has to be issued by somebody who holds none. Operator names cannot
/// contain ':', so no real operator can forge this one.
pub const SHELL_ACTOR: &str = "cli:shell";

/// Settings the console may neither read nor write, besides [`SECRET_VARS`].
const SECRET_SETTINGS: [&str; 3] = ["discord_token", "llm_api_key", "database_url"];

/// Whether `setting` is one the console may never read, write or record.
///
/// The record is written by the same code path that refuses the change, and a refusal recorded with
/// the value it refused would put the secret in the one table built to be kept forever.
pub fn is_secret_setting(setting: &str) -> bool {
    let name = pytext::strip(setting).to_lowercase();
    SECRET_SETTINGS.contains(&name.as_str())
        || SECRET_VARS.iter().any(|var| var.to_lowercase() == name)
}

/// Whoever a console change is attributed to: an [`Operator`] or an [`Actor`].
pub trait Acting: Send + Sync {
    /// What the record's actor column holds: an operator name, or `oidc:<sub>`.
    fn name(&self) -> &str;

    /// Shown beside it: a signed-in person's email.
    fn display(&self) -> Option<&str>;
}

impl Acting for Operator {
    fn name(&self) -> &str {
        Operator::name(self)
    }

    /// Nothing beyond the name: a token holder is shown as their name.
    fn display(&self) -> Option<&str> {
        None
    }
}

impl Acting for Actor {
    fn name(&self) -> &str {
        &self.name
    }

    fn display(&self) -> Option<&str> {
        self.display.as_deref()
    }
}

/// Why a change cannot be written to the record.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UnrecordableChange {
    #[error("a change must name who made it")]
    NoOperator,
    #[error("a change must name what it changed")]
    NoSetting,
    /// A change naming an environment-only secret reached the record.
    #[error("{0} is environment-only and must not reach the record")]
    SecretNeverRecorded(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    /// An ordinary edit that took effect.
    Applied,
    /// An attempt the system rejected. `reason` says why.
    Refused,
    /// A change that widened what the agent may do, or who may use the console. Distinct from
    /// `Applied` so that "what got more permissive, and who did it" is a filter.
    Escalation,
}

impl ChangeKind {
    pub const ALL: [Self; 3] = [Self::Applied, Self::Refused, Self::Escalation];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Refused => "refused",
            Self::Escalation => "escalation",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// What a change did: the setting, how it ended, and the values around it.
///
/// `before` and `after` are rendered strings rather than typed values: the record outlives the schema
/// of whatever was being configured.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    pub setting: &'a str,
    pub kind: ChangeKind,
    pub before: Option<&'a str>,
    pub after: Option<&'a str>,
    pub reason: Option<&'a str>,
}

/// One change that may be recorded. Constructing it is checking it, so the fields are private.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigurationChange {
    operator: String,
    operator_display: Option<String>,
    setting: String,
    kind: ChangeKind,
    before: Option<String>,
    after: Option<String>,
    reason: Option<String>,
}

impl ConfigurationChange {
    /// `display` is shown beside the operator: a signed-in person's email, never an identity.
    pub fn new(
        operator: &str,
        display: Option<&str>,
        change: Change<'_>,
    ) -> Result<Self, UnrecordableChange> {
        if pytext::strip(operator).is_empty() {
            return Err(UnrecordableChange::NoOperator);
        }
        if pytext::strip(change.setting).is_empty() {
            return Err(UnrecordableChange::NoSetting);
        }
        if is_secret_setting(change.setting) {
            let setting = change.setting.to_owned();
            return Err(UnrecordableChange::SecretNeverRecorded(setting));
        }
        Ok(Self {
            operator: operator.to_owned(),
            operator_display: display.map(str::to_owned),
            setting: change.setting.to_owned(),
            kind: change.kind,
            before: change.before.map(str::to_owned),
            after: change.after.map(str::to_owned),
            reason: change.reason.map(str::to_owned),
        })
    }

    pub fn operator(&self) -> &str {
        &self.operator
    }

    pub fn operator_display(&self) -> Option<&str> {
        self.operator_display.as_deref()
    }

    pub fn setting(&self) -> &str {
        &self.setting
    }

    pub fn kind(&self) -> ChangeKind {
        self.kind
    }

    pub fn before(&self) -> Option<&str> {
        self.before.as_deref()
    }

    pub fn after(&self) -> Option<&str> {
        self.after.as_deref()
    }

    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// The entry this becomes once it is written as `sequence` at `recorded_at`.
    pub fn recorded(&self, sequence: i64, recorded_at: DateTime<Utc>) -> ChangeRecord {
        let change = self.clone();
        ChangeRecord {
            sequence,
            recorded_at,
            operator: change.operator,
            setting: change.setting,
            kind: change.kind,
            before: change.before,
            after: change.after,
            reason: change.reason,
            operator_display: change.operator_display,
        }
    }
}

/// One written entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRecord {
    pub sequence: i64,
    pub recorded_at: DateTime<Utc>,
    pub operator: String,
    pub setting: String,
    pub kind: ChangeKind,
    pub before: Option<String>,
    pub after: Option<String>,
    pub reason: Option<String>,
    pub operator_display: Option<String>,
}

/// Append and read. An edit or a deletion is not something a caller can express, so no console route
/// can reach one.
#[async_trait]
pub trait ChangeRecordStore: Send + Sync {
    /// Writes one entry, at the store's own time unless `now` is given. Returns what was written.
    async fn record(
        &self,
        change: &ConfigurationChange,
        now: Option<DateTime<Utc>>,
    ) -> anyhow::Result<ChangeRecord>;

    /// The newest entries first, for the console's audit view.
    async fn recent(&self, limit: usize) -> anyhow::Result<Vec<ChangeRecord>>;
}

/// How many entries the audit view shows when it does not say.
pub const DEFAULT_RECENT: usize = 100;

// The console path takes an `Acting`, which only the authenticated request hands out, so a handler
// cannot attribute a change to a name it was given. `by_shell` is the one way to write an entry that
// is not a named operator.

/// An edit that took effect.
pub fn applied(
    operator: &dyn Acting,
    setting: &str,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<ConfigurationChange, UnrecordableChange> {
    let change = Change {
        setting,
        kind: ChangeKind::Applied,
        before,
        after,
        reason: None,
    };
    ConfigurationChange::new(operator.name(), operator.display(), change)
}

/// An attempt the system rejected, and why.
///
/// `attempted` is the value that was *asked for* and did not take effect. "Somebody tried to allowlist
/// this tool and was refused" is the entry that matters when the same tool turns up enabled a week
/// later.
pub fn refused(
    operator: &dyn Acting,
    setting: &str,
    reason: &str,
    before: Option<&str>,
    attempted: Option<&str>,
) -> Result<ConfigurationChange, UnrecordableChange> {
    let change = Change {
        setting,
        kind: ChangeKind::Refused,
        before,
        after: attempted,
        reason: Some(reason),
    };
    ConfigurationChange::new(operator.name(), operator.display(), change)
}

/// A change that widened what the agent, or the console, may do.
pub fn escalation(
    operator: &dyn Acting,
    setting: &str,
    before: Option<&str>,
    after: Option<&str>,
    reason: Option<&str>,
) -> Result<ConfigurationChange, UnrecordableChange> {
    let change = Change {
        setting,
        kind: ChangeKind::Escalation,
        before,
        after,
        reason,
    };
    ConfigurationChange::new(operator.name(), operator.display(), change)
}

/// A change made from the operator CLI, attributed to the shell.
///
/// For issuing and revoking console credentials, which cannot be attributed to a console operator
/// without inventing one.
pub fn by_shell(change: Change<'_>) -> Result<ConfigurationChange, UnrecordableChange> {
    ConfigurationChange::new(SHELL_ACTOR, None, change)
}

/// A change record for tests and single-process development. It does not survive a restart.
pub struct InMemoryChangeRecord {
    entries: Mutex<Vec<ChangeRecord>>,
    clock: Clock,
}

impl Default for InMemoryChangeRecord {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            clock: system_clock(),
        }
    }
}

impl InMemoryChangeRecord {
    fn entries(&self) -> MutexGuard<'_, Vec<ChangeRecord>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl ChangeRecordStore for InMemoryChangeRecord {
    async fn record(
        &self,
        change: &ConfigurationChange,
        now: Option<DateTime<Utc>>,
    ) -> anyhow::Result<ChangeRecord> {
        let mut entries = self.entries();
        let at = now.unwrap_or_else(|| (self.clock)());
        let entry = change.recorded(entries.len() as i64 + 1, at);
        entries.push(entry.clone());
        Ok(entry)
    }

    async fn recent(&self, limit: usize) -> anyhow::Result<Vec<ChangeRecord>> {
        Ok(self.entries().iter().rev().take(limit).cloned().collect())
    }
}
