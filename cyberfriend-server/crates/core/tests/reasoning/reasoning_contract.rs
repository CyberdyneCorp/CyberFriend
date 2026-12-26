//! The shared contract, and the provenance record that must not lie.
//!
//! The invariant is enforced by the constructor, so a mis-attribution fails in a test rather than
//! being a misleading row in production.
use cyberfriend_core::app::reasoning::contract::{
    AnswerPath, DEPENDENCY_FAILED_TEXT, Decision, DecisionMaker, LoggingRunRecorder, NOTHING_FOUND,
    RunRecord, RunRecorder, RunStatus, TerminalCause, abstention_answer, failure_answer,
};

#[test]
fn a_decision_attributed_to_a_model_must_have_cost_a_model_call() {
    let refused = Decision::new("sufficiency", "sufficient", DecisionMaker::Model, 0).unwrap_err();
    assert!(refused.to_string().contains("attributed to a model"));
}

#[test]
fn a_cheap_signal_cannot_claim_model_calls() {
    let maker = DecisionMaker::RelevanceGate;
    let refused = Decision::new("sufficiency", "irrelevant", maker, 1).unwrap_err();
    assert!(refused.to_string().contains("cheap signal costs none"));
}

#[test]
fn every_non_model_maker_records_zero_model_calls() {
    for maker in [
        DecisionMaker::RelevanceGate,
        DecisionMaker::EmptyResult,
        DecisionMaker::Policy,
        DecisionMaker::Driver,
        DecisionMaker::Classifier,
    ] {
        let decision = Decision::new("d", "o", maker, 0).unwrap();
        assert_eq!(decision.model_calls(), 0, "{maker:?}");
    }
}

#[test]
fn abstention_is_a_successful_status_and_failure_is_not() {
    assert!(RunStatus::Abstained.successful());
    assert!(RunStatus::Answered.successful());
    assert!(!RunStatus::Failed.successful());
}

#[test]
fn abstention_and_failure_do_not_share_a_wording() {
    assert_eq!(abstention_answer().text, NOTHING_FOUND);
    assert!(abstention_answer().abstained);
    assert_eq!(failure_answer().text, DEPENDENCY_FAILED_TEXT);
    assert!(!failure_answer().abstained);
    assert_ne!(NOTHING_FOUND, DEPENDENCY_FAILED_TEXT);
}

#[test]
fn the_record_totals_the_model_calls_of_its_decisions() {
    let record = RunRecord {
        decisions: vec![
            Decision::classifier("route", "fixed"),
            Decision::new("sufficiency", "sufficient", DecisionMaker::Model, 1).unwrap(),
        ],
        ..RunRecord::new(
            AnswerPath::Fixed,
            RunStatus::Answered,
            TerminalCause::EvidenceSufficient,
        )
    };
    assert_eq!(record.model_calls(), 1);
    let named = record.decisions_named("route");
    assert_eq!(
        named.iter().map(|d| d.name()).collect::<Vec<_>>(),
        ["route"]
    );
}

#[test]
fn the_default_recorder_accepts_a_record() {
    LoggingRunRecorder.record(&RunRecord::new(
        AnswerPath::Loop,
        RunStatus::Abstained,
        TerminalCause::AccessBlocked,
    ));
}
