//! Messages that state several facts, and channel messages that give away the author's own.
use std::sync::LazyLock;

use indexmap::IndexSet;

use super::{
    FactAction, FactIntent, collapse, fact_intent,
    grammar::{I_USE, PREFER_IN},
    set::stated,
};
use crate::{
    domain::currency::{CURRENCY_NAMES, CURRENCY_NAMES_OR_CODES},
    ports::facts::FactKind,
    pyregex::Pattern,
    pytext,
};

/// Where a fact starts in a longer message. A clause runs to the next one, so every fact a message
/// states needs a starter here.
static CLAUSE_START: LazyLock<Pattern> = LazyLock::new(|| {
    let (currency, currency_or_code) = (&*CURRENCY_NAMES, &*CURRENCY_NAMES_OR_CODES);
    Pattern::with_lookaround(
        &[
            r"(?i)\b(?:my|meu|minha|call\s+me|(?:you\s+can\s+)?call\s+me|pode\s+me\s+chamar|",
            r"(?:eu\s+)?me\s+chamo|me\s+cham[ae]|",
            // "morro" (a typo of "moro") only where a clause can start: after "o" or "do" it is the
            // hill in "subi o morro no domingo".
            r"(?:eu\s+)?moro|",
            r"(?<!\b[oa]\s)(?<!\b[dn][oa]\s)(?<!\bum\s)morro(?=\s+(?:n[oa]s?|em)\b)|",
            r"resido|i\s+live|",
            r"sou\s+de|i'?m\s+from|i\s+am\s+from|",
            r"(?:eu\s+)?tenho(?=\s+\d)|i'?m(?=\s+\d)|i\s+am(?=\s+\d)|",
            r"(?:eu\s+)?nasci|nascid[oa]|i\s+was\s+born|born\s+on|",
            // A currency preference, only where a currency follows: "uso reais" and "prefiro ver em
            // euros", not "uso o Discord" or "prefiro café".
            r"moeda\s+preferida|preferred\s+currency|",
            &format!(r"{PREFER_IN}(?=\s+{currency_or_code}\b)|{I_USE}(?=\s+{currency}\b))\b"),
        ]
        .concat(),
    )
});
static CLAUSE_TAIL: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)[\s,;.!]*(?:\b(?:e|and)\b)?[\s,;.!]*$"));

pub const AGE: &str = "age";
pub const WHERE_YOURE_FROM: &str = "where you're from";

/// An age goes stale on the next birthday, and follows from the birth date. English "I'm 45" only
/// as the whole clause or before "years"/"and": "I'm 100% sure" is not an age.
static STATES_AN_AGE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)^(?:(?:eu\s+)?tenho\s+\d{1,3}\s+anos\b|",
        r"(?:i'?m|i\s+am)\s+\d{1,3}(?:$|\s+(?:years?|y/?o|and)\b))",
    ))
});
/// Where somebody is from, or was born, is not where they live.
static STATES_AN_ORIGIN: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)^(?:sou\s+de|i'?m\s+from|i\s+am\s+from|(?:eu\s+)?nasci\s+(?:em|n[oa]s?)|",
        r"i\s+was\s+born\s+in)\b",
    ))
});

/// The message cut where each fact starts, connectors trimmed. Whatever precedes the first fact
/// ("Oi", "Hello there") is dropped.
fn clauses(text: &str) -> Vec<&str> {
    let found = CLAUSE_START.captures_all(text);
    let mut starts: Vec<_> = found.iter().map(|clause| clause.start()).collect();
    starts.push(text.len());
    starts
        .windows(2)
        .map(|bounds| pytext::strip(CLAUSE_TAIL.before_match(&text[bounds[0]..bounds[1]])))
        .collect()
}

/// Inside an introduction, a loose currency clause may run on past the currency: "uso reais no dia a
/// dia" states reais all the same. On its own such a message is a question unless the currency ends
/// it, so this is only tried on a clause.
static CURRENCY_CLAUSE: LazyLock<[Pattern; 2]> = LazyLock::new(|| {
    [
        (PREFER_IN, &*CURRENCY_NAMES_OR_CODES),
        (I_USE, &*CURRENCY_NAMES),
    ]
    .map(|(verb, named)| Pattern::new(&format!(r"(?i)^{verb}\s+(?P<value>{named})\b")))
});

fn stated_in_clause(clause: &str) -> Option<(FactKind, String)> {
    stated(clause).or_else(|| {
        let found = CURRENCY_CLAUSE.iter().find_map(|p| p.captures(clause))?;
        Some((FactKind::PreferredCurrency, found.name("value")?.to_owned()))
    })
}

/// Several facts stated in one message, or `None`.
///
/// Two or more parts must be recognised, so a single fact keeps its own path. Every part stated is
/// accounted for in the reply: saved, or named as not kept.
pub(super) fn introduction(text: &str) -> Option<FactIntent> {
    let mut sets = Vec::new();
    let mut not_kept = Vec::new();
    for clause in clauses(text) {
        if let Some(set) = stated_in_clause(clause) {
            sets.push(set);
        } else if STATES_AN_AGE.is_match(clause) {
            not_kept.push(AGE);
        } else if STATES_AN_ORIGIN.is_match(clause) {
            not_kept.push(WHERE_YOURE_FROM);
        }
    }
    if sets.is_empty() || sets.len() + not_kept.len() < 2 {
        return None;
    }
    let not_kept: IndexSet<_> = not_kept.into_iter().collect();
    Some(FactIntent {
        sets,
        not_kept: not_kept.into_iter().collect(),
        ..FactIntent::new(FactAction::SetMany)
    })
}

static MENTION: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"<@[!&]?\d+>[,:;]?"));

/// What a channel message must not be archived for stating: the ways of reaching a person, where
/// they live, and when they were born.
fn is_contact(kind: FactKind) -> bool {
    matches!(
        kind,
        FactKind::Email | FactKind::Phone | FactKind::HomeAddress | FactKind::BirthDate
    )
}

/// Whether a channel message is someone giving their own email, phone, home address or birth date,
/// alone or among other things.
///
/// For ingest, not for asks: such a message must never enter the corpus. The assistant promises to
/// show the address only in its owner's DMs; a stored copy of the message would hand it to anyone
/// who can read the channel.
///
/// Every mention is removed, not only the assistant's, because ingest does not know which account
/// is the assistant. "@someone my email is ..." is withheld just the same, which errs on the
/// private side. A malformed address still counts.
pub fn states_own_contact(text: &str) -> bool {
    let cleaned = collapse(&MENTION.replace_all(text, " "));
    match fact_intent(&cleaned) {
        Some(intent) if intent.action == FactAction::Set => intent.kind.is_some_and(is_contact),
        Some(intent) if intent.action == FactAction::SetMany => {
            intent.sets.iter().any(|(kind, _)| is_contact(*kind))
        }
        // Any clause, whatever the rest of the message is: "call me when it's done, my email is
        // ..." is not an introduction, and still gives an email.
        _ => clauses(&cleaned)
            .into_iter()
            .filter_map(stated)
            .any(|(kind, _)| is_contact(kind)),
    }
}
