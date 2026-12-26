//! Fixed path or loop, and how well that is decided.
use std::collections::BTreeSet;

use super::words::{contains_any, padded};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Fixed,
    Loop,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Loop => "loop",
        }
    }
}

/// Why a question was routed to the loop. Absent means the fixed path. Declared, and so listed, in
/// alphabetical order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RoutingSignal {
    Comparison,
    DerivedState,
    ExternalSystem,
    MultipleQuestions,
    SeparableSubgoals,
}

impl RoutingSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comparison => "comparison",
            Self::DerivedState => "derived_state",
            Self::ExternalSystem => "external_system",
            Self::MultipleQuestions => "multiple_questions",
            Self::SeparableSubgoals => "separable_subgoals",
        }
    }
}

/// Connectors that join two lines of enquiry rather than two noun phrases. "Bugs and features" is
/// one lookup; "what did X say and whether Y replied" is two, and the difference is the verb phrase
/// after the connector.
const SUBGOAL_CONNECTORS: [&str; 15] = [
    " and then ",
    " and also ",
    " as well as ",
    " and whether ",
    " and who ",
    " and what ",
    " and when ",
    " and which ",
    " and how ",
    " and if ",
    " and did ",
    " and was ",
    " and is ",
    " after that ",
    "; then ",
];

const COMPARISON_TERMS: [&str; 8] = [
    "compare",
    "comparison",
    " versus ",
    " vs ",
    " vs. ",
    "difference between",
    "how does it differ",
    "which of",
];

/// Questions whose answer is state derived from several lookups: what was asked of me, which of
/// those I already answered, and which are still open. They read like simple lookups and are not,
/// which is the misroute that costs the most.
const DERIVED_STATE_TERMS: [&str; 22] = [
    "need to do",
    "do i need",
    "on my plate",
    "still open",
    "still waiting",
    "waiting on me",
    "waiting on you",
    "follow up",
    "followed up",
    "follow-up",
    "outstanding",
    "unanswered",
    "did i reply",
    "haven't replied",
    "owe ",
    "action items",
    "my todos",
    "to-do",
    "what should i",
    "anything i missed",
    "catch me up",
    "what did i miss",
];

const EXTERNAL_SYSTEM_TERMS: [&str; 13] = [
    "github",
    "gitlab",
    "linear",
    "jira",
    "notion",
    "sentry",
    "pagerduty",
    "confluence",
    "pull request",
    " pr ",
    "issue tracker",
    "ticket",
    "calendar",
];

/// Where the question goes, and the cheap signals that decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingDecision {
    pub route: Route,
    pub signals: BTreeSet<RoutingSignal>,
    /// Zero by construction: nothing here calls a model.
    pub model_calls: u32,
}

impl RoutingDecision {
    pub fn new(route: Route) -> Self {
        Self {
            route,
            signals: BTreeSet::new(),
            model_calls: 0,
        }
    }

    pub fn reason(&self) -> String {
        if self.signals.is_empty() {
            return "single_lookup".into();
        }
        let names: Vec<_> = self.signals.iter().map(|s| s.as_str()).collect();
        names.join(", ")
    }
}

/// Every loop-indicating signal present in the question.
pub fn signals_in(text: &str) -> BTreeSet<RoutingSignal> {
    let padded = padded(text);
    let present = [
        (
            contains_any(&padded, &SUBGOAL_CONNECTORS),
            RoutingSignal::SeparableSubgoals,
        ),
        (
            text.matches('?').count() > 1,
            RoutingSignal::MultipleQuestions,
        ),
        (
            contains_any(&padded, &COMPARISON_TERMS),
            RoutingSignal::Comparison,
        ),
        (
            contains_any(&padded, &DERIVED_STATE_TERMS),
            RoutingSignal::DerivedState,
        ),
        (
            contains_any(&padded, &EXTERNAL_SYSTEM_TERMS),
            RoutingSignal::ExternalSystem,
        ),
    ];
    let found = present.into_iter().filter(|(present, _)| *present);
    found.map(|(_, signal)| signal).collect()
}

/// Routes a question. Any loop signal is enough; none means the fixed path.
pub fn classify(text: &str) -> RoutingDecision {
    let signals = signals_in(text);
    let route = if signals.is_empty() {
        Route::Fixed
    } else {
        Route::Loop
    };
    RoutingDecision {
        signals,
        ..RoutingDecision::new(route)
    }
}

/// Whether the question asks one thing, as a filter route needs.
///
/// False when it also compares, reaches an external system, joins a second line of enquiry or asks
/// a second question: those keep the loop, which can ask the filter question as one of its
/// sub-goals rather than losing the rest.
pub fn single_lookup(text: &str) -> bool {
    signals_in(text)
        .iter()
        .all(|signal| *signal == RoutingSignal::DerivedState)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelledQuestion {
    pub text: &'static str,
    pub expected: Route,
}

/// Counts named from the loop's point of view, since that is the costly call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfusionMatrix {
    pub loop_correct: usize,
    pub fixed_correct: usize,
    pub routed_to_loop_but_fixed: usize,
    pub routed_to_fixed_but_loop: usize,
}

impl ConfusionMatrix {
    pub fn total(&self) -> usize {
        self.loop_correct
            + self.fixed_correct
            + self.routed_to_loop_but_fixed
            + self.routed_to_fixed_but_loop
    }

    pub fn accuracy(&self) -> f64 {
        if self.total() == 0 {
            return 0.0;
        }
        (self.loop_correct + self.fixed_correct) as f64 / self.total() as f64
    }
}

/// Scores a labelled set. Reported per cell, because the two errors differ: a hard question on the
/// fixed path answers shallowly, an easy one on the loop merely costs more.
pub fn confusion_matrix(
    examples: &[LabelledQuestion],
    classifier: impl Fn(&str) -> RoutingDecision,
) -> ConfusionMatrix {
    let mut matrix = ConfusionMatrix::default();
    for example in examples {
        let cell = match (example.expected, classifier(example.text).route) {
            (Route::Loop, Route::Loop) => &mut matrix.loop_correct,
            (Route::Fixed, Route::Fixed) => &mut matrix.fixed_correct,
            (Route::Fixed, Route::Loop) => &mut matrix.routed_to_loop_but_fixed,
            (Route::Loop, Route::Fixed) => &mut matrix.routed_to_fixed_but_loop,
        };
        *cell += 1;
    }
    matrix
}
