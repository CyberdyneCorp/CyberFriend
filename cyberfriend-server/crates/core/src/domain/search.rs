//! Retrieval requests and results.
//!
//! [`SearchQuery`] carries the asker's *intent* and nothing else. The readable-channel predicate is
//! deliberately not a field: the corrective loop rewrites queries to widen a search, and a "broaden
//! the filters" step must not be able to reach permissions. The store applies authorization from
//! the viewer, which is passed separately and required.
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use super::identity::{ChannelRef, Channels, PersonRef};

/// How a score was produced.
///
/// Scores from different methods are never comparable. Reciprocal Rank Fusion yields about 0.016
/// for a *first-place* result, which reads like "1.6% relevant" to anything that thresholds it
/// without checking provenance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelevanceSource {
    Lexical,
    Vector,
    FusedRrf,
    Reranked,
}

impl RelevanceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lexical => "lexical",
            Self::Vector => "vector",
            Self::FusedRrf => "fused_rrf",
            Self::Reranked => "reranked",
        }
    }
}

/// Intent only. Freely rewritable; contains no authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// A preference, not a permission.
    pub channels: Option<Channels>,
    pub authors: Option<BTreeSet<PersonRef>>,
    pub limit: usize,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            since: None,
            until: None,
            channels: None,
            authors: None,
            limit: 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub window_id: i64,
    pub channel: ChannelRef,
    pub text: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub score: f64,
    pub relevance_source: RelevanceSource,
    pub message_ids: Vec<i64>,
    /// Who wrote every line in `text`, when the hit is one person's lines (an author-scoped
    /// search). Empty for an ordinary, multi-author window.
    pub author_display: String,
}

/// Somebody a name in a question may refer to, and the name they go by.
///
/// Only ever produced under a viewer, so listing candidates cannot name somebody known only from
/// channels the viewer may not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonCandidate {
    pub ref_: PersonRef,
    pub display: String,
}
