//! A second figure beside US dollars, in the currency the asker prefers.
//!
//! Every figure the assistant reads is in US dollars. A person who said "prefiro ver em reais" gets
//! the dollar figure and, beside it, the same amount in reais.
//!
//! Converted in code, never by a model, at one daily ECB reference rate. The code sent for it is one
//! of `domain::currency`'s, and nothing about the person goes with it. A rate that cannot be read
//! leaves the answer in dollars alone: it never fails the answer and is never guessed.
use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    app::{
        asker::current_facts,
        language::{Language, detect, language_named},
    },
    domain::{
        currency::{Currency, USD, supported, supported_codes},
        identity::{Channels, PersonRef, Viewer},
    },
    ports::facts::{FactKind, FactStore},
    pydecimal::PyDecimal,
};

/// Code, English name, Portuguese name.
const CURRENCY_NAMES: [(&str, &str, &str); 30] = [
    ("AUD", "Australian dollar", "dólar australiano"),
    ("BRL", "Brazilian real", "real brasileiro"),
    ("CAD", "Canadian dollar", "dólar canadense"),
    ("CHF", "Swiss franc", "franco suíço"),
    ("CNY", "Chinese yuan", "yuan chinês"),
    ("CZK", "Czech koruna", "coroa tcheca"),
    ("DKK", "Danish krone", "coroa dinamarquesa"),
    ("EUR", "euro", "euro"),
    ("GBP", "pound sterling", "libra esterlina"),
    ("HKD", "Hong Kong dollar", "dólar de Hong Kong"),
    ("HUF", "Hungarian forint", "florim húngaro"),
    ("IDR", "Indonesian rupiah", "rupia indonésia"),
    ("ILS", "Israeli shekel", "shekel israelense"),
    ("INR", "Indian rupee", "rupia indiana"),
    ("ISK", "Icelandic króna", "coroa islandesa"),
    ("JPY", "Japanese yen", "iene"),
    ("KRW", "South Korean won", "won sul-coreano"),
    ("MXN", "Mexican peso", "peso mexicano"),
    ("MYR", "Malaysian ringgit", "ringgit malaio"),
    ("NOK", "Norwegian krone", "coroa norueguesa"),
    ("NZD", "New Zealand dollar", "dólar neozelandês"),
    ("PHP", "Philippine peso", "peso filipino"),
    ("PLN", "Polish złoty", "zloty polonês"),
    ("RON", "Romanian leu", "leu romeno"),
    ("SEK", "Swedish krona", "coroa sueca"),
    ("SGD", "Singapore dollar", "dólar de Singapura"),
    ("THB", "Thai baht", "baht tailandês"),
    ("TRY", "Turkish lira", "lira turca"),
    ("USD", "US dollar", "dólar americano"),
    ("ZAR", "South African rand", "rand sul-africano"),
];

/// "real brasileiro (BRL)" / "Brazilian real (BRL)". `None` for a code that is not supported.
pub fn currency_name(code: &str, language: Language) -> Option<String> {
    let (code, english, portuguese) = CURRENCY_NAMES.iter().find(|(known, ..)| *known == code)?;
    let name = match language {
        Language::Portuguese => portuguese,
        _ => english,
    };
    Some(format!("{name} ({code})"))
}

/// Every supported code, for the reply that refuses an unknown one.
pub fn supported_list() -> String {
    let mut codes = supported_codes();
    codes.sort_unstable();
    codes.join(", ")
}

/// 1,234.56 as Portuguese writes it: 1.234,56.
pub fn portuguese_digits(figure: &str) -> String {
    let swapped = |c| match c {
        ',' => '.',
        '.' => ',',
        other => other,
    };
    figure.chars().map(swapped).collect()
}

/// An amount as its reader writes it: "R$ 345.120,00" or "R$345,120.00".
///
/// Portuguese groups with dots and a decimal comma, and puts a space after the symbol; English the
/// other way round. A currency with no symbol of its own is written with its code ("CHF 1,234.56"),
/// which reads the same in both.
pub fn money(value: &PyDecimal, currency: &Currency, language: Language) -> String {
    let portuguese = language == Language::Portuguese;
    let mut figure = value.grouped(currency.places);
    if portuguese {
        figure = portuguese_digits(&figure);
    }
    match currency.symbol {
        "" => format!("{} {figure}", currency.code),
        symbol if portuguese => format!("{symbol} {figure}"),
        symbol => format!("{symbol}{figure}"),
    }
}

/// US dollars into one preferred currency, at one rate, for one reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub currency: &'static Currency,
    /// Units of the currency per US dollar.
    pub rate: PyDecimal,
    pub language: Language,
}

impl Conversion {
    /// The dollar amount in this currency: "R$ 345.120,00".
    pub fn shown(&self, usd: &PyDecimal) -> String {
        money(&(usd * &self.rate), self.currency, self.language)
    }
}

/// The converted figure to put after a dollar one, as " (R$ 5.40)", or "" when there is none.
pub fn beside(conversion: Option<&Conversion>, usd: &PyDecimal) -> String {
    conversion.map_or_else(String::new, |c| format!(" ({})", c.shown(usd)))
}

/// [`beside`] for a figure that already stands in brackets: " · R$ 5.40".
pub fn beside_in_brackets(conversion: Option<&Conversion>, usd: &PyDecimal) -> String {
    conversion.map_or_else(String::new, |c| format!(" · {}", c.shown(usd)))
}

/// The footnote saying which rate a converted figure used, or "".
///
/// A daily reference rate is a record of a fixing, not a live rate, and the converted figure is only
/// as current as it is.
pub fn rate_note(conversion: Option<&Conversion>) -> String {
    let Some(conversion) = conversion else {
        return String::new();
    };
    let code = conversion.currency.code;
    let rate = conversion.rate.grouped(4);
    match conversion.language {
        Language::Portuguese => format!(
            "_{code} pela taxa de referência diária: 1 USD = {} {code} (Frankfurter/BCE)._",
            portuguese_digits(&rate)
        ),
        _ => {
            format!(
                "_{code} at the daily reference rate: 1 USD = {rate} {code} (Frankfurter/ECB)._"
            )
        }
    }
}

/// [`rate_note`] as the lines to append to a rendered answer: none, or one.
pub fn rate_lines(conversion: Option<&Conversion>) -> Vec<String> {
    conversion.map(|c| rate_note(Some(c))).into_iter().collect()
}

/// Where the USD rate of a supported currency comes from.
#[async_trait]
pub trait UsdRates: Send + Sync {
    /// Units of `code` per US dollar. There is no error: a missing rate leaves an answer in
    /// dollars, it never fails one.
    async fn usd_to(&self, code: &str) -> Option<PyDecimal>;
}

/// The conversion for a stored preference, or `None` when there is nothing to add: no preference,
/// dollars themselves, or a rate that could not be read.
pub async fn conversion_to(
    code: Option<&str>,
    rates: Option<&dyn UsdRates>,
    language: Language,
) -> Option<Conversion> {
    let currency = supported(code?).filter(|c| c.code != USD)?;
    let Some(rate) = rates?.usd_to(currency.code).await else {
        tracing::info!(currency = currency.code, "currency.rate_unavailable");
        return None;
    };
    Some(Conversion {
        currency,
        rate,
        language,
    })
}

/// The current asker's conversion, for a tool rendering its answer.
///
/// The preference is read from the asker's facts for this answer, never from anything the model
/// wrote; outside an answer there are none, and nothing is added. `language` is the one the renderer
/// already settled on, when it has its own rule: the second figure and its footnote must read like
/// the rest of the answer.
pub async fn asker_conversion(
    rates: Option<&dyn UsdRates>,
    question: &str,
    language: Option<Language>,
) -> Option<Conversion> {
    let code = current_facts()?.preferred_currency?;
    let written = language.unwrap_or_else(|| figure_language(question));
    conversion_to(Some(&code), rates, written).await
}

/// How the figures are written: the question's language, else the saved one.
pub fn figure_language(question: &str) -> Language {
    let detected = detect(question);
    if detected.known() {
        return detected;
    }
    let saved = current_facts().and_then(|facts| facts.preferred_language);
    language_named(saved.as_deref())
}

/// A person's conversion, for a message with no answer around it.
///
/// An alert is sent by a sweep, not in reply to a question, so there are no asker facts to read.
/// This reads the one person's stored preference instead, keyed by the alert's owner, the only
/// reader of the direct message it goes into.
pub struct PreferredCurrencies {
    facts: Arc<dyn FactStore>,
    rates: Arc<dyn UsdRates>,
}

impl PreferredCurrencies {
    pub fn new(facts: Arc<dyn FactStore>, rates: Arc<dyn UsdRates>) -> Self {
        Self { facts, rates }
    }

    pub async fn conversion_for(
        &self,
        person: &PersonRef,
        language: Language,
    ) -> Option<Conversion> {
        // No channels: only the person's own facts are read, never a message.
        let owner = Viewer {
            person: person.clone(),
            visible_channels: Channels::new(),
        };
        let stored = match self.facts.facts_of(&owner).await {
            Ok(stored) => stored,
            Err(error) => {
                tracing::error!(%person, ?error, "currency.preference_failed");
                return None;
            }
        };
        let code = stored.get(FactKind::PreferredCurrency);
        conversion_to(code, Some(self.rates.as_ref()), language).await
    }
}
