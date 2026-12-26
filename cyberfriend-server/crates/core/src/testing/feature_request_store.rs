use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Shared;
use crate::{
    domain::identity::PersonRef,
    ports::feature_requests::{
        FeatureRequest, FeatureRequestStore, NewSuggestion, StoreResult, StoreVerdict,
    },
};

/// Answers every submission with one verdict, about request 12.
#[derive(Debug)]
pub struct FakeFeatureRequestStore {
    pub verdict: StoreVerdict,
    /// Each with the moment and the daily limit it came with.
    pub submitted: Shared<Vec<(NewSuggestion, DateTime<Utc>, i64)>>,
}

impl FakeFeatureRequestStore {
    pub fn answering(verdict: StoreVerdict) -> Self {
        Self {
            verdict,
            submitted: Shared::default(),
        }
    }
}

impl Default for FakeFeatureRequestStore {
    fn default() -> Self {
        Self::answering(StoreVerdict::Stored)
    }
}

#[async_trait]
impl FeatureRequestStore for FakeFeatureRequestStore {
    async fn submit(
        &self,
        suggestion: &NewSuggestion,
        now: DateTime<Utc>,
        daily_limit: i64,
    ) -> anyhow::Result<StoreResult> {
        let mut submitted = self.submitted.lock();
        submitted.push((suggestion.clone(), now, daily_limit));
        Ok(StoreResult {
            verdict: self.verdict,
            request_id: (self.verdict != StoreVerdict::Limited).then_some(12),
        })
    }

    async fn for_person(
        &self,
        _person: &PersonRef,
        _limit: usize,
    ) -> anyhow::Result<Vec<FeatureRequest>> {
        Ok(Vec::new())
    }

    async fn set_notify(
        &self,
        _person: &PersonRef,
        _request_id: i64,
        _notify: bool,
    ) -> anyhow::Result<bool> {
        Ok(true)
    }
}
