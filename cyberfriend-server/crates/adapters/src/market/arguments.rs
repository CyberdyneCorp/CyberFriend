//! What a market data tool will accept, decided before anything is sent.
//!
//! The egress guard checks membership against the text a call would send, and that is the boundary.
//! This is the per-argument check behind it: the guard sees the arguments joined into one string,
//! while a provider has to know that `from` is a currency, `asset` is an instrument, and nothing else
//! was passed.
use cyberfriend_core::{pydecimal::PyDecimal, pytext};
use serde_json::{Map, Number, Value};

/// Above this an "amount" is not money anybody is converting. It never leaves the process, so the
/// bound is about producing a sensible figure, not about egress.
pub fn max_amount() -> PyDecimal {
    PyDecimal::new(1, 15)
}

/// Why arguments were not accepted. Logged; never echoed to the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.as_str())]
pub enum ArgumentRefusal {
    UnexpectedArgument,
    MissingArgument,
    NotAMember,
    InvalidAmount,
    SameCurrency,
}

impl ArgumentRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnexpectedArgument => "unexpected_argument",
            Self::MissingArgument => "missing_argument",
            Self::NotAMember => "not_a_member",
            Self::InvalidAmount => "invalid_amount",
            Self::SameCurrency => "same_currency",
        }
    }
}

/// Validated arguments, in the only form a provider may use them.
///
/// `terms` are canonical members of the provider's closed vocabulary and are the only text that
/// reaches the wire. `amount` is kept apart on purpose: it is applied in process and never sent, so a
/// number cannot become a channel the membership check does not see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub terms: Vec<String>,
    pub amount: Option<PyDecimal>,
}

impl Lookup {
    pub fn new(terms: &[&str]) -> Self {
        Self {
            terms: terms.iter().map(|&term| term.into()).collect(),
            amount: None,
        }
    }
}

/// The canonical spelling of `value`, or `None` when it is not a member.
///
/// Exact membership after folding case and trimming the ends. Nothing is extracted from a longer
/// string: "USD please" is not USD, it is free text that happens to contain a code.
pub fn member(value: &Value, vocabulary: &[&'static str]) -> Option<&'static str> {
    let candidate = pytext::strip(value.as_str()?).to_uppercase();
    vocabulary.iter().copied().find(|known| *known == candidate)
}

/// A positive, finite JSON number, or `None`.
///
/// A string is refused even when it looks numeric. The schema says number, and a string amount would
/// also be a string argument the egress guard counts against the closed vocabulary.
pub fn amount(value: &Value) -> Option<PyDecimal> {
    let parsed = decimal(value.as_number()?)?;
    (parsed.is_positive() && parsed <= max_amount()).then_some(parsed)
}

/// Python's `Decimal(str(number))`: the shortest text that reads back as the same number.
pub fn decimal(number: &Number) -> Option<PyDecimal> {
    let written = match number.as_f64() {
        Some(float) if number.is_f64() => format!("{float:?}"),
        _ => number.to_string(),
    };
    written.parse().ok()
}

/// Refuses extra or missing keys before looking at any value.
///
/// An extra key is not harmless noise here: it is a field the model chose to fill, and nothing
/// downstream reads it -- which is exactly where text goes when it is meant to be carried rather than
/// used.
pub fn only(arguments: &Map<String, Value>, expected: &[&str]) -> Result<(), ArgumentRefusal> {
    if arguments.keys().any(|key| !expected.contains(&&**key)) {
        return Err(ArgumentRefusal::UnexpectedArgument);
    }
    if expected.iter().any(|key| !arguments.contains_key(*key)) {
        return Err(ArgumentRefusal::MissingArgument);
    }
    Ok(())
}

/// Arguments that are exactly one member of one vocabulary.
pub fn single_member(
    arguments: &Map<String, Value>,
    key: &str,
    vocabulary: &[&'static str],
) -> Result<Lookup, ArgumentRefusal> {
    only(arguments, &[key])?;
    let member = member(&arguments[key], vocabulary).ok_or(ArgumentRefusal::NotAMember)?;
    Ok(Lookup::new(&[member]))
}
