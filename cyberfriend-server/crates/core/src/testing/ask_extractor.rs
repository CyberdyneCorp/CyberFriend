use async_trait::async_trait;

use super::Shared;
use crate::app::{
    asks::{
        model::{AskCandidate, ExtractedAsk, Extraction},
        ports::AskExtractor,
    },
    decisions::model::ExtractedDecision,
};

/// Answers every candidate with the same extraction, and keeps the candidates it was given.
#[derive(Debug, Default)]
pub struct StubExtractor {
    pub result: Extraction,
    pub fail: bool,
    pub calls: Shared<Vec<AskCandidate>>,
}

impl StubExtractor {
    pub fn asks(asks: impl IntoIterator<Item = ExtractedAsk>) -> Self {
        Self::returning(asks, [])
    }

    pub fn decisions(decisions: impl IntoIterator<Item = ExtractedDecision>) -> Self {
        Self::returning([], decisions)
    }

    pub fn returning(
        asks: impl IntoIterator<Item = ExtractedAsk>,
        decisions: impl IntoIterator<Item = ExtractedDecision>,
    ) -> Self {
        Self {
            result: Extraction {
                asks: asks.into_iter().collect(),
                decisions: decisions.into_iter().collect(),
            },
            ..Self::default()
        }
    }

    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Self::default()
        }
    }
}

#[async_trait]
impl AskExtractor for StubExtractor {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        self.calls.lock().push(candidate.clone());
        anyhow::ensure!(!self.fail, "endpoint unavailable");
        Ok(self.result.clone())
    }
}
