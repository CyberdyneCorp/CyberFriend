use async_trait::async_trait;
use indexmap::IndexMap;

use super::Shared;
use crate::app::decisions::{model::Decision, ports::DecisionStore};

/// In-memory `DecisionStore`: upsert then prune, per source message.
#[derive(Debug, Default)]
pub struct FakeDecisionStore {
    pub decisions: Shared<IndexMap<String, Decision>>,
    /// Every message `withdraw` was asked about.
    pub withdrawn: Shared<Vec<i64>>,
    pub fail: bool,
}

impl FakeDecisionStore {
    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Self::default()
        }
    }

    fn remove(&self, goes: impl Fn(&Decision) -> bool) -> u64 {
        let mut decisions = self.decisions.lock();
        let before = decisions.len();
        decisions.retain(|_, decision| !goes(decision));
        (before - decisions.len()) as u64
    }
}

#[async_trait]
impl DecisionStore for FakeDecisionStore {
    async fn record_decisions(
        &self,
        source_message_id: i64,
        decisions: &[Decision],
    ) -> anyhow::Result<u64> {
        anyhow::ensure!(!self.fail, "database unavailable");
        let kept = |decision: &Decision| decisions.iter().any(|new| new.key == decision.key);
        self.remove(|old| old.source_message_id == source_message_id && !kept(old));
        let fresh = decisions.iter().map(|d| (d.key.clone(), d.clone()));
        self.decisions.lock().extend(fresh);
        Ok(decisions.len() as u64)
    }

    async fn withdraw(&self, source_message_ids: &[i64]) -> anyhow::Result<u64> {
        self.withdrawn.lock().extend(source_message_ids);
        Ok(self.remove(|decision| source_message_ids.contains(&decision.source_message_id)))
    }

    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64> {
        Ok(self.remove(|decision| decision.evidence_message_ids.contains(&message_id)))
    }
}
