//! Implements [`DocumentStore`] and [`DocumentSearchBackend`].
//!
//! Every write that changes which channels a document entered through refreshes the chunks'
//! `channel_ids` in the same transaction: that column *is* the permission predicate, and a stale
//! one is a disclosure or a silent loss.
use std::{collections::BTreeSet, sync::Arc};

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        documents::{
            model::{
                Document, DocumentChunk, DocumentCost, DocumentEntry, DocumentFormat, DocumentHit,
                DocumentOrigin, FetchRecord, StoredDocument,
            },
            ports::{DocumentSearchBackend, DocumentStore},
            retrieval::fuse_document_hits,
        },
        indexing::ChannelPurge,
        optout::PersonDocumentPurge,
        retention::DocumentRetention,
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        search::SearchQuery,
    },
    ports::sources::EmbeddingClient,
};
use sqlx::{FromRow, PgConnection, PgPool, Postgres, postgres::PgArguments, query::QueryScalar};

use crate::{
    documents_sql,
    postgres::{OVERFETCH, PLATFORM, embed_one, person_id},
    sql,
};

/// As `app::windowing` estimates it: cost reporting has to use the same estimate as sizing, or the
/// two numbers describe different worlds.
const CHARS_PER_TOKEN: i64 = 3;

async fn refresh_chunk_channels(
    connection: &mut PgConnection,
    document_id: i64,
) -> sqlx::Result<()> {
    sqlx::query(documents_sql::REFRESH_CHUNK_CHANNELS)
        .bind(document_id)
        .execute(connection)
        .await?;
    Ok(())
}

/// Refreshes each of the documents whose entries changed, once.
async fn refresh_all(connection: &mut PgConnection, affected: &[i64]) -> sqlx::Result<()> {
    let documents: BTreeSet<i64> = affected.iter().copied().collect();
    for document_id in documents {
        refresh_chunk_channels(&mut *connection, document_id).await?;
    }
    Ok(())
}

async fn content_hash(
    connection: &mut PgConnection,
    identity: &str,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(documents_sql::DOCUMENT_CONTENT_HASH)
        .bind(identity)
        .fetch_optional(connection)
        .await
}

/// A statement that deletes entries and returns the documents they were of.
type EntryPurge<'q> = QueryScalar<'q, Postgres, i64, PgArguments>;

/// Removes entries, and the documents that leaves without any: one nobody shares any more is not
/// kept for its own sake. Its chunks go with it by cascade.
async fn purge(connection: &mut PgConnection, entries: EntryPurge<'_>) -> sqlx::Result<u64> {
    let affected = entries.fetch_all(&mut *connection).await?;
    refresh_all(connection, &affected).await?;
    sqlx::query(documents_sql::DELETE_ORPHANED_DOCUMENTS)
        .execute(connection)
        .await?;
    Ok(affected.len() as u64)
}

#[derive(FromRow)]
struct DocumentRow {
    id: i64,
    content_hash: String,
    origin: String,
    media_type: String,
    title: Option<String>,
    byte_size: i64,
    external_uri: Option<String>,
    source_revision: Option<String>,
    fetched_at: Option<DateTime<Utc>>,
}

impl TryFrom<DocumentRow> for Document {
    type Error = anyhow::Error;

    fn try_from(row: DocumentRow) -> anyhow::Result<Self> {
        Ok(Self {
            origin: DocumentOrigin::parse(&row.origin)
                .with_context(|| format!("unknown document origin {:?}", row.origin))?,
            media_type: DocumentFormat::parse(&row.media_type)
                .with_context(|| format!("unknown document format {:?}", row.media_type))?,
            content_hash: row.content_hash,
            byte_size: row.byte_size,
            title: row.title,
            external_uri: row.external_uri,
            source_revision: row.source_revision,
            metadata: Vec::new(),
            fetched_at: row.fetched_at,
            document_id: Some(row.id),
        })
    }
}

#[derive(FromRow)]
struct CostRow {
    documents: i64,
    chunks: i64,
    document_chars: i64,
    windows: i64,
    window_chars: i64,
}

pub struct PostgresDocumentStore {
    pool: PgPool,
}

impl PostgresDocumentStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl DocumentStore for PostgresDocumentStore {
    async fn upsert_document(&self, document: &Document) -> anyhow::Result<StoredDocument> {
        let metadata: serde_json::Map<_, _> = document
            .metadata
            .iter()
            .map(|(key, value)| (key.clone(), value.clone().into()))
            .collect();
        let mut tx = self.pool.begin().await?;
        let previous = content_hash(&mut tx, document.identity()).await?;
        let document_id: i64 = sqlx::query_scalar(documents_sql::UPSERT_DOCUMENT)
            .bind(document.identity())
            .bind(&document.content_hash)
            .bind(document.origin.as_str())
            .bind(document.media_type.as_str())
            .bind(&document.title)
            .bind(document.byte_size)
            .bind(&document.external_uri)
            .bind(&document.source_revision)
            .bind(serde_json::to_string(&metadata)?)
            .bind(document.fetched_at)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(StoredDocument {
            document_id,
            content_changed: previous.as_ref() != Some(&document.content_hash),
        })
    }

    async fn document_content_hash(&self, identity: &str) -> anyhow::Result<Option<String>> {
        let mut connection = self.pool.acquire().await?;
        Ok(content_hash(&mut connection, identity).await?)
    }

    async fn record_entry(&self, document_id: i64, entry: &DocumentEntry) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let uploader = match &entry.uploader {
            Some(person) => Some(person_id(&mut tx, person, "").await?),
            None => None,
        };
        sqlx::query(documents_sql::RECORD_ENTRY)
            .bind(document_id)
            .bind(entry.channel.platform_channel_id)
            .bind(entry.message_id)
            .bind(uploader)
            .bind(entry.attachment_id)
            .bind(entry.source_url.as_deref().unwrap_or_default())
            .bind(entry.entered_at)
            .execute(&mut *tx)
            .await?;
        // The share has happened; the chunks must become visible through that channel in the same
        // transaction, not on some later pass.
        refresh_chunk_channels(&mut tx, document_id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn replace_chunks(
        &self,
        document_id: i64,
        chunks: &[DocumentChunk],
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(documents_sql::DELETE_CHUNKS)
            .bind(document_id)
            .execute(&mut *tx)
            .await?;
        for chunk in chunks {
            sqlx::query(documents_sql::INSERT_CHUNK)
                .bind(document_id)
                .bind(i64::try_from(chunk.ordinal)?)
                .bind(&chunk.text)
                .bind(&chunk.location)
                .bind(&chunk.heading)
                .execute(&mut *tx)
                .await?;
        }
        refresh_chunk_channels(&mut tx, document_id).await?;
        tx.commit().await?;
        Ok(chunks.len() as u64)
    }

    async fn tombstone_document(&self, document_id: i64, at: DateTime<Utc>) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        for statement in [
            sqlx::query(documents_sql::TOMBSTONE_DOCUMENT),
            sqlx::query(documents_sql::TOMBSTONE_DOCUMENT_CHUNKS),
        ] {
            statement
                .bind(at)
                .bind(document_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn tombstone_entries_for_message(
        &self,
        message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let affected: Vec<i64> = sqlx::query_scalar(documents_sql::TOMBSTONE_ENTRIES_FOR_MESSAGE)
            .bind(at)
            .bind(message_id)
            .fetch_all(&mut *tx)
            .await?;
        refresh_all(&mut tx, &affected).await?;
        tx.commit().await?;
        Ok(affected.len() as u64)
    }

    async fn purge_channel_documents(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        let entries = sqlx::query_scalar(documents_sql::PURGE_CHANNEL_ENTRIES)
            .bind(channel.platform_channel_id);
        let mut tx = self.pool.begin().await?;
        let removed = purge(&mut tx, entries).await?;
        tx.commit().await?;
        Ok(removed)
    }

    async fn purge_person_documents(&self, person: &PersonRef) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        let entries = sqlx::query_scalar(documents_sql::PURGE_PERSON_ENTRIES).bind(person_id);
        let removed = purge(&mut tx, entries).await?;
        tx.commit().await?;
        Ok(removed)
    }

    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64> {
        let entries = sqlx::query_scalar(documents_sql::PURGE_ENTRIES_BEFORE).bind(cutoff);
        let mut tx = self.pool.begin().await?;
        let removed = purge(&mut tx, entries).await?;
        tx.commit().await?;
        Ok(removed)
    }

    async fn record_fetch(&self, record: &FetchRecord) -> anyhow::Result<()> {
        sqlx::query(documents_sql::RECORD_FETCH)
            .bind(&record.target)
            .bind(&record.outcome)
            .bind(record.channel.platform_channel_id)
            .bind(record.message_id)
            .bind(&record.document_hash)
            .bind(record.attempts)
            .bind(record.at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn fetch_attempts(&self, target: &str) -> anyhow::Result<i64> {
        let attempts: i32 = sqlx::query_scalar(documents_sql::FETCH_ATTEMPTS)
            .bind(target)
            .fetch_one(&self.pool)
            .await?;
        Ok(attempts.into())
    }

    async fn chunks_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<(i64, String)>> {
        let chunks = sqlx::query_as(documents_sql::CHUNKS_MISSING_EMBEDDINGS)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(chunks)
    }

    async fn store_chunk_embedding(&self, chunk_id: i64, embedding: &[f32]) -> anyhow::Result<()> {
        sqlx::query(documents_sql::STORE_CHUNK_EMBEDDING)
            .bind(sql::vector_literal(embedding))
            .bind(chunk_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn external_documents_due(&self, limit: usize) -> anyhow::Result<Vec<Document>> {
        let rows: Vec<DocumentRow> = sqlx::query_as(documents_sql::EXTERNAL_DOCUMENTS_DUE)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    async fn document_cost(&self) -> anyhow::Result<DocumentCost> {
        let row: CostRow = sqlx::query_as(documents_sql::EMBEDDING_COST)
            .fetch_one(&self.pool)
            .await?;
        Ok(DocumentCost {
            documents: row.documents,
            chunks: row.chunks,
            estimated_tokens: row.document_chars / CHARS_PER_TOKEN,
            conversation_windows: row.windows,
            conversation_estimated_tokens: row.window_chars / CHARS_PER_TOKEN,
        })
    }
}

#[async_trait]
impl DocumentRetention for PostgresDocumentStore {
    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64> {
        DocumentStore::purge_documents_before(self, cutoff).await
    }
}

#[async_trait]
impl PersonDocumentPurge for PostgresDocumentStore {
    async fn purge_person_documents(&self, person: &PersonRef) -> anyhow::Result<u64> {
        DocumentStore::purge_person_documents(self, person).await
    }
}

#[async_trait]
impl ChannelPurge for PostgresDocumentStore {
    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        self.purge_channel_documents(channel).await
    }
}

/// A ranked chunk. `S` is the type of the ranking's score.
#[derive(FromRow)]
struct HitRow<S> {
    id: i64,
    document_id: i64,
    text: String,
    location: String,
    heading: Option<String>,
    title: Option<String>,
    channel_id: i64,
    message_id: Option<i64>,
    source_url: Option<String>,
    score: S,
}

fn hits<S: Into<f64>>(rows: Vec<HitRow<S>>) -> Vec<DocumentHit> {
    let hits = rows.into_iter().map(|row| DocumentHit {
        chunk_id: row.id,
        document_id: row.document_id,
        channel: ChannelRef::new(PLATFORM, row.channel_id),
        text: row.text,
        location: row.location,
        score: row.score.into(),
        title: row.title,
        heading: row.heading,
        entry_message_id: row.message_id,
        source_url: row.source_url,
    });
    hits.collect()
}

/// Lexical and vector retrieval over document chunks, fused.
///
/// Both rankings bind the viewer's channel set into their own statement, so each scan is
/// constrained rather than its output filtered.
pub struct DocumentSearch {
    pool: PgPool,
    embeddings: Arc<dyn EmbeddingClient>,
}

impl DocumentSearch {
    pub fn new(pool: PgPool, embeddings: Arc<dyn EmbeddingClient>) -> Self {
        Self { pool, embeddings }
    }
}

#[async_trait]
impl DocumentSearchBackend for DocumentSearch {
    async fn search_documents(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> anyhow::Result<Vec<DocumentHit>> {
        let channels = sql::channel_ids(viewer);
        if channels.is_empty() {
            // Nothing readable means nothing to search. An unconstrained query would return the
            // whole corpus.
            return Ok(Vec::new());
        }
        let candidates = sql::limit(query.limit.saturating_mul(OVERFETCH));

        // Rolled back at the end, which also takes back the session setting before the connection
        // returns to the pool.
        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::SESSION_SETUP).execute(&mut *tx).await?;
        let lexical: Vec<HitRow<f32>> = sqlx::query_as(documents_sql::LEXICAL_DOCUMENT_SEARCH)
            .bind(&query.text)
            .bind(&channels)
            .bind(candidates)
            .fetch_all(&mut *tx)
            .await?;
        let embedding = embed_one(&*self.embeddings, &query.text).await?;
        let vector: Vec<HitRow<f64>> = sqlx::query_as(documents_sql::VECTOR_DOCUMENT_SEARCH)
            .bind(embedding)
            .bind(&channels)
            .bind(candidates)
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(fuse_document_hits(
            &[hits(lexical), hits(vector)],
            Some(query.limit),
        ))
    }
}
