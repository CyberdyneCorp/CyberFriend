use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::ports::usage::{
    QuestionPage, TracedQuestion, UsageRows, UsageSource, UsageUnavailable, UsageWindow,
};

/// Rows and questions as the trace store would hold them, before any exclusion.
#[derive(Debug, Default)]
pub struct FakeUsageSource {
    pub rows: UsageRows,
    /// Every traced question per platform id.
    pub questions_held: BTreeMap<String, Vec<TracedQuestion>>,
    pub down: bool,
    /// A store that ignores the `since` bound of `questions`, as a loosened query would: what the
    /// service filters itself must still hold.
    pub ignores_since: bool,
    pub aggregate_calls: Shared<Vec<(UsageWindow, BTreeSet<String>)>>,
    /// The user and the page of each.
    pub question_calls: Shared<Vec<(String, i64)>>,
}

impl FakeUsageSource {
    fn check(&self) -> Result<(), UsageUnavailable> {
        if self.down {
            return Err(UsageUnavailable("down".into()));
        }
        Ok(())
    }

    fn held(&self, user_id: &str) -> impl Iterator<Item = &TracedQuestion> {
        self.questions_held.get(user_id).into_iter().flatten()
    }
}

#[async_trait]
impl UsageSource for FakeUsageSource {
    async fn aggregate(
        &self,
        window: &UsageWindow,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<UsageRows, UsageUnavailable> {
        self.check()?;
        let mut calls = self.aggregate_calls.lock();
        calls.push((*window, excluded_trace_ids.clone()));
        Ok(self.rows.clone())
    }

    async fn count(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<i64, UsageUnavailable> {
        self.check()?;
        let counted = self.held(user_id).filter(|question| {
            (since..until).contains(&question.timestamp)
                && !excluded_trace_ids.contains(&question.trace_id)
        });
        Ok(counted.count() as i64)
    }

    async fn questions(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        page: i64,
    ) -> Result<QuestionPage, UsageUnavailable> {
        self.check()?;
        self.question_calls.lock().push((user_id.into(), page));
        let is_asked_for = |question: &&TracedQuestion| {
            (self.ignores_since || since <= question.timestamp) && question.timestamp < until
        };
        let mut questions: Vec<_> = self.held(user_id).filter(is_asked_for).cloned().collect();
        questions.sort_by_key(|question| std::cmp::Reverse(question.timestamp));
        let total_pages = i64::from(!questions.is_empty());
        Ok(QuestionPage {
            questions,
            page,
            total_pages,
        })
    }
}
