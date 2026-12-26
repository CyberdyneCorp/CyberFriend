//! Feature requests: what a person may suggest, and what is kept of it.
//!
//! [`FeatureRequestService`] is the policy a person meets at `/suggest` and `/suggestions`:
//!
//! - **Only their own words.** The text is kept as given, up to 1000 characters, with the language
//!   and the ids of where it was given. Nothing about the conversation around it is stored.
//! - **No contact details.** A suggestion carrying an email address, a phone number or a wallet
//!   address is refused with the reason, before anything reaches the store: the team reads these, and
//!   "email me at ..." would hand them somebody's address outside the facts store that promises to
//!   keep it private.
//! - **Idempotent and bounded.** The same suggestion twice is one row, answered with its number; a
//!   daily number is accepted per person. Both are decided by the store, inside the write.
//! - **Privacy choices hold.** Nothing is stored for somebody who opted out, and an opt-out or
//!   erasure deletes what they suggested.
use std::sync::{Arc, LazyLock};

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use super::{
    clock::{Clock, system_clock},
    language::{Language, detect},
    routing::states_own_contact,
};
use crate::{
    domain::{chain::find_addresses, identity::PersonRef},
    ports::feature_requests::{
        DEFAULT_DAILY_LIMIT, FeatureRequest, FeatureRequestStore, MAX_TEXT_CHARS, NewSuggestion,
        RequestStatus, StoreVerdict, SuggestionSource,
    },
    pyregex::Pattern,
    pytext,
};

/// How many of their own suggestions `/suggestions` shows, newest first.
pub const LISTING_LIMIT: usize = 20;

/// A status as the person reads it: Portuguese, else English.
pub fn status_label(status: RequestStatus, language: Language) -> &'static str {
    let (english, portuguese) = match status {
        RequestStatus::New => ("new", "nova"),
        RequestStatus::Triaged => ("triaged", "em análise"),
        RequestStatus::Planned => ("planned", "planejada"),
        RequestStatus::Done => ("done", "feita"),
        RequestStatus::Declined => ("declined", "recusada"),
        RequestStatus::Duplicate => ("duplicate", "duplicada"),
    };
    match language {
        Language::Portuguese => portuguese,
        Language::English | Language::Unknown => english,
    }
}

/// What kind of contact detail made a suggestion unstorable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContactKind {
    Email,
    Phone,
    Wallet,
    /// Stated as the person's own contact ("my address is ..."), of any kind.
    Contact,
}

impl ContactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
            Self::Wallet => "wallet",
            Self::Contact => "contact",
        }
    }
}

/// What happened to a suggestion. Each maps to a sentence the person sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitResult {
    Recorded { request_id: Option<i64> },
    AlreadyRecorded { request_id: Option<i64> },
    Empty,
    TooLong,
    ContainsContact(ContactKind),
    Limited,
    OptedOut,
}

impl SubmitResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recorded { .. } => "recorded",
            Self::AlreadyRecorded { .. } => "already_recorded",
            Self::Empty => "empty",
            Self::TooLong => "too_long",
            Self::ContainsContact(_) => "contains_contact",
            Self::Limited => "limited",
            Self::OptedOut => "opted_out",
        }
    }

    pub fn is_stored(self) -> bool {
        matches!(self, Self::Recorded { .. })
    }
}

static EMAIL: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
});
static OBFUSCATED_EMAIL: LazyLock<Pattern> = LazyLock::new(|| {
    let at = r"[\[({<]\s*(?:at|arroba)\s*[\])}>]";
    let dot = r"[\[({<]\s*(?:dot|ponto)\s*[\])}>]";
    // "leo[at]gmail.com", "leo (at) gmail [dot] com"
    let bracketed = format!(r"[\w.+-]+\s*{at}\s*[\w-]+(?:\s*(?:{dot}|\.)\s*[\w-]+)+");
    // "leo at gmail dot com", "leo arroba gmail ponto com": the spelled-out dot is required, so
    // "look at coinbase.com" is not an address.
    let spelled = r"[\w.+-]+\s+(?:at|arroba)\s+[\w-]+(?:\s+(?:dot|ponto)\s+[\w-]+)+";
    Pattern::new(&format!("(?i){bracketed}|{spelled}"))
});
static BTC: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\b(?:bc1[a-z0-9]{11,71}|[13][a-km-zA-HJ-NP-Z1-9]{25,34})\b"));
/// Dates and times, taken out before phones are looked for: "2026-09-25 10:00" is twelve digits in a
/// row of digits and separators, and not a number to call.
static DATE_TIME: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\b\d{4}-\d{2}-\d{2}(?:[ T]\d{1,2}:\d{2}(?::\d{2})?)?\b",
        r"|\b\d{1,2}:\d{2}(?::\d{2})?\b",
    ))
});
static PHONE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(r"(?<![\w+])(?<plus>\+?)\(?\d[\d\s().-]{5,}\d(?!\w)")
});
static PHONE_WORD: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:tel|phone|telefone|fone|cel|celular|whats(?:app)?|zap|wpp|sms|call|ligar|liga)",
        r"\b",
    ))
});
static DIGIT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\d"));
static HANDLE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::with_lookaround(r"(?<![\w<@])@[A-Za-z0-9_.]{3,}|\b[\w.]{2,32}#\d{4}\b")
});
/// A "@name" is only somebody's contact where they say where to find it: "like @everyone uses" is
/// not.
static HANDLE_PLACE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:telegram|tg|twitter|x|instagram|insta|ig|signal|discord|whats(?:app)?|zap|",
        r"contact|contato|dm|message|mensagem|reach|chama|fala)\b",
    ))
});

/// A number written "+55 11 ..." is a phone from eight digits on, and so is one next to a word like
/// "tel" or "whatsapp": "zap 98765-4321".
const PHONE_DIGITS_SAID: usize = 8;
/// Without either, ten: a Brazilian mobile without its area code has nine, and so do too many
/// ordinary numbers to refuse them all.
const PHONE_DIGITS_BARE: usize = 10;
const PHONE_DIGITS_MAX: usize = 15;

fn has_phone(text: &str) -> bool {
    let undated = DATE_TIME.replace_all(text, " ");
    let is_named = PHONE_WORD.is_match(&undated);
    let numbers = PHONE.captures_all(&undated);
    numbers.iter().any(|number| {
        let has_plus = number.name("plus") == Some("+");
        let fewest = if has_plus || is_named {
            PHONE_DIGITS_SAID
        } else {
            PHONE_DIGITS_BARE
        };
        let digits = DIGIT.find_all(number.as_str()).count();
        (fewest..=PHONE_DIGITS_MAX).contains(&digits)
    })
}

/// The first kind of contact detail `text` carries, or `None`.
pub fn contact_in(text: &str) -> Option<ContactKind> {
    // So a fullwidth "＠" or digit is read as the ASCII one.
    let folded: String = text.nfkc().collect();
    if !find_addresses(&folded).is_empty() || BTC.is_match(&folded) {
        return Some(ContactKind::Wallet);
    }
    if EMAIL.is_match(&folded) || OBFUSCATED_EMAIL.is_match(&folded) {
        return Some(ContactKind::Email);
    }
    if has_phone(&folded) {
        return Some(ContactKind::Phone);
    }
    let has_handle = HANDLE.is_match(&folded) && HANDLE_PLACE.is_match(&folded);
    (has_handle || states_own_contact(&folded)).then_some(ContactKind::Contact)
}

/// sha256 of the text lowercased, punctuation stripped, whitespace collapsed.
///
/// So "Dark mode, please!" and "dark mode please" are one suggestion.
pub fn normalized_hash(text: &str) -> Vec<u8> {
    static PUNCTUATION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\p{P}").expect("valid pattern"));
    let folded = text.nfc().collect::<String>().to_lowercase();
    let unpunctuated = PUNCTUATION.replace_all(&folded, "");
    Sha256::digest(pytext::collapse(&unpunctuated).as_bytes()).to_vec()
}

/// "pt" or "en": the text's own language, else the caller's.
pub fn language_code(text: &str, fallback: Language) -> Option<&'static str> {
    let detected = detect(text);
    let language = if detected.known() { detected } else { fallback };
    match language {
        Language::Portuguese => Some("pt"),
        Language::English => Some("en"),
        Language::Unknown => None,
    }
}

/// Submitting, listing and opting into news of a person's own suggestions.
pub struct FeatureRequestService {
    store: Arc<dyn FeatureRequestStore>,
    daily_limit: i64,
    clock: Clock,
}

impl FeatureRequestService {
    pub fn new(store: Arc<dyn FeatureRequestStore>) -> Self {
        Self {
            store,
            daily_limit: DEFAULT_DAILY_LIMIT,
            clock: system_clock(),
        }
    }

    pub fn with_daily_limit(mut self, daily_limit: i64) -> Self {
        self.daily_limit = daily_limit;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// `language` is what the text is taken for when its own language cannot be told.
    pub async fn submit(
        &self,
        person: &PersonRef,
        text: &str,
        source: SuggestionSource,
        display_name: &str,
        language: Language,
    ) -> anyhow::Result<SubmitResult> {
        let text = pytext::collapse(text);
        if let Some(refusal) = refusal(&text) {
            return Ok(refusal);
        }
        let suggestion = NewSuggestion {
            person: person.clone(),
            normalized_hash: normalized_hash(&text),
            language: language_code(&text, language).map(str::to_owned),
            text,
            source,
            display_name: display_name.to_owned(),
        };
        let now = (self.clock)();
        let result = self
            .store
            .submit(&suggestion, now, self.daily_limit)
            .await?;
        let request_id = result.request_id;
        Ok(match result.verdict {
            StoreVerdict::Stored => SubmitResult::Recorded { request_id },
            StoreVerdict::Duplicate => SubmitResult::AlreadyRecorded { request_id },
            StoreVerdict::Limited => SubmitResult::Limited,
            StoreVerdict::OptedOut => SubmitResult::OptedOut,
        })
    }

    pub async fn list_own(&self, person: &PersonRef) -> anyhow::Result<Vec<FeatureRequest>> {
        self.store.for_person(person, LISTING_LIMIT).await
    }

    pub async fn set_notify(
        &self,
        person: &PersonRef,
        request_id: i64,
        notify: bool,
    ) -> anyhow::Result<bool> {
        self.store.set_notify(person, request_id, notify).await
    }
}

/// Why `text` cannot be stored, decided before the store is asked.
fn refusal(text: &str) -> Option<SubmitResult> {
    if text.is_empty() {
        return Some(SubmitResult::Empty);
    }
    if pytext::len(text) > MAX_TEXT_CHARS {
        return Some(SubmitResult::TooLong);
    }
    contact_in(text).map(SubmitResult::ContainsContact)
}
