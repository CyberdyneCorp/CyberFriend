//! Questions about what the group decided, answered from the `decision` rows.
//!
//! Claimed narrowly. A question this misses is answered by retrieval, and one it claims and finds
//! nothing for is handed back to retrieval, so a wrong claim never costs a "nothing was decided".
//!
//! Every shape is about what a group settled: "we", "a gente", the passive. "What did you decide"
//! asks the bot, "o que o João decidiu" asks about one person, and "decide between A and B" asks
//! for help deciding; none of them is a lookup of the log.
use std::{ops::Range, sync::LazyLock};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{classify::single_lookup, facts::fact_intent, market::market_question};
use crate::{
    app::{
        language::Language,
        timespan::{Span, cut_span, cut_topic, fold},
    },
    pyregex::Pattern,
};

/// A decision question, what it was about, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionQuestion {
    /// As typed ("o deploy"), empty when none was named.
    pub topic: String,
    /// `None` when no time was named.
    pub span: Option<Span>,
    /// The language of the shape, which the reply is written in.
    pub language: Language,
    /// Zero by construction: nothing here calls a model.
    pub model_calls: u32,
}

const PT_TOPIC: &str = concat!(
    r"(?:\s+(?:sobre|a\s+respeito\s+d[aeo]s?|acerca\s+d[aeo]s?|(?:em|com)\s+relacao\s+a[os]?",
    r"|quanto\s+a[os]?|pr[ao]s?|para\s+[ao]s?|d[aeo]s?|n[ao]s?)\s+(?P<topic>.+?))",
);
const EN_TOPIC: &str = concat!(
    r"(?:\s+(?:(?:on|upon)\s+)?(?:about|on|upon|regarding|concerning|for|with)",
    r"\s+(?P<topic>.+?)|\s+(?:on|upon))",
);

/// Matched in order against folded text, from its first word to its last.
static SHAPES: LazyLock<Vec<(Pattern, Language)>> = LazyLock::new(|| {
    let pt_what = r"(?:e\s+)?(?:o\s*que|oq|o\s+q)(?:\s+(?:e\s+)?que)?";
    let pt_group = r"(?:a\s+gente|agente|o\s+time|a\s+equipe|o\s+pessoal|a\s+galera)";
    let pt_decided = concat!(
        r"(?:decidimos|decidiram|combinamos|combinaram|definimos|definiram",
        r"|fechamos|acordamos|se\s+decidiu",
        r"|(?:foi|foram|ficou|ficaram|tinha\s+ficado)\s+",
        r"(?:decidid|combinad|definid|acordad|fechad)[oa]s?)",
    );
    let pt_decision = r"decis(?:ao|oes)(?:\s+tomadas?)?";
    let en_we = r"(?:we|the\s+team|the\s+group|everyone)";
    let en_decided = r"(?:decide|decided|agree|agreed|settle|settled)(?:\s+to\s+do)?";
    let en_decision = r"decisions?(?:\s+(?:we\s+made|made|taken))?";

    let shape = |head: &str, topic: &str, language| {
        let pattern = Pattern::new(&format!(r"^{head}{topic}\s*[?.!]*\s*$"));
        (pattern, language)
    };
    let pt = |head: &str| shape(head, &format!("{PT_TOPIC}?"), Language::Portuguese);
    let en = |head: &str| shape(head, &format!("{EN_TOPIC}?"), Language::English);
    vec![
        // "o que decidimos (sobre Y)", "o que ficou decidido do Y", "o que a gente combinou". The
        // singular only after a group: Portuguese drops the subject, and a bare "o que decidiu?"
        // is "what did you decide?".
        pt(&format!(
            r"{pt_what}\s+(?:{pt_group}\s+(?:decidiu|combinou|definiu)|(?:(?:nos|{pt_group})\s+)?{pt_decided})"
        )),
        // "qual foi a decisão sobre Y", "quais as decisões do Y"
        pt(&format!(
            r"(?:e\s+)?(?:qual|quais)(?:\s+(?:foi|foram|e|sao|era|eram))?(?:\s+(?:a|as))?\s+{pt_decision}"
        )),
        // "que decisões tomamos sobre Y", "quais decisões foram tomadas"
        pt(concat!(
            r"(?:e\s+)?(?:que|quais)\s+decisoes\s+",
            r"(?:tomamos|tomaram|a\s+gente\s+tomou|foram\s+tomadas)",
        )),
        // "teve alguma decisão sobre Y", "houve decisões sobre Y"
        pt(&format!(
            r"(?:e\s+)?(?:teve|tem|houve|ha|rolou)\s+(?:alguma\s+)?{pt_decision}"
        )),
        // "decisões sobre Y?": only with a topic, which the shape requires.
        shape(r"(?:as\s+)?decisoes", PT_TOPIC, Language::Portuguese),
        // "what did we decide (about Y)", "what have we agreed on"
        en(&format!(
            r"(?:so\s+|and\s+)?what\s+(?:did|have|had)\s+{en_we}\s+{en_decided}"
        )),
        // "what was decided (about Y)", "what has been agreed on Y"
        en(concat!(
            r"(?:so\s+|and\s+)?what\s+(?:was|were|has\s+been|have\s+been|got|had\s+been)\s+",
            r"(?:decided|agreed|settled)",
        )),
        // "what was the decision on Y", "what were our decisions about Y"
        en(&format!(
            r"(?:so\s+|and\s+)?what(?:'s|\s+is|\s+was|\s+were|\s+are)\s+(?:the|our)\s+{en_decision}"
        )),
        // "what decisions did we make about Y", "which decisions were made"
        en(concat!(
            r"(?:what|which)\s+decisions\s+(?:did\s+we\s+(?:make|take)|have\s+we\s+(?:made|taken)",
            r"|were\s+(?:made|taken)|have\s+been\s+made)",
        )),
        // "did we decide anything about Y": only with a topic.
        shape(
            &format!(r"(?:did|have)\s+{en_we}\s+{en_decided}(?:\s+(?:anything|something))?"),
            EN_TOPIC,
            Language::English,
        ),
        // "were there any decisions about Y", "any decisions on Y"
        en(r"(?:(?:were|was)\s+there\s+)?any\s+decisions?(?:\s+(?:made|taken))?"),
        // "decisions about Y?": only with a topic.
        shape(r"(?:the\s+)?decisions", EN_TOPIC, Language::English),
    ]
});

/// Asking for help choosing, not for what was chosen.
static CHOOSING: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\b(?:between|entre)\b"));

/// A topic that is a pronoun needs the conversation to resolve it, which retrieval has and this
/// route does not.
const PRONOUN_TOPICS: [&str; 19] = [
    "it", "that", "this", "those", "these", "me", "you", "isso", "isto", "aquilo", "ele", "ela",
    "esse", "essa", "este", "esta", "mim", "voce", "vc",
];

/// "E o que decidimos?" continues a conversation about something; with no topic it would list every
/// recent decision instead.
static FOLLOW_UP_OPENING: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^(?:e|and|so)\s"));

/// A channel is a place, not a topic: ranking decisions against "#leadership" lists other channels'
/// decisions under that heading. Retrieval takes these.
static CHANNEL_MENTION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"<#\d+>|(?:^|\s)#[\w-]"));

/// Whether the question asks for more than one lookup, or belongs elsewhere.
fn deferred(text: &str) -> bool {
    !single_lookup(text)
        || CHOOSING.is_match(&fold(text))
        || market_question(text, &[]).is_some()
        || fact_intent(text).is_some()
}

/// Where the topic is, if one was named, and the language of the first shape that fits.
fn shape_of(folded: &str) -> Option<(Option<Range<usize>>, Language)> {
    SHAPES.iter().find_map(|(pattern, language)| {
        let found = pattern.captures(folded)?;
        Some((found.range_of("topic"), *language))
    })
}

/// The decision question being asked, or `None` for everything else.
///
/// `now` and `tz` resolve the time it names. A time that cannot be read as one span is `None`
/// rather than dropped, for the reason [`cut_span`] gives.
pub fn decision_question(text: &str, now: DateTime<Utc>, tz: Tz) -> Option<DecisionQuestion> {
    if deferred(text) {
        return None;
    }
    let cut = cut_span(text, now, tz)?;
    let (topic, language) = shape_of(&cut.folded)?;
    let topic = cut_topic(topic.map_or("", |range| cut.as_typed(range)));
    if needs_context(&topic, &cut.folded) {
        return None;
    }
    Some(DecisionQuestion {
        topic,
        span: cut.span,
        language,
        model_calls: 0,
    })
}

/// Whether the topic, or its absence, is something only retrieval can read.
fn needs_context(topic: &str, folded: &str) -> bool {
    if topic.is_empty() {
        return FOLLOW_UP_OPENING.is_match(folded);
    }
    PRONOUN_TOPICS.contains(&fold(topic).as_str()) || CHANNEL_MENTION.is_match(topic)
}
