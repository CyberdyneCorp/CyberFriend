//! Storing what a person asked to have asked on their behalf.
//!
//! The store holds the bounds that a command must not be the only thing enforcing: a task belongs
//! to exactly one person, an interval is between one hour and twenty-four, and a due task is
//! claimed once however many sweeps are running.
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::identity::PersonRef;

pub const MIN_INTERVAL_HOURS: i32 = 1;
pub const MAX_INTERVAL_HOURS: i32 = 24;

/// What a run did, as the owner is shown it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskOutcome {
    Reported,
    Nothing,
    Failed,
    Closed,
}

impl TaskOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Nothing => "nothing",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Reported, Self::Nothing, Self::Failed, Self::Closed]
            .into_iter()
            .find(|outcome| outcome.as_str() == text)
    }
}

/// One task, as its owner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledTask {
    pub id: i64,
    pub question: String,
    pub interval_hours: i32,
    pub next_run_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_outcome: Option<TaskOutcome>,
    pub disabled_at: Option<DateTime<Utc>>,
    pub disabled_reason: String,
}

impl ScheduledTask {
    /// A task that has never run.
    pub fn new(
        id: i64,
        question: impl Into<String>,
        interval_hours: i32,
        next_run_at: DateTime<Utc>,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            question: question.into(),
            interval_hours,
            next_run_at,
            created_at,
            last_run_at: None,
            last_outcome: None,
            disabled_at: None,
            disabled_reason: String::new(),
        }
    }

    pub fn active(&self) -> bool {
        self.disabled_at.is_none()
    }
}

/// A claimed task, with whose it is.
///
/// Carries the owner's platform id because the run is performed as them: the answer is scoped to
/// what *they* may read, and delivered to them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueTask {
    pub id: i64,
    pub person: PersonRef,
    pub question: String,
}

#[async_trait]
pub trait ScheduleStore: Send + Sync {
    /// Stores a task, or `None` when the person is already at their cap.
    async fn create(
        &self,
        person: &PersonRef,
        question: &str,
        interval_hours: i32,
        first_run_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<ScheduledTask>>;

    /// Their own tasks, newest first. Never anybody else's.
    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<ScheduledTask>>;

    /// Deletes one of their tasks; `false` when it is not theirs or not there.
    ///
    /// One answer for both, deliberately: a caller that could tell them apart could learn that
    /// somebody else's task exists.
    async fn delete(&self, person: &PersonRef, task_id: i64) -> anyhow::Result<bool>;

    /// Claims tasks due at `now`, advancing each schedule before it runs.
    async fn claim_due(&self, now: DateTime<Utc>, limit: usize) -> anyhow::Result<Vec<DueTask>>;

    /// Records what a run did.
    async fn record_run(
        &self,
        task_id: i64,
        outcome: TaskOutcome,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()>;

    /// Stops every task of a person who cannot be messaged. Returns how many.
    async fn disable(
        &self,
        person: &PersonRef,
        reason: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;
}
