//! What a market figure is, and how it says how current it is.
//!
//! A price with no time attached is the failure this capability exists to prevent: a figure a reader
//! cannot date reads as "now". So the time is part of the value, and the three kinds of time a source
//! can give are kept distinct all the way to the rendered text.
//!
//! The rendered block opens by naming what it is, like a web result does, so the distinction from the
//! team's conversations survives being quoted into a prompt as fenced data.
use chrono::{DateTime, NaiveDate, Utc};
use cyberfriend_core::pydecimal::PyDecimal;

/// What the time on a quote refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    /// The source says when the price was observed.
    QuoteTime,
    /// A published daily reference rate, which is a record of a fixing and must never be read as a
    /// rate someone could trade at now.
    ReferenceDate,
    /// The source gave no time, so the only honest time is when we asked, and it is labelled as that.
    RetrievalTime,
}

impl Timing {
    pub const ALL: [Self; 3] = [Self::QuoteTime, Self::ReferenceDate, Self::RetrievalTime];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuoteTime => "quote_time",
            Self::ReferenceDate => "reference_date",
            Self::RetrievalTime => "retrieval_time",
        }
    }
}

/// A moment, or a whole day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsOf {
    Moment(DateTime<Utc>),
    Day(NaiveDate),
}

impl AsOf {
    fn day(self) -> NaiveDate {
        match self {
            Self::Moment(moment) => moment.date_naive(),
            Self::Day(day) => day,
        }
    }
}

/// One figure from one source, with the time it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub instrument: String,
    pub value: PyDecimal,
    pub unit: String,
    pub source: &'static str,
    pub url: String,
    pub timing: Timing,
    pub as_of: AsOf,
    /// Older than the source says it is ever updated (a price feed's heartbeat): still the figure
    /// with its own time, said to be out of date.
    pub stale: bool,
}

/// A number as a person reads it: grouped, never in exponent form.
pub fn figure(value: &PyDecimal) -> String {
    value.plain_grouped()
}

/// An amount of money, to the cent.
pub fn money(value: &PyDecimal) -> String {
    value.grouped(2)
}

/// The time line, worded so its meaning cannot be mistaken.
pub fn stated_time(quote: &Quote) -> String {
    let source = quote.source;
    let moment = match quote.as_of {
        AsOf::Moment(moment) => moment.format("%Y-%m-%d %H:%M UTC").to_string(),
        AsOf::Day(day) => day.to_string(),
    };
    match quote.timing {
        Timing::ReferenceDate => format!(
            "{} -- daily reference rate published for that date, not a live or tradeable rate",
            quote.as_of.day()
        ),
        Timing::QuoteTime if quote.stale => format!(
            "{moment} -- quote time reported by {source}; stale: older than the feed's regular \
             update interval, so it may not be the current price"
        ),
        Timing::QuoteTime => format!("{moment} -- quote time reported by {source}"),
        Timing::RetrievalTime => {
            format!("{moment} -- retrieval time; {source} reports no quote time")
        }
    }
}

/// A quote as data: what it is, the figure, its time, and its source.
pub fn render(quote: &Quote, line: &str) -> String {
    let source = quote.source;
    let time = stated_time(quote);
    let cited = format!("source: {source} {}", quote.url);
    format!(
        "Market data from {source}. This is an external live source, not from this server's \
         conversations. It reports a figure and recommends nothing.\n{line}\ntime: {time}\n{}",
        cited.trim_end()
    )
}
