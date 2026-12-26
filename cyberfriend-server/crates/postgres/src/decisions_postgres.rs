//! Implements [`DecisionStore`] and [`DecisionSearch`], and the ledger of the decision backfill.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        decisions::{
            backfill::{BackfillLedger, BackfillWindow, ScannedMessage},
            model::{Decision, DecisionRequest, ReportedDecision, search_terms},
            ports::{DecisionSearch, DecisionStore},
        },
        ingest::DecisionSink,
    },
    domain::identity::{ChannelRef, Viewer},
    ports::sources::EmbeddingClient,
};
use sqlx::{FromRow, PgPool};

use crate::{
    decisions_sql,
    postgres::{PLATFORM, person_id},
    sql,
};

#[derive(FromRow)]
struct DecisionRow {
    source_message_id: i64,
    channel_id: i64,
    summary: String,
    topic: String,
    decided_at: DateTime<Utc>,
    author_display: String,
    source_content: String,
}

impl From<DecisionRow> for ReportedDecision {
    fn from(row: DecisionRow) -> Self {
        Self {
            source_message_id: row.source_message_id,
            channel: ChannelRef::new(PLATFORM, row.channel_id),
            summary: row.summary,
            topic: row.topic,
            decided_at: row.decided_at,
            author_display: row.author_display,
            source_excerpt: row.source_content,
        }
    }
}

pub struct PostgresDecisionStore {
    pool: PgPool,
    embeddings: Arc<dyn EmbeddingClient>,
}

impl PostgresDecisionStore {
    pub fn new(pool: PgPool, embeddings: Arc<dyn EmbeddingClient>) -> Self {
        Self { pool, embeddings }
    }

    /// One vector per decision, or none for any of them when the endpoint fails: a decision is
    /// worth more than its vector, and one without is still found by its words.
    async fn embed(&self, decisions: &[Decision]) -> Vec<Option<String>> {
        if decisions.is_empty() {
            return Vec::new();
        }
        let texts: Vec<_> = decisions.iter().map(Decision::embedding_text).collect();
        let count = decisions.len();
        match self.embeddings.embed(&texts).await {
            Ok(vectors) if vectors.len() == count => vectors
                .iter()
                .map(|vector| Some(sql::vector_literal(vector)))
                .collect(),
            Ok(_) => {
                tracing::warn!(count, "decisions.embedding_count_mismatch");
                vec![None; count]
            }
            Err(error) => {
                tracing::warn!(count, ?error, "decisions.embedding_failed");
                vec![None; count]
            }
        }
    }
}

#[async_trait]
impl DecisionStore for PostgresDecisionStore {
    /// Embeds before the transaction opens, so a slow endpoint never holds a connection.
    async fn record_decisions(
        &self,
        source_message_id: i64,
        decisions: &[Decision],
    ) -> anyhow::Result<u64> {
        let vectors = self.embed(decisions).await;
        let mut tx = self.pool.begin().await?;
        let mut written = 0;
        for (decision, vector) in decisions.iter().zip(vectors) {
            let author = person_id(&mut tx, &decision.author, "").await?;
            let stored = sqlx::query(decisions_sql::UPSERT_DECISION)
                .bind(&decision.key)
                .bind(decision.source_message_id)
                .bind(decision.channel.platform_channel_id)
                .bind(decision.thread_id)
                .bind(author)
                .bind(&decision.evidence_message_ids)
                .bind(&decision.summary)
                .bind(&decision.topic)
                .bind(decision.confidence)
                .bind(decision.decided_at)
                .bind(vector)
                .execute(&mut *tx)
                .await?;
            written += stored.rows_affected();
        }
        let keep: Vec<_> = decisions.iter().map(|d| d.key.as_str()).collect();
        sqlx::query(decisions_sql::PRUNE_DECISIONS)
            .bind(source_message_id)
            .bind(keep)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(written)
    }

    async fn withdraw(&self, source_message_ids: &[i64]) -> anyhow::Result<u64> {
        if source_message_ids.is_empty() {
            return Ok(0);
        }
        let removed = sqlx::query(decisions_sql::WITHDRAW_DECISIONS)
            .bind(source_message_ids)
            .execute(&self.pool)
            .await?;
        Ok(removed.rows_affected())
    }

    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64> {
        let removed = sqlx::query(decisions_sql::WITHDRAW_MESSAGE_DECISIONS)
            .bind(message_id)
            .execute(&self.pool)
            .await?;
        Ok(removed.rows_affected())
    }
}

#[async_trait]
impl DecisionSearch for PostgresDecisionStore {
    async fn search(
        &self,
        viewer: &Viewer,
        request: &DecisionRequest,
        query_embedding: Option<&[f32]>,
    ) -> anyhow::Result<Vec<ReportedDecision>> {
        let channel_ids = sql::channel_ids(viewer);
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<DecisionRow> = sqlx::query_as(decisions_sql::SEARCH_DECISIONS)
            .bind(query_embedding.map(sql::vector_literal))
            .bind(search_terms(&request.topic))
            .bind(channel_ids)
            .bind(request.min_confidence)
            .bind(request.since)
            .bind(request.until)
            .bind(!request.topic.is_empty())
            .bind(request.min_similarity)
            .bind(sql::limit(request.limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }
}

#[async_trait]
impl DecisionSink for PostgresDecisionStore {
    async fn withdraw_message(&self, message_id: i64) -> anyhow::Result<u64> {
        DecisionStore::withdraw_message(self, message_id).await
    }
}

/// Which archived messages the decision backfill puts back in the extraction queue.
pub struct PostgresDecisionBackfill {
    pool: PgPool,
}

impl PostgresDecisionBackfill {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BackfillLedger for PostgresDecisionBackfill {
    async fn live_messages_since(
        &self,
        window: &BackfillWindow,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<ScannedMessage>> {
        let channel_ids: Vec<i64> = window.channel_ids.iter().copied().collect();
        let rows: Vec<(i64, String)> = sqlx::query_as(decisions_sql::BACKFILL_SCAN)
            .bind(window.since)
            .bind(window.until)
            .bind(channel_ids)
            .bind(after_id)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        let scanned = rows.into_iter().map(|(id, content)| ScannedMessage {
            platform_message_id: id,
            content,
        });
        Ok(scanned.collect())
    }

    async fn reset_extraction(&self, message_ids: &[i64]) -> anyhow::Result<u64> {
        let reset = sqlx::query(decisions_sql::BACKFILL_RESET)
            .bind(message_ids)
            .execute(&self.pool)
            .await?;
        Ok(reset.rows_affected())
    }
}
