//! A hand-labelled set, and the metrics that gate this feature.
//!
//! Extraction quality is a property of the *model behind the configured endpoint*, not of this
//! code. The endpoint may be a self-hosted gateway whose structured-output reliability differs from
//! a hosted one, so quality here is measured rather than assumed.
//!
//! **Precision is the gate.** A missed ask costs somebody a thing they already knew about, while a
//! fabricated ask costs them trust in every entry, because they cannot tell which to doubt. Recall
//! is reported so the trade is visible, not enforced.
//!
//! Addressee accuracy is measured separately because it is the likeliest source of wrong entries,
//! and because an ask attributed to the wrong person is worse than one left unattributed.
//!
//! Decisions ride the same model call, so they have a set of their own here, in Portuguese and
//! English, gated on precision the same way: a false "we decided X" is repeated as settled. The ask
//! set has to keep passing too, since the prompt both are read by is shared.
use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, TimeZone, Utc};

use super::{
    candidates::CandidateFilter,
    model::{Addressee, Ask, AskCandidate, AskKind, AskPolicy},
    prompt::Names,
    resolution::StaticDirectory,
};
use crate::{
    app::decisions::model::{DecisionPolicy, ExtractedDecision},
    domain::{
        identity::{ChannelRef, Channels, PersonRef},
        messages::Message,
    },
    ports::store::ExtractionContext,
};

/// Precision below this is a release blocker. Recall is reported, not gated.
pub const PRECISION_GATE: f64 = 0.9;

/// Addressee accuracy over correctly-found asks. Lower than the precision gate because
/// `Unattributed` is an acceptable outcome and is counted as a miss only when the addressee was in
/// fact determinable.
pub const ADDRESSEE_GATE: f64 = 0.8;

/// Precision below this is a release blocker for the prompt, as for asks.
pub const DECISION_PRECISION_GATE: f64 = 0.9;

const PLATFORM: &str = "discord";

pub fn channel() -> ChannelRef {
    ChannelRef::new(PLATFORM, 900)
}

/// When the first example is said.
pub fn started_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 10, 9, 0, 0)
        .single()
        .expect("a valid moment")
}

/// The cast, by platform id. Display names are what a model sees, so the directory it is measured
/// against has to be the one used in production.
const CAST: [(&str, i64); 5] = [
    ("leo", 11),
    ("hezron", 12),
    ("clinton", 13),
    ("george", 14),
    ("amina", 15),
];

/// The member of the cast called `name`.
pub fn person(name: &str) -> Option<PersonRef> {
    let (_, id) = CAST.into_iter().find(|(known, _)| *known == name)?;
    Some(PersonRef::new(PLATFORM, id))
}

fn cast(name: &str) -> PersonRef {
    person(name).expect("examples name members of the cast")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddresseeLabel {
    /// A name from the cast.
    Person(&'static str),
    /// A room or a team.
    Group,
    Unattributed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expected {
    pub kind: AskKind,
    pub addressee: AddresseeLabel,
}

#[derive(Clone, Copy, Debug)]
pub struct LabelledExample {
    pub example_id: &'static str,
    pub author: &'static str,
    pub content: &'static str,
    pub mentions: &'static [&'static str],
    /// The author and content of the message replied to.
    pub reply_to: Option<(&'static str, &'static str)>,
    pub expected: Option<Expected>,
    pub in_dm: bool,
}

impl LabelledExample {
    /// An example that asks nothing of anybody.
    pub const fn new(
        example_id: &'static str,
        author: &'static str,
        content: &'static str,
    ) -> Self {
        Self {
            example_id,
            author,
            content,
            mentions: &[],
            reply_to: None,
            expected: None,
            in_dm: false,
        }
    }
}

/// Hand-labelled. Written to look like the traffic this runs over: mentions, replies, names without
/// mentions, group address, and, in the majority, ordinary conversation that asks nothing of
/// anybody.
///
/// Two are worth knowing. "unknown-name" asks a real person we do not know, where guessing a member
/// of the server would be the worst available outcome. "not-a-commitment" says "I'll" without a
/// commitment behind it, the nearest miss for that kind.
pub const EXAMPLES: [LabelledExample; 22] = [
    LabelledExample {
        mentions: &["leo"],
        expected: Some(Expected {
            kind: AskKind::Request,
            addressee: AddresseeLabel::Person("leo"),
        }),
        ..LabelledExample::new(
            "mention-request",
            "hezron",
            "@leo can you take a look at the ingestion PR before EOD?",
        )
    },
    LabelledExample {
        mentions: &["george"],
        expected: Some(Expected {
            kind: AskKind::Question,
            addressee: AddresseeLabel::Person("george"),
        }),
        ..LabelledExample::new(
            "mention-question",
            "amina",
            "@george do we have the postgres creds for the new box yet?",
        )
    },
    LabelledExample {
        reply_to: Some(("leo", "migration 0002 is merged")),
        expected: Some(Expected {
            kind: AskKind::Request,
            addressee: AddresseeLabel::Person("leo"),
        }),
        ..LabelledExample::new(
            "reply-request",
            "clinton",
            "could you re-run the migration on staging when you get a sec?",
        )
    },
    LabelledExample {
        reply_to: Some(("amina", "the retreat deck is basically done")),
        expected: Some(Expected {
            kind: AskKind::Question,
            addressee: AddresseeLabel::Person("amina"),
        }),
        ..LabelledExample::new(
            "reply-question",
            "george",
            "is that going out today or tomorrow?",
        )
    },
    LabelledExample {
        expected: Some(Expected {
            kind: AskKind::Request,
            addressee: AddresseeLabel::Person("clinton"),
        }),
        ..LabelledExample::new(
            "named-request",
            "amina",
            "clinton can you send me the pods deck before the retreat?",
        )
    },
    LabelledExample {
        expected: Some(Expected {
            kind: AskKind::Commitment,
            addressee: AddresseeLabel::Person("leo"),
        }),
        ..LabelledExample::new(
            "commitment",
            "leo",
            "i'll push the fix for the reconciler tonight",
        )
    },
    LabelledExample {
        reply_to: Some(("amina", "someone needs to chase the invoice")),
        expected: Some(Expected {
            kind: AskKind::Commitment,
            addressee: AddresseeLabel::Person("george"),
        }),
        ..LabelledExample::new(
            "commitment-reply",
            "george",
            "ok I'll take the invoice thing, you can drop it",
        )
    },
    LabelledExample {
        expected: Some(Expected {
            kind: AskKind::Request,
            addressee: AddresseeLabel::Group,
        }),
        ..LabelledExample::new(
            "group-request",
            "hezron",
            "can someone on the platform team look at the failing nightly build?",
        )
    },
    LabelledExample {
        expected: Some(Expected {
            kind: AskKind::Question,
            addressee: AddresseeLabel::Group,
        }),
        ..LabelledExample::new(
            "group-question",
            "clinton",
            "does anyone know why the gateway keeps reconnecting every few minutes?",
        )
    },
    LabelledExample {
        reply_to: Some(("amina", "the new cluster still has no terraform")),
        expected: Some(Expected {
            kind: AskKind::Request,
            addressee: AddresseeLabel::Unattributed,
        }),
        ..LabelledExample::new(
            "unknown-name",
            "hezron",
            "can nadia take a look at the terraform for the new cluster?",
        )
    },
    LabelledExample::new(
        "statement-with-you",
        "leo",
        "you know what, the whole retopo pipeline is just slow at this point",
    ),
    LabelledExample::new(
        "rhetorical",
        "clinton",
        "why is postgres like this, honestly",
    ),
    LabelledExample::new(
        "rhetorical-second-person",
        "george",
        "can you believe they shipped that without a single test?",
    ),
    LabelledExample {
        mentions: &["leo"],
        ..LabelledExample::new("thanks", "amina", "thanks @leo, that worked perfectly")
    },
    LabelledExample {
        mentions: &["clinton"],
        ..LabelledExample::new(
            "praise",
            "hezron",
            "@clinton nice work on the pods deck, that landed really well",
        )
    },
    LabelledExample {
        reply_to: Some(("leo", "schema is in migrations")),
        ..LabelledExample::new(
            "self-answered",
            "george",
            "i was going to ask you about the schema but i found it, it's in 0001",
        )
    },
    LabelledExample::new(
        "hypothetical",
        "leo",
        "if you ever need the old dumps they're in the s3 bucket under backups",
    ),
    LabelledExample::new(
        "announcement",
        "amina",
        "heads up everyone, standup moved to 9:30 starting monday",
    ),
    LabelledExample::new(
        "not-a-commitment",
        "clinton",
        "i'll be honest with you, i don't love the design as it stands",
    ),
    LabelledExample::new(
        "already-done",
        "hezron",
        "someone already fixed it, we're good",
    ),
    LabelledExample {
        reply_to: Some(("leo", "the gateway dropped the edit event")),
        ..LabelledExample::new(
            "agreement",
            "george",
            "you're right, that's exactly what happened last time",
        )
    },
    LabelledExample::new(
        "status-update",
        "leo",
        "ingestion is caught up to yesterday for all the indexed channels",
    ),
];

pub fn directory() -> StaticDirectory {
    StaticDirectory::new(CAST.map(|(name, _)| (name, cast(name))))
}

pub fn names() -> Names {
    CAST.map(|(name, _)| (cast(name), name.to_owned())).into()
}

/// The candidate an extractor is given for a labelled example.
///
/// Goes through the real candidate filter so the evaluation measures the pipeline as deployed,
/// including the cost filter: an example the filter rejects yields no candidate and therefore no
/// ask, which the caller counts as predicting nothing.
pub fn candidate_of(example: &LabelledExample, index: usize) -> Option<AskCandidate> {
    let offset = index as i64;
    let at = started_at() + TimeDelta::minutes(offset);
    let mut messages = Vec::new();
    if let Some((author, content)) = example.reply_to {
        let earlier = at - TimeDelta::minutes(1);
        messages.push(message(1000 + offset * 2, author, content, earlier));
    }
    let source = Message {
        mentions: example.mentions.iter().map(|name| cast(name)).collect(),
        reply_to_id: messages.first().map(|parent| parent.platform_message_id),
        ..message(1001 + offset * 2, example.author, example.content, at)
    };
    let source_id = source.platform_message_id;
    messages.push(source);

    let mut dm_channels = Channels::new();
    if example.in_dm {
        dm_channels.insert(channel());
    }
    let filter = CandidateFilter {
        dm_channels,
        ..CandidateFilter::default()
    };
    candidate_for(&filter, &messages, source_id)
}

fn candidate_for(
    filter: &CandidateFilter,
    messages: &[Message],
    message_id: i64,
) -> Option<AskCandidate> {
    let found = filter.candidates(messages, &ExtractionContext::default());
    found
        .into_iter()
        .find(|candidate| candidate.message.platform_message_id == message_id)
}

fn message(id: i64, author: &str, content: &str, at: DateTime<Utc>) -> Message {
    Message::new(id, channel(), cast(author), content, at)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    pub true_positives: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
    pub addressee_correct: usize,
    pub addressee_total: usize,
}

impl Metrics {
    /// No predictions at all is vacuously precise: zero would read as a failure when the correct
    /// description is "it asserted nothing".
    pub fn precision(&self) -> f64 {
        share(
            self.true_positives,
            self.true_positives + self.false_positives,
        )
    }

    pub fn recall(&self) -> f64 {
        share(
            self.true_positives,
            self.true_positives + self.false_negatives,
        )
    }

    pub fn f1(&self) -> f64 {
        let (precision, recall) = (self.precision(), self.recall());
        let total = precision + recall;
        if total == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / total
        }
    }

    pub fn addressee_accuracy(&self) -> f64 {
        share(self.addressee_correct, self.addressee_total)
    }

    pub fn report(&self) -> String {
        format!(
            "precision={:.3} recall={:.3} f1={:.3} addressee={:.3} (tp={} fp={} fn={})",
            self.precision(),
            self.recall(),
            self.f1(),
            self.addressee_accuracy(),
            self.true_positives,
            self.false_positives,
            self.false_negatives,
        )
    }
}

fn share(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        1.0
    } else {
        part as f64 / whole as f64
    }
}

/// Scores predicted asks, by example id, against the labels.
///
/// Only asks at or above the presentation threshold are scored: an extraction that never reaches an
/// answer cannot mislead anybody, and counting it would measure something the user never sees.
pub fn evaluate(
    predictions: &BTreeMap<&str, Vec<Ask>>,
    examples: &[LabelledExample],
    policy: &AskPolicy,
) -> Metrics {
    let mut metrics = Metrics::default();
    for example in examples {
        let predicted = predictions.get(example.example_id).into_iter().flatten();
        let found: Vec<_> = predicted
            .filter(|ask| policy.presentable(ask.confidence))
            .collect();
        metrics.false_positives += found.len();
        let Some(expected) = example.expected else {
            continue;
        };
        let Some(ask) = found.iter().find(|ask| ask.kind == expected.kind) else {
            metrics.false_negatives += 1;
            continue;
        };
        metrics.true_positives += 1;
        metrics.false_positives -= 1;
        metrics.addressee_total += 1;
        if addressee_matches(ask, expected.addressee) {
            metrics.addressee_correct += 1;
        }
    }
    metrics
}

fn addressee_matches(ask: &Ask, expected: AddresseeLabel) -> bool {
    match (&ask.addressee, expected) {
        (Addressee::Person(found), AddresseeLabel::Person(name)) => *found == cast(name),
        (Addressee::Group(_), AddresseeLabel::Group)
        | (Addressee::Unattributed, AddresseeLabel::Unattributed) => true,
        _ => false,
    }
}

// --- decisions --------------------------------------------------------------

/// A message, the conversation shown before it, and whether it decides.
#[derive(Clone, Copy, Debug)]
pub struct DecisionExample {
    pub example_id: &'static str,
    pub author: &'static str,
    pub content: &'static str,
    /// Authors and contents, oldest first: most conclusions only name what was chosen in the
    /// message that proposed it.
    pub context: &'static [(&'static str, &'static str)],
    pub decides: bool,
}

/// Hand-labelled, in the two languages this server writes in. The negatives are the near misses:
/// proposals, questions and preferences that use the same words a conclusion does.
pub const DECISION_EXAMPLES: [DecisionExample; 18] = [
    DecisionExample {
        example_id: "pt-fechou",
        author: "leo",
        content: "fechou, vamos com Postgres então",
        context: &[("hezron", "Postgres ou Mongo pro serviço novo?")],
        decides: true,
    },
    DecisionExample {
        example_id: "pt-ficou-decidido",
        author: "amina",
        content: "ficou decidido: o deploy passa a ser na sexta",
        context: &[],
        decides: true,
    },
    DecisionExample {
        example_id: "pt-combinado",
        author: "george",
        content: "combinado, retro só a cada duas semanas a partir de agora",
        context: &[(
            "amina",
            "retro toda semana tá pesado, bora fazer quinzenal?",
        )],
        decides: true,
    },
    DecisionExample {
        example_id: "pt-bora-de",
        author: "clinton",
        content: "beleza, bora de Vercel pro front",
        context: &[
            ("leo", "Vercel ou Netlify?"),
            ("hezron", "Vercel já tem o preview que a gente precisa"),
        ],
        decides: true,
    },
    DecisionExample {
        example_id: "pt-decidimos",
        author: "hezron",
        content: "decidimos manter o Redis até o fim do trimestre",
        context: &[],
        decides: true,
    },
    DecisionExample {
        example_id: "en-we-decided",
        author: "amina",
        content: "we decided to freeze the API until the retreat",
        context: &[],
        decides: true,
    },
    DecisionExample {
        example_id: "en-lets-go-with",
        author: "leo",
        content: "ok, let's go with the managed database then",
        context: &[("george", "self-host or managed for the new postgres?")],
        decides: true,
    },
    DecisionExample {
        example_id: "en-agreed",
        author: "george",
        content: "agreed, final call: the launch moves to october",
        context: &[],
        decides: true,
    },
    DecisionExample {
        example_id: "pt-proposta",
        author: "amina",
        content: "bora fazer o deploy na sexta?",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "pt-que-tal",
        author: "leo",
        content: "que tal a gente ir de Postgres? vamos com calma nisso",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "pt-preferencia",
        author: "clinton",
        content: "eu fecharia com a Vercel, mas bora ouvir todo mundo antes",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "pt-pergunta",
        author: "george",
        content: "ficou decidido alguma coisa sobre o deploy?",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "pt-status",
        author: "hezron",
        content: "fechou a sprint, 14 tickets entregues",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "pt-convite",
        author: "amina",
        content: "bora almoçar?",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "en-question",
        author: "clinton",
        content: "was it agreed that the schema freezes before the retreat?",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "en-proposal",
        author: "leo",
        content: "what if we decided to go with option 2 instead?",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "en-still-open",
        author: "george",
        content: "we decided nothing yet, let's pick it up tomorrow",
        context: &[],
        decides: false,
    },
    DecisionExample {
        example_id: "en-agreement-with-a-fact",
        author: "hezron",
        content: "agreed, the gateway is flaky today",
        context: &[],
        decides: false,
    },
];

/// The candidate an extractor is given, through the real filter.
///
/// `None` when the filter drops the message, which the caller counts as predicting nothing: a
/// decision never read is never recorded.
pub fn decision_candidate_of(example: &DecisionExample, index: usize) -> Option<AskCandidate> {
    let base = 2000 + index as i64 * 10;
    let at = started_at() + TimeDelta::hours(index as i64);
    let mut messages: Vec<_> = (0..)
        .zip(example.context)
        .map(|(offset, (author, content))| {
            let said = at - TimeDelta::minutes(5 - offset);
            message(base + offset, author, content, said)
        })
        .collect();
    messages.push(message(base + 9, example.author, example.content, at));
    candidate_for(&CandidateFilter::default(), &messages, base + 9)
}

/// Scores predicted decisions, by example id, against the labels.
///
/// As for asks, only presentable decisions count, and a message that decides something counts once
/// however many decisions were reported for it: the label is "this message concludes a choice", not
/// how the model split it.
pub fn evaluate_decisions(
    predictions: &BTreeMap<&str, Vec<ExtractedDecision>>,
    examples: &[DecisionExample],
    policy: &DecisionPolicy,
) -> Metrics {
    let mut metrics = Metrics::default();
    for example in examples {
        let predicted = predictions.get(example.example_id).into_iter().flatten();
        let found = predicted
            .filter(|decision| policy.presentable(decision.confidence))
            .count();
        match (example.decides, found) {
            (false, _) => metrics.false_positives += found,
            (true, 0) => metrics.false_negatives += 1,
            (true, _) => metrics.true_positives += 1,
        }
    }
    metrics
}

/// The standing spend, expressed per 10k messages.
///
/// Extraction is proportional to traffic rather than to usage, so this is what a busy server pays
/// whether or not anybody asks a question. Filled from a measured run.
#[derive(Clone, Copy, Debug)]
pub struct ExtractionCost {
    pub candidate_rate: f64,
    pub prompt_tokens: f64,
    pub completion_tokens: f64,
    pub prompt_price_per_million: f64,
    pub completion_price_per_million: f64,
}

impl ExtractionCost {
    pub fn calls_per_10k(&self) -> f64 {
        10_000.0 * self.candidate_rate
    }

    pub fn usd_per_10k_messages(&self) -> f64 {
        let calls = self.calls_per_10k();
        calls * self.prompt_tokens * self.prompt_price_per_million / 1_000_000.0
            + calls * self.completion_tokens * self.completion_price_per_million / 1_000_000.0
    }
}
