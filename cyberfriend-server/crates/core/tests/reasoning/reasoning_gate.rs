//! The relevance gate: what it refuses to do, mostly.
//!
//! The calibration numbers are synthetic. Real thresholds need our own corpus scored by a real
//! cross-encoder, and until that exists the gate ships disabled.
use cyberfriend_core::{
    app::reasoning::{
        evidence::Evidence,
        gate::{
            Calibration, CalibrationSample, CoverageBucket, GateReason, RefinementBudget,
            RelevanceGate, check_refinement_context_budget, relevance_score,
        },
    },
    domain::search::RelevanceSource,
    testing::reasoning::channel,
};

fn item(window_id: i64, score: f64, source: RelevanceSource) -> Evidence {
    Evidence::new(window_id, channel(100), "text", score, source)
}

fn reranked(window_id: i64, score: f64) -> Evidence {
    item(window_id, score, RelevanceSource::Reranked)
}

fn samples(buckets: &[(CoverageBucket, &[f64])]) -> Vec<CalibrationSample> {
    let of_bucket = |&(bucket, scores): &(CoverageBucket, &[f64])| {
        let sample = move |&score: &f64| CalibrationSample { bucket, score };
        scores.iter().map(sample).collect::<Vec<_>>()
    };
    buckets.iter().flat_map(of_bucket).collect()
}

/// Four buckets. Partial is "one message on topic, the rest is noise".
fn calibrated() -> Calibration {
    Calibration::from_samples(&samples(&[
        (CoverageBucket::Covered, &[0.62, 0.71, 0.88]),
        (CoverageBucket::Partial, &[0.48, 0.55, 0.66]),
        (CoverageBucket::UncoveredAdjacent, &[0.31, 0.40]),
        (CoverageBucket::UncoveredFar, &[0.02, 0.05, 0.09]),
    ]))
    .unwrap()
}

fn acting() -> RelevanceGate {
    RelevanceGate::new(calibrated(), true, true).unwrap()
}

#[test]
fn the_gate_is_off_by_default() {
    let gate = RelevanceGate::default();
    assert!(!gate.enabled());
    assert_eq!(*gate.calibration(), Calibration::default());
}

#[test]
fn enabling_the_gate_without_a_calibrated_reranker_refuses_to_boot() {
    let refused = RelevanceGate::new(Calibration::default(), true, false).err();
    assert!(refused.unwrap().to_string().contains("calibrated for"));
}

#[test]
fn the_evaluation_bypass_needs_the_gate() {
    let refused = RelevanceGate::new(calibrated(), false, true).err();
    assert!(refused.unwrap().to_string().contains("bypass"));
}

/// A fused RRF score gives first place about 0.016. Thresholding it as if it were a probability is a
/// silent misjudgement, so the accessor refuses.
#[test]
fn only_the_rerankers_own_score_is_ever_read() {
    let calibration = calibrated();
    let fused = item(1, 0.016, RelevanceSource::FusedRrf);
    assert_eq!(relevance_score(&fused, &calibration), None);
    assert_eq!(relevance_score(&reranked(2, 0.7), &calibration), Some(0.7));
}

#[test]
fn no_score_is_readable_from_an_uncalibrated_reranker() {
    let uncalibrated = Calibration::default();
    assert_eq!(relevance_score(&reranked(1, 0.9), &uncalibrated), None);
}

#[test]
fn a_candidate_without_a_reranker_score_makes_the_band_unreadable() {
    let mixed = [reranked(1, 0.01), item(2, 0.016, RelevanceSource::FusedRrf)];
    assert_eq!(acting().all_below_low_band(&mixed), None);
    let reason = acting().evaluate(&mixed).reason;
    assert_eq!(reason, GateReason::MissingRerankerScore);
}

#[test]
fn the_low_band_short_circuits_only_when_the_bypass_is_on() {
    let far_below = [reranked(1, 0.01), reranked(2, 0.02)];

    let reading_only = RelevanceGate::new(calibrated(), true, false).unwrap();
    assert_eq!(reading_only.all_below_low_band(&far_below), Some(true));
    let decision = reading_only.evaluate(&far_below);
    assert!(!decision.skip_evaluation());
    assert_eq!(decision.reason, GateReason::BypassDisabled);

    let decision = acting().evaluate(&far_below);
    assert!(decision.skip_evaluation());
    assert_eq!(decision.reason, GateReason::AllBelowLowBand);
}

#[test]
fn one_candidate_above_the_band_keeps_the_expensive_stage() {
    let decision = acting().evaluate(&[reranked(1, 0.01), reranked(2, 0.7)]);
    assert!(!decision.skip_evaluation());
    assert_eq!(decision.reason, GateReason::SomeAboveLowBand);
    assert_eq!(decision.best_score, Some(0.7));
}

#[test]
fn the_low_threshold_clears_the_uncovered_far_maximum() {
    let calibration = calibrated();
    assert!(calibration.low_threshold > 0.09);
    assert_eq!(calibration.excluded_score, 0.09);
    assert!(calibration.low_threshold < calibration.covered_floor);
}

/// A threshold equal to the score it exists to exclude does not exclude it.
#[test]
fn a_high_threshold_must_clear_the_partial_maximum() {
    let calibration = calibrated();
    assert!(calibration.high_threshold.unwrap() > calibration.partial_maximum);
}

/// Expected on this corpus: short windows put partial and covered on top of each other.
#[test]
fn the_high_band_is_dropped_when_no_covered_sample_clears_partial() {
    let overlapping = samples(&[
        (CoverageBucket::Covered, &[0.50, 0.55]),
        (CoverageBucket::Partial, &[0.60]),
        (CoverageBucket::UncoveredFar, &[0.05]),
    ]);
    let calibration = Calibration::from_samples(&overlapping).unwrap();
    assert_eq!(calibration.high_threshold, None);
}

#[test]
fn calibration_fails_when_no_threshold_separates_the_buckets() {
    let inseparable = samples(&[
        (CoverageBucket::Covered, &[0.30]),
        (CoverageBucket::UncoveredFar, &[0.35]),
    ]);
    let refused = Calibration::from_samples(&inseparable).unwrap_err();
    assert!(refused.to_string().contains("no separating low threshold"));
}

#[test]
fn calibration_requires_both_of_the_decisive_buckets() {
    let partial = samples(&[(CoverageBucket::Partial, &[0.5])]);
    let refused = Calibration::from_samples(&partial).unwrap_err();
    assert!(refused.to_string().contains("covered and uncovered-far"));
}

#[test]
fn the_rule_of_three_bound_is_reported_rather_than_implied() {
    assert_eq!(calibrated().sample_size, 11);
    let of = |sample_size| Calibration {
        sample_size,
        ..Calibration::default()
    };
    assert_eq!(of(12).rule_of_three_bound(), 0.25);
    assert_eq!(of(0).rule_of_three_bound(), 1.0);
}

fn budget(gate_enabled: bool, refinement_enabled: bool) -> RefinementBudget {
    RefinementBudget {
        gate_enabled,
        refinement_enabled,
        max_sources: 10,
        max_chunk_tokens: 1000,
        context_budget_tokens: 4000,
    }
}

#[test]
fn gate_plus_refinement_context_budget_is_checked_at_startup() {
    let refused = check_refinement_context_budget(budget(true, true)).unwrap_err();
    assert!(refused.to_string().contains("unrefined size"));
}

#[test]
fn neither_feature_alone_produces_the_starvation_risk() {
    for (gate, refinement) in [(true, false), (false, true), (false, false)] {
        let checked = check_refinement_context_budget(budget(gate, refinement));
        assert_eq!(checked, Ok(()), "{gate} {refinement}");
    }
}
