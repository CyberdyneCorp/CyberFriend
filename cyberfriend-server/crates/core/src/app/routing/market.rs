//! Questions for a current market figure, which must not be answered from the corpus.
//!
//! A channel message quoting a price is a record of what somebody said, not a price. Retrieval
//! ranks "BTC is at 60k" from last month highly for "what is BTC at", and the answer then presents
//! a stale figure as current. A missed price question falls back to exactly that, so the rules
//! lean inclusive.
use std::{collections::BTreeSet, sync::LazyLock};

use super::words::{Words, contains_any, padded};
use crate::{pyregex::Pattern, pytext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketKind {
    Crypto,
    Index,
    Conversion,
}

impl MarketKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crypto => "crypto",
            Self::Index => "index",
            Self::Conversion => "conversion",
        }
    }
}

/// A question for a current market figure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketQuestion {
    pub kind: MarketKind,
    /// "Should I buy BTC": it still gets the figure, with a plain statement that no recommendation
    /// is made.
    pub advisory: bool,
}

/// Every way a coin is named, with the ticker it stands for.
const CRYPTO_TERMS: [(&str, &str); 6] = [
    ("btc", "BTC"),
    ("bitcoin", "BTC"),
    ("bitcoins", "BTC"),
    ("eth", "ETH"),
    ("ether", "ETH"),
    ("ethereum", "ETH"),
];
static INDEX: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"s\s*&\s*p(?:\s*500)?|\bs\s+and\s+p(?:\s*500)?\b|\bsp\s?500\b|\bspx\b")
});
const PRICE_TERMS: [&str; 28] = [
    " price",
    " prices",
    " priced",
    " worth",
    " trading",
    " quote",
    " value of",
    " how much",
    " cost",
    " going for",
    " at now",
    " at right now",
    " right now",
    " currently",
    " current",
    " today",
    " level",
    " where is",
    " where's",
    " cotação",
    " cotacao",
    " preço",
    " preco",
    " valor",
    " quanto",
    " hoje",
    " agora",
    " atual",
];
static ADVICE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\b(should i|shall i|is it a good time|good time to|worth buying|",
        r"buy or sell|invest in|would you buy|recommend|devo|vale a pena|",
        r"comprar|vender)\b",
    ))
});
const ADVICE_VERBS: [&str; 6] = ["buy", "sell", "hold", "invest", "short", "long"];

/// Conversation and past-time markers. "What did Ana say BTC would hit" and "what was BTC at last
/// month" are questions about a record, and the corpus is the right place to look. "Semana" and
/// "mês" are not markers on their own: "quanto está o bitcoin essa semana" asks for the figure now.
const RECORD_MARKERS: [&str; 28] = [
    "said",
    "say",
    "says",
    "mentioned",
    "posted",
    "wrote",
    "discussed",
    "discussion",
    "talked",
    "predicted",
    "prediction",
    "decided",
    "decide",
    "was",
    "were",
    "yesterday",
    "last",
    "ago",
    "channel",
    "thread",
    "disse",
    "falou",
    "ontem",
    "passado",
    "passada",
    "foi",
    "estava",
    "era",
];

/// An explicit claim on the present outranks the record markers: "what is the current BTC price? I
/// was away". Only words that date the figure itself qualify: "today" does not, since "what did Ana
/// say about BTC today" is about a message.
const PRESENT_MARKERS: [&str; 8] = [
    "current",
    "currently",
    "now",
    "presently",
    "atual",
    "atualmente",
    "agora",
    "nowadays",
];
const PRESENT_PHRASES: [&str; 2] = [" these days ", " hoje em dia "];

/// An amount of an instrument, which with a currency beside it is a conversion of a price: "how
/// many dollars is one bitcoin". A currency alone is not enough: "we accept BTC and USD" asks
/// nothing.
static AMOUNT: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\b(\d+(?:[.,]\d+)?|one|a single|um|uma|how many|quantos)\b"));

const CURRENCY_WORDS: [(&str, &str); 17] = [
    ("dollar", "USD"),
    ("dollars", "USD"),
    ("dólar", "USD"),
    ("dolar", "USD"),
    ("dólares", "USD"),
    ("dolares", "USD"),
    ("euro", "EUR"),
    ("euros", "EUR"),
    ("real", "BRL"),
    ("reais", "BRL"),
    ("pound", "GBP"),
    ("pounds", "GBP"),
    ("sterling", "GBP"),
    ("yen", "JPY"),
    ("iene", "JPY"),
    ("libra", "GBP"),
    ("libras", "GBP"),
];
/// Codes that count in lower case too. The rest of ISO 4217 counts only in capitals, so "all",
/// "top" and "try" in a sentence are words.
const COMMON_CODES: [&str; 11] = [
    "usd", "eur", "brl", "gbp", "jpy", "cad", "aud", "chf", "cny", "ars", "mxn",
];
const CONVERSION_TERMS: [&str; 16] = [
    " convert",
    " conversion",
    " exchange rate",
    " exchange",
    " in ",
    " to ",
    " into ",
    " rate",
    " em ",
    " para ",
    " câmbio",
    " cambio",
    " converter",
    " cotação",
    " cotacao",
    " how much",
];
const EXCHANGE_RATE_TERMS: [&str; 3] = [" exchange rate", " câmbio", " cambio"];

static CODE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\b[A-Z]{3}\b"));
static LETTERS: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[^\W\d_]+"));
static NUMBER_OR_LETTERS: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\d+(?:[.,]\d+)?|[^\W\d_]+"));
static PUNCTUATION: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[^\w\s]"));

fn currencies_in(text: &str, iso_codes: &[&str]) -> BTreeSet<String> {
    let mut found: BTreeSet<_> = CODE
        .find_all(text)
        .filter(|code| iso_codes.contains(code))
        .map(str::to_owned)
        .collect();
    for word in LETTERS.find_all(&text.to_lowercase()) {
        if COMMON_CODES.contains(&word) {
            found.insert(word.to_uppercase());
        } else if let Some((_, code)) = CURRENCY_WORDS.iter().find(|(name, _)| *name == word) {
            found.insert((*code).to_owned());
        }
    }
    found
}

/// Whether the question asks what to do with an asset, not what it costs.
pub fn asks_for_advice(text: &str) -> bool {
    let words = Words::matching(&LETTERS, text);
    ADVICE.is_match(&text.to_lowercase()) || (words.any(&ADVICE_VERBS) && words.any(&["i", "we"]))
}

fn names_a_coin(words: &Words) -> bool {
    CRYPTO_TERMS.iter().any(|(term, _)| words.has(term))
}

/// The market figure a question asks for now, or `None`.
///
/// `iso_codes` is the currency vocabulary the conversion tool accepts. It is handed in so routing
/// keeps no copy of it: a code the tool would refuse is not a conversion this can recognise.
pub fn market_question(text: &str, iso_codes: &[&str]) -> Option<MarketQuestion> {
    let lowered = padded(text);
    let words = Words::matching(&LETTERS, text);
    if about_the_record(&lowered, &words) {
        return None;
    }
    let advisory = asks_for_advice(text);
    let currencies = currencies_in(text, iso_codes);
    let kind = kind_asked(&lowered, &words, advisory, &currencies)?;
    Some(MarketQuestion { kind, advisory })
}

fn kind_asked(
    lowered: &str,
    words: &Words,
    advisory: bool,
    currencies: &BTreeSet<String>,
) -> Option<MarketKind> {
    let short = pytext::split(lowered).count() <= 4;
    let priced = short || advisory || contains_any(lowered, &PRICE_TERMS);
    let converting = contains_any(lowered, &CONVERSION_TERMS);
    // A crypto amount beside a currency is a price asked for in that currency.
    let in_a_currency = !currencies.is_empty() && (converting || AMOUNT.is_match(lowered));
    let at_a_rate = !currencies.is_empty() && contains_any(lowered, &EXCHANGE_RATE_TERMS);

    if names_a_coin(words) && (priced || in_a_currency) {
        Some(MarketKind::Crypto)
    } else if priced && INDEX.is_match(lowered) {
        Some(MarketKind::Index)
    } else if (currencies.len() >= 2 && converting) || at_a_rate {
        Some(MarketKind::Conversion)
    } else {
        None
    }
}

/// Whether a question is about what was said rather than the figure now.
fn about_the_record(lowered: &str, words: &Words) -> bool {
    if !words.any(&RECORD_MARKERS) {
        return false;
    }
    // Punctuation read as spaces, so "these days?" is the phrase it reads as.
    let bare = padded(&PUNCTUATION.replace_all(lowered, " "));
    !words.any(&PRESENT_MARKERS) && !contains_any(&bare, &PRESENT_PHRASES)
}

// A follow-up to a price question names no instrument: "and now?", "ok but what is it trading at",
// "e agora?". Read alone it is nothing, so it is recognised against the asker's previous question,
// and needs both a continuation cue and a reason to think the figure is still what is wanted.
const FOLLOW_UP_OPENERS: [&str; 12] = [
    " and ",
    " ok ",
    " okay ",
    " so ",
    " but ",
    " what about ",
    " how about ",
    " e ",
    " mas ",
    " então ",
    " entao ",
    " e quanto ",
];
const FOLLOW_UP_PRONOUNS: [&str; 7] = ["it", "that", "this", "ele", "isso", "esse", "este"];
const FOLLOW_UP_REFRESH: [&str; 8] = [
    "again",
    "update",
    "updated",
    "latest",
    "still",
    "novamente",
    "denovo",
    "ainda",
];
const FOLLOW_UP_MAX_WORDS: usize = 8;

/// A follow-up to a price question, and what it follows up on.
///
/// `subject` is built only from closed-vocabulary terms and numbers found in the asker's earlier
/// question ("BTC price", "100 USD to BRL"), never the remembered text itself. Remembered turns are
/// data, and nothing a sentence could be smuggled in may reach the tool proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketFollowUp {
    pub question: MarketQuestion,
    pub subject: String,
}

impl MarketFollowUp {
    pub fn text_for(&self, follow_up: &str) -> String {
        let asked = pytext::strip(follow_up);
        format!("{asked} (following up on: {})", self.subject)
    }
}

/// The market question `text` continues, or `None`.
///
/// `previous_questions` are the asker's own earlier questions, oldest first. The newest one must be
/// the price question, or a follow-up to it: a price asked before an unrelated question is not what
/// "and now?" refers to.
pub fn market_follow_up(
    text: &str,
    previous_questions: &[String],
    iso_codes: &[&str],
) -> Option<MarketFollowUp> {
    if !follows_up(text, iso_codes) {
        return None;
    }
    for earlier_text in previous_questions.iter().rev() {
        if let Some(earlier) = market_question(earlier_text, iso_codes) {
            return Some(MarketFollowUp {
                question: MarketQuestion {
                    kind: earlier.kind,
                    advisory: asks_for_advice(text),
                },
                subject: subject_of(earlier_text, earlier.kind, iso_codes),
            });
        }
        if !follows_up(earlier_text, iso_codes) {
            return None;
        }
    }
    None
}

/// Whether a question is shaped like a follow-up still wanting the figure.
fn follows_up(text: &str, iso_codes: &[&str]) -> bool {
    let lowered = padded(text);
    let words = Words::matching(&LETTERS, text);
    if pytext::split(&lowered).count() > FOLLOW_UP_MAX_WORDS || about_the_record(&lowered, &words) {
        return false;
    }
    let continues = words.any(&FOLLOW_UP_PRONOUNS)
        || FOLLOW_UP_OPENERS
            .iter()
            .any(|opener| lowered.starts_with(opener));
    continues
        && (words.any(&PRESENT_MARKERS)
            || words.any(&FOLLOW_UP_REFRESH)
            || contains_any(&lowered, &PRICE_TERMS)
            || !currencies_in(text, iso_codes).is_empty())
}

/// The instrument an earlier question named, in closed-vocabulary terms.
fn subject_of(text: &str, kind: MarketKind, iso_codes: &[&str]) -> String {
    let suffix = match kind {
        MarketKind::Index => return "S&P 500 level".into(),
        MarketKind::Crypto => "price",
        MarketKind::Conversion => "exchange rate",
    };
    let mut terms: Vec<String> = Vec::new();
    for token in NUMBER_OR_LETTERS.find_all(text) {
        if let Some(term) = subject_term(token, kind, iso_codes)
            && !terms.contains(&term)
        {
            terms.push(term);
        }
    }
    format!("{} {suffix}", terms.join(" "))
}

fn subject_term(token: &str, kind: MarketKind, iso_codes: &[&str]) -> Option<String> {
    if kind == MarketKind::Crypto {
        let lowered = token.to_lowercase();
        let coin = CRYPTO_TERMS.iter().find(|(name, _)| *name == lowered);
        return coin.map(|(_, ticker)| (*ticker).to_owned());
    }
    if token.starts_with(char::is_numeric) {
        return Some(token.to_owned());
    }
    currencies_in(token, iso_codes).into_iter().next()
}
