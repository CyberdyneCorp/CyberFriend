//! Document ingestion: capture, parse, chunk, index, reconcile.
//!
//! A bad file is an ordinary input. Attachments are uploaded by anyone in the server, so an
//! archive bomb, a malformed PDF or a file whose name lies about its contents is counted as a skip
//! and ingestion continues. The only errors returned are those of the store.
//!
//! Visibility comes from Discord. A document is readable because someone shared it into a channel,
//! and [`DocumentEntry`] is the record of that act. Nothing here consults an external system's
//! permissions, so there is exactly one permission model in the corpus.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::ensure;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use super::{
    chunking::ProseChunker,
    links::{ExternalLink, links_from_message},
    model::{
        CandidateAttachment, Document, DocumentEntry, DocumentFormat, DocumentOrigin,
        ExtractedDocument, FetchRecord, FetchedExternal, IngestReport, SkipReason,
    },
    policy::{CredentialScopeError, DocumentPolicy},
    ports::{ContentFetcher, DocumentParser, DocumentStore, ExternalDocumentSource},
    sniffing::classify,
};
use crate::{
    app::clock::{Clock, system_clock},
    domain::{identity::ChannelRef, messages::Message},
    ports::sources::EmbeddingClient,
};

/// The single sentence a user ever sees about a document we could not read, whether it is missing,
/// private, or refused: saying which would confirm that it exists.
pub const UNRETRIEVABLE: &str = "That document could not be retrieved.";

pub const FETCHED: &str = "fetched";
pub const UNRETRIEVABLE_OUTCOME: &str = "unretrievable";
pub const SKIPPED: &str = "skipped";

pub fn content_hash(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Why one document was not indexed; `None` when it was.
type Skipped = Option<SkipReason>;

/// A document's bytes, and what their source said about them.
struct Received<'a> {
    data: &'a [u8],
    filename: &'a str,
    media_type: &'a str,
    origin: DocumentOrigin,
    external_uri: Option<&'a str>,
    revision: Option<&'a str>,
}

impl<'a> Received<'a> {
    fn external(fetched: &'a FetchedExternal, uri: &'a str) -> Self {
        Self {
            data: &fetched.data,
            filename: &fetched.filename,
            media_type: &fetched.media_type,
            origin: DocumentOrigin::External,
            external_uri: Some(uri),
            revision: fetched.revision.as_deref(),
        }
    }
}

/// Turns attachments and configured-source links into retrievable prose.
pub struct DocumentIngestService {
    store: Arc<dyn DocumentStore>,
    parser: Arc<dyn DocumentParser>,
    chunker: ProseChunker,
    fetcher: Arc<dyn ContentFetcher>,
    policy: DocumentPolicy,
    indexed_channels: BTreeSet<i64>,
    sources: BTreeMap<String, Arc<dyn ExternalDocumentSource>>,
    clock: Clock,
}

impl DocumentIngestService {
    /// Fails on an over-scoped credential, which must stop the deployment rather than quietly read
    /// something it should not have, months later.
    pub fn new(
        store: Arc<dyn DocumentStore>,
        parser: Arc<dyn DocumentParser>,
        chunker: ProseChunker,
        fetcher: Arc<dyn ContentFetcher>,
        policy: DocumentPolicy,
        indexed_channels: BTreeSet<i64>,
        external_sources: Vec<Arc<dyn ExternalDocumentSource>>,
    ) -> Result<Self, CredentialScopeError> {
        if policy.external.enabled {
            policy.external.verify_credentials()?;
        }
        Ok(Self {
            store,
            parser,
            chunker,
            fetcher,
            policy,
            indexed_channels,
            sources: external_sources
                .into_iter()
                .map(|source| (source.name().to_owned(), source))
                .collect(),
            clock: system_clock(),
        })
    }

    pub fn with_clock(self, clock: Clock) -> Self {
        Self { clock, ..self }
    }

    pub fn is_indexed(&self, channel: &ChannelRef) -> bool {
        self.indexed_channels.contains(&channel.platform_channel_id)
    }

    /// Everything one message brings with it: its files and its links.
    pub async fn capture_message(
        &self,
        message: &Message,
        attachments: &[CandidateAttachment],
    ) -> anyhow::Result<IngestReport> {
        let mut report = self.capture_attachments(message, attachments).await?;
        let links = self.capture_links(message).await?;
        report.indexed += links.indexed;
        report.skipped.extend(links.skipped);
        report.fetch_failures.extend(links.fetch_failures);
        Ok(report)
    }

    pub async fn capture_attachments(
        &self,
        message: &Message,
        attachments: &[CandidateAttachment],
    ) -> anyhow::Result<IngestReport> {
        let mut report = IngestReport::default();
        if !self.is_indexed(&message.channel) || !message.is_visible() {
            // Out of scope means never retrieved, not retrieved and discarded.
            report.skipped = attachments
                .iter()
                .map(|a| (a.filename.clone(), SkipReason::OutOfScope))
                .collect();
            return Ok(report);
        }
        for attachment in attachments {
            let Some(reason) = self.ingest_attachment(attachment).await? else {
                report.indexed += 1;
                continue;
            };
            report.skipped.push((attachment.filename.clone(), reason));
            if reason == SkipReason::FetchFailed {
                report.fetch_failures.push(attachment.url.clone());
            }
        }
        Ok(report)
    }

    async fn ingest_attachment(&self, attachment: &CandidateAttachment) -> anyhow::Result<Skipped> {
        let max_bytes = self.policy.limits.max_input_bytes;
        let record = |outcome: &str, attempts, document_hash| FetchRecord {
            target: attachment.url.clone(),
            outcome: outcome.into(),
            channel: attachment.channel.clone(),
            message_id: attachment.message_id,
            at: (self.clock)(),
            document_hash,
            attempts,
        };
        if usize::try_from(attachment.byte_size).is_ok_and(|declared| declared > max_bytes) {
            // Only saves a download: the real limit applies to the bytes that actually arrive.
            self.store.record_fetch(&record(SKIPPED, 1, None)).await?;
            return Ok(Some(SkipReason::TooLarge));
        }

        let attempts = self.store.fetch_attempts(&attachment.url).await?;
        if attempts >= self.policy.max_attachment_attempts {
            // A permanently broken link must not be retried on every reconciliation pass.
            return Ok(Some(SkipReason::FetchFailed));
        }

        let Some(data) = self.fetch_bytes(&attachment.url, max_bytes).await else {
            let failed = record(UNRETRIEVABLE_OUTCOME, attempts + 1, None);
            self.store.record_fetch(&failed).await?;
            return Ok(Some(SkipReason::FetchFailed));
        };

        let entry = DocumentEntry {
            channel: attachment.channel.clone(),
            message_id: attachment.message_id,
            entered_at: (self.clock)(),
            uploader: attachment.uploader.clone(),
            attachment_id: Some(attachment.attachment_id),
            source_url: Some(attachment.url.clone()),
        };
        let received = Received {
            data: &data,
            filename: &attachment.filename,
            media_type: &attachment.declared_media_type,
            origin: DocumentOrigin::Attachment,
            external_uri: None,
            revision: None,
        };
        let skipped = self.ingest_bytes(&received, Some(&entry)).await?;
        let done = record(outcome_of(skipped), 1, Some(content_hash(&data)));
        self.store.record_fetch(&done).await?;
        Ok(skipped)
    }

    async fn fetch_bytes(&self, url: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let timeout = self.policy.limits.timeout();
        match self.fetcher.fetch(url, max_bytes, timeout).await {
            Ok(data) => data,
            Err(_) => {
                tracing::warn!(url, "document.fetch_failed");
                None
            }
        }
    }

    /// Follows the configured-source links in a message, and nothing else.
    ///
    /// The switch is checked before any link is looked at, so "disabled" means no outbound request
    /// of any kind rather than a request that is discarded.
    pub async fn capture_links(&self, message: &Message) -> anyhow::Result<IngestReport> {
        let mut report = IngestReport::default();
        if !self.policy.external.enabled || !self.is_indexed(&message.channel) {
            return Ok(report);
        }
        for link in links_from_message(message, &self.policy) {
            let Some(reason) = self.ingest_link(&link).await? else {
                report.indexed += 1;
                continue;
            };
            report.skipped.push((link.url.clone(), reason));
            if reason == SkipReason::Unretrievable {
                report.fetch_failures.push(link.url);
            }
        }
        Ok(report)
    }

    async fn ingest_link(&self, link: &ExternalLink<'_>) -> anyhow::Result<Skipped> {
        let Some(source) = self.sources.get(&link.source.name) else {
            return Ok(Some(SkipReason::SourceNotConfigured));
        };
        let attempts = self.store.fetch_attempts(&link.url).await?;
        if attempts >= self.policy.external.max_attempts {
            return Ok(Some(SkipReason::Unretrievable));
        }

        // A document our credential can read but that is not shared with the team is treated
        // exactly like one that does not exist: saying otherwise is the escalation.
        let fetched = self
            .fetch_external(source.as_ref(), &link.url)
            .await
            .filter(|fetched| link.source.permits_container(&fetched.containers));
        let Some(fetched) = fetched else {
            self.record_link(link, UNRETRIEVABLE_OUTCOME, attempts + 1)
                .await?;
            return Ok(Some(SkipReason::Unretrievable));
        };

        let entry = DocumentEntry {
            channel: link.message.channel.clone(),
            message_id: link.message.platform_message_id,
            entered_at: (self.clock)(),
            uploader: Some(link.message.author.clone()),
            attachment_id: None,
            source_url: Some(link.url.clone()),
        };
        let received = Received::external(&fetched, &link.url);
        let skipped = self.ingest_bytes(&received, Some(&entry)).await?;
        self.record_link(link, outcome_of(skipped), 1).await?;
        Ok(skipped)
    }

    async fn record_link(
        &self,
        link: &ExternalLink<'_>,
        outcome: &str,
        attempts: i64,
    ) -> anyhow::Result<()> {
        let record = FetchRecord {
            target: link.url.clone(),
            outcome: outcome.into(),
            channel: link.message.channel.clone(),
            message_id: link.message.platform_message_id,
            at: (self.clock)(),
            document_hash: None,
            attempts,
        };
        self.store.record_fetch(&record).await
    }

    /// One bounded, read-only fetch. An external system being down is not a reason for message
    /// ingestion to stop, so every error stops here.
    async fn fetch_external(
        &self,
        source: &dyn ExternalDocumentSource,
        url: &str,
    ) -> Option<FetchedExternal> {
        let external = &self.policy.external;
        let fetched = source.fetch(url, external.max_fetch_bytes, external.timeout());
        match fetched.await {
            Ok(fetched) => fetched,
            Err(_) => {
                tracing::warn!(source = source.name(), url, "document.external_unavailable");
                None
            }
        }
    }

    /// Classifies, parses, chunks and stores one document's bytes.
    async fn ingest_bytes(
        &self,
        received: &Received<'_>,
        entry: Option<&DocumentEntry>,
    ) -> anyhow::Result<Skipped> {
        let filename = received.filename;
        let format = match classify(
            received.data,
            filename,
            Some(received.media_type),
            &self.policy.allowed_formats,
            &self.policy.limits,
        ) {
            Ok(format) => format,
            Err(reason) => {
                tracing::info!(filename, reason = reason.as_str(), "document.skipped");
                return Ok(Some(reason));
            }
        };

        let digest = content_hash(received.data);
        let identity = received
            .external_uri
            .filter(|uri| !uri.is_empty())
            .unwrap_or(&digest);
        let known = self.store.document_content_hash(identity).await?;
        let parsed = if known.as_ref() == Some(&digest) {
            None
        } else {
            match self.parse(received, format).await {
                Ok(parsed) => Some(parsed),
                Err(reason) => return Ok(Some(reason)),
            }
        };

        let title = parsed.as_ref().and_then(|document| document.title.clone());
        let document = Document {
            origin: received.origin,
            media_type: format,
            byte_size: received.data.len() as i64,
            title: title
                .filter(|title| !title.is_empty())
                .or_else(|| Some(filename.to_owned())),
            external_uri: received.external_uri.map(str::to_owned),
            source_revision: received.revision.map(str::to_owned),
            metadata: parsed
                .as_ref()
                .map_or_else(Vec::new, |document| document.metadata.clone()),
            fetched_at: Some((self.clock)()),
            document_id: None,
            content_hash: digest,
        };
        let stored = self.store.upsert_document(&document).await?;
        if let Some(parsed) = parsed {
            // The chunks built from the old content are superseded and must not survive.
            let chunks = self.chunker.chunk(&parsed.segments);
            self.store
                .replace_chunks(stored.document_id, &chunks)
                .await?;
        }
        if let Some(entry) = entry {
            self.store.record_entry(stored.document_id, entry).await?;
        }
        Ok(None)
    }

    async fn parse(
        &self,
        received: &Received<'_>,
        format: DocumentFormat,
    ) -> Result<ExtractedDocument, SkipReason> {
        let filename = received.filename;
        let parsed = self
            .parser
            .parse(received.data, format, filename)
            .await
            .inspect_err(|reason| {
                tracing::info!(filename, reason = reason.as_str(), "document.parse_skipped");
            })?;
        if parsed.is_empty() {
            return Err(SkipReason::Empty);
        }
        Ok(parsed)
    }

    /// Withdraws everything a deleted message shared. A document that also entered through a
    /// message that remains stays readable through that one.
    pub async fn handle_message_deleted(
        &self,
        message_id: i64,
        at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<u64> {
        let at = at.unwrap_or_else(|| (self.clock)());
        self.store
            .tombstone_entries_for_message(message_id, at)
            .await
    }

    pub async fn purge_unindexed(&self, channels: &[ChannelRef]) -> anyhow::Result<u64> {
        let mut removed = 0;
        for channel in channels.iter().filter(|channel| !self.is_indexed(channel)) {
            removed += self.store.purge_channel_documents(channel).await?;
            tracing::info!(%channel, "document.purged_channel");
        }
        Ok(removed)
    }

    /// Refreshes indexed external content, and withdraws what is gone.
    ///
    /// Losing access at the source is treated exactly like deletion: serving content from a
    /// document the bot can no longer open is serving from a cache that outlived its permission.
    pub async fn reconcile_external(&self, limit: usize) -> anyhow::Result<IngestReport> {
        let mut report = IngestReport::default();
        if !self.policy.external.enabled {
            return Ok(report);
        }
        for document in self.store.external_documents_due(limit).await? {
            match self.reconcile_one(&document).await? {
                None => report.indexed += 1,
                Some(reason) => {
                    let uri = document.external_uri.unwrap_or_default();
                    report.skipped.push((uri, reason));
                }
            }
        }
        Ok(report)
    }

    async fn reconcile_one(&self, document: &Document) -> anyhow::Result<Skipped> {
        let (Some(uri), Some(document_id)) = (&document.external_uri, document.document_id) else {
            return Ok(Some(SkipReason::SourceNotConfigured));
        };
        let configured = self.policy.external.source_for(uri);
        let source = configured.and_then(|source| self.sources.get(&source.name));
        let (Some(configured), Some(source)) = (configured, source) else {
            self.store
                .tombstone_document(document_id, (self.clock)())
                .await?;
            return Ok(Some(SkipReason::SourceNotConfigured));
        };

        // Gone, refused, or no longer shared with the team all mean: stop returning it.
        let fetched = self
            .fetch_external(source.as_ref(), uri)
            .await
            .filter(|fetched| configured.permits_container(&fetched.containers));
        let Some(fetched) = fetched else {
            self.store
                .tombstone_document(document_id, (self.clock)())
                .await?;
            return Ok(Some(SkipReason::Unretrievable));
        };
        self.ingest_bytes(&Received::external(&fetched, uri), None)
            .await
    }
}

fn outcome_of(skipped: Skipped) -> &'static str {
    if skipped.is_some() { SKIPPED } else { FETCHED }
}

/// Drains the backlog of chunks without an embedding.
///
/// Separate from the conversation worker only because the backlog is a different table; the model
/// and therefore the vector space are the same, which is what lets one query match both kinds.
pub struct DocumentEmbeddingWorker {
    store: Arc<dyn DocumentStore>,
    embeddings: Arc<dyn EmbeddingClient>,
    batch_size: usize,
}

impl DocumentEmbeddingWorker {
    pub const DEFAULT_BATCH: usize = 32;

    pub fn new(
        store: Arc<dyn DocumentStore>,
        embeddings: Arc<dyn EmbeddingClient>,
        batch_size: usize,
    ) -> Self {
        Self {
            store,
            embeddings,
            batch_size,
        }
    }

    /// How many chunks were embedded.
    pub async fn run_once(&self) -> anyhow::Result<usize> {
        let pending = self
            .store
            .chunks_missing_embeddings(self.batch_size)
            .await?;
        if pending.is_empty() {
            return Ok(0);
        }
        let (ids, texts): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
        let vectors = self.embeddings.embed(&texts).await?;
        for (chunk_id, vector) in ids.iter().zip(&vectors) {
            self.store.store_chunk_embedding(*chunk_id, vector).await?;
        }
        ensure!(
            ids.len() == vectors.len(),
            "asked for {} embeddings and received {}",
            ids.len(),
            vectors.len()
        );
        Ok(ids.len())
    }
}
