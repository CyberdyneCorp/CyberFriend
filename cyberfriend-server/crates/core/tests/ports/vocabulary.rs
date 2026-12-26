//! The closed vocabularies of the reasoning loop.
use std::collections::BTreeSet;

use cyberfriend_core::app::reasoning::{
    capabilities::{
        LOOP_STAGES, ModelCapability, SCORING_STAGES, Stage, validate_model_capabilities,
    },
    features::FEATURES,
    verdicts::{Assessment, Score, Verdict},
};

/// The message is the one of the Python release.
#[test]
fn a_model_that_cannot_serve_a_stage_is_refused_by_capability_and_stage() {
    let stages = [
        Stage::Route,
        Stage::Plan,
        Stage::Evaluate,
        Stage::Synthesize,
        Stage::Score,
        Stage::FederatedTools,
    ];
    let chat = BTreeSet::from([ModelCapability::Chat]);
    let refused = validate_model_capabilities("gpt-x", &chat, &stages).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "model 'gpt-x' is missing required capability: structured_output (required by evaluate, \
         plan, score, synthesize); tool_calling (required by federated_tools)"
    );
}

#[test]
fn a_stage_is_only_held_to_what_it_needs() {
    let nothing = BTreeSet::new();
    assert!(validate_model_capabilities("m", &nothing, &[Stage::Route]).is_ok());
    let structured = BTreeSet::from([ModelCapability::Chat, ModelCapability::StructuredOutput]);
    assert!(validate_model_capabilities("m", &structured, &LOOP_STAGES).is_ok());
    assert!(validate_model_capabilities("m", &structured, &SCORING_STAGES).is_ok());
    assert!(validate_model_capabilities("m", &structured, &[Stage::FederatedTools]).is_err());
}

#[test]
fn features_are_distinct() {
    assert_eq!(BTreeSet::from(FEATURES).len(), FEATURES.len());
}

#[test]
fn a_score_outside_the_unit_interval_cannot_be_assessed() {
    for value in [-0.1, 1.5, f64::NAN] {
        assert!(Score::new(value).is_err(), "{value}");
    }
    let refused = Score::new(2.0).unwrap_err().to_string();
    assert_eq!(refused, "assessment score must be in [0, 1], got 2.0");
    let assessment = Assessment {
        score: Score::new(1.0).unwrap(),
        ..Assessment::new(Verdict::Sufficient)
    };
    assert_eq!(assessment.score.get(), 1.0);
}
