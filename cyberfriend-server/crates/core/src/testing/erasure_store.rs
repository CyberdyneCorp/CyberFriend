use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{Calls, Shared};
use crate::{
    domain::identity::PersonRef,
    ports::privacy::{ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, ErasureStore},
};

/// Keeps one request, and the order steps touched it in `calls`.
#[derive(Debug)]
pub struct FakeErasureStore {
    pub calls: Calls,
    pub request: Shared<ErasureRequest>,
    /// What the last sweep asked for.
    pub idle_since: Shared<Option<DateTime<Utc>>>,
}

impl FakeErasureStore {
    /// A store with `request` in it.
    pub fn holding(request: ErasureRequest, calls: Calls) -> Self {
        Self {
            calls,
            request: Shared::new(request),
            idle_since: Shared::default(),
        }
    }

    fn call(&self, name: impl Into<String>) {
        self.calls.lock().push(name.into());
    }
}

#[async_trait]
impl ErasureStore for FakeErasureStore {
    async fn open(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
        counts: &ErasureCounts,
    ) -> anyhow::Result<ErasureRequest> {
        let mut request = self.request.lock();
        request.person = person.clone();
        request.mode = mode;
        request.counts = *counts;
        Ok(request.clone())
    }

    async fn stop_reimport(&self, _request: &ErasureRequest) -> anyhow::Result<()> {
        self.call("stop_reimport");
        Ok(())
    }

    async fn record_traces(&self, _request: &ErasureRequest, traces: i64) -> anyhow::Result<()> {
        self.request.lock().counts.traces = traces;
        Ok(())
    }

    async fn purge_derived(&self, _request: &ErasureRequest) -> anyhow::Result<()> {
        self.call("purge_derived");
        Ok(())
    }

    async fn fold_voice(&self, _request: &ErasureRequest) -> anyhow::Result<i64> {
        self.call("fold_voice");
        Ok(90)
    }

    async fn tombstone(&self, _request: &ErasureRequest) -> anyhow::Result<()> {
        self.call("tombstone");
        Ok(())
    }

    async fn advance(
        &self,
        _request: &ErasureRequest,
        step: ErasureStep,
    ) -> anyhow::Result<ErasureRequest> {
        self.call(format!("step {}", step.number()));
        let mut request = self.request.lock();
        request.step = step.max(request.step);
        Ok(request.clone())
    }

    async fn open_requests(
        &self,
        idle_since: DateTime<Utc>,
        _limit: usize,
    ) -> anyhow::Result<Vec<ErasureRequest>> {
        self.idle_since.set(Some(idle_since));
        let request = self.request.get();
        Ok(if request.complete() {
            Vec::new()
        } else {
            vec![request]
        })
    }
}
