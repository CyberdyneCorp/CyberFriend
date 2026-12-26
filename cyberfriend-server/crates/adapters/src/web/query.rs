//! Where an outbound web query is allowed to come from.
//!
//! The corpus holds private channel content and the agent reads text anyone in the server can write,
//! so the dangerous shape is not "the agent says something wrong" but "the agent *asks the internet*
//! something": a crafted message that steers it into searching for a salary band leaks the salary
//! band in the query string, before any result comes back.
//!
//! Federation covers *whether* a call happens. This covers *what words it carries*, checked against
//! the only text in the run that the asker wrote. The rule is subset, not similarity: a model that
//! wants to search for something the asker did not mention is exactly the case this exists to stop.
//!
//! This is the last check, not the only one: `app::egress` applies the same rooting rule earlier and
//! more strictly (no stopword or plural tolerance). A backstop may be looser than the gate upstream,
//! but may never be absent, because it guards the moment the bytes leave the process.
use std::{collections::BTreeSet, sync::LazyLock};

use cyberfriend_core::{app::authorization::Arguments, pyregex::Pattern, pytext};
use regex::Regex;

use crate::mcp_client::routing::STOPWORDS;

/// The only argument whose value is ever sent to a provider.
pub const ARG_QUERY: &str = "query";
/// The asking person's own question. Checked against, never transmitted.
pub const ARG_ASKED: &str = "asked";
/// A query longer than a question is a payload, not a search.
pub const MAX_QUERY_CHARS: usize = 256;

/// Letters and digits in any script. An ASCII-only class would make every word in Cyrillic, Arabic or
/// a CJK script invisible to the containment test, and a query in one would pass trivially.
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").expect("a constant pattern"));

/// Discord renders mentions as `<@123>`, `<#456>`, `<@&789>`. A query carrying one is carrying an
/// identifier, whoever typed it; so is one carrying a bare id.
static IDENTIFIER: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"<[@#][!&]?\d+>|\b\d{17,20}\b"));

/// Why a query was not sent. Recorded and logged; never sent as a hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryRefusal {
    MissingQuestion,
    EmptyQuery,
    QueryTooLong,
    IdentifierInQuery,
    NotFromQuestion,
}

impl QueryRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingQuestion => "missing_question",
            Self::EmptyQuery => "empty_query",
            Self::QueryTooLong => "query_too_long",
            Self::IdentifierInQuery => "identifier_in_query",
            Self::NotFromQuestion => "not_from_question",
        }
    }
}

/// The verdict on a query that may not be sent.
///
/// `foreign` names the terms that failed. It is logged for an operator and never returned to the
/// model: those words may have come from a crafted message, and echoing them back into context is the
/// smuggling route this module exists to close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedQuery {
    pub refusal: QueryRefusal,
    pub foreign: Vec<String>,
}

impl From<QueryRefusal> for RefusedQuery {
    fn from(refusal: QueryRefusal) -> Self {
        Self {
            refusal,
            foreign: Vec::new(),
        }
    }
}

/// Folds a trailing plural, so "releases" matches "release". Anything cleverer would be a stemmer
/// whose behaviour an attacker could probe for a term that slips through.
fn stem(word: &str) -> &str {
    match word.strip_suffix('s') {
        Some(singular) if pytext::len(word) >= 4 => singular,
        _ => word,
    }
}

/// The significant words of a piece of text, stemmed and lowercased.
pub fn terms(text: &str) -> BTreeSet<String> {
    WORD.find_iter(&text.to_lowercase())
        .map(|word| word.as_str())
        .filter(|word| !STOPWORDS.contains(word))
        .map(|word| stem(word).to_owned())
        .collect()
}

/// The query to send, its spacing tidied, or why it may not be sent given what the person asked.
pub fn check_query(asked: &str, query: &str) -> Result<String, RefusedQuery> {
    if pytext::strip(asked).is_empty() {
        // Nothing to check against must not mean "anything goes".
        return Err(QueryRefusal::MissingQuestion.into());
    }
    let cleaned = pytext::collapse(query);
    if cleaned.is_empty() {
        return Err(QueryRefusal::EmptyQuery.into());
    }
    if pytext::len(&cleaned) > MAX_QUERY_CHARS {
        return Err(QueryRefusal::QueryTooLong.into());
    }
    if IDENTIFIER.is_match(&cleaned) {
        return Err(QueryRefusal::IdentifierInQuery.into());
    }
    let foreign: Vec<String> = terms(&cleaned).difference(&terms(asked)).cloned().collect();
    if foreign.is_empty() {
        return Ok(cleaned);
    }
    Err(RefusedQuery {
        refusal: QueryRefusal::NotFromQuestion,
        foreign,
    })
}

/// The arguments of a web tool call, so that a call site cannot forget the question half: a web tool
/// invoked without it is refused at the boundary.
pub fn web_arguments(question: &str, query: &str) -> Arguments {
    let pairs = [(ARG_QUERY, query), (ARG_ASKED, question)];
    let pair = |(name, value): (&str, &str)| (name.to_owned(), value.into());
    pairs.map(pair).into_iter().collect()
}
