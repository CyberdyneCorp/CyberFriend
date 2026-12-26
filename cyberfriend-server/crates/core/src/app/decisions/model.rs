//! What a decision is, as extracted and as stored.
//!
//! A decision is a claim the *system* made about a conversation, so the row carries what a reader
//! needs to check it: the message it is attributed to, every message the model was shown alongside
//! it, and the model's own confidence, kept rather than thresholded away at write time.
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;

use crate::{
    domain::identity::{ChannelRef, PersonRef},
    pytext,
};

/// One model output, before any of it is trusted.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedDecision {
    /// A neutral one-line restatement in the conversation's language.
    pub summary: String,
    /// A few keywords; the decision's identity is derived from it.
    pub topic: String,
    pub confidence: f64,
}

/// An extracted decision as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub key: String,
    pub source_message_id: i64,
    pub channel: ChannelRef,
    pub author: PersonRef,
    pub summary: String,
    pub topic: String,
    pub confidence: f64,
    pub decided_at: DateTime<Utc>,
    /// The source message plus every message the model was shown with it. The summary may carry
    /// words from any of them, so deleting or opting out of one has to reach the decision too.
    pub evidence_message_ids: Vec<i64>,
    pub thread_id: Option<i64>,
}

impl Decision {
    /// What is embedded: the topic leads, because it is what gets asked about.
    pub fn embedding_text(&self) -> String {
        format!("{}: {}", self.topic, self.summary)
    }
}

/// The thresholds this feature is tuned by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecisionPolicy {
    /// Gates presentation, not storage: a weak extraction is still recorded, because seeing it is
    /// how the threshold is tuned.
    pub min_confidence: f64,
    /// The cosine a decision's embedding must reach against the question's topic to be reported.
    /// Below it the question goes to retrieval, never to "nothing was decided": a missed extraction
    /// is not a non-decision.
    pub min_similarity: f64,
    /// How many decisions one answer lists.
    pub limit: usize,
    pub excerpt_chars: usize,
    /// The window a question with neither topic nor time is answered over.
    pub default_days: i64,
}

impl Default for DecisionPolicy {
    fn default() -> Self {
        Self {
            min_confidence: 0.7,
            min_similarity: 0.4,
            limit: 5,
            excerpt_chars: 240,
            default_days: 30,
        }
    }
}

impl DecisionPolicy {
    pub fn presentable(&self, confidence: f64) -> bool {
        confidence >= self.min_confidence
    }
}

/// What a decision question asks the store for.
///
/// It has no channel or viewer field: whose view the search runs under is the store's required
/// `Viewer` argument, never something a request can carry. The thresholds come from policy, never
/// from a caller.
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionRequest {
    /// Embedded by the caller; the words also rank lexically. Empty lists the period's decisions,
    /// newest first.
    pub topic: String,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub min_confidence: f64,
    pub min_similarity: f64,
    pub limit: usize,
}

/// A stored decision with what a reader needs to check it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportedDecision {
    pub source_message_id: i64,
    pub channel: ChannelRef,
    pub summary: String,
    pub topic: String,
    pub decided_at: DateTime<Utc>,
    pub author_display: String,
    /// The source message's own words, which the citation quotes.
    pub source_excerpt: String,
}

/// Words that name no topic. A lexical match on "o" or "the" is a match on every summary, so they
/// are left out of the words ranked by `ts_rank`.
const FILLER: [&str; 34] = [
    "o", "a", "os", "as", "um", "uma", "de", "do", "da", "dos", "das", "no", "na", "nos", "nas",
    "em", "e", "que", "com", "para", "pra", "pro", "por", "the", "an", "of", "on", "in", "to",
    "and", "for", "with", "our", "we",
];

/// Python's `[^\W_]+`. Unlike `\w` here, it does not include combining marks.
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").expect("valid pattern"));

/// The topic's words that carry meaning, for a `'simple'` text query.
pub fn search_terms(topic: &str) -> String {
    let folded = pytext::casefold(topic);
    let words = WORD.find_iter(&folded).map(|word| word.as_str());
    let kept: Vec<_> = words.filter(|word| !FILLER.contains(word)).collect();
    kept.join(" ")
}

/// The topic's contribution to the decision key. Stable across runs.
///
/// Accents are kept rather than folded: folding could merge two topics a model separated, and a
/// missed merge only costs a second row.
pub fn topic_slug(topic: &str) -> String {
    let folded = pytext::casefold(topic);
    let words: Vec<_> = WORD.find_iter(&folded).map(|word| word.as_str()).collect();
    let slug = words.join("-");
    match pytext::head(&slug, 60) {
        "" => "decision".into(),
        slug => slug.into(),
    }
}

/// Identity for an extracted decision.
///
/// Derived from the source message and the topic, never from the summary: a model rephrases its
/// summary between runs, and a key over generated text would record the same decision again on every
/// pass.
pub fn decision_key(source_message_id: i64, topic: &str) -> String {
    format!("{source_message_id}:{}", topic_slug(topic))
}
