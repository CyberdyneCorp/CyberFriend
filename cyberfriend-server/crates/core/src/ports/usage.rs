//! Usage and cost of traced question runs, read live from the trace store.
//!
//! - [`UsageSource`] is the trace store. Every row it returns carries the asker's platform id and
//!   the day, so the people who must not appear can be removed before anything is summed.
//! - [`UsageDirectory`] is our own database: who must not appear, what a platform id is called,
//!   whether a person was told their questions are recorded, and the voice ledger.
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};

/// The trace store could not be read. Never answered with stale or partial counts.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UsageUnavailable(pub String);

/// `[start, end)`, both at midnight UTC: whole days, so a cache key is stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UsageWindow {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl UsageWindow {
    pub fn days(&self) -> i64 {
        (self.end - self.start).num_days()
    }
}

// --- what the trace store returns ------------------------------------------

/// Traced question runs of one asker, one day, one feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceCount {
    pub user_id: String,
    pub day: NaiveDate,
    pub feature: String,
    pub count: i64,
}

/// Model usage of one asker, one day, one feature, one model.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelCall {
    pub user_id: String,
    pub day: NaiveDate,
    pub feature: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost: f64,
}

/// Federated tool calls of one asker, one day, one feature, one tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub user_id: String,
    pub day: NaiveDate,
    pub feature: String,
    pub tool: String,
    pub calls: i64,
}

/// Everything a summary is built from, before anybody is excluded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageRows {
    pub traces: Vec<TraceCount>,
    pub models: Vec<ModelCall>,
    pub tools: Vec<ToolCall>,
}

/// One question as the console may show it: the asker's words and metadata.
///
/// Nothing else from the trace: no answer, no evidence, no decision trail.
#[derive(Clone, Debug, PartialEq)]
pub struct TracedQuestion {
    pub trace_id: String,
    pub timestamp: DateTime<Utc>,
    pub feature: String,
    pub tools: Vec<String>,
    pub question: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPage {
    pub questions: Vec<TracedQuestion>,
    pub page: i64,
    pub total_pages: i64,
}

/// The trace store, scoped to this application's tag and environment.
#[async_trait]
pub trait UsageSource: Send + Sync {
    /// Per asker and day: runs, model usage and tool calls in `window`.
    ///
    /// Traces in `excluded_trace_ids` are left out by the store's own query.
    async fn aggregate(
        &self,
        window: &UsageWindow,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<UsageRows, UsageUnavailable>;

    /// How many runs `user_id` asked in `[since, until)`.
    async fn count(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<i64, UsageUnavailable>;

    /// One page of `user_id`'s traced questions in `[since, until)`, newest first.
    async fn questions(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        page: i64,
    ) -> Result<QuestionPage, UsageUnavailable>;
}

// --- what our database says ------------------------------------------------

/// Who and what must not appear, read from our database for one request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageExclusions {
    /// Opted out, or an erasure under way: removed entirely.
    pub people: BTreeSet<String>,
    /// Removes a person's runs up to the time of a completed erasure.
    pub erased_before: BTreeMap<String, DateTime<Utc>>,
    /// Traces whose deletion was requested, which the trace store may still hold.
    pub trace_ids: BTreeSet<String>,
}

impl UsageExclusions {
    pub fn excludes_person(&self, user_id: &str) -> bool {
        self.people.contains(user_id)
    }

    /// Day granularity, for counts: the day of the erasure goes too.
    pub fn excludes_day(&self, user_id: &str, day: NaiveDate) -> bool {
        let erased = self.erased_before.get(user_id);
        self.excludes_person(user_id) || erased.is_some_and(|cut| day <= cut.date_naive())
    }

    /// Exact, for question text.
    pub fn excludes_moment(&self, user_id: &str, moment: DateTime<Utc>) -> bool {
        let erased = self.erased_before.get(user_id);
        self.excludes_person(user_id) || erased.is_some_and(|cut| moment <= *cut)
    }
}

/// The person behind a platform id, as the questions view needs them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewedPerson {
    pub person_id: i64,
    pub display_name: String,
    /// When they were told their questions are recorded; `None` if never.
    pub notice_at: Option<DateTime<Utc>>,
}

/// Transcribed seconds in the months a window touches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceUsage {
    /// Per platform id of a person who is not excluded.
    pub by_user: BTreeMap<String, i64>,
    /// Seconds folded out of erased people's rows: a server total only.
    pub anonymous: i64,
}

#[async_trait]
pub trait UsageDirectory: Send + Sync {
    /// Read on every request, so an opt-out or erasure applies at once.
    async fn exclusions(&self, window: &UsageWindow) -> anyhow::Result<UsageExclusions>;

    /// Current display names by platform id; ids without a name are absent.
    async fn names(&self, user_ids: &[String]) -> anyhow::Result<BTreeMap<String, String>>;

    async fn person(&self, user_id: &str) -> anyhow::Result<Option<ViewedPerson>>;

    async fn voice(&self, window: &UsageWindow) -> anyhow::Result<VoiceUsage>;
}
