//! A feature request written as a message, and the routes that outrank it.
//!
//! Only six explicit forms count, at the start of the message. There is no bare-noun or imperative
//! marker, so "qual foi a sugestão do João?" and "you should be able to tell me X" are questions, as
//! they always were.
//!
//! A match is never stored. It is proposed, and only when no other route claims the message or the
//! words after the form ([`route_claiming`]): "sugestão: me diga o preço do BTC" is a price
//! question. The surface shows the proposal with [Record suggestion] and [No, answer it].
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{
    alert_intent::alert_intent,
    catchup::catch_up_request,
    egress::ISO_4217_CODES,
    feature_request_news::clip,
    language::Language,
    routing::{
        decision_question, explicit_web_search, fact_intent, indexing_request, market_follow_up,
        market_question, mcp_change_request, obligation_question, self_description_question,
        time_question,
    },
    routing_crypto::crypto_route,
    said_by::said_by_request,
    self_description::typed_command,
    wording::say,
};
use crate::{domain::identity::PersonRef, pyregex::Pattern, pytext};

/// How much of the suggestion the proposal quotes back.
pub const PROPOSAL_QUOTE_CHARS: usize = 300;

/// One explicit way to start a suggestion.
pub struct SuggestionForm {
    pub name: &'static str,
    pattern: Pattern,
    pub language: Language,
    /// Whether the form only announces a suggestion ("sugestão: ..."); what is stored is then the
    /// words after it. A form that is part of the sentence ("it would be nice if you could show X")
    /// is stored whole, since "show X" alone no longer says what was asked.
    pub labels: bool,
}

/// Accents optional, as people type them on phones; the words themselves fixed.
pub static SUGGESTION_FORMS: LazyLock<[SuggestionForm; 6]> = LazyLock::new(|| {
    let form = |name, pattern: &str, language, labels| SuggestionForm {
        name,
        pattern: Pattern::new(&format!(r"(?i)\A(?:{pattern})")),
        language,
        labels,
    };
    let (en, pt) = (Language::English, Language::Portuguese);
    [
        form(
            "tenho uma sugestão",
            r"tenho\s+uma\s+sugest[aã]o\b",
            pt,
            true,
        ),
        form("sugestão:", r"sugest[aã]o\s*:", pt, true),
        form(
            "seria legal se você",
            r"seria\s+legal\s+se\s+voc[eê]\b",
            pt,
            false,
        ),
        form(
            "I have a feature request",
            r"i\s+have\s+a\s+feature\s+request\b",
            en,
            true,
        ),
        form("feature request:", r"feature\s+request\s*:", en, true),
        form(
            "it would be nice if you could",
            r"it\s+would\s+be\s+nice\s+if\s+you\s+could\b",
            en,
            false,
        ),
    ]
});

static LEADING_MENTION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\A\s*(?:<@[!&]?\d+>[\s,:;]*)+"));
static SEPARATOR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\A[\s:;,.!\-–—]+"));
static WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\w"));

/// A message that starts with an explicit suggestion form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionIntent {
    /// The [`SuggestionForm`]'s name.
    pub form: &'static str,
    pub language: Language,
    /// What would be stored.
    pub text: String,
    /// What follows the form, which the other routes are asked about.
    pub remainder: String,
}

/// The suggestion the message starts with. `None` also for a form with nothing after it: "tenho uma
/// sugestão" alone has no suggestion in it to record.
pub fn suggestion_intent(text: &str) -> Option<SuggestionIntent> {
    let message = pytext::strip(after(&LEADING_MENTION, text));
    let (form, rest) = SUGGESTION_FORMS.iter().find_map(|form| {
        let end = form.pattern.captures(message)?.end();
        Some((form, &message[end..]))
    })?;
    let remainder = pytext::strip(after(&SEPARATOR, rest));
    if !WORD.is_match(remainder) {
        return None;
    }
    Some(SuggestionIntent {
        form: form.name,
        language: form.language,
        text: if form.labels { remainder } else { message }.to_owned(),
        remainder: remainder.to_owned(),
    })
}

/// `text` without what `opening` matches at its start.
fn after<'a>(opening: &Pattern, text: &'a str) -> &'a str {
    let end = opening.captures(text).map_or(0, |found| found.end());
    &text[end..]
}

// --- the routes that outrank a suggestion ---------------------------------

/// A message as the routes read it. `previous` is the asker's own earlier questions, oldest first.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    pub text: &'a str,
    pub previous: &'a [String],
    /// With `tz`, only bounds the periods said-by and decisions read; whether they match does not
    /// depend on them.
    pub now: DateTime<Utc>,
    pub tz: Tz,
}

type Claim = fn(&Asked) -> bool;

/// Every lexical route a message can take instead of the default corpus answer, in the order the
/// pipeline tries them. A new route is added here, and `suggestion_intent`'s tests hold one case per
/// row, so a suggestion can never win over something the assistant can actually do.
pub const ROUTE_CLAIMS: [(&str, Claim); 14] = [
    ("fact", |a| fact_intent(a.text).is_some()),
    ("indexing", |a| indexing_request(a.text)),
    ("typed_command", |a| typed_command(a.text).is_some()),
    ("alert", |a| alert_intent(a.text, a.previous).is_some()),
    ("catch_up", |a| catch_up_request(a.text).is_some()),
    ("said_by", |a| {
        said_by_request(a.text, a.now, a.tz).is_some()
    }),
    ("self_description", |a| self_description_question(a.text)),
    ("obligations", |a| obligation_question(a.text).is_some()),
    ("decisions", |a| {
        decision_question(a.text, a.now, a.tz).is_some()
    }),
    ("mcp_change", |a| mcp_change_request(a.text)),
    ("market", |a| {
        let codes: Vec<_> = ISO_4217_CODES.iter().copied().collect();
        market_question(a.text, &codes).is_some()
            || market_follow_up(a.text, a.previous, &codes).is_some()
    }),
    ("time", |a| time_question(a.text)),
    ("crypto", |a| crypto_route(a.text, a.previous).is_some()),
    ("web_search", |a| explicit_web_search(a.text)),
];

/// The route that would answer the message instead of the corpus.
pub fn route_claiming(asked: &Asked) -> Option<&'static str> {
    let mut routes = ROUTE_CLAIMS.iter();
    routes.find_map(|(name, claims)| claims(asked).then_some(*name))
}

// --- the proposal ---------------------------------------------------------

/// What [Record suggestion] would store, for the asker to confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionProposal {
    pub person: PersonRef,
    pub text: String,
    pub language: Language,
    /// The [`SuggestionForm`]'s name.
    pub form: &'static str,
}

/// The proposal, quoting the suggestion back on one line.
pub fn proposal_text(text: &str, language: Language) -> String {
    let quote = clip(text, PROPOSAL_QUOTE_CHARS);
    say!(
        language,
        "That sounds like a feature request:\n> {quote}\n\
         Shall I record it for the team? They will see your text and your name. Or I can answer it \
         as a question.",
        "Isso parece uma sugestão:\n> {quote}\n\
         Quer que eu registre para a equipe? Ela vai ver o seu texto e o seu nome. Ou posso \
         responder como uma pergunta.",
    )
}
