//! Reading everything the assistant holds about one person, for `/privacy`.
//!
//! One read across every store of personal data, keyed on the person and nothing else, so the only
//! data it can return is the asker's own. Channel content is read only for the channels the caller
//! says the person can read now: archived messages elsewhere are neither counted nor named, because
//! a count is already a disclosure that such channels exist.
//!
//! The inventory carries values because the direct-message view shows them. The guild view is
//! rendered from [`Inventory::summary`], a type with no field that could hold a value.
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexSet;
use serde::{Deserialize, Serialize};

use super::facts::FactKind;
use crate::domain::identity::{ChannelRef, PersonRef};

/// How many of the person's latest remembered questions the DM view shows.
pub const RECENT_QUESTIONS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldFact {
    pub kind: FactKind,
    pub value: String,
}

/// Remembered conversation, split by where it happened.
///
/// Direct messages and server channels, not channel by channel: a channel the person asked in may
/// be one they can no longer read, and naming it would say it exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryCounts {
    pub direct_turns: i64,
    pub direct_summaries: i64,
    pub channel_turns: i64,
    pub channel_summaries: i64,
}

impl MemoryCounts {
    pub fn total(&self) -> i64 {
        self.direct_turns + self.direct_summaries + self.channel_turns + self.channel_summaries
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldTask {
    pub id: i64,
    pub question: String,
    pub interval_hours: i32,
    pub last_outcome: Option<String>,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldAlert {
    pub id: i64,
    pub kind: String,
    pub chain: Option<String>,
    pub address: Option<String>,
    pub asset: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationSetting {
    /// `None` when the person never chose; the default is on.
    pub enabled: Option<bool>,
    pub queued: i64,
}

/// Attachments on the person's archived messages in readable channels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaCounts {
    /// Rows per media kind (voice, audio, image).
    pub by_kind: Vec<(String, i64)>,
    /// The ones a transcript or description was stored for.
    pub with_text: i64,
}

impl MediaCounts {
    pub fn total(&self) -> i64 {
        self.by_kind.iter().map(|(_, count)| count).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldSuggestion {
    pub id: i64,
    pub text: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldToken {
    pub label: Option<String>,
    pub issued_at: DateTime<Utc>,
}

/// A connected-app key held for the person: whose service, its last four characters and since when.
/// Never the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldKey {
    pub service: String,
    pub last4: String,
    pub connected_at: DateTime<Utc>,
}

/// A channel the person can read now, and how many of their messages it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedChannel {
    pub channel: ChannelRef,
    pub messages: i64,
}

/// Everything held about one person, values included. DM only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    /// `false` when no person row exists: nothing has ever been stored.
    pub known: bool,
    pub platforms: Vec<String>,
    /// `false` once the person opted out: nothing they send is archived.
    pub archiving: bool,
    pub facts: Vec<HeldFact>,
    pub memory: MemoryCounts,
    pub recent_questions: Vec<String>,
    pub tasks: Vec<HeldTask>,
    pub alerts: Vec<HeldAlert>,
    pub notifications: NotificationSetting,
    pub voice_seconds_this_month: i64,
    pub media: MediaCounts,
    pub suggestions: Vec<HeldSuggestion>,
    pub tokens: Vec<HeldToken>,
    pub keys: Vec<HeldKey>,
    pub archived: Vec<ArchivedChannel>,
    /// Exported traces of questions the person asked that are not deleted yet.
    pub traces: i64,
}

impl Default for Inventory {
    /// The inventory of an unknown person, whose messages would be archived.
    fn default() -> Self {
        Self {
            known: false,
            platforms: Vec::new(),
            archiving: true,
            facts: Vec::new(),
            memory: MemoryCounts::default(),
            recent_questions: Vec::new(),
            tasks: Vec::new(),
            alerts: Vec::new(),
            notifications: NotificationSetting::default(),
            voice_seconds_this_month: 0,
            media: MediaCounts::default(),
            suggestions: Vec::new(),
            tokens: Vec::new(),
            keys: Vec::new(),
            archived: Vec::new(),
            traces: 0,
        }
    }
}

impl Inventory {
    /// What a server channel may show: counts and fact kinds, no values.
    pub fn summary(&self) -> InventorySummary {
        let kinds: IndexSet<FactKind> = self.facts.iter().map(|fact| fact.kind).collect();
        InventorySummary {
            known: self.known,
            platforms: self.platforms.clone(),
            archiving: self.archiving,
            fact_kinds: kinds.into_iter().collect(),
            memory: self.memory,
            tasks: self.tasks.len(),
            alerts: self.alerts.len(),
            notifications: self.notifications,
            voice_seconds_this_month: self.voice_seconds_this_month,
            media: self.media.total(),
            suggestions: self.suggestions.len(),
            tokens: self.tokens.len(),
            keys: self.keys.len(),
            archived: self.archived.clone(),
            traces: self.traces,
        }
    }
}

/// The guild view's input. Deliberately has nowhere to put a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventorySummary {
    pub known: bool,
    pub platforms: Vec<String>,
    pub archiving: bool,
    pub fact_kinds: Vec<FactKind>,
    pub memory: MemoryCounts,
    pub tasks: usize,
    pub alerts: usize,
    pub notifications: NotificationSetting,
    pub voice_seconds_this_month: i64,
    pub media: i64,
    pub suggestions: usize,
    pub tokens: usize,
    pub keys: usize,
    pub archived: Vec<ArchivedChannel>,
    pub traces: i64,
}

#[async_trait]
pub trait PrivacyStore: Send + Sync {
    /// Everything held about `person`, reading channel content only in `readable_channel_ids`.
    ///
    /// An unknown person is `Inventory::default()`, and is not created: reading must not invent
    /// people.
    async fn inventory(
        &self,
        person: &PersonRef,
        readable_channel_ids: &[i64],
        month: NaiveDate,
    ) -> anyhow::Result<Inventory>;
}

// --- delete everything -----------------------------------------------------

/// The display name an erased person's record keeps. Not their account id, so the unnamed-people
/// repair never looks their name up again.
pub const ERASED_NAME: &str = "(erased)";

/// The two buttons: delete everything, or delete everything and leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErasureMode {
    Erase,
    EraseAndOptOut,
}

impl ErasureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Erase => "erase",
            Self::EraseAndOptOut => "erase_and_opt_out",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Erase, Self::EraseAndOptOut]
            .into_iter()
            .find(|mode| mode.as_str() == text)
    }
}

/// The last step of an erasure that finished. The discriminants are what `erasure_request.step`
/// holds.
///
/// Steps 3 and 4 (traces quoting their messages, traces of their questions) are one call and finish
/// together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(i16)]
pub enum ErasureStep {
    Recorded = 1,
    ReimportStopped = 2,
    TracesMarked = 4,
    Purged = 5,
    VoiceFolded = 6,
    Tombstoned = 7,
    Complete = 8,
}

impl ErasureStep {
    pub const ALL: [Self; 7] = [
        Self::Recorded,
        Self::ReimportStopped,
        Self::TracesMarked,
        Self::Purged,
        Self::VoiceFolded,
        Self::Tombstoned,
        Self::Complete,
    ];

    pub fn number(self) -> i16 {
        self as i16
    }

    pub fn from_number(number: i16) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.number() == number)
    }
}

/// What the reply reports, taken from the inventory before anything goes. Stored as JSON with these
/// field names; a missing field is 0 and an unknown one is ignored.
///
/// `messages` and `media` count only channels the person could read when they confirmed: a count of
/// the rest would say that channels they cannot see are archived. Everything of theirs is deleted
/// regardless. `traces` is filled in by the trace step, as "at least".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErasureCounts {
    pub messages: i64,
    pub media: i64,
    pub facts: i64,
    pub memory: i64,
    pub tasks: i64,
    pub alerts: i64,
    pub suggestions: i64,
    pub tokens: i64,
    pub keys: i64,
    pub voice_seconds: i64,
    pub traces: i64,
}

impl ErasureCounts {
    pub fn of(inventory: &Inventory) -> Self {
        Self {
            messages: inventory.archived.iter().map(|a| a.messages).sum(),
            media: inventory.media.total(),
            facts: inventory.facts.len() as i64,
            memory: inventory.memory.total(),
            tasks: inventory.tasks.len() as i64,
            alerts: inventory.alerts.len() as i64,
            suggestions: inventory.suggestions.len() as i64,
            tokens: inventory.tokens.len() as i64,
            keys: inventory.keys.len() as i64,
            voice_seconds: inventory.voice_seconds_this_month,
            traces: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErasureRequest {
    pub id: i64,
    pub person_id: i64,
    pub person: PersonRef,
    pub mode: ErasureMode,
    pub step: ErasureStep,
    pub requested_at: DateTime<Utc>,
    pub counts: ErasureCounts,
}

impl ErasureRequest {
    pub fn complete(&self) -> bool {
        self.step == ErasureStep::Complete
    }
}

/// The durable request and the steps that are plain SQL.
///
/// Every step method is idempotent: a resumed erasure repeats the step it was in when the process
/// stopped.
#[async_trait]
pub trait ErasureStore: Send + Sync {
    /// Records the request, creating the person row if unseen.
    ///
    /// With one already open for the person, that one is returned; a request to also stop archiving
    /// upgrades it and repeats its steps.
    async fn open(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
        counts: &ErasureCounts,
    ) -> anyhow::Result<ErasureRequest>;

    /// Sets `person.erased_before` to the request time (never earlier than it was).
    async fn stop_reimport(&self, request: &ErasureRequest) -> anyhow::Result<()>;

    async fn record_traces(&self, request: &ErasureRequest, traces: i64) -> anyhow::Result<()>;

    /// `purge_person_derived(person_id)`.
    async fn purge_derived(&self, request: &ErasureRequest) -> anyhow::Result<()>;

    /// Moves the person's `media_usage` seconds into the anonymous total; returns the seconds
    /// moved.
    async fn fold_voice(&self, request: &ErasureRequest) -> anyhow::Result<i64>;

    /// Clears the name and preferences, keeping id, platform ids and `erased_before`.
    async fn tombstone(&self, request: &ErasureRequest) -> anyhow::Result<()>;

    async fn advance(
        &self,
        request: &ErasureRequest,
        step: ErasureStep,
    ) -> anyhow::Result<ErasureRequest>;

    /// Open requests with no step finished since `idle_since`, oldest first.
    async fn open_requests(
        &self,
        idle_since: DateTime<Utc>,
        limit: usize,
    ) -> anyhow::Result<Vec<ErasureRequest>>;
}
