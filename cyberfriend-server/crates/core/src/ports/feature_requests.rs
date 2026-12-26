//! Storing what people asked the assistant to learn to do.
//!
//! A suggestion is the person's own words and the ids of where they gave it, and nothing about the
//! conversation around it. The store holds the bounds that a command must not be the only thing
//! enforcing: one row per person and normalised text, a rolling daily limit decided inside the
//! insert under a lock on the person row, and no row at all for somebody who has opted out.
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::identity::PersonRef;

/// The longest suggestion kept, in characters. The table checks the same bound.
pub const MAX_TEXT_CHARS: usize = 1000;

/// Accepted suggestions per person in any rolling 24 hours.
pub const DEFAULT_DAILY_LIMIT: i64 = 5;

/// The longest admin note the console keeps, in characters.
pub const MAX_NOTE_CHARS: usize = 2000;

/// How the suggestion arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Command,
    Dm,
    Channel,
    /// Typed in the web user area.
    Web,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Dm => "dm",
            Self::Channel => "channel",
            Self::Web => "web",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Command, Self::Dm, Self::Channel, Self::Web]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }
}

/// Where the team is with a suggestion. Set in the admin console.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RequestStatus {
    New,
    Triaged,
    Planned,
    Done,
    Declined,
    Duplicate,
}

impl RequestStatus {
    pub const ALL: [Self; 6] = [
        Self::New,
        Self::Triaged,
        Self::Planned,
        Self::Done,
        Self::Declined,
        Self::Duplicate,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Triaged => "triaged",
            Self::Planned => "planned",
            Self::Done => "done",
            Self::Declined => "declined",
            Self::Duplicate => "duplicate",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == text)
    }
}

/// Where the suggestion was given: ids only, never a channel name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionSource {
    pub kind: SourceKind,
    pub platform: String,
    pub guild_id: Option<i64>,
    pub channel_id: Option<i64>,
}

/// What the service hands the store: validated text and its provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSuggestion {
    pub person: PersonRef,
    pub text: String,
    pub normalized_hash: Vec<u8>,
    pub language: Option<String>,
    pub source: SuggestionSource,
    /// The person's name as the platform shows it, for the team's view.
    pub display_name: String,
}

/// One suggestion, as its author sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureRequest {
    pub id: i64,
    pub text: String,
    pub status: RequestStatus,
    pub created_at: DateTime<Utc>,
    pub notify_on_change: bool,
}

/// What the store did with a submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StoreVerdict {
    Stored,
    Duplicate,
    Limited,
    OptedOut,
}

impl StoreVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Duplicate => "duplicate",
            Self::Limited => "limited",
            Self::OptedOut => "opted_out",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreResult {
    pub verdict: StoreVerdict,
    /// The new row's number, or the existing one's for a duplicate.
    pub request_id: Option<i64>,
}

#[async_trait]
pub trait FeatureRequestStore: Send + Sync {
    /// Stores a suggestion unless it is a resubmission, over the limit, or from somebody who opted
    /// out. A resubmission is answered with the existing row's number, before the limit is looked
    /// at.
    async fn submit(
        &self,
        suggestion: &NewSuggestion,
        now: DateTime<Utc>,
        daily_limit: i64,
    ) -> anyhow::Result<StoreResult>;

    /// Their own suggestions, newest first. Never anybody else's.
    async fn for_person(
        &self,
        person: &PersonRef,
        limit: usize,
    ) -> anyhow::Result<Vec<FeatureRequest>>;

    /// Whether to message them on a status change; `false` when not theirs.
    async fn set_notify(
        &self,
        person: &PersonRef,
        request_id: i64,
        notify: bool,
    ) -> anyhow::Result<bool>;
}

// --- triage: the team's side -----------------------------------------------

/// One suggestion as the team sees it in the console.
///
/// The person's name is read from their person row when the list is asked for, so a rename shows and
/// nothing about them is copied onto the row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriageEntry {
    pub id: i64,
    pub text: String,
    pub language: Option<String>,
    pub status: RequestStatus,
    pub admin_note: Option<String>,
    pub duplicate_of: Option<i64>,
    pub source_kind: SourceKind,
    pub person_name: String,
    /// The *other* people who suggested the same normalised text.
    pub same_text_elsewhere: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriagePage {
    pub entries: Vec<TriageEntry>,
    /// How many suggestions the filter matches, across every page.
    pub total: i64,
}

/// What an admin asked to change. A `None` field is left as it is.
///
/// The note and the duplicate link can be cleared, which is `Some(None)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriageChange {
    pub status: Option<RequestStatus>,
    pub admin_note: Option<Option<String>>,
    pub duplicate_of: Option<Option<i64>>,
}

impl TriageChange {
    pub fn is_empty(&self) -> bool {
        self.status.is_none() && self.admin_note.is_none() && self.duplicate_of.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriageRefusal {
    NotFound,
    /// `duplicate_of` names a suggestion that does not exist.
    UnknownDuplicate,
}

impl TriageRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::UnknownDuplicate => "unknown_duplicate",
        }
    }
}

/// The row before and after a change that was applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Triaged {
    pub before: TriageEntry,
    pub after: TriageEntry,
}

/// The console's port: every suggestion, and the admin's changes to one.
#[async_trait]
pub trait FeatureRequestTriage: Send + Sync {
    /// Newest first, optionally one status only.
    async fn triage_page(
        &self,
        status: Option<RequestStatus>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<TriagePage>;

    /// Applies `change`, recording who made it. The outer error is a store that could not be asked.
    async fn triage(
        &self,
        request_id: i64,
        change: &TriageChange,
        actor: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Result<Triaged, TriageRefusal>>;
}

// --- status news: telling the author ---------------------------------------

/// A status change the author asked to hear about and has not been told.
///
/// Claimed means `notified_status` already holds `status`; `previous` is what it held, so an unsent
/// message can be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusNews {
    pub request_id: i64,
    pub person: PersonRef,
    pub status: RequestStatus,
    pub previous: String,
    pub language: Option<String>,
    pub text: String,
}

#[async_trait]
pub trait StatusNewsStore: Send + Sync {
    /// Claims changes to tell, for people who opted in to hearing them.
    ///
    /// Skips people who opted out, turned notifications off, or whose direct messages are known to
    /// be closed; their rows stay unclaimed.
    async fn claim_status_news(&self, limit: usize) -> anyhow::Result<Vec<StatusNews>>;

    /// Puts back a claim whose message was not sent, unless it moved on.
    async fn release(&self, news: &StatusNews) -> anyhow::Result<()>;

    /// Their direct messages are closed: stop trying until they reopen them.
    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()>;
}
