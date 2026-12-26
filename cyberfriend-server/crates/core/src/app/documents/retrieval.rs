//! One query, both kinds of evidence.
//!
//! Conversation windows and document chunks live in different tables, but they are embedded by the
//! same model into the same vector space, so a question about "the rollout plan" reaches the
//! discussion and the spec without the asker choosing which.
//!
//! Fusion is by rank rather than score: similarities over windows and over document chunks are not
//! the same number, because the lengths and shapes of the text differ. The viewer is required here
//! too, and nothing in this module searches unscoped.
use std::{hash::Hash, sync::Arc};

use indexmap::IndexMap;

use super::{model::DocumentHit, ports::DocumentSearchBackend};
use crate::{
    app::fusion::RRF_K,
    domain::{
        identity::{ChannelRef, Viewer},
        search::{RelevanceSource, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
};

/// Ordered as ties are broken: conversation first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EvidenceKind {
    Conversation,
    Document,
}

impl EvidenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Document => "document",
        }
    }
}

/// A result from either corpus, carrying what its citation needs.
///
/// One type with a `kind`, because every consumer downstream (disclosure checks, citation
/// rendering, fencing) has to handle both, and two types invite a branch that forgets one.
#[derive(Clone, Debug, PartialEq)]
pub struct CorpusHit {
    pub kind: EvidenceKind,
    pub channel: ChannelRef,
    pub text: String,
    pub score: f64,
    pub relevance_source: RelevanceSource,
    pub window_id: Option<i64>,
    pub document_id: Option<i64>,
    pub chunk_id: Option<i64>,
    pub title: Option<String>,
    pub location: Option<String>,
    pub heading: Option<String>,
    pub message_id: Option<i64>,
    pub source_url: Option<String>,
}

impl CorpusHit {
    /// Identity for fusion. The two corpora have separate id spaces: on a bare integer, window 7
    /// and chunk 7 would collide and look like a very relevant result rather than a bug.
    pub fn key(&self) -> (EvidenceKind, i64) {
        let id = match self.kind {
            EvidenceKind::Conversation => self.window_id,
            EvidenceKind::Document => self.chunk_id,
        };
        (self.kind, id.unwrap_or(0))
    }
}

impl From<SearchHit> for CorpusHit {
    fn from(hit: SearchHit) -> Self {
        Self {
            kind: EvidenceKind::Conversation,
            channel: hit.channel,
            text: hit.text,
            score: hit.score,
            relevance_source: hit.relevance_source,
            window_id: Some(hit.window_id),
            document_id: None,
            chunk_id: None,
            title: None,
            location: None,
            heading: None,
            message_id: hit.message_ids.first().copied(),
            source_url: None,
        }
    }
}

impl From<DocumentHit> for CorpusHit {
    fn from(hit: DocumentHit) -> Self {
        Self {
            kind: EvidenceKind::Document,
            channel: hit.channel,
            text: hit.text,
            score: hit.score,
            relevance_source: RelevanceSource::Vector,
            window_id: None,
            document_id: Some(hit.document_id),
            chunk_id: Some(hit.chunk_id),
            title: hit.title,
            location: Some(hit.location),
            heading: hit.heading,
            message_id: hit.entry_message_id,
            source_url: hit.source_url,
        }
    }
}

/// Sums reciprocal ranks per key, best first and then by key. Each key keeps its first hit.
fn fuse_by<T: Clone, K: Ord + Hash>(
    rankings: &[Vec<T>],
    key: impl Fn(&T) -> K,
    limit: Option<usize>,
) -> Vec<(f64, T)> {
    let mut fused: IndexMap<K, (f64, &T)> = IndexMap::new();
    for ranking in rankings {
        for (rank, hit) in ranking.iter().enumerate() {
            fused.entry(key(hit)).or_insert((0.0, hit)).0 += 1.0 / (RRF_K + rank + 1) as f64;
        }
    }
    fused.sort_by(|a, (score_a, _), b, (score_b, _)| score_b.total_cmp(score_a).then(a.cmp(b)));
    fused
        .into_values()
        .take(limit.unwrap_or(usize::MAX))
        .map(|(score, hit)| (score, hit.clone()))
        .collect()
}

/// Reciprocal rank fusion across corpora.
pub fn fuse(rankings: &[Vec<CorpusHit>], limit: Option<usize>) -> Vec<CorpusHit> {
    fuse_by(rankings, CorpusHit::key, limit)
        .into_iter()
        .map(|(score, hit)| CorpusHit {
            score,
            relevance_source: RelevanceSource::FusedRrf,
            ..hit
        })
        .collect()
}

/// Fuses the lexical and vector legs of a document search.
///
/// Here rather than in the store so there is one fusion rule in the system.
pub fn fuse_document_hits(rankings: &[Vec<DocumentHit>], limit: Option<usize>) -> Vec<DocumentHit> {
    fuse_by(rankings, |hit| hit.chunk_id, limit)
        .into_iter()
        .map(|(score, hit)| DocumentHit { score, ..hit })
        .collect()
}

/// Searches conversation and documents together, always for a viewer.
pub struct CorpusSearch {
    conversation: Arc<dyn SearchBackend>,
    documents: Arc<dyn DocumentSearchBackend>,
}

impl CorpusSearch {
    pub fn new(
        conversation: Arc<dyn SearchBackend>,
        documents: Arc<dyn DocumentSearchBackend>,
    ) -> Self {
        Self {
            conversation,
            documents,
        }
    }

    /// Both corpora, fused.
    ///
    /// The viewer reaches both backends unchanged. Each applies the predicate inside its own
    /// statement, and this layer only merges what came back.
    pub async fn search(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> anyhow::Result<Vec<CorpusHit>> {
        if viewer.visible_channels.is_empty() {
            return Ok(Vec::new());
        }
        let conversation = self.conversation.search(viewer, query).await?;
        let conversation = conversation.into_iter().map(CorpusHit::from).collect();
        let documents = self.search_documents(viewer, query).await?;
        Ok(fuse(&[conversation, documents], Some(query.limit)))
    }

    pub async fn search_documents(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> anyhow::Result<Vec<CorpusHit>> {
        let hits = self.documents.search_documents(viewer, query).await?;
        Ok(hits.into_iter().map(CorpusHit::from).collect())
    }
}
