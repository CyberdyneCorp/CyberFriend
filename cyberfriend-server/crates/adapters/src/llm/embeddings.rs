//! Embeddings over any OpenAI-compatible endpoint.
use anyhow::{Context, anyhow, ensure};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use cyberfriend_core::ports::sources::EmbeddingClient;
use serde_json::{Value, json};
use tracing::warn;

use super::endpoint::{Backoff, Endpoint};

const BATCH_SIZE: usize = 64;
const MAX_RETRIES: u32 = 5;

#[derive(Debug)]
pub struct OpenAICompatibleEmbeddings {
    endpoint: Endpoint,
    model: String,
    dimensions: usize,
    batch_size: usize,
}

impl OpenAICompatibleEmbeddings {
    pub fn new(endpoint: Endpoint, model: impl Into<String>, dimensions: usize) -> Self {
        Self {
            endpoint,
            model: model.into(),
            dimensions,
            batch_size: BATCH_SIZE,
        }
    }

    pub fn with_batch_size(self, batch_size: usize) -> Self {
        Self { batch_size, ..self }
    }

    async fn embed_batch(&self, batch: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        let answer = self.ask(batch).await?;
        let rows = answer["data"].as_array().filter(|rows| !rows.is_empty());
        let rows = rows.context("No embedding data received")?;
        let vectors = rows.iter().map(|row| vector(&row["embedding"]));
        let vectors: Vec<_> = vectors.collect::<anyhow::Result<_>>()?;
        self.check_dimensions(&vectors)?;
        Ok(vectors)
    }

    async fn ask(&self, batch: &[String]) -> anyhow::Result<Value> {
        let body = json!({"model": self.model, "input": batch, "encoding_format": "base64"});
        let mut backoff = Backoff::new();
        let mut attempt = 1;
        loop {
            match self.endpoint.post("/embeddings", &body).await {
                Err(error) if error.may_pass() && attempt < MAX_RETRIES => {
                    warn!(attempt, error = error.name(), "embed.retry");
                }
                answer => return Ok(answer?),
            }
            backoff.wait().await;
            attempt += 1;
        }
    }

    /// Fails loudly when the width is not the one the schema pins.
    ///
    /// Otherwise it fails at insert, with an opaque error far from the cause. Changing the
    /// embedding model is a reindex, not a swap.
    fn check_dimensions(&self, vectors: &[Vec<f32>]) -> anyhow::Result<()> {
        for vector in vectors {
            ensure!(
                vector.len() == self.dimensions,
                "embedding model '{}' returned {} dimensions, but the schema expects {}; \
                 changing the model requires a reindex",
                self.model,
                vector.len(),
                self.dimensions
            );
        }
        Ok(())
    }
}

/// One embedding: packed little-endian floats as asked for, or a list from an endpoint that
/// ignores the encoding.
fn vector(embedding: &Value) -> anyhow::Result<Vec<f32>> {
    let Some(packed) = embedding.as_str() else {
        return serde_json::from_value(embedding.clone()).context("an embedding is not a list");
    };
    let bytes = STANDARD
        .decode(packed)
        .map_err(|_| anyhow!("an embedding is not base64"))?;
    let (floats, rest) = bytes.as_chunks::<4>();
    ensure!(rest.is_empty(), "an embedding holds a partial number");
    Ok(floats.iter().copied().map(f32::from_le_bytes).collect())
}

#[async_trait]
impl EmbeddingClient for OpenAICompatibleEmbeddings {
    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(self.batch_size) {
            vectors.extend(self.embed_batch(batch).await?);
        }
        Ok(vectors)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }
}
