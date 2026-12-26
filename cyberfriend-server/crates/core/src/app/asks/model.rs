//! What an ask is, and the vocabulary the rest of the package shares.
//!
//! An ask is a claim the *system* made about people ("Hezron is waiting on Leo" is inference), so
//! every field that could be guessed is instead explicit: the addressee has an `Unattributed`
//! value, the confidence is carried rather than thresholded away at write time, and the status
//! names the observable event that produced it.
use std::{collections::BTreeSet, sync::LazyLock};

use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;

use crate::{
    app::decisions::model::ExtractedDecision,
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    pytext,
};

/// The three things worth extracting, kept distinct.
///
/// A request and a question are owed *to* someone else, a commitment is owed *by* the speaker, and
/// conflating them makes "what do I need to do" either miss promises or invent duties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AskKind {
    Request,
    Question,
    Commitment,
}

impl AskKind {
    pub const ALL: [Self; 3] = [Self::Request, Self::Question, Self::Commitment];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Question => "question",
            Self::Commitment => "commitment",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// State reached by observation only.
///
/// There is deliberately no closed-by-ageing value: an ask nobody answered in three weeks is
/// `Stale`, and hiding it would hide exactly what the person was asking about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AskStatus {
    #[default]
    Open,
    Answered,
    Stale,
}

impl AskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Stale => "stale",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Open, Self::Answered, Self::Stale]
            .into_iter()
            .find(|status| status.as_str() == text)
    }
}

/// Statuses that still represent something outstanding.
pub const OUTSTANDING: [AskStatus; 2] = [AskStatus::Open, AskStatus::Stale];

/// The observable event that closed an ask. Never a model's judgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClosedBy {
    Reply,
    Reaction,
}

impl ClosedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Reaction => "reaction",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Reply, Self::Reaction]
            .into_iter()
            .find(|event| event.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddresseeKind {
    Person,
    Group,
    Unattributed,
}

impl AddresseeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Group => "group",
            Self::Unattributed => "unattributed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Person, Self::Group, Self::Unattributed]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CorrectionResolution {
    Done,
    NotApplicable,
}

impl CorrectionResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::NotApplicable => "not_applicable",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Done, Self::NotApplicable]
            .into_iter()
            .find(|resolution| resolution.as_str() == text)
    }
}

/// Why a message was considered worth extracting from.
///
/// Recorded because it is the cost control: extraction runs on messages carrying one of these, and
/// knowing which one fired is how the filter is tuned without lowering quality.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddresseeSignal {
    Mention,
    Reply,
    BotDm,
    SecondPerson,
    /// First-person commitment ("I'll take that"). The addressee of a promise is the person making
    /// it, so a commitment is plausibly addressed even when it mentions nobody.
    FirstPerson,
    /// The message concludes a choice ("we decided to ship Friday"). Not an addressee at all: it is
    /// here because the same model call reads decisions.
    Decision,
}

impl AddresseeSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Reply => "reply",
            Self::BotDm => "bot_dm",
            Self::SecondPerson => "second_person",
            Self::FirstPerson => "first_person",
            Self::Decision => "decision",
        }
    }
}

/// Who an ask fell to, including "we could not tell".
///
/// A person can exist here only when one was actually resolved: guessing has nowhere to enter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Addressee {
    Person(PersonRef),
    /// A group's label. Made with [`Addressee::group`], which never leaves it empty.
    Group(String),
    Unattributed,
}

impl Addressee {
    pub fn group(label: &str) -> Self {
        Self::Group(match pytext::strip(label) {
            "" => "group".into(),
            label => label.into(),
        })
    }

    pub fn kind(&self) -> AddresseeKind {
        match self {
            Self::Person(_) => AddresseeKind::Person,
            Self::Group(_) => AddresseeKind::Group,
            Self::Unattributed => AddresseeKind::Unattributed,
        }
    }

    pub fn person(&self) -> Option<&PersonRef> {
        match self {
            Self::Person(person) => Some(person),
            _ => None,
        }
    }

    pub fn group_label(&self) -> Option<&str> {
        match self {
            Self::Group(label) => Some(label),
            _ => None,
        }
    }

    pub fn is_attributed(&self) -> bool {
        self.kind() == AddresseeKind::Person
    }

    /// The addressee's contribution to the ask key. Stable across runs.
    pub fn slug(&self) -> String {
        match self {
            Self::Person(person) => format!("person:{person}"),
            Self::Group(label) => format!("group:{}", slug(label)),
            Self::Unattributed => "unattributed".into(),
        }
    }
}

static SLUG_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[^a-z0-9]+").expect("valid pattern"));

fn slug(value: &str) -> String {
    let lowered = value.to_lowercase();
    let dashed = SLUG_BREAK.replace_all(&lowered, "-");
    match pytext::head(dashed.trim_matches('-'), 40) {
        "" => "group".into(),
        slug => slug.into(),
    }
}

/// Identity for an extracted ask.
///
/// Derived from the source rather than from the extracted text: models disagree with themselves
/// across runs, and a key over generated text would recreate every ask as a new obligation on each
/// pass, including ones the addressee had already dismissed.
pub fn ask_key(source_message_id: i64, kind: AskKind, addressee: &Addressee) -> String {
    format!("{source_message_id}:{}:{}", kind.as_str(), addressee.slug())
}

/// A message worth paying a model to read, and what it is read against.
#[derive(Clone, Debug, PartialEq)]
pub struct AskCandidate {
    pub message: Message,
    pub signal: AddresseeSignal,
    pub context: Vec<Message>,
    pub reply_parent: Option<Message>,
}

impl AskCandidate {
    pub fn new(message: Message, signal: AddresseeSignal) -> Self {
        Self {
            message,
            signal,
            context: Vec::new(),
            reply_parent: None,
        }
    }

    pub fn channel(&self) -> &ChannelRef {
        &self.message.channel
    }
}

/// One model output, before any of it is trusted.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedAsk {
    pub kind: AskKind,
    pub text: String,
    pub confidence: f64,
    /// Whatever the model believed it was told: a name, a team, or nothing. A *hint* because
    /// resolution, not the model, decides who an ask is recorded against.
    pub addressee_hint: Option<String>,
    pub addressee_is_group: bool,
}

/// Everything one model call reported about one candidate message.
///
/// Asks and decisions come back together because a second pass over the same message would pay for
/// it twice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extraction {
    pub asks: Vec<ExtractedAsk>,
    pub decisions: Vec<ExtractedDecision>,
}

/// An extracted obligation as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub key: String,
    pub source_message_id: i64,
    pub channel: ChannelRef,
    pub requester: PersonRef,
    pub addressee: Addressee,
    pub kind: AskKind,
    pub text: String,
    pub confidence: f64,
    pub asked_at: DateTime<Utc>,
    pub status: AskStatus,
    pub thread_id: Option<i64>,
    pub closed_at: Option<DateTime<Utc>>,
    pub closed_by: Option<ClosedBy>,
    pub ask_id: Option<i64>,
}

impl Ask {
    pub fn is_outstanding(&self) -> bool {
        OUTSTANDING.contains(&self.status)
    }
}

/// A person's statement about their own ask. Outranks extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    pub ask_key: String,
    pub by: PersonRef,
    pub resolution: CorrectionResolution,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CorrectionOutcome {
    Applied,
    /// Rejected because the corrector is not the addressee. Allowing this would make closing
    /// someone else's obligations a way to hide them.
    NotAddressee,
    UnknownAsk,
}

impl CorrectionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::NotAddressee => "not_addressee",
            Self::UnknownAsk => "unknown_ask",
        }
    }
}

/// Intent only.
///
/// There is no channel, viewer or permission field here, and there must never be one: who the asks
/// belong to is taken from the viewer at the store boundary, so asking about someone else's
/// obligations is not expressible.
#[derive(Clone, Debug, PartialEq)]
pub struct ObligationRequest {
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub kinds: BTreeSet<AskKind>,
    pub include_commitments: bool,
    pub statuses: Vec<AskStatus>,
    /// Presentation threshold. Not authorization: lowering it surfaces weaker extractions from
    /// channels the viewer can already read, never other people's channels.
    pub min_confidence: f64,
    pub limit: usize,
}

impl Default for ObligationRequest {
    fn default() -> Self {
        Self {
            since: None,
            until: None,
            kinds: AskKind::ALL.into(),
            include_commitments: true,
            statuses: OUTSTANDING.to_vec(),
            min_confidence: 0.0,
            limit: 50,
        }
    }
}

/// What one pass of observable state transitions changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateRefresh {
    pub answered_by_reply: u64,
    pub answered_by_reaction: u64,
    pub marked_stale: u64,
}

impl StateRefresh {
    pub fn total(&self) -> u64 {
        self.answered_by_reply + self.answered_by_reaction + self.marked_stale
    }
}

/// An ask together with the evidence a reader needs to check it.
#[derive(Clone, Debug, PartialEq)]
pub struct ReportedAsk {
    pub ask: Ask,
    pub requester_display: String,
    pub source_excerpt: String,
}

/// The thresholds this feature is tuned by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AskPolicy {
    /// Gates presentation, not storage: a sub-threshold ask is still recorded, because knowing the
    /// extractor produced it is how the threshold gets tuned.
    pub min_confidence: f64,
    pub stale_after: TimeDelta,
    pub excerpt_chars: usize,
}

impl Default for AskPolicy {
    fn default() -> Self {
        Self {
            min_confidence: 0.6,
            stale_after: TimeDelta::days(21),
            excerpt_chars: 240,
        }
    }
}

impl AskPolicy {
    pub fn presentable(&self, confidence: f64) -> bool {
        confidence >= self.min_confidence
    }
}
