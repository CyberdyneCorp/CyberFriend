//! What only a real database can prove about document retrieval.
//!
//! The permission predicate is an array overlap on the chunk row, in the same statement as the
//! ranking: it must neither leak a document to someone who reads none of its channels nor quietly
//! reduce how many results a restricted viewer gets.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::documents::{
        model::{
            Document, DocumentChunk, DocumentEntry, DocumentFormat, DocumentHit, DocumentOrigin,
            FetchRecord, StoredDocument,
        },
        ports::{DocumentSearchBackend, DocumentStore},
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        search::SearchQuery,
    },
};
use cyberfriend_postgres::documents_store::{DocumentSearch, PostgresDocumentStore};

use super::support::{DIMENSIONS, Embeddings, TestDatabase, moment, viewer};

const OPEN: i64 = 100;
const PRIVATE: i64 = 300;
const THIRD: i64 = 400;
const THURSDAY: &str = "the rollout is on Thursday";

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T00:00:00Z")
}

fn document(identity: &str) -> Document {
    Document {
        content_hash: identity.into(),
        origin: DocumentOrigin::Attachment,
        media_type: DocumentFormat::Markdown,
        byte_size: 100,
        title: Some("spec".into()),
        external_uri: None,
        source_revision: None,
        metadata: Vec::new(),
        fetched_at: Some(t0()),
        document_id: None,
    }
}

fn chunks(texts: &[&str]) -> Vec<DocumentChunk> {
    let chunk = |(ordinal, text): (usize, &&str)| DocumentChunk {
        ordinal,
        text: (*text).into(),
        location: format!("p. {}", ordinal + 1),
        heading: None,
        chunk_id: None,
    };
    texts.iter().enumerate().map(chunk).collect()
}

struct Documents {
    db: TestDatabase,
    store: PostgresDocumentStore,
}

impl Documents {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        for channel in [OPEN, PRIVATE, THIRD] {
            db.channel(channel).await;
        }
        let store = PostgresDocumentStore::new(db.pool());
        Self { db, store }
    }

    /// Stores a document of one chunk and shares it, `(channel, message)` by `(channel, message)`.
    async fn shared(&self, identity: &str, text: &str, entries: &[(i64, i64)]) -> StoredDocument {
        let stored = self
            .store
            .upsert_document(&document(identity))
            .await
            .unwrap();
        self.replace(stored, text).await;
        for &(channel, message_id) in entries {
            let entry = DocumentEntry {
                channel: ChannelRef::new("discord", channel),
                message_id,
                entered_at: t0(),
                uploader: Some(PersonRef::new("discord", 7)),
                attachment_id: None,
                source_url: None,
            };
            self.store
                .record_entry(stored.document_id, &entry)
                .await
                .unwrap();
        }
        stored
    }

    async fn replace(&self, stored: StoredDocument, text: &str) {
        let written = self
            .store
            .replace_chunks(stored.document_id, &chunks(&[text]))
            .await
            .unwrap();
        assert_eq!(written, 1);
        self.embed_all().await;
    }

    async fn embed_all(&self) {
        for (id, _) in self.store.chunks_missing_embeddings(1000).await.unwrap() {
            let vector = [0.05; DIMENSIONS];
            self.store.store_chunk_embedding(id, &vector).await.unwrap();
        }
    }

    async fn search(&self, channels: &[i64], query: &SearchQuery) -> Vec<DocumentHit> {
        let who = viewer(&PersonRef::new("discord", 1), channels);
        // The same vector for everything: these tests are about the predicate, not the model.
        let embeddings = Embeddings(|_: &str| Ok(vec![0.05; DIMENSIONS]));
        DocumentSearch::new(self.db.pool(), Arc::new(embeddings))
            .search_documents(&who, query)
            .await
            .unwrap()
    }

    /// Whether a viewer of these channels finds the rollout document.
    async fn finds(&self, channels: &[i64]) -> bool {
        let hits = self.search(channels, &SearchQuery::new("rollout")).await;
        !hits.is_empty()
    }
}

// --- visibility ---------------------------------------------------------

#[tokio::test]
async fn a_document_is_unreachable_to_a_viewer_who_reads_neither_channel() {
    let documents = Documents::new().await;
    documents
        .shared("private-doc", THURSDAY, &[(PRIVATE, 1)])
        .await;
    assert!(documents.finds(&[PRIVATE]).await);
    for channels in [&[OPEN][..], &[THIRD, OPEN], &[]] {
        assert!(!documents.finds(channels).await, "{channels:?}");
    }
}

#[tokio::test]
async fn a_document_shared_into_two_channels_is_readable_through_either() {
    let documents = Documents::new().await;
    documents
        .shared("shared-doc", THURSDAY, &[(OPEN, 1), (PRIVATE, 2)])
        .await;
    assert!(documents.finds(&[OPEN]).await);
    assert!(documents.finds(&[PRIVATE]).await);
    // Shared twice, not stored twice.
    assert_eq!(documents.db.count("document_chunk").await, 1);
}

#[tokio::test]
async fn a_citation_points_at_a_channel_the_viewer_can_actually_read() {
    let documents = Documents::new().await;
    documents
        .shared("shared-doc", THURSDAY, &[(PRIVATE, 1), (OPEN, 2)])
        .await;
    let hits = documents
        .search(&[OPEN], &SearchQuery::new("rollout"))
        .await;
    assert_eq!(hits[0].channel, ChannelRef::new("discord", OPEN));
    assert_eq!(hits[0].entry_message_id, Some(2));
    assert_eq!(hits[0].location, "p. 1");
}

// --- the failure this predicate exists to avoid -------------------------

/// Enough rows that an approximate scan has to choose. Applied after ranking, the channel predicate
/// would return a fraction of what was asked for with no error anywhere, and worst for the people
/// in the fewest channels.
#[tokio::test]
async fn a_restricted_viewer_is_not_quietly_under_served() {
    let documents = Documents::new().await;
    for index in 0..40 {
        for channel in [OPEN, PRIVATE] {
            let identity = format!("doc-{channel}-{index}");
            let text = format!("deployment rollout discussion number {index}");
            documents
                .shared(&identity, &text, &[(channel, index)])
                .await;
        }
    }
    let query = SearchQuery::new("deployment rollout");
    assert_eq!(query.limit, 20);
    let hits = documents.search(&[PRIVATE], &query).await;
    assert_eq!(hits.len(), 20);
    let private = ChannelRef::new("discord", PRIVATE);
    assert!(hits.iter().all(|hit| hit.channel == private));
}

// --- removal ------------------------------------------------------------

#[tokio::test]
async fn deleting_the_introducing_message_withdraws_only_that_share() {
    let documents = Documents::new().await;
    documents
        .shared("shared-doc", THURSDAY, &[(OPEN, 1), (PRIVATE, 2)])
        .await;

    let withdraw = |message| {
        documents
            .store
            .tombstone_entries_for_message(message, Utc::now())
    };
    assert_eq!(withdraw(1).await.unwrap(), 1);
    assert!(!documents.finds(&[OPEN]).await);
    assert!(documents.finds(&[PRIVATE]).await);

    assert_eq!(withdraw(2).await.unwrap(), 1);
    assert!(!documents.finds(&[OPEN, PRIVATE]).await);
}

#[tokio::test]
async fn a_tombstoned_document_stops_being_returned_immediately() {
    let documents = Documents::new().await;
    let stored = documents
        .shared("withdrawn-doc", THURSDAY, &[(OPEN, 1)])
        .await;
    assert!(documents.finds(&[OPEN]).await);
    documents
        .store
        .tombstone_document(stored.document_id, Utc::now())
        .await
        .unwrap();
    assert!(!documents.finds(&[OPEN]).await);
}

#[tokio::test]
async fn superseded_content_is_never_returned_after_reconciliation() {
    let documents = Documents::new().await;
    let stored = documents
        .shared("external-doc", THURSDAY, &[(OPEN, 1)])
        .await;
    documents
        .replace(stored, "the rollout moved to Monday")
        .await;

    let hits = documents
        .search(&[OPEN], &SearchQuery::new("rollout"))
        .await;
    let texts: Vec<_> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(texts, ["the rollout moved to Monday"]);
}

#[tokio::test]
async fn a_channel_leaving_scope_takes_its_documents_with_it() {
    let documents = Documents::new().await;
    documents
        .shared("scoped-doc", THURSDAY, &[(PRIVATE, 1)])
        .await;
    let removed = documents
        .store
        .purge_channel_documents(&ChannelRef::new("discord", PRIVATE))
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert!(!documents.finds(&[PRIVATE]).await);
    assert_eq!(documents.db.count("document").await, 0, "an orphan is kept");
}

#[tokio::test]
async fn opt_out_removes_a_persons_uploads() {
    let documents = Documents::new().await;
    documents
        .shared("uploaded-doc", THURSDAY, &[(OPEN, 1)])
        .await;
    let removed = documents
        .store
        .purge_person_documents(&PersonRef::new("discord", 7))
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert!(!documents.finds(&[OPEN]).await);
}

#[tokio::test]
async fn retention_removes_documents_that_entered_before_the_cutoff() {
    let documents = Documents::new().await;
    documents.shared("old-doc", THURSDAY, &[(OPEN, 1)]).await;
    for (days, expected) in [(-1, 0), (1, 1)] {
        let cutoff = t0() + TimeDelta::days(days);
        let removed = documents
            .store
            .purge_documents_before(cutoff)
            .await
            .unwrap();
        assert_eq!(removed, expected, "{days}");
    }
    assert!(!documents.finds(&[OPEN]).await);
}

// --- bookkeeping --------------------------------------------------------

#[tokio::test]
async fn re_ingesting_the_same_bytes_reports_no_change() {
    let documents = Documents::new().await;
    let stable = document("stable-doc");
    let first = documents.store.upsert_document(&stable).await.unwrap();
    let second = documents.store.upsert_document(&stable).await.unwrap();
    assert_eq!(first.document_id, second.document_id);
    assert!(first.content_changed);
    assert!(!second.content_changed);
}

#[tokio::test]
async fn failed_fetches_are_counted_and_successful_ones_are_not() {
    let documents = Documents::new().await;
    let target = "https://cdn.test/spec.md";
    for attempts in [1, 2] {
        let record = FetchRecord {
            target: target.into(),
            outcome: "unretrievable".into(),
            channel: ChannelRef::new("discord", OPEN),
            message_id: 1,
            at: t0(),
            document_hash: None,
            attempts,
        };
        documents.store.record_fetch(&record).await.unwrap();
    }
    for (target, expected) in [(target, 2), ("https://cdn.test/other.md", 0)] {
        let attempts = documents.store.fetch_attempts(target).await.unwrap();
        assert_eq!(attempts, expected, "{target}");
    }
}

#[tokio::test]
async fn document_cost_is_reported_apart_from_conversation() {
    let documents = Documents::new().await;
    let store = &documents.store;
    let stored = store
        .upsert_document(&document("costed-doc"))
        .await
        .unwrap();
    let texts = ["a".repeat(300), "b".repeat(300)];
    store
        .replace_chunks(stored.document_id, &chunks(&[&texts[0], &texts[1]]))
        .await
        .unwrap();
    let cost = store.document_cost().await.unwrap();
    assert_eq!(
        (cost.documents, cost.chunks, cost.estimated_tokens),
        (1, 2, 200)
    );
    assert_eq!(cost.conversation_windows, 0);
}

/// Not in the Python suite, which never read these columns back.
#[tokio::test]
async fn an_external_document_comes_back_for_reconciliation_as_it_was_stored() {
    let documents = Documents::new().await;
    let external = Document {
        origin: DocumentOrigin::External,
        media_type: DocumentFormat::Pdf,
        external_uri: Some("https://docs.test/d/1".into()),
        source_revision: Some("7".into()),
        metadata: vec![("author".into(), "Ana \"A\"".into())],
        ..document("hash")
    };
    let store = &documents.store;
    let stored = store.upsert_document(&external).await.unwrap();
    store
        .upsert_document(&document("attachment"))
        .await
        .unwrap();
    let due = store.external_documents_due(10).await.unwrap();
    let expected = Document {
        document_id: Some(stored.document_id),
        // Written, and not needed to fetch the document again.
        metadata: Vec::new(),
        ..external
    };
    assert_eq!(due, [expected]);
    let author: String = documents
        .db
        .value("SELECT metadata->>'author' FROM document WHERE origin = 'external'")
        .await;
    assert_eq!(author, "Ana \"A\"");
    let hash = store.document_content_hash("https://docs.test/d/1").await;
    assert_eq!(hash.unwrap().as_deref(), Some("hash"));
}
