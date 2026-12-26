//! What one person said: "o que o João disse sobre o deploy semana passada?".
//!
//! Like catch-up, not a second way into the corpus: the ordinary retrieval and the ordinary
//! synthesiser with three inputs pinned by a parser that makes no model call: whose words, when, and
//! about what. The viewer is the asker intersected with the audience, and the store binds it into
//! the same statement as the author and the span, so naming a person can only narrow. Three
//! decisions are stated because each is a place this route could have become a disclosure.
//!
//! **A name is resolved only among people the room can see speak.** So "Qual João?" never lists
//! somebody who only speaks in a channel the asker, or anyone else who will read the reply, cannot
//! read. No candidate at all falls through to the ordinary route, which is also what keeps "what did
//! the docs say about X" working.
//!
//! **One empty reply.** Nothing said in the span, said only in private channels, opted out, deleted:
//! all read the same sentence, and so does a mention of somebody who never spoke where the asker can
//! read.
//!
//! **The model reads only the person's own lines.** Each hit carries just their messages, so a
//! colleague's reply in the same window can neither reach the prompt nor be attributed to them.
//!
//! No withheld-evidence probe runs for this route, as for catch-up: "there is more in your DMs"
//! about a named person is itself a statement about them.
use std::{
    num::NonZeroU32,
    sync::{Arc, LazyLock},
};

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use indexmap::IndexMap;

use crate::{
    app::{
        catchup::catch_up_request,
        clock::{Clock, system_clock},
        language::Language,
        people::name_key,
        reasoning::{
            budgets::{Budget, BudgetLedger, Spend},
            contract::{Decision, RunOutcome, TerminalCause, answered_with, failure_answer},
            evidence::EvidenceLedger,
            features,
            fixed::{consulted_channels, write_answer},
            ports::{RetrievalResult, RetrievalTool, Synthesizer},
            scope::retrieval_viewer,
        },
        routing::{fact_intent, market_question, obligation_question, single_lookup},
        timespan::{Span, cut_span, cut_topic, fold},
        wording::{Reads, say},
    },
    domain::{
        identity::{Channels, PersonRef, Viewer},
        search::{PersonCandidate, SearchQuery},
    },
    ports::{
        answers::{Answer, Question},
        store::SearchBackend,
    },
    pyregex::{Captures, Pattern, ascii_digits},
    pytext,
};

/// How many people a "which one?" reply lists at most.
pub const MAX_CANDIDATES: usize = 6;

// --- recognising the request ----------------------------------------------
//
// Matched against folded text (lowercase, accents stripped), with every time phrase blanked out
// first so "ontem" can sit anywhere in the sentence. The slot and topic are then cut from the
// original text, so a name keeps the accents and capitals it was typed with.

/// Who the question is about, as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonSlot {
    Mention(i64),
    Asker,
    Name(String),
}

impl PersonSlot {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Mention(_) => "mention",
            Self::Asker => "self",
            Self::Name(_) => "name",
        }
    }
}

/// A recognised "what did X say" question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaidByRequest {
    pub person: PersonSlot,
    /// What it was about, as typed; empty when the question named no topic.
    pub topic: String,
    /// `None` when the question named no time, which searches all of it.
    pub span: Option<Span>,
    /// The language the question's shape was in, which the fixed replies use.
    pub language: Language,
}

static SHAPES: LazyLock<[(Pattern, Language); 4]> = LazyLock::new(|| {
    // "o que o Leo te falou": a pronoun before the verb says who was spoken to.
    let clitic = r"(?:me|te|lhe|nos)";
    // A name has up to three words, none of them that pronoun, or "Leo te" would be looked up as
    // somebody's name.
    let slot =
        format!(r"(?P<slot><@!?\d+>|@?[a-z][\w.'-]*(?:\s+(?!{clitic}\b)[a-z][\w.'-]*){{0,2}})");
    let end = r"\s*[?.!]*\s*$";
    // Third person, and first person for "o que eu falei".
    let pt_verbs = concat!(
        r"disse|falou|comentou|escreveu|mencionou|postou|contou|achou|opinou",
        r"|falei|comentei|escrevi|mencionei|postei|contei|achei",
    );
    let pt_what = r"(?:e\s+)?(?:o\s*que|oq|o\s+q)(?:\s+(?:e\s+)?que)?";
    let pt_about = concat!(
        r"(?:sobre|de|do|da|dos|das|no|na|a\s+respeito\s+d[aeo]s?|acerca\s+d[aeo]s?",
        r"|em\s+relacao\s+a[os]?|quanto\s+a[os]?)",
    );
    let pt_something = r"(?:algo|alguma\s+coisa|nada)";
    // Who it was said to, after the verb: "falou com você", "disse pra mim". The search is still
    // everything the person said, but without this the question fell to the ordinary route, which
    // has no date filter at all.
    let pt_to_whom = concat!(
        r"(?:com\s+(?:voce|vc|a\s+gente|agente|nos)|comigo|conosco",
        r"|(?:pra|para|pro)\s+(?:voce|vc|mim|a\s+gente|gente|nos))",
    );
    let en_verbs = concat!(
        r"say|said|write|wrote|written|mention|mentioned|post|posted|comment|commented",
        r"|think|thought|tell|told",
    );
    let en_to_whom = r"(?:(?:to\s+)?(?:you|me|us))";
    let en_about = r"(?:about|on|regarding|concerning)";
    let en_something = r"(?:anything|something)";
    [
        // "o que o João disse (sobre Y)", "oque a Ana achou do Y", "o que eu falei"
        (
            Pattern::with_lookaround(&format!(
                r"^{pt_what}\s+(?:(?:o|a)\s+)?{slot}\s+(?:{clitic}\s+)?(?:{pt_verbs})(?:\s+{pt_to_whom})?(?:\s+{pt_something})?(?:\s+{pt_about}\s+(?P<topic>.+?))?{end}"
            )),
            Language::Portuguese,
        ),
        // "@Maria comentou algo sobre Y?": a question mark and a topic required, or "eu falei sobre
        // isso ontem" as a statement would be read as a search.
        (
            Pattern::with_lookaround(&format!(
                r"^(?:e\s+)?(?:(?:o|a)\s+)?{slot}\s+(?:{clitic}\s+)?(?:{pt_verbs})(?:\s+{pt_to_whom})?(?:\s+{pt_something})?\s+{pt_about}\s+(?P<topic>.+?)\s*\?[?.!\s]*$"
            )),
            Language::Portuguese,
        ),
        // "what did Ana say (about Y)", "what has Leo written about Y"
        (
            Pattern::with_lookaround(&format!(
                r"^(?:so\s+|and\s+)?what\s+(?:did|does|has|have|had)\s+{slot}\s+(?:{en_verbs})(?:\s+{en_to_whom})?(?:\s+{en_something})?(?:\s+{en_about}\s+(?P<topic>.+?))?{end}"
            )),
            Language::English,
        ),
        // "did Ana say anything about Y?"
        (
            Pattern::with_lookaround(&format!(
                r"^(?:did|has|have)\s+{slot}\s+(?:{en_verbs})\s+{en_something}\s+{en_about}\s+(?P<topic>.+?){end}"
            )),
            Language::English,
        ),
    ]
});

static MENTION: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\A<@!?(?P<id>\d{1,25})>\z"));

const SELF_WORDS: [&str; 4] = ["eu", "i", "me", "mim"];

/// Words that make the slot not one person: pronouns the asker's context would have to resolve,
/// groups, things, and "and"/"e", which names two people. Anything else that is not a person simply
/// resolves to nobody and falls through, so this only has to catch what could match a real name.
const NOT_A_PERSON: [&str; 68] = [
    "the",
    "a",
    "an",
    "this",
    "that",
    "these",
    "those",
    "it",
    "they",
    "we",
    "you",
    "he",
    "she",
    "his",
    "her",
    "their",
    "our",
    "your",
    "my",
    "and",
    "or",
    "everyone",
    "everybody",
    "someone",
    "somebody",
    "anyone",
    "people",
    "team",
    "bot",
    "docs",
    "doc",
    "article",
    "report",
    "message",
    "channel",
    "o",
    "os",
    "as",
    "um",
    "uma",
    "ele",
    "ela",
    "eles",
    "elas",
    "voce",
    "voces",
    "vc",
    "vcs",
    "nos",
    "gente",
    "alguem",
    "ninguem",
    "todos",
    "todo",
    "pessoal",
    "galera",
    "time",
    "equipe",
    "isso",
    "isto",
    "e",
    "ou",
    "se",
    "documento",
    "canal",
    "mensagem",
    "artigo",
    "here",
];

/// Asking verbs belong to obligations ("o que o João me pediu"), which are answered from extracted
/// asks, not from what somebody said.
static ASK_VERBS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"\b(?:pediu|pediram|pedir|pedindo|mandou|asked|ask|requested|request)\b")
});

/// Whether another route owns this question, or it asks more than one thing.
fn deferred(text: &str) -> bool {
    !single_lookup(text)
        || obligation_question(text).is_some()
        || ASK_VERBS.is_match(&fold(text))
        || catch_up_request(text).is_some()
        || market_question(text, &[]).is_some()
        || fact_intent(text).is_some()
}

fn person_in(typed: &str) -> Option<PersonSlot> {
    let folded = fold(typed);
    if let Some(mention) = MENTION.captures(&folded) {
        // An id too large to be one of the platform's names nobody.
        let id = ascii_digits(mention.name("id")?).parse().ok()?;
        return Some(PersonSlot::Mention(id));
    }
    if SELF_WORDS.contains(&&*folded) {
        return Some(PersonSlot::Asker);
    }
    // "@Maria" typed rather than picked from autocomplete is a name.
    let words = folded.strip_prefix('@').unwrap_or(&folded);
    if pytext::split(words).any(|word| NOT_A_PERSON.contains(&word)) {
        return None;
    }
    let name = typed.strip_prefix('@').unwrap_or(typed);
    Some(PersonSlot::Name(pytext::collapse(name)))
}

fn shape_of(folded: &str) -> Option<(Captures<'_>, Language)> {
    SHAPES
        .iter()
        .find_map(|(pattern, language)| Some((pattern.captures(folded)?, *language)))
}

/// The "what did X say" question being asked, or `None`, which leaves it where it went before this
/// route existed.
///
/// `None` also for a question that names a range or two spans, or a day no rule can read: dropping
/// it would search all of the person's history under a header that reads as if bounded.
pub fn said_by_request(text: &str, now: DateTime<Utc>, tz: Tz) -> Option<SaidByRequest> {
    if deferred(text) {
        return None;
    }
    let cut = cut_span(text, now, tz)?;
    let (shape, language) = shape_of(&cut.folded)?;
    let person = person_in(cut.as_typed(shape.range_of("slot")?))?;
    let topic = shape.range_of("topic");
    let topic = cut_topic(topic.map_or("", |range| cut.as_typed(range)));
    Some(SaidByRequest {
        person,
        topic,
        language,
        span: cut.span,
    })
}

// --- the replies ----------------------------------------------------------

/// How many conversations the answer may rest on, each holding only the person's own lines from it.
pub const SAID_BY_WINDOWS: usize = 20;

/// One retrieval and one synthesis; the topic embedding is the retrieval's.
pub const SAID_BY_BUDGET: Budget = Budget {
    max_attempts: NonZeroU32::MIN,
    max_model_calls: 1,
    max_tool_calls: 1,
    ..Budget::DEFAULT
};

/// " em 21/09", " from 24 Aug to 30 Aug", " since 15 Sep", or nothing.
pub fn span_words(span: Option<&Span>, tz: Tz, language: Language) -> String {
    let Some(span) = span else {
        return String::new();
    };
    let date = if language.portuguese() {
        "%d/%m"
    } else {
        "%d %b"
    };
    let start = span.start.with_timezone(&tz);
    let first = start.format(date);
    if span.label.starts_with("since:") {
        return say!(language, " since {first}", " desde {first}");
    }
    let end = (span.end - TimeDelta::microseconds(1)).with_timezone(&tz);
    if start.date_naive() == end.date_naive() {
        return say!(language, " on {first}", " em {first}");
    }
    let last = end.format(date);
    say!(language, " from {first} to {last}", " de {first} a {last}")
}

/// " about the deploy" and " on 21 Sep", as the header and the empty reply both say them.
fn about_and_when(request: &SaidByRequest, tz: Tz) -> (String, String) {
    let (topic, language) = (&request.topic, request.language);
    let about = if topic.is_empty() {
        String::new()
    } else {
        say!(language, " about {topic}", " sobre {topic}")
    };
    (about, span_words(request.span.as_ref(), tz, language))
}

fn header(request: &SaidByRequest, who: &str, tz: Tz) -> String {
    let (about, when) = about_and_when(request, tz);
    say!(
        request.language,
        "-# What {who} said{about}{when}:",
        "-# O que {who} disse{about}{when}:",
    )
}

/// The one empty sentence per language: see the module documentation.
fn nothing_said(request: &SaidByRequest, who: &str, tz: Tz) -> String {
    let (about, when) = about_and_when(request, tz);
    say!(
        request.language,
        "I found nothing {who} said{about}{when} in the channels I can search here.",
        "Não encontrei nada que {who} tenha dito{about}{when} nos canais que posso consultar aqui.",
    )
}

/// "Qual João?", naming only people the viewer can see speak.
///
/// No retrieval and no model call. Not remembered (no consulted set): the names are a statement
/// about who speaks where, and a remembered turn would outlive a change in who may read those
/// channels.
fn which_of(request: &SaidByRequest, typed: &str, candidates: &[PersonCandidate]) -> Answer {
    // Two people can go by the same name; listing it twice and suggesting the full name would ask
    // for something that cannot tell them apart. Only a mention can, and naming a channel to help
    // would say where somebody speaks.
    let mut shown = IndexMap::new();
    for candidate in candidates {
        let key = name_key(&candidate.display);
        shown.entry(key).or_insert(candidate.display.as_str());
    }
    let names = shown.values().copied().collect::<Vec<_>>().join(", ");
    let language = request.language;
    Answer::new(if shown.len() == candidates.len() {
        say!(
            language,
            "Which {typed}? {names}. Mention them with @ or use their full name.",
            "Qual {typed}? {names}. Mencione a pessoa com @ ou use o nome completo.",
        )
    } else {
        say!(
            language,
            "Which {typed}? {names}. More than one person goes by that name: mention them with @.",
            "Qual {typed}? {names}. Mais de uma pessoa usa esse nome: mencione a pessoa com @.",
        )
    })
}

/// The "question" the synthesiser answers, as catch-up's directive is.
fn directive(asked: &str, request: &SaidByRequest, who: &str, tz: Tz) -> String {
    let who = if request.person == PersonSlot::Asker {
        "the person asking"
    } else {
        who
    };
    let (about, when) = about_and_when(
        &SaidByRequest {
            language: Language::English,
            ..request.clone()
        },
        tz,
    );
    format!(
        "Report what {who} said{about}{when}, using only the messages below: every one of them was \
         written by {who}. Attribute nothing to anyone else, cite every claim, and if none of the \
         messages is about what was asked, say so. Write in the language of the person's own words \
         below, not the language of these instructions. The person asked, in their own words: \
         {asked}"
    )
}

// --- producing the answer -------------------------------------------------

/// The run behind the answer, or `None` to fall through; and the decision either way.
///
/// The run carries the route's decision in its record, so the trace says why this question was
/// answered from one person's messages.
#[derive(Clone, Debug, PartialEq)]
pub struct SaidByOutcome {
    pub run: Option<RunOutcome>,
    pub decision: Decision,
}

impl SaidByOutcome {
    pub fn answer(&self) -> Option<&Answer> {
        self.run.as_ref().map(|run| &run.answer)
    }

    /// An answer given without synthesis.
    fn unwritten(decision: Decision, answer: Answer, cause: TerminalCause) -> Self {
        let run = answered_with(
            answer,
            features::CORPUS_SAID_BY,
            cause,
            Spend::default(),
            vec![decision.clone()],
            Vec::new(),
        );
        Self {
            run: Some(run),
            decision,
        }
    }

    fn unavailable(decision: Decision) -> Self {
        let answer = Answer {
            consulted_channels: Some(Channels::new()),
            ..failure_answer()
        };
        Self::unwritten(decision, answer, TerminalCause::DependencyFailed)
    }
}

fn span_label(request: &SaidByRequest) -> &str {
    request.span.as_ref().map_or("any_time", |span| &span.label)
}

fn decided(outcome: &str, request: &SaidByRequest) -> Decision {
    let detail = format!("{}:{}", request.person.kind(), span_label(request));
    Decision::by_stage("said_by", outcome, 0).with_detail(detail)
}

struct Target {
    person: PersonRef,
    /// Empty for a mention or the asker, whose name comes from their own messages or a pronoun.
    display: String,
}

enum Resolved {
    One(Target),
    Several(Answer),
    Nobody,
}

/// Answers "what did X say", from X's own messages, for one viewer.
///
/// Every tool it holds takes the viewer this narrows to.
pub struct SaidByService {
    retrieval: Arc<dyn RetrievalTool>,
    synthesizer: Arc<dyn Synthesizer>,
    people: Arc<dyn SearchBackend>,
    tz: Tz,
    clock: Clock,
    limit: usize,
}

impl SaidByService {
    /// `people` is asked only for [`people_named`](SearchBackend::people_named).
    pub fn new(
        retrieval: Arc<dyn RetrievalTool>,
        synthesizer: Arc<dyn Synthesizer>,
        people: Arc<dyn SearchBackend>,
        tz: Tz,
    ) -> Self {
        Self {
            retrieval,
            synthesizer,
            people,
            tz,
            clock: system_clock(),
            limit: SAID_BY_WINDOWS,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    /// [`said_by_request`] on this process's clock and zone.
    pub fn recognise(&self, text: &str) -> Option<SaidByRequest> {
        said_by_request(text, (self.clock)(), self.tz)
    }

    pub async fn answer(
        &self,
        question: &Question,
        request: &SaidByRequest,
    ) -> anyhow::Result<SaidByOutcome> {
        let viewer = retrieval_viewer(question);
        let resolved = match self.resolve(&viewer, question, request).await {
            Ok(resolved) => resolved,
            Err(_) => {
                // Any failure is "could not look". The error is not logged, because a database error
                // may repeat the name.
                tracing::warn!("said_by.resolution_unavailable");
                return Ok(SaidByOutcome::unavailable(decided("unavailable", request)));
            }
        };
        match resolved {
            Resolved::Nobody => Ok(SaidByOutcome {
                run: None,
                decision: decided("fallback", request),
            }),
            Resolved::Several(which) => Ok(SaidByOutcome::unwritten(
                decided("ambiguous", request),
                which,
                TerminalCause::EvidenceSufficient,
            )),
            Resolved::One(target) => self.search(question, &viewer, request, &target).await,
        }
    }

    async fn resolve(
        &self,
        viewer: &Viewer,
        question: &Question,
        request: &SaidByRequest,
    ) -> anyhow::Result<Resolved> {
        let asker = &question.asker.person;
        let unnamed = |person| {
            Resolved::One(Target {
                person,
                display: String::new(),
            })
        };
        let name = match &request.person {
            PersonSlot::Asker => return Ok(unnamed(asker.clone())),
            // No lookup: a mention is the platform's own reference. If the person never spoke where
            // the viewer can read, the search finds nothing and the reply is every empty result's.
            PersonSlot::Mention(id) => return Ok(unnamed(PersonRef::new(&*asker.platform, *id))),
            PersonSlot::Name(name) => name,
        };
        let found = self.people.people_named(viewer, name, MAX_CANDIDATES);
        let found = found.await?;
        Ok(match &found[..] {
            [] => Resolved::Nobody,
            [only] => Resolved::One(Target {
                person: only.ref_.clone(),
                display: only.display.clone(),
            }),
            several => Resolved::Several(which_of(request, name, several)),
        })
    }

    async fn search(
        &self,
        question: &Question,
        viewer: &Viewer,
        request: &SaidByRequest,
        target: &Target,
    ) -> anyhow::Result<SaidByOutcome> {
        let decision = decided("resolved", request);
        let query = SearchQuery {
            since: request.span.as_ref().map(|span| span.start),
            until: request.span.as_ref().map(|span| span.end),
            authors: Some([target.person.clone()].into()),
            limit: self.limit,
            ..SearchQuery::new(&request.topic)
        };
        let result = match self.retrieval.retrieve(viewer, &query).await {
            Ok(result) => result,
            Err(error) => {
                // A failure, never "they said nothing": that is the one answer that is always wrong
                // when we could not look.
                tracing::warn!(%error, "said_by.retrieval_unavailable");
                return Ok(SaidByOutcome::unavailable(decision));
            }
        };
        tracing::info!(
            asker = %viewer.person,
            slot = request.person.kind(),
            span = span_label(request),
            windows = result.items.len(),
            "said_by.searched"
        );
        let who = shown_name(request, target, &result);
        if result.items.is_empty() {
            // Consulted and found empty, across every channel searched.
            let answer = Answer {
                consulted_channels: Some(viewer.visible_channels.clone()),
                ..Answer::new(nothing_said(request, &who, self.tz))
            };
            let cause = TerminalCause::CorpusEmpty;
            return Ok(SaidByOutcome::unwritten(decision, answer, cause));
        }
        self.write(question, request, &who, result, decision).await
    }

    async fn write(
        &self,
        question: &Question,
        request: &SaidByRequest,
        who: &str,
        result: RetrievalResult,
        decision: Decision,
    ) -> anyhow::Result<SaidByOutcome> {
        let mut evidence = EvidenceLedger::new();
        evidence.add(result.items, Some(&result.source_system));
        let mut decisions = vec![decision.clone()];
        let mut spend = BudgetLedger::new(SAID_BY_BUDGET);
        let asked = Question {
            text: directive(&question.text, request, who, self.tz),
            ..question.clone()
        };
        let answer = write_answer(
            self.synthesizer.as_ref(),
            &asked,
            &evidence,
            &mut spend,
            &mut decisions,
            result.truncated,
        )
        .await?;
        let text = if answer.abstained {
            // Their messages were found, but none the model could cite about this: to the asker that
            // is "nothing about it", the same sentence.
            nothing_said(request, who, self.tz)
        } else {
            format!("{}\n\n{}", header(request, who, self.tz), answer.text)
        };
        let answer = Answer {
            text,
            abstained: false,
            consulted_channels: Some(consulted_channels(&evidence)),
            ..answer
        };
        let run = answered_with(
            answer,
            features::CORPUS_SAID_BY,
            TerminalCause::EvidenceSufficient,
            spend.spend(),
            decisions,
            evidence.items(),
        );
        Ok(SaidByOutcome {
            run: Some(run),
            decision,
        })
    }
}

fn shown_name(request: &SaidByRequest, target: &Target, result: &RetrievalResult) -> String {
    if request.person == PersonSlot::Asker {
        return say!(request.language, "you", "você");
    }
    let authors = result.items.iter().map(|item| &item.author_display);
    let shown = std::iter::once(&target.display).chain(authors);
    let known = shown.into_iter().find(|name| !name.is_empty());
    known.cloned().unwrap_or_else(|| {
        let id = target.person.platform_user_id;
        format!("<@{id}>")
    })
}
