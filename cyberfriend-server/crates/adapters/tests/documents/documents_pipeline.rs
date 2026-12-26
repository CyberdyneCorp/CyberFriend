//! Ingestion, removal, scope and reconciliation, against an in-memory store.
//!
//! The fake store models the rules that matter rather than the SQL: identity by content hash,
//! entries as independent shares, and visibility as the union of the live entries' channels.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::bail;
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::documents::parsers;
use cyberfriend_core::{
    app::documents::{
        chunking::ProseChunker,
        model::{
            CandidateAttachment, Document, DocumentChunk, DocumentCost, DocumentEntry,
            DocumentFormat, FetchRecord, FetchedExternal, ParseOutcome, SkipReason, StoredDocument,
        },
        pipeline::{DocumentEmbeddingWorker, DocumentIngestService, content_hash},
        policy::{CredentialScopeError, DocumentPolicy, ExternalPolicy, ExternalSource},
        ports::{ContentFetcher, DocumentParser, DocumentStore, ExternalDocumentSource},
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
    },
    ports::sources::EmbeddingClient,
};
use indexmap::IndexMap;

use super::documents_corpus::{docx_bomb, malformed_pdf, markdown, pdf, test_limits, test_policy};

pub const OPEN: i64 = 100;
const PRIVATE: i64 = 300;
const UNINDEXED: i64 = 999;

const SPEC_URL: &str = "https://cdn.test/spec.md";
const LINK: &str = "https://drive.google.com/d/abc123";

fn t0() -> DateTime<Utc> {
    "2026-09-13T00:00:00Z".parse().unwrap()
}

fn uploader() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn channel(id: i64) -> ChannelRef {
    ChannelRef::new("discord", id)
}

pub fn message(id: i64, channel_id: i64) -> Message {
    saying(id, channel_id, "here it is")
}

fn saying(id: i64, channel_id: i64, content: &str) -> Message {
    Message::new(id, channel(channel_id), uploader(), content, t0())
}

pub fn attachment(url: &str, filename: &str) -> CandidateAttachment {
    CandidateAttachment {
        attachment_id: 500,
        filename: filename.into(),
        declared_media_type: "text/markdown".into(),
        url: url.into(),
        byte_size: 1024,
        channel: channel(OPEN),
        message_id: 1,
        uploader: Some(uploader()),
        metadata: IndexMap::new(),
    }
}

/// The specification, attached to this message.
fn spec_in(message_id: i64, channel_id: i64) -> CandidateAttachment {
    CandidateAttachment {
        channel: channel(channel_id),
        message_id,
        ..attachment(SPEC_URL, "spec.md")
    }
}

pub fn viewer(channels: &[i64]) -> Viewer {
    Viewer {
        person: PersonRef::new("discord", 1),
        visible_channels: channels.iter().map(|id| channel(*id)).collect(),
    }
}

fn spec() -> Vec<u8> {
    markdown(&[("Rollout", "We deploy on Thursday, behind a flag.")])
}

fn other() -> Vec<u8> {
    markdown(&[("Budget", "The number is forty two thousand.")])
}

struct Row {
    document: Document,
    chunks: Vec<DocumentChunk>,
    live_entries: Vec<DocumentEntry>,
    deleted: bool,
}

impl Row {
    /// Withdraws the entries that match, and counts them.
    fn withdraw(&mut self, matches: impl Fn(&DocumentEntry) -> bool) -> u64 {
        let before = self.live_entries.len();
        self.live_entries.retain(|entry| !matches(entry));
        (before - self.live_entries.len()) as u64
    }
}

#[derive(Default)]
struct Contents {
    rows: BTreeMap<i64, Row>,
    fetches: Vec<FetchRecord>,
    unembedded: Vec<(i64, String)>,
    embedded: Vec<(i64, Vec<f32>)>,
}

#[derive(Default)]
pub struct FakeDocumentStore(Mutex<Contents>);

impl FakeDocumentStore {
    fn lock(&self) -> MutexGuard<'_, Contents> {
        self.0.lock().unwrap()
    }

    fn withdraw(&self, matches: impl Fn(&DocumentEntry) -> bool) -> u64 {
        let mut contents = self.lock();
        contents
            .rows
            .values_mut()
            .map(|row| row.withdraw(&matches))
            .sum()
    }

    fn fetches(&self) -> Vec<FetchRecord> {
        self.lock().fetches.clone()
    }

    pub fn chunks(&self) -> Vec<DocumentChunk> {
        let contents = self.lock();
        contents
            .rows
            .values()
            .flat_map(|row| row.chunks.clone())
            .collect()
    }

    /// The text of every chunk this viewer can retrieve. Models the schema's predicate: overlap of
    /// the entries' channels.
    pub fn visible_to(&self, who: &Viewer) -> String {
        let contents = self.lock();
        let readable = contents.rows.values().filter(|row| {
            !row.deleted && row.live_entries.iter().any(|e| who.may_read(&e.channel))
        });
        let texts: Vec<_> = readable
            .flat_map(|row| row.chunks.iter().map(|chunk| chunk.text.clone()))
            .collect();
        texts.join(" ")
    }
}

#[async_trait]
impl DocumentStore for FakeDocumentStore {
    async fn upsert_document(&self, document: &Document) -> anyhow::Result<StoredDocument> {
        let mut contents = self.lock();
        let next_id = contents.rows.len() as i64 + 1;
        let known = contents
            .rows
            .iter_mut()
            .find(|(_, row)| row.document.identity() == document.identity());
        let stored = |document_id| Document {
            document_id: Some(document_id),
            ..document.clone()
        };
        if let Some((&document_id, row)) = known {
            let content_changed = row.document.content_hash != document.content_hash;
            row.document = stored(document_id);
            return Ok(StoredDocument {
                document_id,
                content_changed,
            });
        }
        let row = Row {
            document: stored(next_id),
            chunks: Vec::new(),
            live_entries: Vec::new(),
            deleted: false,
        };
        contents.rows.insert(next_id, row);
        Ok(StoredDocument {
            document_id: next_id,
            content_changed: true,
        })
    }

    async fn document_content_hash(&self, identity: &str) -> anyhow::Result<Option<String>> {
        let contents = self.lock();
        let row = contents
            .rows
            .values()
            .find(|row| !row.deleted && row.document.identity() == identity);
        Ok(row.map(|row| row.document.content_hash.clone()))
    }

    async fn record_entry(&self, document_id: i64, entry: &DocumentEntry) -> anyhow::Result<()> {
        let mut contents = self.lock();
        let row = contents.rows.get_mut(&document_id).unwrap();
        row.live_entries.push(entry.clone());
        Ok(())
    }

    async fn replace_chunks(
        &self,
        document_id: i64,
        chunks: &[DocumentChunk],
    ) -> anyhow::Result<u64> {
        self.lock().rows.get_mut(&document_id).unwrap().chunks = chunks.to_vec();
        Ok(chunks.len() as u64)
    }

    async fn tombstone_document(&self, document_id: i64, _: DateTime<Utc>) -> anyhow::Result<()> {
        self.lock().rows.get_mut(&document_id).unwrap().deleted = true;
        Ok(())
    }

    async fn tombstone_entries_for_message(
        &self,
        message_id: i64,
        _: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        Ok(self.withdraw(|entry| entry.message_id == message_id))
    }

    async fn purge_channel_documents(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        Ok(self.withdraw(|entry| entry.channel == *channel))
    }

    async fn purge_person_documents(&self, person: &PersonRef) -> anyhow::Result<u64> {
        Ok(self.withdraw(|entry| entry.uploader.as_ref() == Some(person)))
    }

    async fn purge_documents_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<u64> {
        Ok(self.withdraw(|entry| entry.entered_at < cutoff))
    }

    async fn record_fetch(&self, record: &FetchRecord) -> anyhow::Result<()> {
        self.lock().fetches.push(record.clone());
        Ok(())
    }

    async fn fetch_attempts(&self, target: &str) -> anyhow::Result<i64> {
        let contents = self.lock();
        let failures = contents
            .fetches
            .iter()
            .filter(|fetch| fetch.target == target && fetch.outcome != "fetched");
        Ok(failures.map(|fetch| fetch.attempts).max().unwrap_or(0))
    }

    async fn chunks_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<(i64, String)>> {
        let contents = self.lock();
        Ok(contents.unembedded.iter().take(limit).cloned().collect())
    }

    async fn store_chunk_embedding(&self, chunk_id: i64, embedding: &[f32]) -> anyhow::Result<()> {
        self.lock().embedded.push((chunk_id, embedding.to_vec()));
        Ok(())
    }

    async fn external_documents_due(&self, limit: usize) -> anyhow::Result<Vec<Document>> {
        let contents = self.lock();
        let due = contents
            .rows
            .values()
            .filter(|row| !row.deleted && row.document.external_uri.is_some());
        Ok(due.take(limit).map(|row| row.document.clone()).collect())
    }

    async fn document_cost(&self) -> anyhow::Result<DocumentCost> {
        let contents = self.lock();
        let live: Vec<_> = contents.rows.values().filter(|row| !row.deleted).collect();
        let chunks: Vec<_> = live.iter().flat_map(|row| &row.chunks).collect();
        let chars: usize = chunks.iter().map(|chunk| chunk.text.chars().count()).sum();
        Ok(DocumentCost {
            documents: live.len() as i64,
            chunks: chunks.len() as i64,
            estimated_tokens: chars as i64 / 3,
            ..Default::default()
        })
    }
}

pub struct FakeFetcher {
    responses: BTreeMap<String, Vec<u8>>,
    calls: Mutex<Vec<String>>,
}

impl FakeFetcher {
    pub fn of(responses: &[(&str, &[u8])]) -> Arc<Self> {
        let responses = responses
            .iter()
            .map(|(url, data)| ((*url).to_owned(), data.to_vec()));
        Arc::new(Self {
            responses: responses.collect(),
            calls: Mutex::default(),
        })
    }

    fn spec() -> Arc<Self> {
        Self::of(&[(SPEC_URL, &spec())])
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ContentFetcher for FakeFetcher {
    async fn fetch(&self, url: &str, _: usize, _: Duration) -> anyhow::Result<Option<Vec<u8>>> {
        self.calls.lock().unwrap().push(url.into());
        Ok(self.responses.get(url).cloned())
    }
}

/// The real parsers, without the process.
#[derive(Default)]
pub struct InProcessParser {
    calls: Mutex<usize>,
}

#[async_trait]
impl DocumentParser for InProcessParser {
    async fn parse(&self, data: &[u8], format: DocumentFormat, _: &str) -> ParseOutcome {
        *self.calls.lock().unwrap() += 1;
        parsers::parse(data, format, &test_limits())
    }
}

pub fn external(data: &[u8]) -> FetchedExternal {
    FetchedExternal {
        data: data.to_vec(),
        filename: "spec.md".into(),
        media_type: "text/markdown".into(),
        revision: Some("v1".into()),
        containers: ["team-drive".to_owned()].into(),
    }
}

/// The same, but in a folder that the team does not share.
fn elsewhere(data: &[u8]) -> FetchedExternal {
    FetchedExternal {
        containers: ["someone-elses-folder".to_owned()].into(),
        ..external(data)
    }
}

pub struct FakeDriveSource {
    /// `Err` when Drive is down.
    result: Mutex<Result<Option<FetchedExternal>, ()>>,
    calls: Mutex<Vec<String>>,
}

impl FakeDriveSource {
    pub fn returning(result: Option<FetchedExternal>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(Ok(result)),
            calls: Mutex::default(),
        })
    }

    fn becomes(&self, result: Result<Option<FetchedExternal>, ()>) {
        *self.result.lock().unwrap() = result;
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ExternalDocumentSource for FakeDriveSource {
    fn name(&self) -> &str {
        "drive"
    }

    async fn fetch(
        &self,
        url: &str,
        _: usize,
        _: Duration,
    ) -> anyhow::Result<Option<FetchedExternal>> {
        self.calls.lock().unwrap().push(url.into());
        match self.result.lock().unwrap().clone() {
            Ok(result) => Ok(result),
            Err(()) => bail!("drive is down"),
        }
    }
}

pub fn external_policy(enabled: bool) -> DocumentPolicy {
    let drive = ExternalSource {
        name: "drive".into(),
        hosts: ["drive.google.com".to_owned()].into(),
        scopes: ["https://www.googleapis.com/auth/drive.file".to_owned()].into(),
        shared_containers: ["team-drive".to_owned()].into(),
    };
    DocumentPolicy {
        external: ExternalPolicy {
            enabled,
            sources: vec![drive],
            ..Default::default()
        },
        ..test_policy()
    }
}

pub struct Setup {
    pub policy: DocumentPolicy,
    pub source: Option<Arc<FakeDriveSource>>,
    pub store: Arc<FakeDocumentStore>,
    pub fetcher: Arc<FakeFetcher>,
    pub parser: Arc<InProcessParser>,
    pub indexed: BTreeSet<i64>,
}

impl Setup {
    pub fn new(store: &Arc<FakeDocumentStore>, fetcher: &Arc<FakeFetcher>) -> Self {
        Self {
            policy: test_policy(),
            source: None,
            store: store.clone(),
            fetcher: fetcher.clone(),
            parser: Arc::default(),
            indexed: [OPEN, PRIVATE].into(),
        }
    }

    fn try_build(self) -> Result<DocumentIngestService, CredentialScopeError> {
        DocumentIngestService::new(
            self.store,
            self.parser,
            ProseChunker::new(test_policy().chunking),
            self.fetcher,
            self.policy,
            self.indexed,
            self.source
                .into_iter()
                .map(|source| source as Arc<dyn ExternalDocumentSource>)
                .collect(),
        )
    }

    pub fn build(self) -> DocumentIngestService {
        self.try_build().unwrap()
    }
}

/// A store with a fetcher that has the specification, and the service over them.
fn with_spec() -> (
    Arc<FakeDocumentStore>,
    Arc<FakeFetcher>,
    DocumentIngestService,
) {
    let (store, fetcher) = (Arc::default(), FakeFetcher::spec());
    let service = Setup::new(&store, &fetcher).build();
    (store, fetcher, service)
}

/// A store, and a service that follows links into this source.
fn linked_to(source: &Arc<FakeDriveSource>) -> (Arc<FakeDocumentStore>, DocumentIngestService) {
    let store = Arc::default();
    let service = Setup {
        policy: external_policy(true),
        source: Some(source.clone()),
        ..Setup::new(&store, &FakeFetcher::of(&[]))
    };
    (store, service.build())
}

#[tokio::test]
async fn an_attachment_is_retrieved_at_ingest_and_becomes_retrievable() {
    let (store, fetcher, service) = with_spec();
    let report = service
        .capture_attachments(&message(1, OPEN), &[spec_in(1, OPEN)])
        .await
        .unwrap();
    assert_eq!(report.indexed, 1);
    assert!(store.visible_to(&viewer(&[OPEN])).contains("Thursday"));
    // Fetched now, not linked: Discord's CDN URLs expire.
    assert_eq!(fetcher.calls(), [SPEC_URL]);
    assert_eq!(
        store.fetches()[0].document_hash,
        Some(content_hash(&spec()))
    );
}

#[tokio::test]
async fn an_attachment_outside_indexing_scope_is_never_retrieved() {
    let (_, fetcher, service) = with_spec();
    let report = service
        .capture_attachments(&message(1, UNINDEXED), &[spec_in(1, UNINDEXED)])
        .await
        .unwrap();
    assert_eq!(report.indexed, 0);
    assert_eq!(fetcher.calls(), [""; 0]);
    assert_eq!(report.skipped[0].1, SkipReason::OutOfScope);
}

#[tokio::test]
async fn an_attachment_that_declares_too_many_bytes_is_never_retrieved() {
    let (store, fetcher, service) = with_spec();
    let huge = CandidateAttachment {
        byte_size: i64::MAX,
        ..spec_in(1, OPEN)
    };
    let report = service
        .capture_attachments(&message(1, OPEN), &[huge])
        .await
        .unwrap();
    assert_eq!(
        report.skipped,
        [("spec.md".to_owned(), SkipReason::TooLarge)]
    );
    assert_eq!(fetcher.calls(), [""; 0]);
    assert_eq!(store.fetches()[0].outcome, "skipped");
}

#[tokio::test]
async fn a_failed_retrieval_is_recorded_and_not_retried_forever() {
    let store = Arc::default();
    let fetcher = FakeFetcher::of(&[]);
    let service = Setup::new(&store, &fetcher).build();
    let allowed = usize::try_from(test_policy().max_attachment_attempts).unwrap();
    for _ in 0..allowed + 3 {
        let report = service
            .capture_attachments(&message(1, OPEN), &[spec_in(1, OPEN)])
            .await
            .unwrap();
        assert_eq!(report.fetch_failures, [SPEC_URL]);
    }
    assert_eq!(fetcher.calls().len(), allowed);
    assert!(
        store
            .fetches()
            .iter()
            .all(|fetch| fetch.outcome == "unretrievable")
    );
}

#[tokio::test]
async fn one_hostile_file_does_not_stop_the_next_one() {
    let store = Arc::default();
    let fetcher = FakeFetcher::of(&[
        ("https://cdn.test/bomb.docx", &docx_bomb()),
        ("https://cdn.test/broken.pdf", &malformed_pdf()),
        (SPEC_URL, &spec()),
    ]);
    let files = [
        attachment("https://cdn.test/bomb.docx", "bomb.docx"),
        attachment("https://cdn.test/broken.pdf", "broken.pdf"),
        attachment(SPEC_URL, "spec.md"),
    ];
    let report = Setup::new(&store, &fetcher)
        .build()
        .capture_attachments(&message(1, OPEN), &files)
        .await
        .unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(report.skipped_count(), 2);
    assert!(store.visible_to(&viewer(&[OPEN])).contains("Thursday"));
}

/// A citation has to say where in the document to look, not just which one.
#[tokio::test]
async fn a_pdf_keeps_its_page_locations_through_to_the_chunks() {
    let first: Vec<_> = (0..20)
        .map(|i| format!("Line {i} of the opening summary."))
        .collect();
    let data = pdf(
        &[first.join("\n").as_str(), "the detail is on page two"],
        &[],
    );
    let store = Arc::default();
    let url = "https://cdn.test/report.pdf";
    let report = CandidateAttachment {
        declared_media_type: "application/pdf".into(),
        byte_size: data.len() as i64,
        ..attachment(url, "report.pdf")
    };
    Setup::new(&store, &FakeFetcher::of(&[(url, &data)]))
        .build()
        .capture_attachments(&message(1, OPEN), &[report])
        .await
        .unwrap();

    let chunks = store.chunks();
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| c.location.starts_with("p. ")));
    assert_eq!(chunks[0].location, "p. 1 line 1");
    // The last page's text is indexed rather than dropped off the end.
    assert!(chunks.iter().any(|c| c.text.contains("page two")));
}

#[tokio::test]
async fn a_document_is_unreachable_to_a_viewer_who_reads_neither_channel() {
    let (store, _, service) = with_spec();
    service
        .capture_attachments(&message(1, PRIVATE), &[spec_in(1, PRIVATE)])
        .await
        .unwrap();
    assert_ne!(store.visible_to(&viewer(&[PRIVATE])), "");
    assert_eq!(store.visible_to(&viewer(&[OPEN])), "");
    assert_eq!(store.visible_to(&viewer(&[])), "");
}

/// The specification shared in both channels: by message 1 in the open one, 2 in the private one.
async fn shared_twice() -> (Arc<FakeDocumentStore>, DocumentIngestService) {
    let (store, _, service) = with_spec();
    for (id, channel_id) in [(1, OPEN), (2, PRIVATE)] {
        service
            .capture_attachments(&message(id, channel_id), &[spec_in(id, channel_id)])
            .await
            .unwrap();
    }
    (store, service)
}

#[tokio::test]
async fn the_same_document_in_two_channels_is_one_document_readable_via_either() {
    let (store, _) = shared_twice().await;
    // Embedded once, shared twice.
    assert_eq!(store.lock().rows.len(), 1);
    assert_ne!(store.visible_to(&viewer(&[OPEN])), "");
    assert_ne!(store.visible_to(&viewer(&[PRIVATE])), "");
}

#[tokio::test]
async fn deleting_the_introducing_message_withdraws_only_its_share() {
    let (store, service) = shared_twice().await;
    assert_eq!(service.handle_message_deleted(1, None).await.unwrap(), 1);
    assert_eq!(store.visible_to(&viewer(&[OPEN])), "");
    assert_ne!(store.visible_to(&viewer(&[PRIVATE])), "");

    service.handle_message_deleted(2, None).await.unwrap();
    assert_eq!(store.visible_to(&viewer(&[OPEN, PRIVATE])), "");
}

#[tokio::test]
async fn a_channel_leaving_scope_takes_its_documents_with_it() {
    let (store, fetcher, service) = with_spec();
    service
        .capture_attachments(&message(1, PRIVATE), &[spec_in(1, PRIVATE)])
        .await
        .unwrap();
    let narrowed = Setup {
        indexed: [OPEN].into(),
        ..Setup::new(&store, &fetcher)
    }
    .build();
    let removed = narrowed
        .purge_unindexed(&[channel(OPEN), channel(PRIVATE)])
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert_eq!(store.visible_to(&viewer(&[PRIVATE])), "");
}

/// Checked when the service is built, not at the first fetch.
#[tokio::test]
async fn an_over_scoped_credential_stops_the_service_from_starting() {
    let mut policy = external_policy(true);
    policy.external.sources[0].shared_containers.clear();
    let setup = Setup {
        policy,
        ..Setup::new(&Arc::default(), &FakeFetcher::of(&[]))
    };
    assert!(setup.try_build().is_err());
}

#[tokio::test]
async fn a_configured_link_is_fetched_and_indexed() {
    let source = FakeDriveSource::returning(Some(external(&spec())));
    let (store, service) = linked_to(&source);
    let linked = saying(1, OPEN, &format!("the spec {LINK}"));
    let report = service.capture_links(&linked).await.unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(source.calls(), [LINK]);
    assert!(store.visible_to(&viewer(&[OPEN])).contains("Thursday"));
}

#[tokio::test]
async fn nothing_is_fetched_when_external_access_is_disabled() {
    let source = FakeDriveSource::returning(Some(external(&spec())));
    let service = Setup {
        policy: external_policy(false),
        source: Some(source.clone()),
        ..Setup::new(&Arc::default(), &FakeFetcher::of(&[]))
    }
    .build();
    let report = service.capture_links(&saying(1, OPEN, LINK)).await.unwrap();
    assert_eq!(report.indexed, 0);
    assert_eq!(source.calls(), [""; 0]);
}

/// The credential can read it; the team cannot. The answer must be the same as for a document that
/// does not exist: indexed nowhere, and recorded without confirming it is there.
#[tokio::test]
async fn a_document_the_team_does_not_share_is_not_disclosed() {
    let private = elsewhere(b"# Salaries\nEverything you should not see.");
    let (store, service) = linked_to(&FakeDriveSource::returning(Some(private)));
    let linked = saying(1, OPEN, "https://drive.google.com/d/secret");
    let report = service.capture_links(&linked).await.unwrap();
    assert_eq!(report.indexed, 0);
    assert_eq!(report.skipped[0].1, SkipReason::Unretrievable);
    assert_eq!(store.visible_to(&viewer(&[OPEN, PRIVATE])), "");
    let fetches = store.fetches();
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].outcome, "unretrievable");
    assert_eq!(fetches[0].document_hash, None);
}

#[tokio::test]
async fn every_fetch_is_recorded_with_what_where_and_which_message() {
    let (store, service) = linked_to(&FakeDriveSource::returning(Some(external(&spec()))));
    service
        .capture_links(&saying(77, OPEN, LINK))
        .await
        .unwrap();
    let record = store.fetches().pop().unwrap();
    assert_eq!(record.target, LINK);
    assert_eq!(record.channel, channel(OPEN));
    assert_eq!(record.message_id, 77);
    assert_eq!(record.outcome, "fetched");
}

#[tokio::test]
async fn an_unavailable_external_system_does_not_stop_attachment_ingestion() {
    let source = FakeDriveSource::returning(None);
    source.becomes(Err(()));
    let store = Arc::default();
    let service = Setup {
        policy: external_policy(true),
        source: Some(source.clone()),
        ..Setup::new(&store, &FakeFetcher::spec())
    }
    .build();
    let linked = saying(1, OPEN, &format!("see {LINK}"));
    let report = service
        .capture_message(&linked, &[spec_in(1, OPEN)])
        .await
        .unwrap();
    // The attachment still went in.
    assert_eq!(report.indexed, 1);
    assert_eq!(source.calls(), [LINK]);
    assert!(store.visible_to(&viewer(&[OPEN])).contains("Thursday"));
}

/// Visibility is the Discord channel's, whatever the document's own permissions say.
#[tokio::test]
async fn an_external_link_carries_the_channel_it_was_posted_in() {
    let (store, service) = linked_to(&FakeDriveSource::returning(Some(external(&spec()))));
    service
        .capture_links(&saying(1, PRIVATE, LINK))
        .await
        .unwrap();
    assert_ne!(store.visible_to(&viewer(&[PRIVATE])), "");
    assert_eq!(store.visible_to(&viewer(&[OPEN])), "");
}

/// The specification, followed from a link in the open channel.
async fn followed(
    source: &Arc<FakeDriveSource>,
) -> (Arc<FakeDocumentStore>, DocumentIngestService) {
    let (store, service) = linked_to(source);
    let report = service.capture_links(&saying(1, OPEN, LINK)).await.unwrap();
    assert_eq!(report.indexed, 1);
    (store, service)
}

#[tokio::test]
async fn changed_source_content_is_re_chunked_and_supersedes_the_old() {
    let source = FakeDriveSource::returning(Some(external(&spec())));
    let (store, service) = followed(&source).await;
    source.becomes(Ok(Some(external(&other()))));
    let report = service.reconcile_external(20).await.unwrap();
    assert_eq!(report.indexed, 1);
    let text = store.visible_to(&viewer(&[OPEN]));
    assert!(text.contains("forty two thousand"));
    assert!(!text.contains("Thursday"));
}

/// One document can cost more to embed than a month of conversation.
#[tokio::test]
async fn unchanged_content_is_not_parsed_or_embedded_again() {
    let parser = Arc::<InProcessParser>::default();
    let service = Setup {
        policy: external_policy(true),
        source: Some(FakeDriveSource::returning(Some(external(&spec())))),
        parser: parser.clone(),
        ..Setup::new(&Arc::default(), &FakeFetcher::of(&[]))
    }
    .build();
    service.capture_links(&saying(1, OPEN, LINK)).await.unwrap();
    assert_eq!(*parser.calls.lock().unwrap(), 1);
    service.reconcile_external(20).await.unwrap();
    assert_eq!(*parser.calls.lock().unwrap(), 1);
}

/// Revoked, deleted, or refused: all the same here.
#[tokio::test]
async fn losing_access_at_the_source_is_treated_as_deletion() {
    let source = FakeDriveSource::returning(Some(external(&spec())));
    let (store, service) = followed(&source).await;
    source.becomes(Ok(None));
    let report = service.reconcile_external(20).await.unwrap();
    assert_eq!(
        report.skipped,
        [(LINK.to_owned(), SkipReason::Unretrievable)]
    );
    assert_eq!(store.visible_to(&viewer(&[OPEN, PRIVATE])), "");
}

#[tokio::test]
async fn a_document_moved_out_of_the_shared_scope_stops_being_returned() {
    let source = FakeDriveSource::returning(Some(external(&spec())));
    let (store, service) = followed(&source).await;
    source.becomes(Ok(Some(elsewhere(&spec()))));
    service.reconcile_external(20).await.unwrap();
    assert_eq!(store.visible_to(&viewer(&[OPEN, PRIVATE])), "");
}

#[tokio::test]
async fn retention_and_opt_out_cover_documents_not_only_messages() {
    let (store, _, service) = with_spec();
    service
        .capture_attachments(&message(1, OPEN), &[spec_in(1, OPEN)])
        .await
        .unwrap();
    let before = store.purge_documents_before(t0() - TimeDelta::days(1));
    assert_eq!(before.await.unwrap(), 0);
    assert_ne!(store.visible_to(&viewer(&[OPEN])), "");
    assert_eq!(store.purge_person_documents(&uploader()).await.unwrap(), 1);
    assert_eq!(store.visible_to(&viewer(&[OPEN])), "");
}

#[tokio::test]
async fn document_embedding_cost_is_reported_separately() {
    let (store, _, service) = with_spec();
    service
        .capture_attachments(&message(1, OPEN), &[spec_in(1, OPEN)])
        .await
        .unwrap();
    let cost = store.document_cost().await.unwrap();
    assert_eq!(cost.documents, 1);
    assert!(cost.chunks >= 1);
    assert!(cost.estimated_tokens > 0);
}

/// The hash is what the Python release stored for the same bytes.
#[test]
fn identical_bytes_are_one_document() {
    assert_eq!(content_hash(&spec()), content_hash(&spec()));
    assert_ne!(content_hash(&spec()), content_hash(&other()));
    assert_eq!(
        content_hash(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

/// Answers with this many vectors, whatever it is asked.
struct FakeEmbeddings(usize);

#[async_trait]
impl EmbeddingClient for FakeEmbeddings {
    async fn embed(&self, _: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok((0..self.0).map(|index| vec![index as f32]).collect())
    }

    fn dimensions(&self) -> usize {
        1
    }
}

#[tokio::test]
async fn the_embedding_backlog_is_drained_in_batches() {
    let store = Arc::new(FakeDocumentStore::default());
    let worker =
        |vectors| DocumentEmbeddingWorker::new(store.clone(), Arc::new(FakeEmbeddings(vectors)), 2);
    assert_eq!(worker(2).run_once().await.unwrap(), 0);

    store.lock().unembedded = vec![(7, "a".into()), (8, "b".into()), (9, "c".into())];
    assert_eq!(worker(2).run_once().await.unwrap(), 2);
    assert_eq!(store.lock().embedded, [(7, vec![0.0]), (8, vec![1.0])]);
    // A client that answers for fewer texts than it was given is an error, not a silent gap.
    assert!(worker(1).run_once().await.is_err());
}
