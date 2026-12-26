//! Documents as stored, and the vocabulary the ingestion path speaks.
//!
//! A document is bytes that entered the corpus through Discord. Everything about its *visibility*
//! comes from that entry, never from the system the bytes came from: [`DocumentEntry`] records
//! which channel let it in, and a document may have several. That is the whole permission model
//! for documents, deliberately.
//!
//! [`TextSegment`] is the parser's output rather than a flat string because the chunker prefers
//! heading and section boundaries, and only the parser knows where those are.
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;

use crate::{
    domain::identity::{ChannelRef, PersonRef},
    pytext,
};

/// How a document reached us. Not a permission; permissions come from the channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentOrigin {
    Attachment,
    External,
}

impl DocumentOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::External => "external",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Attachment, Self::External]
            .into_iter()
            .find(|origin| origin.as_str() == value)
    }
}

/// The formats we are willing to parse. A closed set, by design.
///
/// Every entry is attack surface, so the list is an allowlist that grows only deliberately, and
/// the value is what *content sniffing* concluded, never what a filename claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DocumentFormat {
    PlainText,
    Markdown,
    Csv,
    Pdf,
    Docx,
    Xml,
}

impl DocumentFormat {
    pub const ALL: [Self; 6] = [
        Self::PlainText,
        Self::Markdown,
        Self::Csv,
        Self::Pdf,
        Self::Docx,
        Self::Xml,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlainText => "text/plain",
            Self::Markdown => "text/markdown",
            Self::Csv => "text/csv",
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Xml => "application/xml",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|format| format.as_str() == value)
    }
}

/// Why a candidate document was not indexed.
///
/// Skipping is the normal outcome for hostile input, so the reasons are a closed vocabulary that
/// can be counted and alerted on rather than free text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkipReason {
    NotAllowlisted,
    FormatMismatch,
    TooLarge,
    ExtractedTooLarge,
    TooDeep,
    TimedOut,
    ParserFailed,
    Empty,
    FetchFailed,
    ExternalDisabled,
    SourceNotConfigured,
    Unretrievable,
    OutOfScope,
}

impl SkipReason {
    pub const ALL: [Self; 13] = [
        Self::NotAllowlisted,
        Self::FormatMismatch,
        Self::TooLarge,
        Self::ExtractedTooLarge,
        Self::TooDeep,
        Self::TimedOut,
        Self::ParserFailed,
        Self::Empty,
        Self::FetchFailed,
        Self::ExternalDisabled,
        Self::SourceNotConfigured,
        Self::Unretrievable,
        Self::OutOfScope,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAllowlisted => "not_allowlisted",
            Self::FormatMismatch => "format_mismatch",
            Self::TooLarge => "too_large",
            Self::ExtractedTooLarge => "extracted_too_large",
            Self::TooDeep => "too_deep",
            Self::TimedOut => "timed_out",
            Self::ParserFailed => "parser_failed",
            Self::Empty => "empty",
            Self::FetchFailed => "fetch_failed",
            Self::ExternalDisabled => "external_disabled",
            Self::SourceNotConfigured => "source_not_configured",
            Self::Unretrievable => "unretrievable",
            Self::OutOfScope => "out_of_scope",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == value)
    }
}

/// One addressable piece of extracted text.
///
/// `location` is what a citation shows a reader ("p. 4", "footnote 2"), so it travels with the
/// text and survives chunking rather than being reconstructed afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSegment {
    pub text: String,
    pub location: String,
    /// 0 for body text.
    pub heading_level: u8,
}

impl TextSegment {
    pub fn body(text: impl Into<String>, location: impl Into<String>) -> Self {
        Self::heading(text, location, 0)
    }

    pub fn heading(text: impl Into<String>, location: impl Into<String>, level: u8) -> Self {
        Self {
            text: text.into(),
            location: location.into(),
            heading_level: level,
        }
    }

    pub fn is_heading(&self) -> bool {
        self.heading_level > 0
    }
}

/// Author-supplied name and value pairs, in file order.
pub type Metadata = Vec<(String, String)>;

/// What a parser produced from one file.
///
/// `metadata` is carried deliberately, and is treated as content: a PDF's /Title and /Keywords
/// are author-controlled text that no reader ever looks at, which makes them an attractive place
/// to hide instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedDocument {
    pub media_type: DocumentFormat,
    pub segments: Vec<TextSegment>,
    pub title: Option<String>,
    pub metadata: Metadata,
}

impl ExtractedDocument {
    pub fn text(&self) -> String {
        let texts: Vec<_> = self.segments.iter().map(|s| s.text.as_str()).collect();
        texts.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.segments
            .iter()
            .all(|s| pytext::strip(&s.text).is_empty())
    }
}

/// A parse attempt: either a document or the reason there is none.
pub type ParseOutcome = Result<ExtractedDocument, SkipReason>;

/// A retrieval unit of prose.
///
/// Sized and split by [`ProseChunker`](super::chunking::ProseChunker), which is not the
/// conversational windower: window logic over a PDF produces units that break mid-sentence and
/// retrieve badly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentChunk {
    pub ordinal: usize,
    pub text: String,
    pub location: String,
    pub heading: Option<String>,
    pub chunk_id: Option<i64>,
}

/// One act of sharing: this document, into this channel, by this message.
///
/// The disclosure decision is the share, so entries are additive and independent: a document that
/// entered through two channels is readable by anyone who can read either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentEntry {
    pub channel: ChannelRef,
    pub message_id: i64,
    pub entered_at: DateTime<Utc>,
    pub uploader: Option<PersonRef>,
    pub attachment_id: Option<i64>,
    pub source_url: Option<String>,
}

/// A parsed document and where it came in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub content_hash: String,
    pub origin: DocumentOrigin,
    pub media_type: DocumentFormat,
    pub byte_size: i64,
    pub title: Option<String>,
    pub external_uri: Option<String>,
    pub source_revision: Option<String>,
    pub metadata: Metadata,
    pub fetched_at: Option<DateTime<Utc>>,
    pub document_id: Option<i64>,
}

impl Document {
    /// What makes this document the same document across ingestions.
    ///
    /// For an attachment it is the bytes: the same file posted twice is one document with two
    /// entries, embedded once. For an external document it is the URI, because its content is
    /// expected to change underneath us and a hash-keyed identity would orphan the entries on
    /// every edit.
    pub fn identity(&self) -> &str {
        self.external_uri
            .as_deref()
            .filter(|uri| !uri.is_empty())
            .unwrap_or(&self.content_hash)
    }
}

/// The result of persisting a document.
///
/// `content_changed` is what drives re-chunking: unchanged bytes must not be re-embedded, because
/// one document can cost more than a month of the channel's conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredDocument {
    pub document_id: i64,
    pub content_changed: bool,
}

/// A retrieved chunk, with everything a citation needs.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentHit {
    pub chunk_id: i64,
    pub document_id: i64,
    pub channel: ChannelRef,
    pub text: String,
    pub location: String,
    pub score: f64,
    pub title: Option<String>,
    pub heading: Option<String>,
    /// Links the excerpt back to the moment it was shared, the only context that explains why the
    /// reader is allowed to see it.
    pub entry_message_id: Option<i64>,
    pub source_url: Option<String>,
}

/// What one ingestion attempt did, for logging and for tests.
///
/// Skips are counted rather than returned as errors: a hostile file is an expected input, and
/// ingestion continues past it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngestReport {
    pub indexed: usize,
    /// The filename or link, and why it was skipped.
    pub skipped: Vec<(String, SkipReason)>,
    pub fetch_failures: Vec<String>,
}

impl IngestReport {
    pub fn skipped_count(&self) -> usize {
        self.skipped.len()
    }
}

/// Embedding cost attributable to documents, kept apart from conversation.
///
/// One upload can produce more chunks than a month of that channel's talk, so a combined number
/// hides which of the two is spending the money.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocumentCost {
    pub documents: i64,
    pub chunks: i64,
    pub estimated_tokens: i64,
    pub conversation_windows: i64,
    pub conversation_estimated_tokens: i64,
}

/// An audit row: what was fetched, from where, and which message linked it.
///
/// Deliberately carries no reason for an unretrievable outcome. "Forbidden" and "not found" are
/// different facts about a document's existence, and keeping them apart here is how that
/// difference eventually leaks out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRecord {
    pub target: String,
    pub outcome: String,
    pub channel: ChannelRef,
    pub message_id: i64,
    pub at: DateTime<Utc>,
    pub document_hash: Option<String>,
    pub attempts: i64,
}

/// An attachment we may or may not be allowed to look at.
///
/// Carries the *declared* media type and filename, so the bytes can be found to disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateAttachment {
    pub attachment_id: i64,
    pub filename: String,
    pub declared_media_type: String,
    pub url: String,
    pub byte_size: i64,
    pub channel: ChannelRef,
    pub message_id: i64,
    pub uploader: Option<PersonRef>,
    pub metadata: IndexMap<String, String>,
}

/// What an external system returned for a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedExternal {
    pub data: Vec<u8>,
    pub filename: String,
    pub media_type: String,
    pub revision: Option<String>,
    /// The shared drives, folders or workspaces it lives in. The policy judges them.
    pub containers: BTreeSet<String>,
}
