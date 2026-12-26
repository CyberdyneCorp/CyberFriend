//! Questions about what was asked of the asker, answered from the `ask` rows.
//!
//! "What did people ask me today" is a *filter over structured rows*, by addressee, status and
//! time, not a search for text that resembles the question. So it is recognised here, before either
//! retrieval path is chosen.
//!
//! Deliberately *narrow*. A question it misses is answered by retrieval as before, a worse answer
//! and not a wrong one, while a question it claims wrongly is answered from the wrong instrument
//! entirely.
use std::sync::LazyLock;

use chrono::{DateTime, Days, NaiveTime, Utc};

use super::{
    classify::single_lookup,
    words::{contains_any, padded},
};
use crate::pyregex::Pattern;

/// Which obligation question was asked. What other people asked of me excludes my own promises,
/// while what I need to do includes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObligationIntent {
    AskedOfMe,
    MyObligations,
}

impl ObligationIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskedOfMe => "asked_of_me",
            Self::MyObligations => "my_obligations",
        }
    }
}

/// Phrases that name the viewer as the person asked. Each already contains the self-reference, so
/// they need no further guard.
const ASKED_OF_ME_TERMS: [&str; 14] = [
    "ask me",
    "asked me",
    "asking me",
    "asks me",
    "ask of me",
    "asked of me",
    "ask me to",
    "asked me to",
    "ask anything of me",
    "requested of me",
    "asked me for",
    "want from me",
    "wants from me",
    "wanted from me",
];

/// Phrases that name an outstanding duty. Every one also has to come with a first-person reference:
/// "what does sam need to do" is about somebody else, and answering it from the asker's own rows
/// would be wrong.
const MY_OBLIGATION_TERMS: [&str; 21] = [
    "need to do",
    "needs doing",
    "on my plate",
    "todo",
    "to-do",
    "to do list",
    "action item",
    "still open",
    "outstanding",
    "waiting on me",
    "owe",
    "on the hook",
    "supposed to do",
    "committed to",
    "promise",
    "should i do",
    "should i be doing",
    "my tasks",
    "my list",
    "left to do",
    "pending on me",
];

static SELF_REFERENCE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)\b(i|me|my|mine|i'm|im|i've|ive)\b"));

/// A span of days a question named, resolved against a clock.
///
/// Held as day offsets rather than as a duration so that "today" means the day and not the last 24
/// hours: somebody asking at 09:00 what was asked of them today is not asking about yesterday
/// evening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    /// Day boundaries back from today that the span starts at.
    pub days_back: u64,
    /// How many days wide the span is. `None` runs up to now.
    pub days_wide: Option<u64>,
}

impl Period {
    /// From `days_back` days ago up to now.
    pub const fn since(days_back: u64) -> Self {
        Self {
            days_back,
            days_wide: None,
        }
    }

    pub const fn days(days_back: u64, days_wide: u64) -> Self {
        Self {
            days_back,
            days_wide: Some(days_wide),
        }
    }

    /// The span in UTC days; without an end it runs up to now.
    pub fn bounds(&self, now: DateTime<Utc>) -> (DateTime<Utc>, Option<DateTime<Utc>>) {
        let today = now.date_naive().and_time(NaiveTime::MIN).and_utc();
        let start = today - Days::new(self.days_back);
        (start, self.days_wide.map(|days| start + Days::new(days)))
    }
}

/// The first phrase found wins.
const PERIODS: [(&str, Period); 10] = [
    ("this morning", Period::since(0)),
    ("yesterday", Period::days(1, 1)),
    ("today", Period::since(0)),
    ("last week", Period::days(14, 7)),
    ("this week", Period::since(7)),
    ("past week", Period::since(7)),
    ("last 7 days", Period::since(7)),
    ("this month", Period::since(30)),
    ("last month", Period::days(60, 30)),
    ("past month", Period::since(30)),
];

/// An obligation question, and the period it asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObligationQuestion {
    pub intent: ObligationIntent,
    pub period: Option<Period>,
    /// Zero by construction: nothing here calls a model.
    pub model_calls: u32,
}

/// The span of days the question named in English, if it named one.
pub fn named_period(text: &str) -> Option<Period> {
    let padded = padded(text);
    let named = PERIODS.iter().find(|(phrase, _)| padded.contains(phrase));
    named.map(|(_, period)| *period)
}

/// The obligation question being asked, or `None` for everything else.
///
/// `None` is the common case and the safe one: it leaves the question on the retrieval paths.
pub fn obligation_question(text: &str) -> Option<ObligationQuestion> {
    if !single_lookup(text) {
        return None;
    }
    let padded = padded(text);
    let intent = if contains_any(&padded, &ASKED_OF_ME_TERMS) {
        ObligationIntent::AskedOfMe
    } else if contains_any(&padded, &MY_OBLIGATION_TERMS) && SELF_REFERENCE.is_match(text) {
        ObligationIntent::MyObligations
    } else {
        return None;
    };
    Some(ObligationQuestion {
        intent,
        period: named_period(text),
        model_calls: 0,
    })
}
