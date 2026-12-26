//! Ports for document ingestion, parsing, fetching and retrieval.
//!
//! Writes take what they need, and every method that returns document content takes a [`Viewer`]:
//! an unfiltered read of the document corpus is not expressible here.
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::model::{
    Document, DocumentChunk, DocumentCost, DocumentEntry, DocumentFormat, DocumentHit, FetchRecord,
    FetchedExternal, ParseOutcome, StoredDocument,
};
use crate::domain::{
    identity::{ChannelRef, PersonRef, Viewer},
    search::SearchQuery,
};

/// Extracts text from one file, under limits, without trusting it.
#[async_trait]
pub trait DocumentParser: Send + Sync {
    /// The extracted text, or why the file was skipped. No other error exists: a hostile file is
    /// an ordinary input here.
    ///
    /// Must not resolve external entities, and must return within the configured time limit
    /// whatever the file does, which means killing the parser, not waiting for it.
    async fn parse(&self, data: &[u8], format: DocumentFormat, filename: &str) -> ParseOutcome;
}

/// Retrieves attachment bytes at ingest time.
#[async_trait]
pub trait ContentFetcher: Send + Sync {
    /// Bytes, or `None` if they could not be retrieved within the limits: a failed attachment is
    /// a skipped attachment, never a failed message.
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> anyhow::Result<Option<Vec<u8>>>;
}

/// A read-only reader for one configured external system.
///
/// Read-only is a property of the trait, not a runtime check: there is no write method to call.
#[async_trait]
pub trait ExternalDocumentSource: Send + Sync {
    fn name(&self) -> &str;

    /// The document, or `None` if it could not be retrieved.
    ///
    /// `None` covers "no such document", "not shared with this credential" and "refused" without
    /// distinguishing them, because the distinction confirms that a document exists.
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> anyhow::Result<Option<FetchedExternal>>;
}

/// Persistence for documents, their entries and their chunks.
#[async_trait]
pub trait DocumentStore: Send + Sync {
    /// Inserts or updates by [`Document::identity`], reporting whether the content changed.
    async fn upsert_document(&self, document: &Document) -> anyhow::Result<StoredDocument>;

    /// The hash last indexed for this identity. Lets an unchanged document skip parsing and
    /// re-embedding entirely.
    async fn document_content_hash(&self, identity: &str) -> anyhow::Result<Option<String>>;

    /// Records one act of sharing, and widens the document's visibility. Entries are additive.
    async fn record_entry(&self, document_id: i64, entry: &DocumentEntry) -> anyhow::Result<()>;

    /// Rebuilds a document's chunks, discarding the previous ones.
    async fn replace_chunks(
        &self,
        document_id: i64,
        chunks: &[DocumentChunk],
    ) -> anyhow::Result<u64>;

    /// Stops returning a document everywhere, immediately.
    async fn tombstone_document(&self, document_id: i64, at: DateTime<Utc>) -> anyhow::Result<()>;

    /// Withdraws the shares a deleted message made. A document that also entered elsewhere stays
    /// readable through that other channel.
    async fn tombstone_entries_for_message(
        &self,
        message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<u64>;

    /// Removes a channel's entries when it leaves indexing scope.
    async fn purge_channel_documents(&self, channel: &ChannelRef) -> anyhow::Result<u64>;

    /// Opt-out: removes the documents a person introduced, not only their messages.
    async fn purge_person_documents(&self, person: &PersonRef) -> anyhow::Result<u64>;

    /// Retention: documents that entered before the cutoff.
    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64>;

    /// Audits one fetch attempt: what, from where, and which message linked it.
    async fn record_fetch(&self, record: &FetchRecord) -> anyhow::Result<()>;

    /// How many times this target has already failed, so retries can stop.
    async fn fetch_attempts(&self, target: &str) -> anyhow::Result<i64>;

    async fn chunks_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<(i64, String)>>;

    async fn store_chunk_embedding(&self, chunk_id: i64, embedding: &[f32]) -> anyhow::Result<()>;

    /// Indexed external documents, oldest fetch first, for reconciliation.
    async fn external_documents_due(&self, limit: usize) -> anyhow::Result<Vec<Document>>;

    /// Embedding volume attributable to documents, and to conversation.
    async fn document_cost(&self) -> anyhow::Result<DocumentCost>;
}

/// Retrieval over document chunks. The viewer is required, as everywhere.
#[async_trait]
pub trait DocumentSearchBackend: Send + Sync {
    /// Chunks from documents that entered through a channel the viewer reads.
    ///
    /// The viewer's channel set is bound into the same statement as the ranking. Filtering an
    /// approximate scan afterwards under-returns, and does so worst for the people in the fewest
    /// channels.
    async fn search_documents(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> anyhow::Result<Vec<DocumentHit>>;
}
