use async_trait::async_trait;

use super::Shared;
use crate::ports::sources::EmbeddingClient;

/// The same three numbers for every text.
#[derive(Debug, Default)]
pub struct FakeEmbeddings {
    pub calls: Shared<usize>,
    /// The next call fails, once.
    pub fail_next: Shared<bool>,
}

#[async_trait]
impl EmbeddingClient for FakeEmbeddings {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        *self.calls.lock() += 1;
        let fails = std::mem::take(&mut *self.fail_next.lock());
        anyhow::ensure!(!fails, "endpoint unavailable");
        Ok(vec![vec![0.1, 0.2, 0.3]; texts.len()])
    }

    fn dimensions(&self) -> usize {
        3
    }
}
