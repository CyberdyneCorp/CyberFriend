//! What a run has gathered, and whether the last round added anything.
//!
//! Deduplication is the mechanism behind no-progress detection: equivalent *queries* are refused
//! before they are issued, and equivalent *results* end the run after.
//!
//! This is also where an evidence item's *kind* stops being internal. A reader who cannot tell what
//! colleagues said from what a search engine returned can trust neither, so `source_system` travels
//! from the item into the citation the surface renders.
use std::collections::{BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;

use crate::{
    domain::{
        identity::ChannelRef,
        search::{RelevanceSource, SearchHit, SearchQuery},
    },
    ports::answers::{CORPUS, Citation},
    pytext,
};

pub const EXCERPT_CHARS: usize = 240;

/// The corpus itself: messages people in this server wrote.
pub const SOURCE_DISCORD: &str = CORPUS;

/// Anything an egress provider returned. Not the corpus, and never rendered as though it were.
pub const SOURCE_WEB: &str = "web";

/// Source systems that *are* the team's own record. Stated positively rather than as "not the web":
/// a source added later is outside the corpus until someone deliberately says otherwise.
pub const CORPUS_SOURCE_SYSTEMS: [&str; 1] = [SOURCE_DISCORD];

/// The channel id an item that belongs to no channel is filed under. Paired with the source system
/// as its platform, so `issues:0` can never compare equal to a Discord channel.
pub const EXTERNAL_CHANNEL_ID: i64 = 0;

pub fn is_corpus_source(source_system: &str) -> bool {
    CORPUS_SOURCE_SYSTEMS.contains(&source_system)
}

/// A retrieved window, plus what a citation needs to point at it.
#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    pub window_id: i64,
    pub channel: ChannelRef,
    pub text: String,
    pub score: f64,
    pub relevance_source: RelevanceSource,
    pub url: String,
    pub author_display: String,
    pub message_ids: Vec<i64>,
    pub source_system: String,
    /// What a reader is shown of this item, when that is not simply its text. A split web result
    /// keeps the provider's "this is external content" header for the model, and a citation quoting
    /// that header would show the same sentence under every link.
    pub excerpt: String,
}

impl Evidence {
    pub fn new(
        window_id: i64,
        channel: ChannelRef,
        text: impl Into<String>,
        score: f64,
        relevance_source: RelevanceSource,
    ) -> Self {
        Self {
            window_id,
            channel,
            text: text.into(),
            score,
            relevance_source,
            url: String::new(),
            author_display: String::new(),
            message_ids: Vec::new(),
            source_system: SOURCE_DISCORD.into(),
            excerpt: String::new(),
        }
    }

    /// A corpus window. The hit's own author label is not used unless the caller passes it on.
    pub fn from_hit(
        hit: SearchHit,
        url: impl Into<String>,
        author_display: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            author_display: author_display.into(),
            message_ids: hit.message_ids,
            ..Self::new(
                hit.window_id,
                hit.channel,
                hit.text,
                hit.score,
                hit.relevance_source,
            )
        }
    }

    pub fn from_corpus(&self) -> bool {
        is_corpus_source(&self.source_system)
    }

    pub fn citation(&self) -> Citation {
        let excerpt = if self.excerpt.is_empty() {
            &self.text
        } else {
            &self.excerpt
        };
        Citation {
            channel: self.channel.clone(),
            // A window cites its first message so the link lands on the conversation; 0 marks a
            // window with no resolvable message.
            message_id: self.message_ids.first().copied().unwrap_or(0),
            author_display: self.author_display.clone(),
            excerpt: pytext::head(excerpt, EXCERPT_CHARS).into(),
            url: self.url.clone(),
            // Carried, not re-derived: a surface that guessed would guess wrong exactly when it
            // matters.
            source_system: self.source_system.clone(),
        }
    }
}

/// Labels under which an external result states where it can be opened.
///
/// The rendering contract every local provider follows: a line that *starts* with one of these was
/// written by the adapter, and every untrusted value sits behind a label of its own. A remote MCP
/// server follows no contract, so its result simply has no link.
pub const LINK_LABELS: [&str; 2] = ["url:", "source:"];

/// An absolute http(s) link with nothing in it that could break the line.
pub fn openable(url: &str) -> bool {
    let Some((scheme, rest)) = url.trim_start_matches(|c| c <= ' ').split_once(':') else {
        return false;
    };
    let http = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    let has_host = rest
        .strip_prefix("//")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']));
    http && has_host && !url.chars().any(pytext::is_space)
}

/// The first link a block states on a labelled line, or "".
pub fn link_in(block: &str) -> &str {
    for line in pytext::lines(block) {
        let line = pytext::strip(line);
        let lowered = line.to_lowercase();
        if !LINK_LABELS.iter().any(|label| lowered.starts_with(label)) {
            continue;
        }
        let tokens: Vec<_> = pytext::split(line).collect();
        if let Some(link) = tokens.into_iter().rev().find(|token| openable(token)) {
            return link;
        }
    }
    ""
}

/// One piece of an external result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedResult {
    pub text: String,
    pub link: String,
    /// The result alone, for the citation a reader sees; empty means the whole text.
    pub excerpt: String,
}

/// Splits a tool result into its linked results, each with its link.
///
/// Blocks are separated by a blank line. When every block after the leading header states a link,
/// each becomes its own piece of evidence with the header kept in front, because the header is what
/// says "this is external content". Anything else stays whole, with the first link it states.
pub fn linked_results(text: &str) -> Vec<LinkedResult> {
    let blocks: Vec<_> = text
        .split("\n\n")
        .filter(|block| !pytext::strip(block).is_empty())
        .collect();
    if let [header, results @ ..] = blocks.as_slice() {
        let all_linked = results.iter().all(|block| !link_in(block).is_empty());
        if !results.is_empty() && link_in(header).is_empty() && all_linked {
            let split = |block: &&str| LinkedResult {
                text: format!("{header}\n\n{block}"),
                link: link_in(block).into(),
                excerpt: pytext::strip(block).into(),
            };
            return results.iter().map(split).collect();
        }
    }
    let first = blocks.iter().map(|b| link_in(b)).find(|l| !l.is_empty());
    vec![LinkedResult {
        text: text.into(),
        link: first.unwrap_or_default().into(),
        excerpt: String::new(),
    }]
}

/// A key under which two retrievals count as the same retrieval.
///
/// Word order and case do not make a query different; the time range, the result count and the
/// channel *preference* do.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QuerySignature {
    terms: Vec<String>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    limit: usize,
    channels: Vec<String>,
    authors: Vec<String>,
}

pub fn query_signature(query: &SearchQuery) -> QuerySignature {
    let lowered = query.text.to_lowercase();
    let mut terms: Vec<_> = pytext::split(&lowered).map(str::to_owned).collect();
    terms.sort_unstable();
    QuerySignature {
        terms,
        since: query.since,
        until: query.until,
        limit: query.limit,
        channels: names(query.channels.iter().flatten()),
        authors: names(query.authors.iter().flatten()),
    }
}

fn names(refs: impl Iterator<Item = impl ToString>) -> Vec<String> {
    let mut names: Vec<_> = refs.map(|r| r.to_string()).collect();
    names.sort_unstable();
    names
}

/// External evidence was filed under the corpus, or under nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("external evidence needs a source system outside the corpus, got '{0}'")]
pub struct NotExternal(pub String);

/// The evidence a run holds, keyed by window so re-retrieval is free.
#[derive(Debug, Default)]
pub struct EvidenceLedger {
    items: IndexMap<i64, Evidence>,
    signatures: HashSet<QuerySignature>,
    external: i64,
}

impl EvidenceLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds retrieved evidence; returns how much of it was new.
    ///
    /// `source_system` stamps items that did not carry their own. Provenance is reported per result
    /// but stored per item; without this every item would silently re-default to the corpus, and a
    /// web result would be presented as something a colleague said.
    pub fn add(
        &mut self,
        items: impl IntoIterator<Item = Evidence>,
        source_system: Option<&str>,
    ) -> usize {
        let before = self.items.len();
        for mut item in items {
            if let Some(source) = source_system
                && item.source_system == SOURCE_DISCORD
            {
                item.source_system = source.into();
            }
            self.items.entry(item.window_id).or_insert(item);
        }
        self.items.len() - before
    }

    /// Folds in one result from a system that is not the corpus; returns its first piece.
    ///
    /// A tool result has no window, and still needs an id: that is what the model is shown inside
    /// the fence and cites back. The minted ids are negative, and a corpus window id is a database
    /// row id and therefore positive, so an external item can never take a retrieved one's place.
    ///
    /// With no `url`, one item is minted per linked result, so the answer cites the result it rests
    /// on rather than a bundle with one link between them.
    pub fn add_external(
        &mut self,
        text: &str,
        source_system: &str,
        attribution: &str,
        url: &str,
    ) -> Result<Evidence, NotExternal> {
        if source_system.is_empty() || is_corpus_source(source_system) {
            return Err(NotExternal(source_system.into()));
        }
        let parts = if url.is_empty() {
            linked_results(text)
        } else {
            vec![LinkedResult {
                text: text.into(),
                link: url.into(),
                excerpt: String::new(),
            }]
        };
        let mut minted: Vec<_> = parts
            .into_iter()
            .map(|part| self.mint(part, source_system, attribution))
            .collect();
        // `linked_results` always returns at least the text itself.
        Ok(minted.swap_remove(0))
    }

    fn mint(&mut self, part: LinkedResult, source_system: &str, attribution: &str) -> Evidence {
        self.external += 1;
        let item = Evidence {
            url: part.link,
            author_display: attribution.into(),
            source_system: source_system.into(),
            excerpt: part.excerpt,
            ..Evidence::new(
                -self.external,
                ChannelRef::new(source_system, EXTERNAL_CHANNEL_ID),
                part.text,
                // Not ranked against anything: zero, from the least committal source, so nothing
                // downstream can read it as a relevance judgement.
                0.0,
                RelevanceSource::Lexical,
            )
        };
        self.items.insert(item.window_id, item.clone());
        item
    }

    /// Records a query about to be issued; false if it is a repeat.
    pub fn note_query(&mut self, query: &SearchQuery) -> bool {
        self.signatures.insert(query_signature(query))
    }

    pub fn items(&self) -> Vec<Evidence> {
        self.items.values().cloned().collect()
    }

    pub fn window_ids(&self) -> BTreeSet<i64> {
        self.items.keys().copied().collect()
    }

    /// What this run holds that did not come from the corpus. "Nothing was found" is about the
    /// corpus, and answering it over evidence the run is holding would be false.
    pub fn external(&self) -> Vec<&Evidence> {
        self.items.values().filter(|i| !i.from_corpus()).collect()
    }

    pub fn get(&self, window_id: i64) -> Option<&Evidence> {
        self.items.get(&window_id)
    }

    /// Citations for ids the run actually holds. A model naming a window that was never retrieved
    /// is not evidence of anything, so unknown ids are dropped.
    pub fn citations(&self, window_ids: &[i64]) -> Vec<Citation> {
        let mut seen = HashSet::new();
        window_ids
            .iter()
            .filter(|id| seen.insert(**id))
            .filter_map(|id| self.items.get(id))
            .map(Evidence::citation)
            .collect()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
