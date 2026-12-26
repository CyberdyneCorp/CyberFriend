//! Spans of days named in Portuguese, for the routes that read a period.
//!
//! English is read by [`named_period`](super::routing::named_period). That table is also what
//! obligation questions are read against, so Portuguese stays out of it: teaching it a new language
//! would change what "o que me pediram ontem" answers.
use super::routing::{Period, words};

/// Longest phrase first, so "semana passada" is not read as "semana".
pub const PT_PERIODS: [(&str, Period); 19] = [
    ("hoje de manha", Period::since(0)),
    ("hoje de manhã", Period::since(0)),
    ("esta manha", Period::since(0)),
    ("esta manhã", Period::since(0)),
    ("anteontem", Period::days(2, 1)),
    ("ontem", Period::days(1, 1)),
    ("hoje", Period::since(0)),
    ("semana passada", Period::days(14, 7)),
    ("ultima semana", Period::since(7)),
    ("última semana", Period::since(7)),
    ("esta semana", Period::since(7)),
    ("ultimos 7 dias", Period::since(7)),
    ("últimos 7 dias", Period::since(7)),
    ("mes passado", Period::days(60, 30)),
    ("mês passado", Period::days(60, 30)),
    ("ultimo mes", Period::since(30)),
    ("último mês", Period::since(30)),
    ("este mes", Period::since(30)),
    ("este mês", Period::since(30)),
];

/// Lowercased, whitespace-collapsed and space-padded, without question marks, so " x " matches a
/// word.
pub fn padded(text: &str) -> String {
    words::padded(&text.replace('?', " "))
}

/// The first of `periods` whose phrase the text holds.
pub(crate) fn first_named(text: &str, periods: &[(&str, Period)]) -> Option<Period> {
    let words = padded(text);
    let named = periods.iter().find(|(phrase, _)| words.contains(phrase));
    named.map(|(_, period)| *period)
}

/// The span a Portuguese question named, or `None`.
pub fn portuguese_period(text: &str) -> Option<Period> {
    first_named(text, &PT_PERIODS)
}
