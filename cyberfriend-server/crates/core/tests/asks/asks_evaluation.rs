//! The labelled set, the metrics over it, and the resolution accuracy it proves.
//!
//! The model's own precision can only be measured against the configured endpoint. What is measured
//! here, deterministically and for free, is everything downstream of the model: given ideal
//! extractions, does the pipeline attribute them to the right people? A failure there would
//! otherwise be indistinguishable from a model failure in the live numbers.
use std::collections::{BTreeMap, BTreeSet};

use cyberfriend_core::app::{
    asks::{
        evaluation::{
            ADDRESSEE_GATE, AddresseeLabel, DECISION_EXAMPLES, DECISION_PRECISION_GATE, EXAMPLES,
            Metrics, PRECISION_GATE, candidate_of, channel, decision_candidate_of, directory,
            evaluate, evaluate_decisions, person, started_at,
        },
        model::{Addressee, Ask, AskKind, AskPolicy, ExtractedAsk, ask_key},
        resolution::resolve_addressee,
    },
    decisions::model::{DecisionPolicy, ExtractedDecision},
};
use cyberfriend_core::testing::builders::ask_of;

/// What an ideal model would return as the addressee of a positive example, and whether it is a
/// group.
///
/// Written out rather than derived from the label, because the interesting case is exactly where the
/// two differ: "nadia" is what the message says, and nobody is what the pipeline must record.
fn ideal_hint(example_id: &str) -> (Option<&'static str>, bool) {
    match example_id {
        "mention-request" => (Some("leo"), false),
        "mention-question" => (Some("george"), false),
        "named-request" => (Some("clinton"), false),
        "group-request" => (Some("the platform team"), true),
        "group-question" => (Some("anyone"), true),
        "unknown-name" => (Some("nadia"), false),
        "reply-request" | "reply-question" | "commitment" | "commitment-reply" => (None, false),
        other => panic!("no ideal extraction for {other}"),
    }
}

fn score(predictions: BTreeMap<&str, Vec<Ask>>) -> Metrics {
    evaluate(&predictions, &EXAMPLES, &AskPolicy::default())
}

fn score_decisions(predictions: BTreeMap<&str, Vec<ExtractedDecision>>) -> Metrics {
    evaluate_decisions(&predictions, &DECISION_EXAMPLES, &DecisionPolicy::default())
}

fn any_ask(kind: AskKind, confidence: f64) -> Ask {
    Ask {
        channel: channel(),
        requester: person("hezron").unwrap(),
        confidence,
        asked_at: started_at(),
        ..ask_of(1, kind, Addressee::Person(person("leo").unwrap()))
    }
}

fn a_decision(confidence: f64) -> ExtractedDecision {
    ExtractedDecision {
        summary: "deploy na sexta".into(),
        topic: "deploy".into(),
        confidence,
    }
}

#[test]
fn every_example_is_labelled_consistently() {
    let ids: BTreeSet<_> = EXAMPLES.iter().map(|e| e.example_id).collect();
    assert_eq!(ids.len(), EXAMPLES.len());
    for example in EXAMPLES {
        assert!(person(example.author).is_some(), "{example:?}");
        assert!(example.mentions.iter().all(|m| person(m).is_some()));
        assert!(
            example
                .reply_to
                .is_none_or(|(who, _)| person(who).is_some())
        );
        if let Some(AddresseeLabel::Person(name)) = example.expected.map(|e| e.addressee) {
            assert!(person(name).is_some(), "{example:?}");
        }
    }
}

/// Precision is the gate, so the set has to be able to fail on precision.
#[test]
fn the_set_contains_more_negatives_than_positives() {
    let positives = EXAMPLES.iter().filter(|e| e.expected.is_some()).count();
    assert!(positives < EXAMPLES.len() - positives);
}

/// An ask the candidate filter drops is never extracted at any quality.
#[test]
fn every_positive_example_survives_the_cost_filter() {
    for (index, example) in EXAMPLES.iter().enumerate() {
        let reaches = candidate_of(example, index).is_some();
        assert!(reaches || example.expected.is_none(), "{example:?}");
    }
}

/// Otherwise the precision measurement is flattered by the cost filter.
#[test]
fn most_negatives_reach_the_extractor() {
    let negatives = EXAMPLES.iter().enumerate();
    let negatives: Vec<_> = negatives.filter(|(_, e)| e.expected.is_none()).collect();
    let reaching = negatives
        .iter()
        .filter(|(index, example)| candidate_of(example, *index).is_some());
    assert!(reaching.count() >= negatives.len() - 2);
}

/// The model's job is held constant.
#[test]
fn resolution_reaches_the_labelled_addressee_from_ideal_extractions() {
    let mut predictions = BTreeMap::new();
    for (index, example) in EXAMPLES.iter().enumerate() {
        let Some(expected) = example.expected else {
            continue;
        };
        let candidate = candidate_of(example, index).unwrap();
        let (hint, addressee_is_group) = ideal_hint(example.example_id);
        let extracted = ExtractedAsk {
            kind: expected.kind,
            text: "the thing that was asked".into(),
            confidence: 0.9,
            addressee_hint: hint.map(str::to_owned),
            addressee_is_group,
        };
        let addressee = resolve_addressee(&candidate, &extracted, &directory());
        let message_id = candidate.message.platform_message_id;
        let ask = Ask {
            key: ask_key(message_id, expected.kind, &addressee),
            channel: candidate.channel().clone(),
            requester: candidate.message.author.clone(),
            ..ask_of(message_id, expected.kind, addressee)
        };
        predictions.insert(example.example_id, vec![ask]);
    }

    let metrics = score(predictions);
    assert_eq!(metrics.addressee_accuracy(), 1.0, "{}", metrics.report());
    assert_eq!(metrics.recall(), 1.0, "{}", metrics.report());
}

#[test]
fn precision_counts_an_ask_found_where_none_exists() {
    let metrics = score([("thanks", vec![any_ask(AskKind::Request, 0.9)])].into());
    assert_eq!(metrics.false_positives, 1);
    assert_eq!(metrics.precision(), 0.0);
}

#[test]
fn recall_counts_an_ask_that_was_missed() {
    let metrics = score(BTreeMap::new());
    assert_eq!(metrics.true_positives, 0);
    let positives = EXAMPLES.iter().filter(|e| e.expected.is_some()).count();
    assert_eq!(metrics.false_negatives, positives);
}

/// A request recorded as a commitment tells somebody they promised something.
#[test]
fn the_wrong_kind_is_not_a_match() {
    let wrong = any_ask(AskKind::Commitment, 0.9);
    let metrics = score([("mention-request", vec![wrong])].into());
    assert_eq!(metrics.true_positives, 0);
    assert_eq!(metrics.false_positives, 1);
}

/// They never reach an answer, so they cannot mislead anybody.
#[test]
fn sub_threshold_extractions_are_not_scored() {
    let metrics = score([("thanks", vec![any_ask(AskKind::Request, 0.1)])].into());
    assert_eq!(metrics.false_positives, 0);
}

#[test]
fn asserting_nothing_is_precise_not_wrong() {
    assert_eq!(Metrics::default().precision(), 1.0);
}

#[test]
fn the_gates_are_stated_and_favour_precision() {
    let gates = [ADDRESSEE_GATE, PRECISION_GATE];
    assert!(gates.is_sorted_by(|a, b| a < b));
}

#[test]
fn the_report_reads_as_it_always_has() {
    let metrics = score([("mention-request", vec![any_ask(AskKind::Request, 0.9)])].into());
    assert_eq!(
        metrics.report(),
        "precision=1.000 recall=0.100 f1=0.182 addressee=1.000 (tp=1 fp=0 fn=9)"
    );
}

// --- the decision set ------------------------------------------------------

#[test]
fn every_decision_example_is_labelled_consistently() {
    let ids: BTreeSet<_> = DECISION_EXAMPLES.iter().map(|e| e.example_id).collect();
    assert_eq!(ids.len(), DECISION_EXAMPLES.len());
    for example in DECISION_EXAMPLES {
        assert!(person(example.author).is_some(), "{example:?}");
        assert!(example.context.iter().all(|(who, _)| person(who).is_some()));
    }
}

#[test]
fn the_decision_set_covers_both_languages_and_can_fail_on_precision() {
    let ids = |decides: bool| {
        let examples = DECISION_EXAMPLES.iter().filter(|e| e.decides == decides);
        examples.map(|e| e.example_id).collect::<Vec<_>>()
    };
    let (positives, negatives) = (ids(true), ids(false));
    assert!(positives.len() <= negatives.len());
    for language in ["pt-", "en-"] {
        for set in [&positives, &negatives] {
            assert!(set.iter().any(|id| id.starts_with(language)), "{language}");
        }
    }
}

fn is_read(decides: bool) {
    for (index, example) in DECISION_EXAMPLES.iter().enumerate() {
        if example.decides == decides {
            let candidate = decision_candidate_of(example, index);
            assert!(candidate.is_some(), "{example:?}");
        }
    }
}

/// A decision the filter drops is never recorded at any quality.
#[test]
fn every_decision_survives_the_cost_filter() {
    is_read(true);
}

/// They share the markers, so the model, not the filter, is measured.
#[test]
fn every_near_miss_reaches_the_extractor() {
    is_read(false);
}

#[test]
fn the_proposal_is_shown_as_context_to_the_decision() {
    let mut examples = DECISION_EXAMPLES.iter().enumerate();
    let (index, example) = examples.find(|(_, e)| e.example_id == "pt-fechou").unwrap();
    let candidate = decision_candidate_of(example, index).unwrap();
    let shown: Vec<_> = candidate.context.iter().map(|m| &*m.content).collect();
    let said: Vec<_> = example.context.iter().map(|(_, said)| *said).collect();
    assert_eq!(shown, said);
}

#[test]
fn a_decision_found_in_a_proposal_is_a_false_positive() {
    let metrics = score_decisions([("pt-proposta", vec![a_decision(0.9)])].into());
    assert_eq!(metrics.false_positives, 1);
    assert_eq!(metrics.precision(), 0.0);
}

#[test]
fn ideal_decisions_meet_the_gate_and_weak_ones_are_not_scored() {
    let deciding = DECISION_EXAMPLES.iter().filter(|e| e.decides);
    let mut predictions: BTreeMap<_, _> = deciding
        .map(|e| (e.example_id, vec![a_decision(0.9)]))
        .collect();
    predictions.insert("pt-convite", vec![a_decision(0.3)]);
    let metrics = score_decisions(predictions);
    assert!(metrics.precision() >= DECISION_PRECISION_GATE);
    assert_eq!(metrics.recall(), 1.0);
}
