//! One query reaching both corpora, and the viewer reaching both backends.
//!
//! Windows and chunks have separate id spaces, so fusing on a bare integer makes window 7 and
//! chunk 7 the same result, which looks like a very relevant hit rather than a bug.
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::DateTime;
use cyberfriend_core::{
    app::documents::{
        model::DocumentHit,
        ports::DocumentSearchBackend,
        retrieval::{CorpusHit, CorpusSearch, EvidenceKind, fuse, fuse_document_hits},
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
};

fn window_hit(window_id: i64) -> SearchHit {
    SearchHit {
        window_id,
        channel: ChannelRef::new("discord", 100),
        text: "we deploy on Thursday".into(),
        starts_at: DateTime::UNIX_EPOCH,
        ends_at: DateTime::UNIX_EPOCH,
        score: 0.5,
        relevance_source: RelevanceSource::Vector,
        message_ids: Vec::new(),
        author_display: String::new(),
    }
}

fn document_hit(chunk_id: i64) -> DocumentHit {
    DocumentHit {
        chunk_id,
        document_id: 1,
        channel: ChannelRef::new("discord", 100),
        text: "the rollout plan".into(),
        location: "p. 2".into(),
        score: 0.5,
        title: Some("Rollout spec".into()),
        heading: None,
        entry_message_id: Some(42),
        source_url: None,
    }
}

/// Both backends: each answers with one hit, id 7, and remembers who asked.
#[derive(Default)]
struct Fake {
    viewers: Mutex<Vec<Viewer>>,
}

impl Fake {
    fn asked_by(&self) -> Vec<Viewer> {
        self.viewers.lock().unwrap().clone()
    }
}

#[async_trait]
impl SearchBackend for Fake {
    async fn search(&self, viewer: &Viewer, _: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        self.viewers.lock().unwrap().push(viewer.clone());
        Ok(vec![window_hit(7)])
    }

    async fn thread_context(&self, _: &Viewer, _: i64, _: usize) -> anyhow::Result<Vec<Message>> {
        unreachable!()
    }

    async fn list_channels(&self, _: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        unreachable!()
    }

    async fn people_named(
        &self,
        _: &Viewer,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        unreachable!()
    }
}

#[async_trait]
impl DocumentSearchBackend for Fake {
    async fn search_documents(
        &self,
        viewer: &Viewer,
        _: &SearchQuery,
    ) -> anyhow::Result<Vec<DocumentHit>> {
        self.viewers.lock().unwrap().push(viewer.clone());
        Ok(vec![document_hit(7)])
    }
}

fn viewer(channels: &[i64]) -> Viewer {
    Viewer {
        person: PersonRef::new("discord", 1),
        visible_channels: channels
            .iter()
            .map(|id| ChannelRef::new("discord", *id))
            .collect(),
    }
}

/// The hits, and who each backend was asked by.
async fn search(who: &Viewer) -> (Vec<CorpusHit>, Vec<Viewer>, Vec<Viewer>) {
    let (conversation, documents) = (Arc::new(Fake::default()), Arc::new(Fake::default()));
    let hits = CorpusSearch::new(conversation.clone(), documents.clone())
        .search(who, &SearchQuery::new("rollout"))
        .await
        .unwrap();
    (hits, conversation.asked_by(), documents.asked_by())
}

#[tokio::test]
async fn a_query_matches_conversation_and_documents_together() {
    let (hits, ..) = search(&viewer(&[100])).await;
    let kinds: HashSet<_> = hits.iter().map(|hit| hit.kind).collect();
    assert_eq!(
        kinds,
        [EvidenceKind::Conversation, EvidenceKind::Document].into()
    );
    assert!(
        hits.iter()
            .all(|hit| hit.relevance_source == RelevanceSource::FusedRrf)
    );
}

#[tokio::test]
async fn the_same_viewer_reaches_both_backends_unchanged() {
    let who = viewer(&[100, 300]);
    let (_, conversation, documents) = search(&who).await;
    assert_eq!(conversation, std::slice::from_ref(&who));
    assert_eq!(documents, [who]);
}

#[tokio::test]
async fn a_viewer_with_no_readable_channels_searches_nothing() {
    let (hits, conversation, documents) = search(&viewer(&[])).await;
    assert_eq!(hits, []);
    assert_eq!(conversation, []);
    assert_eq!(documents, []);
}

#[test]
fn a_window_and_a_chunk_with_the_same_id_are_different_results() {
    let fused = fuse(
        &[vec![window_hit(7).into()], vec![document_hit(7).into()]],
        None,
    );
    assert_eq!(fused.len(), 2);
}

#[test]
fn a_document_hit_keeps_everything_a_citation_needs() {
    let hit = CorpusHit::from(document_hit(3));
    assert_eq!(hit.title.as_deref(), Some("Rollout spec"));
    assert_eq!(hit.location.as_deref(), Some("p. 2"));
    // The message that introduced the document.
    assert_eq!(hit.message_id, Some(42));
}

/// A BM25 rank and a cosine rank are not the same number.
#[test]
fn document_legs_fuse_by_rank_not_by_score() {
    let lexical = vec![document_hit(1), document_hit(2)];
    let vector = vec![document_hit(2), document_hit(3)];
    let fused = fuse_document_hits(&[lexical, vector], Some(3));
    // Ranked well by both legs.
    assert_eq!(fused[0].chunk_id, 2);
    assert_eq!(fused.len(), 3);
}
