//! Time spans a question names, in Portuguese or English.
//!
//! `parse_span("o que ela disse ontem?", now, tz)` is the span "ontem" covers, as half-open UTC
//! bounds. It is lexical and pure, like the rest of routing: no model call, no clock of its own.
//!
//! Days are the deployment's days, not UTC's. "Ontem" asked at 22:00 in Sao Paulo is already
//! "today" in UTC, and a span cut at UTC midnight would answer about the wrong day for three hours
//! of every evening.
//!
//! Weeks are calendar weeks starting on Monday: "semana passada" is the previous Monday to Monday,
//! not the rolling seven to fourteen days ago that [`Period`](super::routing::Period) means by
//! "last week".
use std::{ops::Range, sync::LazyLock};

use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;

use crate::{
    pyregex::{Captures, Pattern, ascii_digits},
    pytext,
};

/// A span of time a question named, half-open.
///
/// `label` is a stable key for provenance and tests ("yesterday", "last_week", "2026-09",
/// "since:monday"), not text for a reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub label: String,
}

/// Local calendar days, before they are placed in a time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalDays {
    first: NaiveDate,
    /// The first day not covered. `None` runs up to now.
    after: Option<NaiveDate>,
    label: String,
}

impl LocalDays {
    fn one(day: NaiveDate, label: impl Into<String>) -> Self {
        Self::until(day, day + Days::new(1), label)
    }

    fn until(first: NaiveDate, after: NaiveDate, label: impl Into<String>) -> Self {
        Self {
            first,
            after: Some(after),
            label: label.into(),
        }
    }

    fn up_to_now(first: NaiveDate, label: impl Into<String>) -> Self {
        Self {
            first,
            after: None,
            label: label.into(),
        }
    }
}

/// Reads a match against the local date of "now". `None` means the words matched but name no real
/// day ("31/02").
type Resolver = fn(&Captures, NaiveDate) -> Option<LocalDays>;

struct Rule {
    pattern: Pattern,
    resolve: Resolver,
}

/// Longer than a year is not a span anybody names in days, and an unbounded number overflows date
/// arithmetic.
pub const MAX_DAYS: u64 = 366;

const WEEKDAYS: [(&str, u32); 14] = [
    ("segunda", 0),
    ("terca", 1),
    ("quarta", 2),
    ("quinta", 3),
    ("sexta", 4),
    ("sabado", 5),
    ("domingo", 6),
    ("monday", 0),
    ("tuesday", 1),
    ("wednesday", 2),
    ("thursday", 3),
    ("friday", 4),
    ("saturday", 5),
    ("sunday", 6),
];

const WEEKDAY_LABELS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

const MONTHS: [(&str, u32); 24] = [
    ("janeiro", 1),
    ("fevereiro", 2),
    ("marco", 3),
    ("abril", 4),
    ("maio", 5),
    ("junho", 6),
    ("julho", 7),
    ("agosto", 8),
    ("setembro", 9),
    ("outubro", 10),
    ("novembro", 11),
    ("dezembro", 12),
    ("january", 1),
    ("february", 2),
    ("march", 3),
    ("april", 4),
    ("may", 5),
    ("june", 6),
    ("july", 7),
    ("august", 8),
    ("september", 9),
    ("october", 10),
    ("november", 11),
    ("december", 12),
];

const NUMBER_WORDS: [(&str, u32); 26] = [
    ("um", 1),
    ("uma", 1),
    ("dois", 2),
    ("duas", 2),
    ("tres", 3),
    ("quatro", 4),
    ("cinco", 5),
    ("seis", 6),
    ("sete", 7),
    ("oito", 8),
    ("nove", 9),
    ("dez", 10),
    ("quinze", 15),
    ("trinta", 30),
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
    ("ten", 10),
    ("fifteen", 15),
    ("thirty", 30),
];

/// Longest first, so "sexta" is never read as a prefix of a longer word.
fn alternation(words: &[(&str, u32)]) -> String {
    let mut words: Vec<_> = words.iter().map(|(word, _)| *word).collect();
    words.sort_by_key(|word| std::cmp::Reverse(word.len()));
    words.join("|")
}

fn value_of(words: &[(&str, u32)], word: &str) -> Option<u32> {
    words.iter().find(|(w, _)| *w == word).map(|(_, v)| *v)
}

const SINCE_WORDS: &str = "since|desde|a partir d[aeo]";
/// "desde ontem", "since the 21/09", "desde a semana passada": a since-word right before a span
/// opens it up to now.
static SINCE_BEFORE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(&format!(r"\b(?:{SINCE_WORDS}) (?:(?:o|a|the) )?$")));
static SINCE_LEADING: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(&format!(r"\A(?:{SINCE_WORDS})\b")));

/// Lowercase, accents stripped, whitespace collapsed.
///
/// Accent-insensitive because people type "mes passado" and "terca" as often as "mês passado" and
/// "terça".
pub fn fold(text: &str) -> String {
    pytext::collapse(&pytext::without_accents(&text.to_lowercase()))
}

// --- resolvers ---

fn days_ago(days: u64, label: &str, today: NaiveDate) -> Option<LocalDays> {
    Some(LocalDays::one(today - Days::new(days), label))
}

fn monday(day: NaiveDate) -> NaiveDate {
    day - Days::new(day.weekday().num_days_from_monday().into())
}

fn this_week(_: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let monday = monday(today);
    Some(LocalDays::until(monday, monday + Days::new(7), "this_week"))
}

fn last_week(_: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let monday = monday(today);
    Some(LocalDays::until(monday - Days::new(7), monday, "last_week"))
}

fn first_of_month(day: NaiveDate) -> NaiveDate {
    day - Days::new(day.day0().into())
}

/// Both take the first day of a month.
fn next_month(first: NaiveDate) -> NaiveDate {
    first_of_month(first + Days::new(31))
}

fn previous_month(first: NaiveDate) -> NaiveDate {
    first_of_month(first - Days::new(1))
}

fn this_month(_: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let first = first_of_month(today);
    Some(LocalDays::until(first, next_month(first), "this_month"))
}

fn last_month(_: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let first = first_of_month(today);
    Some(LocalDays::until(previous_month(first), first, "last_month"))
}

/// The last `days` days, today counted as one of them, up to now.
fn last_days(days: u64, today: NaiveDate) -> Option<LocalDays> {
    if !(1..=MAX_DAYS).contains(&days) {
        return None;
    }
    let first = today - Days::new(days - 1);
    Some(LocalDays::up_to_now(first, format!("last_{days}_days")))
}

fn counted_days(found: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let token = found.name("n")?;
    let days = value_of(&NUMBER_WORDS, token).or_else(|| number(token))?;
    last_days(days.into(), today)
}

fn number(token: &str) -> Option<u32> {
    ascii_digits(token).parse().ok()
}

/// The most recent such day strictly before today, up to now: "desde segunda" said on a Monday
/// means last Monday. It would be an odd way to say "today".
fn since_weekday(found: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let weekday = value_of(&WEEKDAYS, found.name("weekday")?)?;
    let back = match (today.weekday().num_days_from_monday() + 7 - weekday) % 7 {
        0 => 7,
        back => back,
    };
    let label = format!("since:{}", WEEKDAY_LABELS[weekday as usize]);
    Some(LocalDays::up_to_now(today - Days::new(back.into()), label))
}

/// A named month: this year's, or last year's if it has not come yet.
fn month(found: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let month = value_of(&MONTHS, found.name("month")?)?;
    let year = match found.name("year") {
        Some(year) => number(year)?.cast_signed(),
        None if month <= today.month() => today.year(),
        None => today.year() - 1,
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let label = format!("{year:04}-{month:02}");
    Some(LocalDays::until(first, next_month(first), label))
}

fn one_day(day: NaiveDate) -> LocalDays {
    LocalDays::one(day, day.to_string())
}

/// What may come right before a year-less dd/mm for it to be read as a date: "no dia 21/09", "em
/// 21/09", "since 21/09", "até 23/09", or nothing at all.
static DATE_CUE_BEFORE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(&format!(
        r"(?:^\W*|\b(?:dia|em|no|on|ate|until|till|from|entre|between|{SINCE_WORDS}) (?:(?:o|a|the) )?)$"
    ))
});

/// dd/mm or dd/mm/yyyy, day first: the deployment reads dates the Brazilian way. Without a year, a
/// date that has not come yet this year is last year's.
///
/// A year-less n/m in the middle of a sentence is as often a fraction or a score ("1/2 ETH", "score
/// 10/10") as a day, so it is only a date after a date cue or as the question's first words.
fn day_month(found: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let (day, month) = (number(found.name("day")?)?, number(found.name("month")?)?);
    if let Some(year) = found.name("year") {
        return NaiveDate::from_ymd_opt(full_year(year)?, month, day).map(one_day);
    }
    if found.name("dia").is_none() && !DATE_CUE_BEFORE.is_match(found.before()) {
        return None;
    }
    let this_year = NaiveDate::from_ymd_opt(today.year(), month, day)?;
    if this_year <= today {
        return Some(one_day(this_year));
    }
    NaiveDate::from_ymd_opt(today.year() - 1, month, day).map(one_day)
}

fn full_year(token: &str) -> Option<i32> {
    let year = number(token)?.cast_signed();
    Some(if pytext::len(token) == 2 {
        2000 + year
    } else {
        year
    })
}

fn iso_date(found: &Captures, _: NaiveDate) -> Option<LocalDays> {
    let part = |name| found.name(name).and_then(number);
    let year = part("year")?.cast_signed();
    NaiveDate::from_ymd_opt(year, part("month")?, part("day")?).map(one_day)
}

/// "dia 15": this month's, or last month's if it has not come yet.
fn day_of_month(found: &Captures, today: NaiveDate) -> Option<LocalDays> {
    let day = number(found.name("day")?)?;
    let mut first = first_of_month(today);
    if day > today.day() {
        first = previous_month(first);
    }
    first.with_day(day).map(one_day)
}

// --- rules ---

/// Matched against folded text. Order does not matter: the longest match wins (see [`best`]), so
/// "day before yesterday" is never read as "yesterday".
static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let weekday = format!(r"(?P<weekday>{})(?:(?:-| )feira)?", alternation(&WEEKDAYS));
    let months = alternation(&MONTHS);
    let numbers = alternation(&NUMBER_WORDS);
    // Years a chat message plausibly means; also keeps date arithmetic in range.
    let year = r"(?:19|20)\d{2}";
    // A quantity after n/m makes it a fraction, never a day: "em 1/2 ETH".
    let units = "eth|weth|btc|sol|usdc|usdt|dai|tokens?";
    let rule = |pattern: &str, resolve: Resolver| Rule {
        pattern: Pattern::new(pattern),
        resolve,
    };
    let bounded = |pattern: &str, resolve: Resolver| Rule {
        pattern: Pattern::with_lookaround(pattern),
        resolve,
    };
    vec![
        rule(r"\b(?:hoje|today)\b", |_, today| {
            days_ago(0, "today", today)
        }),
        rule(r"\b(?:ontem|yesterday)\b", |_, today| {
            days_ago(1, "yesterday", today)
        }),
        rule(
            r"\b(?:anteontem|antes de ontem|(?:the )?day before yesterday)\b",
            |_, today| days_ago(2, "day_before_yesterday", today),
        ),
        rule(
            r"\b(?:(?:n?esta|n?essa) semana|semana atual|this week)\b",
            this_week,
        ),
        rule(
            r"\b(?:semana (?:passada|anterior)|(?:last|previous) week)\b",
            last_week,
        ),
        rule(
            r"\b(?:(?:n?este|n?esse) mes|mes atual|this month)\b",
            this_month,
        ),
        rule(
            r"\b(?:mes (?:passado|anterior)|(?:last|previous) month)\b",
            last_month,
        ),
        rule(
            &format!(r"\b(?:ultimos|last|past) (?P<n>\d{{1,4}}|{numbers}) (?:dias|days)\b"),
            counted_days,
        ),
        rule(r"\bpast week\b", |_, today| last_days(7, today)),
        rule(r"\bpast month\b", |_, today| last_days(30, today)),
        rule(
            &format!(r"\b(?:{SINCE_WORDS}) (?:(?:a|o|the|last) )?{weekday}\b"),
            since_weekday,
        ),
        // A month needs a preposition: bare "may" is a verb, and "o evento de setembro" is a
        // topic, not a filter on when something was said.
        rule(
            &format!(
                r"\b(?:em|in|during|no mes de|{SINCE_WORDS}) (?P<month>{months})(?: (?:de |of )?(?P<year>{year}))?\b"
            ),
            month,
        ),
        bounded(
            &format!(
                r"(?<![\d/])(?P<dia>\bdia )?\b(?P<day>\d{{1,2}})/(?P<month>\d{{1,2}})(?:/(?P<year>{year}|\d{{2}}))?\b(?!/)(?! ?(?:%|{units}\b))"
            ),
            day_month,
        ),
        bounded(
            &format!(r"(?<![\d-])\b(?P<year>{year})-(?P<month>\d{{2}})-(?P<day>\d{{2}})\b(?!-)"),
            iso_date,
        ),
        bounded(r"\bdia (?P<day>\d{1,2})\b(?!/)", day_of_month),
    ]
});

struct Found<'a> {
    text: Captures<'a>,
    days: LocalDays,
}

/// A span negated in passing ("semana passada, não esta semana") is not asked for.
static NEGATED_BEFORE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\b(?:nao|not) $"));
/// A span that bounds a range ("até ontem", "entre 21/09 e 23/09") is only one end of what was
/// asked.
static RANGE_BEFORE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"\b(?:ate|until|till|through|entre|between) (?:(?:o|a|the) )?$")
});
static RANGE_AFTER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(&format!(
        r"^ (?:ate|until|till|through|thru)\b|^ (?:to|a) (?:(?:o|a|the) )?(?:dia )?(?:\d|{}\b)",
        alternation(&WEEKDAYS)
    ))
});

/// Every phrase that names a real day or span, rule by rule.
fn spans_named(folded: &str, today: NaiveDate) -> Vec<Found<'_>> {
    let mut found = Vec::new();
    for rule in RULES.iter() {
        for text in rule.pattern.captures_all(folded) {
            if let Some(days) = (rule.resolve)(&text, today) {
                found.push(Found { text, days });
            }
        }
    }
    found
}

/// The longest phrase that names a real span; the earliest on a tie.
///
/// `None` when the question names more than that one span: two different spans ("hoje e ontem") or
/// a range ("desde segunda até quarta"). Keeping one of them would search a narrower span than was
/// asked, and miss evidence quietly.
fn best(folded: &str, today: NaiveDate) -> Option<Found<'_>> {
    let mut found = spans_named(folded, today);
    found.retain(|f| !NEGATED_BEFORE.is_match(f.text.before()));
    let longest_first = |f: &Found| {
        let range = f.text.range();
        (std::cmp::Reverse(range.len()), range.start)
    };
    // The first of equals: two rules may match the same words.
    let index = (0..found.len()).min_by_key(|i| longest_first(&found[*i]))?;
    let best = found.swap_remove(index);
    let second = found.iter().any(|other| conflicts(other, &best));
    (!second && !bounds_a_range(&best.text)).then_some(best)
}

/// Whether `other` is a second span, not a piece of `best` or a repeat.
fn conflicts(other: &Found, best: &Found) -> bool {
    let (outer, inner) = (best.text.range(), other.text.range());
    let inside = outer.start <= inner.start && inner.end <= outer.end;
    !inside && other.days != best.days
}

fn bounds_a_range(found: &Captures) -> bool {
    RANGE_BEFORE.is_match(found.before()) || RANGE_AFTER.is_match(found.after())
}

/// Whether a since-word turns the span into "from then up to now".
fn opened(found: &Captures) -> bool {
    SINCE_BEFORE.is_match(found.before()) || SINCE_LEADING.is_match(found.as_str())
}

/// Where already-folded text names a real day or span, as byte ranges in order.
///
/// Every phrase, not just the one [`parse_span`] would pick, with a since-word right before it
/// included, for a caller that wants the rest of the sentence without the time in it.
pub fn span_phrases(folded: &str, today: NaiveDate) -> Vec<Range<usize>> {
    let mut phrases: Vec<_> = spans_named(folded, today)
        .iter()
        .map(|found| {
            let since = SINCE_BEFORE.captures(found.text.before());
            let start = since.map_or(found.text.start(), |since| since.start());
            start..found.text.end()
        })
        .collect();
    phrases.sort_by_key(|phrase| (phrase.start, phrase.end));
    phrases
}

/// A weekday, or a day of a month ("5 de setembro", "september 5"), that no rule turned into a
/// span: "on monday", "de segunda a quarta", "1 a 5 de setembro". A month alone is left out,
/// because "o evento de setembro" is a topic.
static UNRESOLVED_TIME: LazyLock<Pattern> = LazyLock::new(|| {
    let (weekdays, months) = (alternation(&WEEKDAYS), alternation(&MONTHS));
    Pattern::new(&format!(
        r"\b(?:{weekdays})\b|\b\d{{1,2}} (?:de |of )?(?:{months})\b|\b(?:{months}) \d{{1,2}}\b"
    ))
});

/// Whether already-folded text still names a day after its spans are cut.
///
/// For a caller that blanked out [`span_phrases`] and must not quietly drop a time it could not
/// read: that would be a wider search than was asked, stated as if bounded.
pub fn names_unresolved_time(folded: &str) -> bool {
    UNRESOLVED_TIME.is_match(folded)
}

/// The start of a local day. A midnight that happens twice is the first one, and one skipped by a
/// clock change is read with the offset in force before it.
fn midnight(day: NaiveDate, tz: Tz) -> DateTime<Utc> {
    let local = day.and_time(NaiveTime::MIN);
    let placed = tz.from_local_datetime(&local).earliest();
    placed.map_or_else(
        || {
            let before = tz.offset_from_utc_datetime(&(local - Days::new(1)));
            (local - before.fix()).and_utc()
        },
        |placed| placed.with_timezone(&Utc),
    )
}

/// The span `text` names, or `None` when it names none.
///
/// A span that would end before it starts ("desde 25/12" asked in September with the year spelled
/// out) is `None`, so no caller searches an empty or inverted range.
pub fn parse_span(text: &str, now: DateTime<Utc>, tz: Tz) -> Option<Span> {
    let folded = fold(text);
    let found = best(&folded, now.with_timezone(&tz).date_naive())?;
    let LocalDays {
        first,
        mut after,
        mut label,
    } = found.days;
    if after.is_some() && opened(&found.text) {
        after = None;
        label = format!("since:{label}");
    }
    let start = midnight(first, tz);
    let end = after.map_or(now, |day| midnight(day, tz));
    (start < end).then_some(Span { start, end, label })
}

// --- the rest of the sentence ---
//
// A route that reads "about what" out of a question needs the time taken out of it first: "o que
// ela disse sobre o deploy semana passada" is about the deploy.

/// A question with every time phrase blanked out, and the span it named.
///
/// Blanked with spaces rather than removed, so what a route matches in `folded` can be cut out of
/// `typed` ([`Cut::as_typed`]), which keeps the accents and capitals it was written with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    /// Folded (see [`fold`]) and blanked: what a route matches its shapes on.
    pub folded: String,
    /// As typed, blanked the same way, with as many characters as `folded`. The folded text
    /// instead when folding changed the length, which nothing typed on a keyboard does.
    pub typed: String,
    /// `None` when the question named no time.
    pub span: Option<Span>,
}

impl Cut {
    /// The typed words behind a byte range of `folded`.
    pub fn as_typed(&self, folded: Range<usize>) -> &str {
        let skipped = pytext::len(&self.folded[..folded.start]);
        let taken = pytext::len(&self.folded[folded]);
        let start = pytext::head(&self.typed, skipped).len();
        pytext::head(&self.typed[start..], taken)
    }
}

/// `text` with a space for every character within `phrases`, which count characters.
fn blank(text: &str, phrases: &[Range<usize>]) -> String {
    let within = |index| phrases.iter().any(|phrase| phrase.contains(&index));
    let blanked = |(index, c)| if within(index) { ' ' } else { c };
    text.chars().enumerate().map(blanked).collect()
}

/// `text` with its time taken out, or `None` when that time is unreadable.
///
/// `None` for a question that names a range or two spans, which [`parse_span`] refuses, and for one
/// that names a day no rule can read ("de segunda a quarta", "on monday"): a route that dropped it
/// would answer about all of history under words that read as if bounded.
pub fn cut_span(text: &str, now: DateTime<Utc>, tz: Tz) -> Option<Cut> {
    let typed = pytext::collapse(text);
    let folded = fold(&typed);
    let characters = |bytes: Range<usize>| {
        pytext::len(&folded[..bytes.start])..pytext::len(&folded[..bytes.end])
    };
    let phrases: Vec<_> = span_phrases(&folded, now.with_timezone(&tz).date_naive())
        .into_iter()
        .map(characters)
        .collect();
    let span = parse_span(&typed, now, tz);
    if !phrases.is_empty() && span.is_none() {
        return None;
    }
    let blanked = blank(&folded, &phrases);
    if names_unresolved_time(&blanked) {
        return None;
    }
    let same_length = pytext::len(&folded) == pytext::len(&typed);
    let source = if same_length { &typed } else { &folded };
    Some(Cut {
        typed: blank(source, &phrases),
        folded: blanked,
        span,
    })
}

/// A span cut out of "sobre o deploy da semana passada" leaves "o deploy da", and one cut out of
/// "about X in the last 3 days" leaves "X in the". An article goes only with the link before it, so
/// "o plano a" keeps its "a".
static TRAILING_LINK: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?i)\s+(?:de|da|do|na|no|em|in|on|at|from|during|durante|this|last|of)(?:\s+(?:the|o|a|os|as))?$",
    )
});

/// A topic cut from a [`Cut`], without the words a removed span left behind.
pub fn cut_topic(typed: &str) -> String {
    let collapsed = pytext::collapse(typed);
    let mut topic = collapsed.trim_matches([' ', '?', '.', '!', ',']);
    loop {
        let trimmed = pytext::strip(TRAILING_LINK.before_match(topic));
        if trimmed == topic {
            return topic.to_owned();
        }
        topic = trimmed;
    }
}
