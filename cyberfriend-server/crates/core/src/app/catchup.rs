//! Catch-up summaries: an answer over a period of one channel.
//!
//! A summary is not a second way into the corpus. It is the ordinary answer path with two inputs
//! pinned: the viewer is narrowed to one channel, and the query carries a time range. The retrieval,
//! the fence, the synthesiser and the citation resolution are the ones every answer uses. Three
//! decisions are stated because each is a place a summary could have become a disclosure.
//!
//! **The channel bound is applied by narrowing the viewer.** `SearchQuery::channels` is a preference
//! a backend may ignore, so what constrains the scan is the viewer: the asker, intersected with the
//! audience, intersected with the one channel asked about. That can only narrow access.
//!
//! **The channel is resolved by looking it up in what the viewer may read.** Nothing asks whether a
//! channel exists. An id outside the viewer's set gets one refusal, the same for a channel never
//! created, not indexed, not readable by the asker, or not readable by the room.
//!
//! **There are no read receipts, so the period is stated or defaulted.** Guessing from somebody's
//! last message would tell a lurker they missed a month. The reply always says what it covered.
use std::{
    num::NonZeroU32,
    sync::{Arc, LazyLock},
};

use chrono::{DateTime, Utc};

use crate::{
    app::{
        clock::{Clock, system_clock},
        periods::{padded, portuguese_period},
        reasoning::{
            budgets::{Budget, BudgetLedger, Spend},
            contract::{Decision, RunOutcome, TerminalCause, answered_with, failure_answer},
            evidence::EvidenceLedger,
            features,
            fixed::{consulted_channels, write_answer},
            ports::{RetrievalResult, RetrievalTool, Synthesizer},
            scope::retrieval_viewer,
        },
        routing::{Period, market_question, named_period, obligation_question},
    },
    domain::{
        identity::{ChannelRef, Channels, Viewer},
        search::SearchQuery,
    },
    ports::answers::{Answer, Question},
    pyregex::{Pattern, ascii_digits},
};

// --- recognising the request ----------------------------------------------
//
// Lexical, like the rest of `routing`: a model call here would be paid on every question to find the
// few that are catch-ups.
//
// The phrases are split by how much they mean on their own. "what did I miss" is a catch-up whatever
// else the sentence says, so it may default to the channel it was asked in. "summarise" and "o que
// rolou" only mean this when a channel is named beside them; without that guard, "summarise the
// decision about pricing" stops being a search.

/// Catch-up on their own.
const CATCH_UP_TERMS: [&str; 19] = [
    "what did i miss",
    "what have i missed",
    "what did we miss",
    "what i missed",
    "catch me up",
    "bring me up to speed",
    "get me up to speed",
    "o que eu perdi",
    "o que perdi",
    "o que que eu perdi",
    "o que e que eu perdi",
    "o que é que eu perdi",
    "me atualiza",
    "me atualize",
    "me poe a par",
    "me põe a par",
    "me poe em dia",
    "me põe em dia",
    "me coloca a par",
];

/// Catch-up only when a channel is named.
const CATCH_UP_WITH_CHANNEL_TERMS: [&str; 20] = [
    "catch up on",
    "catch-up on",
    "fill me in on",
    "what happened in",
    "what has happened in",
    "what's been happening in",
    "whats been happening in",
    "what's new in",
    "whats new in",
    "summarise",
    "summarize",
    "summary of",
    "recap",
    "resumo",
    "resuma",
    "resumir",
    "o que rolou",
    "o que aconteceu",
    "o que houve",
    "novidades",
];

/// A Discord channel mention. The id is not validated by its shape but by being found among the
/// channels the viewer may read.
static CHANNEL_MENTION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"<#!?(?P<id>\d{1,25})>"));

/// A channel typed as text rather than picked from Discord's list. It carries a name and no id, and
/// matching names is how a caller ends up naming a channel they cannot read and learning it exists.
static BARE_CHANNEL: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)(?:^|[^\w#])#[a-z0-9][a-z0-9_\-]{1,99}"));

/// Words that turn a named span into an open-ended one: "yesterday" is the day itself, "since
/// yesterday" runs up to now.
static SINCE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\b(?:since|desde|from|a partir de)\b"));

/// What a catch-up covers when nobody says: from the start of yesterday to now. The reply states it.
pub const DEFAULT_PERIOD: Period = Period::since(1);

/// What the words said about which channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskedChannel {
    /// None named: the channel the question was asked in.
    Unnamed,
    /// A bare "#name", which no channel can be looked up from.
    NameOnly,
    /// A mention's platform id. Not a [`ChannelRef`]: it becomes a channel only by being found in
    /// what the viewer may read, and that lookup is the permission check.
    Id(u128),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatchUpRequest {
    pub channel: AskedChannel,
    pub period: Period,
    /// Whether the asker named the period. `false` means [`DEFAULT_PERIOD`].
    pub period_named: bool,
}

/// The span a catch-up named, in English or Portuguese. A bounded span that "since" made open-ended
/// is widened.
pub fn catch_up_period(text: &str) -> Option<Period> {
    let period = named_period(text).or_else(|| portuguese_period(text))?;
    if period.days_wide.is_some() && SINCE.is_match(&padded(text)) {
        return Some(Period::since(period.days_back));
    }
    Some(period)
}

fn asked_channel(text: &str) -> AskedChannel {
    if let Some(mention) = CHANNEL_MENTION.captures(text) {
        let id = ascii_digits(mention.name("id").unwrap_or_default());
        return AskedChannel::Id(id.parse().expect("at most 25 digits"));
    }
    if BARE_CHANNEL.is_match(text) {
        AskedChannel::NameOnly
    } else {
        AskedChannel::Unnamed
    }
}

/// The catch-up being asked for, or `None`, which leaves the question on the retrieval path.
pub fn catch_up_request(text: &str) -> Option<CatchUpRequest> {
    if obligation_question(text).is_some() {
        // "catch me up on what's still open" is answered from rows by addressee; summarising a
        // channel would answer a different question.
        return None;
    }
    let channel = asked_channel(text);
    let named = channel != AskedChannel::Unnamed;
    let words = padded(text);
    let has_any = |terms: &[&str]| terms.iter().any(|term| words.contains(term));
    if !has_any(&CATCH_UP_TERMS) && !(named && has_any(&CATCH_UP_WITH_CHANNEL_TERMS)) {
        return None;
    }
    if !named && market_question(text, &[]).is_some() {
        // "what did I miss on bitcoin today" asks for a current figure, and the fallback would
        // summarise whichever room it was asked in. Naming a channel settles it the other way.
        return None;
    }
    let period = catch_up_period(text);
    Some(CatchUpRequest {
        channel,
        period: period.unwrap_or(DEFAULT_PERIOD),
        period_named: period.is_some(),
    })
}

// --- refusals -------------------------------------------------------------

/// One sentence for four different facts. A refusal that told "there is no such channel" from "you
/// may not read it" would answer, for any id somebody cared to try, whether a private channel
/// exists.
pub const CHANNEL_UNAVAILABLE: &str = "I can't catch you up on that channel here. I only \
     summarise channels I index, that you can read, and that everyone who can see this conversation \
     can read — and I won't say which of those it fails, or whether the channel exists at all.";

/// Said when nothing identified a channel at all, before any channel is looked up, so its wording
/// cannot vary with what exists.
pub const NAME_THE_CHANNEL: &str = "Tell me which channel to catch up on, and pick it from \
     Discord's channel list so it arrives as a link — like `what did I miss in #general`.";

pub const NO_SUMMARY: &str = "There was activity in that period, but I couldn't put together a \
     summary I'd stand behind. Ask me something specific about it and I'll look again.";

/// Said for an empty result, and carefully not "the channel was quiet": an empty result means
/// nothing *they* may read was said.
pub const QUIET_PERIOD: &str = "Nothing I can show you was said there in that period.";

// --- producing the summary ------------------------------------------------

/// How many conversation windows a summary may rest on. A prompt-size bound as much as a coverage
/// one; a day of one channel is usually fewer.
pub const CATCH_UP_WINDOWS: usize = 25;

/// One retrieval and one synthesis. There is no corrective round: rewriting the query cannot make a
/// quiet Tuesday busier.
pub const SUMMARY_BUDGET: Budget = Budget {
    max_attempts: NonZeroU32::MIN,
    max_model_calls: 2,
    max_tool_calls: 2,
    ..Budget::DEFAULT
};

type Bounds = (DateTime<Utc>, Option<DateTime<Utc>>);

fn stamp(moment: DateTime<Utc>) -> String {
    moment.format("%a %d %b %Y %H:%M UTC").to_string()
}

/// The "question" a summary is an answer to.
///
/// It goes through the same synthesiser as any answer, so the same system prompt applies. The
/// asker's own words ride along because they often narrow the summary usefully, and the synthesiser
/// neutralises the whole string.
fn directive(asked: &str, (since, until): Bounds) -> String {
    let since = stamp(since);
    let span = until.map_or_else(
        || format!("since {since}"),
        |until| format!("between {since} and {}", stamp(until)),
    );
    format!(
        "Summarise, for someone who was away, what was said in one chat channel {span}, as a \
         digest with these sections, leaving out any section the evidence gives nothing for: \
         Decisions (what was agreed, and by whom); Open questions (asked and not yet answered); \
         Requests (who asked whom for what); Other highlights (grouped by topic, not by message). \
         Do not invent activity and do not pad — if the evidence is thin, say only what it \
         supports. Write the whole digest, headings included, in the language of the person's own \
         words below, not the language of these instructions. The person asked, in their own \
         words: {asked}"
    )
}

/// Finds the asked-for channel among the ones `viewer` may read, or says the refusal instead.
///
/// `viewer` is already the asker narrowed by the audience, so nothing outside what both may read can
/// be named, or told from nothing at all.
pub fn resolve_channel(
    viewer: &Viewer,
    request: &CatchUpRequest,
    here: Option<&ChannelRef>,
) -> Result<ChannelRef, &'static str> {
    let is_wanted = |channel: &&ChannelRef| match request.channel {
        AskedChannel::Id(id) => u128::try_from(channel.platform_channel_id) == Ok(id),
        _ => here.is_some_and(|here| here.platform_channel_id == channel.platform_channel_id),
    };
    let is_named = match request.channel {
        AskedChannel::Id(_) => true,
        AskedChannel::NameOnly => false,
        AskedChannel::Unnamed => here.is_some(),
    };
    if !is_named {
        return Err(NAME_THE_CHANNEL);
    }
    let found = viewer.visible_channels.iter().find(is_wanted);
    found.cloned().ok_or(CHANNEL_UNAVAILABLE)
}

/// The line that says exactly what was covered.
///
/// Always present: a reader who has to infer the span from the contents cannot tell a quiet week
/// from a narrow window.
pub fn period_note(channel: &ChannelRef, (since, until): Bounds, named: bool) -> String {
    let since = stamp(since);
    let span = until.map_or_else(
        || format!("since {since}"),
        |until| format!("from {since} to {}", stamp(until)),
    );
    let id = channel.platform_channel_id;
    if named {
        format!("-# Catching you up on <#{id}> {span}.")
    } else {
        format!("-# No period given, so I used my default: <#{id}> {span}.")
    }
}

/// Summarises a period of one channel, for one viewer, with citations.
///
/// Holds a retrieval tool and a synthesiser and nothing else, so the only way it can reach content
/// is the viewer-scoped tool every answer goes through.
pub struct CatchUpService {
    retrieval: Arc<dyn RetrievalTool>,
    synthesizer: Arc<dyn Synthesizer>,
    limit: usize,
    clock: Clock,
}

impl CatchUpService {
    pub fn new(retrieval: Arc<dyn RetrievalTool>, synthesizer: Arc<dyn Synthesizer>) -> Self {
        Self {
            retrieval,
            synthesizer,
            limit: CATCH_UP_WINDOWS,
            clock: system_clock(),
        }
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The summary, the refusal, or the honest "it was quiet", with the record behind it.
    pub async fn summarise(
        &self,
        question: &Question,
        request: &CatchUpRequest,
        here: Option<&ChannelRef>,
    ) -> anyhow::Result<RunOutcome> {
        let viewer = retrieval_viewer(question);
        let channel = match resolve_channel(&viewer, request, here) {
            Ok(channel) => channel,
            Err(refusal) => return Ok(refused(&viewer, refusal)),
        };
        let bounds = request.period.bounds((self.clock)());
        // The viewer, not the query, is what bounds this to one channel. Intersecting rather than
        // assigning means a channel the asker may not read cannot enter the set even if
        // `resolve_channel` were one day changed to admit one.
        let only: Channels = [channel.clone()].into();
        let scope = Viewer {
            person: viewer.person.clone(),
            visible_channels: &viewer.visible_channels & &only,
        };
        let query = self.query(question, bounds, only.clone());
        let result = match self.retrieval.retrieve(&scope, &query).await {
            Ok(result) => result,
            Err(error) => {
                // A failure, never "it was quiet": saying nothing happened when we could not look
                // is the one answer always wrong.
                tracing::warn!(%error, "catchup.retrieval_unavailable");
                let answer = reading(failure_answer(), Channels::new());
                return Ok(unwritten(
                    answer,
                    TerminalCause::DependencyFailed,
                    Vec::new(),
                ));
            }
        };

        let note = period_note(&channel, bounds, request.period_named);
        tracing::info!(
            asker = %viewer.person,
            windows = result.items.len(),
            period_named = request.period_named,
            days_back = request.period.days_back,
            "catchup.summarised"
        );
        if result.items.is_empty() {
            // Consulted and found empty. Memory re-checks this channel before recalling the turn,
            // which is right: "nothing was said" is itself a statement about a channel.
            let answer = reading(Answer::new(format!("{note}\n{QUIET_PERIOD}")), only);
            return Ok(unwritten(answer, TerminalCause::CorpusEmpty, Vec::new()));
        }
        self.write(question, result, bounds, &note).await
    }

    /// Intent and a time range. No authorization: that is in the viewer.
    ///
    /// The text is the asker's own question, whose words still usefully rank within the period when
    /// somebody asks what they missed *about the deploy*. The channel is stated as the preference it
    /// is, so a backend that honours it agrees with the viewer.
    fn query(&self, question: &Question, (since, until): Bounds, only: Channels) -> SearchQuery {
        SearchQuery {
            since: Some(since),
            until,
            channels: Some(only),
            limit: self.limit,
            ..SearchQuery::new(&question.text)
        }
    }

    /// Synthesises over the retrieved windows exactly as an answer is written, which brings its
    /// grounding rule: an answer left with no citation is not delivered as one.
    async fn write(
        &self,
        question: &Question,
        result: RetrievalResult,
        bounds: Bounds,
        note: &str,
    ) -> anyhow::Result<RunOutcome> {
        let mut evidence = EvidenceLedger::new();
        evidence.add(result.items, Some(&result.source_system));
        let mut decisions = Vec::new();
        let mut spend = BudgetLedger::new(SUMMARY_BUDGET);
        let asked = Question {
            text: directive(&question.text, bounds),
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
        // Not "nothing was found" on abstention: windows were retrieved, so the period was not
        // quiet. What failed is the summary.
        let text = if answer.abstained {
            format!("{note}\n{NO_SUMMARY}")
        } else {
            format!("{note}\n\n{}", answer.text)
        };
        let answer = reading(Answer { text, ..answer }, consulted_channels(&evidence));
        Ok(answered_with(
            answer,
            features::CORPUS_CATCHUP,
            TerminalCause::EvidenceSufficient,
            spend.spend(),
            decisions,
            evidence.items(),
        ))
    }
}

/// `answer`, resting on exactly `channels`.
fn reading(answer: Answer, channels: Channels) -> Answer {
    Answer {
        consulted_channels: Some(channels),
        ..answer
    }
}

/// The log and the trace say which refusal, never which channel: an id there would record exactly
/// the disclosure the refusal exists to prevent.
fn refused(viewer: &Viewer, refusal: &str) -> RunOutcome {
    let reason = if refusal == NAME_THE_CHANNEL {
        "unnamed"
    } else {
        "unavailable"
    };
    tracing::info!(asker = %viewer.person, reason, "catchup.refused");
    let decision = Decision::by_stage("catchup", "refused", 0).with_detail(reason);
    let answer = reading(Answer::new(refusal), Channels::new());
    unwritten(answer, TerminalCause::AccessBlocked, vec![decision])
}

/// An outcome reached without the synthesiser, named so its trace says what it was for.
fn unwritten(answer: Answer, cause: TerminalCause, decisions: Vec<Decision>) -> RunOutcome {
    answered_with(
        answer,
        features::CORPUS_CATCHUP,
        cause,
        Spend::default(),
        decisions,
        Vec::new(),
    )
}
