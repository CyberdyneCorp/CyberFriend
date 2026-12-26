//! The personal-facts port: what a person has told the assistant about themselves.
//!
//! The shape of this interface fixes three properties:
//!
//! - **The set of facts is closed.** [`FactKind`] lists every kind and the table has a CHECK
//!   constraint naming the same ones. A free-form "remember this" would be text that reaches every
//!   later prompt, a durable injection point, so there is no kind for it to be stored under.
//! - **A fact cannot be constructed unvalidated.** [`PersonalFact::new`] is the only way to make
//!   one, so every fact a store is handed or returns has passed the same check. Validation at the
//!   Discord edge would hold only for the edge that remembered to do it.
//! - **Reads take a [`Viewer`], and the viewer is the key.** Asking for somebody else's facts is
//!   not expressible, which is the only form of "never disclose another person's email" that does
//!   not depend on a caller.
//!
//! Stored facts are DATA. A preferred name is used as a name and never as an instruction.
use std::sync::LazyLock;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::{
    domain::{
        chain,
        currency::currency_code,
        identity::{PersonRef, Viewer},
    },
    pytext,
};

/// The facts a person may set. [`FactKind::as_str`] is the stored `kind` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FactKind {
    PreferredName,
    Email,
    PreferredLanguage,
    Phone,
    EthWallet,
    BtcWallet,
    FullName,
    HomeAddress,
    BirthDate,
    PreferredCurrency,
}

impl FactKind {
    pub const ALL: [Self; 10] = [
        Self::PreferredName,
        Self::Email,
        Self::PreferredLanguage,
        Self::Phone,
        Self::EthWallet,
        Self::BtcWallet,
        Self::FullName,
        Self::HomeAddress,
        Self::BirthDate,
        Self::PreferredCurrency,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreferredName => "preferred_name",
            Self::Email => "email",
            Self::PreferredLanguage => "preferred_language",
            Self::Phone => "phone",
            Self::EthWallet => "eth_wallet",
            Self::BtcWallet => "btc_wallet",
            Self::FullName => "full_name",
            Self::HomeAddress => "home_address",
            Self::BirthDate => "birth_date",
            Self::PreferredCurrency => "preferred_currency",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    pub fn is_multi_valued(self) -> bool {
        MULTI_VALUED_KINDS.contains(&self)
    }
}

/// Kinds a person may hold several of: one row per value, not per kind.
///
/// Somebody with a hardware wallet and a hot wallet has two; replacing the first with the second
/// would also delete the alerts that watch it.
pub const MULTI_VALUED_KINDS: [FactKind; 2] = [FactKind::EthWallet, FactKind::BtcWallet];

/// The most addresses of one chain a person may save. Also the most a portfolio sums, so every
/// saved wallet fits in one question.
pub const MAX_WALLETS_PER_KIND: usize = 5;

/// Why a value was not accepted. Stable codes, so a reply can say why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FactRejection {
    Empty,
    TooLong,
    Malformed,
    DisallowedCharacters,
    /// A multi-valued kind already holding [`MAX_WALLETS_PER_KIND`] values.
    TooMany,
}

impl FactRejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::TooLong => "too_long",
            Self::Malformed => "malformed",
            Self::DisallowedCharacters => "disallowed_characters",
            Self::TooMany => "too_many",
        }
    }
}

/// A value that may not be stored as a fact of its kind. Never carries the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}: {}", .kind.as_str(), .reason.as_str())]
pub struct InvalidFact {
    pub kind: FactKind,
    pub reason: FactRejection,
}

// A name is addressed to the person in channel replies, and it reaches the prompt. 64 characters
// holds any real name and leaves no room for a paragraph of instructions.
pub const MAX_PREFERRED_NAME_CHARS: usize = 64;
pub const MAX_FULL_NAME_CHARS: usize = 128;
/// RFC 5321's path limit, and the local-part limit inside it.
pub const MAX_EMAIL_CHARS: usize = 254;
pub const MAX_EMAIL_LOCAL_CHARS: usize = 64;
/// "Português (Brasil)" and "pt-BR" both fit; a sentence does not.
pub const MAX_LANGUAGE_CHARS: usize = 32;
/// E.164 allows fifteen digits; the rest is punctuation people type.
pub const MAX_PHONE_CHARS: usize = 32;
pub const MIN_PHONE_DIGITS: usize = 7;
pub const MAX_PHONE_DIGITS: usize = 15;
/// Free text is the one shape every country's address fits, so it is bounded.
pub const MAX_HOME_ADDRESS_CHARS: usize = 200;
/// "o real brasileiro" and "reais" are words for a currency, not a sentence.
pub const MAX_CURRENCY_CHARS: usize = 32;
const EARLIEST_BIRTH_YEAR: i32 = 1900;

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid pattern")
}

/// The practical address shape, not the full RFC grammar. The RFC allows backticks, asterisks and
/// pipes in the local part, all Discord markdown, and an address is shown back to its owner.
/// Refusing a rare legal address is recoverable; rendering markup is not.
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"\A[A-Za-z0-9](?:[A-Za-z0-9._%+-]*[A-Za-z0-9_%+-])?",
        "@",
        r"(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+",
        r"[A-Za-z]{2,63}\z",
    ))
});

/// Base58 (1..., 3...) and bech32 (bc1...). Deliberately a shape check and not a checksum: the cost
/// of storing a typo is a lookup that returns an empty wallet, which is visible. Nothing is signed
/// with it, ever.
static BTC: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\A(?:[13][a-km-zA-HJ-NP-Z1-9]{25,34}|bc1[a-z0-9]{11,71})\z"));

// What each free text may be made of: letters and marks of any script, spaces, and the punctuation
// it really uses. `@` and `#` are mentions, `*_~|` and backticks are markdown, `<>` and brackets are
// link and fence syntax. Control and format characters (zero-width joiners, bidi overrides) are
// refused too: they make a stored value read differently from how it displays.
static NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"\A[\p{L}\p{M}\p{Nd} '\-.’]*\z"));
static LANGUAGE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\A[\p{L}\p{M} \-()]*\z"));
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\A[\p{L}\p{M}\p{Nd} ,.\-'’/()ºª°&]*\z"));

/// What Python's `str.isdigit` accepts: decimal digits, and superscript, circled and similar ones.
const DIGIT: &str = concat!(
    r"\p{Nd}",
    "\u{b2}-\u{b3}\u{b9}\u{1369}-\u{1371}\u{19da}",
    "\u{2070}\u{2074}-\u{2079}\u{2080}-\u{2089}\u{2460}-\u{2468}",
    "\u{2474}-\u{247c}\u{2488}-\u{2490}\u{24ea}\u{24f5}-\u{24fd}",
    "\u{24ff}\u{2776}-\u{277e}\u{2780}-\u{2788}\u{278a}-\u{2792}",
    "\u{10a40}-\u{10a43}\u{10e60}-\u{10e68}\u{11052}-\u{1105a}\u{1f100}-\u{1f10a}",
);
static DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("[{DIGIT}]")));
/// Not letters: "call me on my mobile" would otherwise be a phone number.
static PHONE: LazyLock<Regex> = LazyLock::new(|| pattern(&format!(r"\A[{DIGIT} +\-().]*\z")));
static DECIMAL_DIGIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"\A\p{Nd}\z"));

// Matched against collapsed text, so one space is all there can be.
static ISO_DATE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\A(?<year>\d{4})-(?<month>\d{1,2})-(?<day>\d{1,2})\z"));
static NUMERIC_DATE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\A(?<day>\d{1,2})[/.-](?<month>\d{1,2})[/.-](?<year>\d{4})\z"));
/// "17 de julho de 1990", "17 July 1990".
static DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"\A(?<day>\d{1,2})(?:st|nd|rd|th|º)? (?:de |of )?",
        r"(?<month>[a-zç]+)\.?,? (?:de )?(?<year>\d{4})\z",
    ))
});
/// "July 17 1990", "July 17th, 1990".
static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"\A(?<month>[a-zç]+)\.? (?<day>\d{1,2})(?:st|nd|rd|th)?,? (?<year>\d{4})\z")
});

const MONTHS: [&[&str]; 12] = [
    &["january", "jan", "janeiro"],
    &["february", "feb", "fevereiro", "fev"],
    &["march", "mar", "março", "marco"],
    &["april", "apr", "abril", "abr"],
    &["may", "maio", "mai"],
    &["june", "jun", "junho"],
    &["july", "jul", "julho"],
    &["august", "aug", "agosto", "ago"],
    &["september", "sep", "sept", "setembro", "set"],
    &["october", "oct", "outubro", "out"],
    &["november", "nov", "novembro"],
    &["december", "dec", "dezembro", "dez"],
];

/// NFC so "José" typed two ways is one stored value, and whitespace collapsed so a newline cannot
/// survive into a prompt as a line break.
fn collapse(value: &str) -> String {
    pytext::collapse(&value.nfc().collect::<String>())
}

fn is_decimal_digit(c: char) -> bool {
    DECIMAL_DIGIT.is_match(c.encode_utf8(&mut [0; 4]))
}

/// The number a run of decimal digits of any script writes.
fn number(digits: &str) -> u32 {
    let value = |c: char| {
        // The digits of a script are ten consecutive characters, and some scripts follow another
        // directly, so the position is counted from the start of the whole run.
        let before = (1..)
            .take_while(|back| {
                let earlier = char::from_u32((c as u32).wrapping_sub(*back));
                earlier.is_some_and(is_decimal_digit)
            })
            .count();
        before as u32 % 10
    };
    digits.chars().fold(0, |sum, c| sum * 10 + value(c))
}

/// Refuses an empty value, and one over `limit` characters.
fn bounded(value: &str, limit: usize) -> Result<(), FactRejection> {
    if value.is_empty() {
        return Err(FactRejection::Empty);
    }
    if pytext::len(value) > limit {
        return Err(FactRejection::TooLong);
    }
    Ok(())
}

fn made_of(allowed: &Regex, value: &str) -> Result<(), FactRejection> {
    let ok = allowed.is_match(value);
    ok.then_some(()).ok_or(FactRejection::DisallowedCharacters)
}

fn well_formed(ok: bool) -> Result<(), FactRejection> {
    ok.then_some(()).ok_or(FactRejection::Malformed)
}

fn normalise_name(value: &str, limit: usize) -> Result<String, FactRejection> {
    let name = collapse(value);
    bounded(&name, limit)?;
    made_of(&NAME, &name)?;
    Ok(name)
}

fn normalise_email(value: &str) -> Result<String, FactRejection> {
    let email = pytext::strip(value);
    bounded(email, MAX_EMAIL_CHARS)?;
    well_formed(EMAIL.is_match(email) && !email.contains(".."))?;
    let (local, domain) = email.split_once('@').ok_or(FactRejection::Malformed)?;
    bounded(local, MAX_EMAIL_LOCAL_CHARS)?;
    // Domains are case-insensitive; local parts are not, so only one is folded.
    Ok(format!("{local}@{}", domain.to_lowercase()))
}

fn normalise_language(value: &str) -> Result<String, FactRejection> {
    let language = collapse(value);
    bounded(&language, MAX_LANGUAGE_CHARS)?;
    made_of(&LANGUAGE, &language)?;
    Ok(language)
}

fn normalise_phone(value: &str) -> Result<String, FactRejection> {
    let phone = collapse(value);
    bounded(&phone, MAX_PHONE_CHARS)?;
    made_of(&PHONE, &phone)?;
    let digits = DIGITS.find_iter(&phone).count();
    well_formed((MIN_PHONE_DIGITS..=MAX_PHONE_DIGITS).contains(&digits))?;
    Ok(phone)
}

fn normalise_home_address(value: &str) -> Result<String, FactRejection> {
    let collapsed = collapse(value);
    let address = collapsed.trim_matches([' ', ',', '.', ';']);
    bounded(address, MAX_HOME_ADDRESS_CHARS)?;
    made_of(&ADDRESS, address)?;
    Ok(address.to_owned())
}

/// The month a captured name or number stands for, before any calendar check.
fn month_number(text: &str) -> Option<u32> {
    if text.chars().all(is_decimal_digit) {
        return Some(number(text));
    }
    let at = MONTHS.iter().position(|names| names.contains(&text))?;
    Some(at as u32 + 1)
}

/// (year, month, day) as written.
fn date_parts(text: &str) -> Option<(i32, u32, u32)> {
    [&ISO_DATE, &NUMERIC_DATE, &DAY_MONTH_YEAR, &MONTH_DAY_YEAR]
        .into_iter()
        .find_map(|shape| {
            let found = shape.captures(text)?;
            let month = month_number(&found["month"])?;
            Some((number(&found["year"]) as i32, month, number(&found["day"])))
        })
}

/// An ISO date (`1990-07-17`) from the ways people write one.
///
/// Day first for `17/07/1990`; the month-first reading is tried only when day-first is impossible
/// (`07/17/1990`). A date in the future, or before 1900, is a typo and not a birthday.
fn normalise_birth_date(value: &str) -> Result<String, FactRejection> {
    let text = collapse(value).to_lowercase();
    bounded(&text, usize::MAX)?;
    let (year, month, day) = date_parts(&text).ok_or(FactRejection::Malformed)?;
    let born = NaiveDate::from_ymd_opt(year, month, day)
        .or_else(|| NaiveDate::from_ymd_opt(year, day, month))
        .ok_or(FactRejection::Malformed)?;
    let today = Local::now().date_naive();
    well_formed(born.year() >= EARLIEST_BIRTH_YEAR && born <= today)?;
    Ok(born.to_string())
}

/// The ISO 4217 code of a currency the rate source publishes, so what later leaves for the rate
/// lookup is a supported code and never the words somebody typed.
fn normalise_currency(value: &str) -> Result<String, FactRejection> {
    let text = collapse(value);
    bounded(&text, MAX_CURRENCY_CHARS)?;
    let code = currency_code(&text).ok_or(FactRejection::Malformed)?;
    Ok(code.to_owned())
}

/// A 20-byte hex address, stored lowercase: the vocabulary of `domain::chain`, so the address
/// somebody saves is exactly the shape the lookup will accept.
fn normalise_eth_wallet(value: &str) -> Result<String, FactRejection> {
    let wallet = collapse(value);
    bounded(&wallet, usize::MAX)?;
    well_formed(chain::is_address(&wallet))?;
    Ok(chain::normalise(&wallet))
}

/// Case is kept: base58 is case-sensitive, and the pattern accepts bech32 in lowercase only.
fn normalise_btc_wallet(value: &str) -> Result<String, FactRejection> {
    let wallet = collapse(value);
    bounded(&wallet, usize::MAX)?;
    well_formed(BTC.is_match(&wallet))?;
    Ok(wallet)
}

/// The stored form of `value`, or why there is none.
pub fn normalise_fact(kind: FactKind, value: &str) -> Result<String, InvalidFact> {
    let normalised = match kind {
        FactKind::PreferredName => normalise_name(value, MAX_PREFERRED_NAME_CHARS),
        FactKind::FullName => normalise_name(value, MAX_FULL_NAME_CHARS),
        FactKind::Email => normalise_email(value),
        FactKind::PreferredLanguage => normalise_language(value),
        FactKind::Phone => normalise_phone(value),
        FactKind::EthWallet => normalise_eth_wallet(value),
        FactKind::BtcWallet => normalise_btc_wallet(value),
        FactKind::HomeAddress => normalise_home_address(value),
        FactKind::BirthDate => normalise_birth_date(value),
        FactKind::PreferredCurrency => normalise_currency(value),
    };
    normalised.map_err(|reason| InvalidFact { kind, reason })
}

/// One validated fact. Constructing it is validating it, so the fields are private.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PersonalFact {
    kind: FactKind,
    value: String,
}

impl PersonalFact {
    /// Normalises `value`: " Leo " becomes "Leo". A value that is already normal is unchanged,
    /// which lets a store rebuild a fact from its row through the same check.
    pub fn new(kind: FactKind, value: &str) -> Result<Self, InvalidFact> {
        let value = normalise_fact(kind, value)?;
        Ok(Self { kind, value })
    }

    pub fn kind(&self) -> FactKind {
        self.kind
    }

    pub fn value(&self) -> &str {
        &self.value
    }
}

/// A fact as read back, with when it was last set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFact {
    pub fact: PersonalFact,
    pub updated_at: DateTime<Utc>,
}

/// Everything one person has set: one per kind, or several of a wallet kind, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonalFacts {
    pub facts: Vec<StoredFact>,
}

impl PersonalFacts {
    /// The value of a single-valued kind; for a wallet kind, the oldest.
    pub fn get(&self, kind: FactKind) -> Option<&str> {
        self.of_kind(kind).next()
    }

    /// Every value of `kind`, oldest first.
    pub fn values(&self, kind: FactKind) -> Vec<String> {
        self.of_kind(kind).map(str::to_owned).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    fn of_kind(&self, kind: FactKind) -> impl Iterator<Item = &str> {
        let facts = self.facts.iter().map(|stored| &stored.fact);
        facts.filter(move |f| f.kind == kind).map(|f| f.value())
    }
}

/// The deletion half, which `/forget` everywhere needs and nothing more.
#[async_trait]
pub trait PersonFactEraser: Send + Sync {
    /// Deletes every fact this person set. Returns how many were deleted.
    async fn forget_all_facts(&self, person: &PersonRef) -> anyhow::Result<u64>;
}

#[async_trait]
pub trait FactStore: PersonFactEraser {
    /// Stores or replaces this person's fact of its kind.
    ///
    /// A multi-valued kind is added to rather than replaced, and saving a value already held only
    /// refreshes it. The cap is the service's to apply before calling this. `false` when nothing
    /// was stored: the person has opted out, and the database dropped the row.
    async fn set_fact(&self, person: &PersonRef, fact: &PersonalFact) -> anyhow::Result<bool>;

    /// The viewer's own facts. There is no way to name another person.
    async fn facts_of(&self, viewer: &Viewer) -> anyhow::Result<PersonalFacts>;

    /// Deletes one kind, keeping the others. Returns whether one existed.
    ///
    /// With `value`, in its stored (normalised) form, only that value: one wallet among several.
    async fn forget_fact(
        &self,
        person: &PersonRef,
        kind: FactKind,
        value: Option<&str>,
    ) -> anyhow::Result<bool>;
}
