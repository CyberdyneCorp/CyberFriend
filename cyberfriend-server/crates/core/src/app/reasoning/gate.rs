//! The cheap signal that decides whether to pay for the expensive one.
//!
//! Where a cross-encoder has already scored candidates, that score answers "is any of this
//! relevant?" for free. Three things make acting on it safe:
//!
//! - **Only a calibrated cross-encoder score is ever thresholded**, through [`relevance_score`]. A
//!   fused RRF score is not a probability: first place is about 0.016.
//! - **The gate refuses to boot uncalibrated.**
//! - **The evaluation bypass is a separate flag, off by default**, and the low-band primitive does
//!   not consult it. Reading the band is always allowed; skipping a stage on it is not.
//!
//! Calibration uses four buckets, not two: partial evidence scores high because it genuinely
//! answers part of the question, so a threshold calibrated against uncovered data passes it as
//! complete. The band worth building for short messages is the low one, whose failure mode is paying
//! for a model call that could have been skipped.
use super::{errors::ConfigurationError, evidence::Evidence};
use crate::{domain::search::RelevanceSource, pyjson};

/// Separation added above an observed maximum: a threshold *equal* to the score it exists to
/// exclude does not exclude it.
pub const EPSILON: f64 = 1e-3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverageBucket {
    Covered,
    /// One message in the window is on topic, the rest is noise.
    Partial,
    /// Topically adjacent but absent: the source of the high outliers a naive gate mistakes for
    /// relevance.
    UncoveredAdjacent,
    UncoveredFar,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationSample {
    pub bucket: CoverageBucket,
    pub score: f64,
}

/// Thresholds, and the evidence for them.
#[derive(Clone, Debug, PartialEq)]
pub struct Calibration {
    pub low_threshold: f64,
    pub high_threshold: Option<f64>,
    /// The specific observation the low threshold exists to sit above. Carried in the data because
    /// a comment is what goes missing when the threshold is next adjusted.
    pub excluded_score: f64,
    pub covered_floor: f64,
    pub partial_maximum: f64,
    pub sample_size: usize,
    pub calibrated_for_answerability: bool,
    pub notes: String,
}

impl Default for Calibration {
    /// Uncalibrated. The gate cannot be enabled against it.
    fn default() -> Self {
        Self {
            low_threshold: 0.0,
            high_threshold: None,
            excluded_score: 0.0,
            covered_floor: 0.0,
            partial_maximum: 0.0,
            sample_size: 0,
            calibrated_for_answerability: false,
            notes: "uncalibrated: no cross-encoder samples supplied".into(),
        }
    }
}

impl Calibration {
    /// Upper bound on the true error rate at 95% confidence given zero observed failures. Zero
    /// failures at n=12 bounds it at about 25%: a clean sweep, not a validated margin.
    pub fn rule_of_three_bound(&self) -> f64 {
        if self.sample_size == 0 {
            1.0
        } else {
            (3.0 / self.sample_size as f64).min(1.0)
        }
    }

    /// Derives thresholds from scored, production-matched samples.
    ///
    /// The low threshold sits just above the uncovered-far maximum. The high one is given only if
    /// it clears the *partial* maximum and still leaves covered samples above it; on a
    /// short-message corpus it is usually unusable, and `None` is the honest outcome.
    pub fn from_samples(samples: &[CalibrationSample]) -> Result<Self, ConfigurationError> {
        let scores = |bucket| -> Vec<f64> {
            let of_bucket = samples.iter().filter(|s| s.bucket == bucket);
            of_bucket.map(|s| s.score).collect()
        };
        let covered = scores(CoverageBucket::Covered);
        let far = scores(CoverageBucket::UncoveredFar);
        let partial = scores(CoverageBucket::Partial);
        let (Some(covered_floor), Some(far_max)) = (minimum(&covered), maximum(&far)) else {
            return Err(ConfigurationError(format!(
                "calibration needs covered and uncovered-far samples; got {} covered and {} \
                 uncovered-far",
                covered.len(),
                far.len()
            )));
        };
        let low = far_max + EPSILON;
        if low >= covered_floor {
            return Err(ConfigurationError(format!(
                "no separating low threshold: uncovered-far reaches {}, but the covered floor is \
                 {}; a gate here would skip answerable questions",
                pyjson::float(far_max),
                pyjson::float(covered_floor)
            )));
        }
        let high = maximum(&partial).map(|partial| partial + EPSILON);
        let partial_max = maximum(&partial).unwrap_or(0.0);
        let size = samples.len();
        Ok(Self {
            low_threshold: low,
            high_threshold: high.filter(|high| covered.iter().any(|score| score > high)),
            excluded_score: far_max,
            covered_floor,
            partial_maximum: partial_max,
            sample_size: size,
            calibrated_for_answerability: true,
            notes: format!(
                "low threshold {low:.4} sits above the uncovered-far maximum {far_max:.4}; covered \
                 floor {covered_floor:.4}; partial maximum {partial_max:.4}; n={size}"
            ),
        })
    }
}

fn maximum(scores: &[f64]) -> Option<f64> {
    scores.iter().copied().reduce(f64::max)
}

fn minimum(scores: &[f64]) -> Option<f64> {
    scores.iter().copied().reduce(f64::min)
}

/// The only way a score reaches a threshold: nothing unless it is the reranker's own *and* the
/// reranker is calibrated for answerability.
pub fn relevance_score(item: &Evidence, calibration: &Calibration) -> Option<f64> {
    let usable = calibration.calibrated_for_answerability
        && item.relevance_source == RelevanceSource::Reranked;
    usable.then_some(item.score)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateReason {
    Disabled,
    BypassDisabled,
    MissingRerankerScore,
    AllBelowLowBand,
    SomeAboveLowBand,
    NoCandidates,
}

impl GateReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::BypassDisabled => "bypass_disabled",
            Self::MissingRerankerScore => "missing_reranker_score",
            Self::AllBelowLowBand => "all_below_low_band",
            Self::SomeAboveLowBand => "some_above_low_band",
            Self::NoCandidates => "no_candidates",
        }
    }
}

/// A decision reached without a model, so there is no model call to report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateDecision {
    pub reason: GateReason,
    pub best_score: Option<f64>,
}

impl GateDecision {
    pub fn skip_evaluation(&self) -> bool {
        self.reason == GateReason::AllBelowLowBand
    }
}

/// Reads the low band; skips the expensive stage only when told it may.
#[derive(Clone, Debug, Default)]
pub struct RelevanceGate {
    calibration: Calibration,
    enabled: bool,
    bypass: bool,
}

impl RelevanceGate {
    pub fn new(
        calibration: Calibration,
        enabled: bool,
        bypass_evaluation: bool,
    ) -> Result<Self, ConfigurationError> {
        if enabled && !calibration.calibrated_for_answerability {
            return Err(ConfigurationError(format!(
                "the relevance gate requires a cross-encoder calibrated for answerability; the \
                 configured reranker is not calibrated ({})",
                calibration.notes
            )));
        }
        if bypass_evaluation && !enabled {
            return Err(ConfigurationError(
                "evaluation bypass requires the relevance gate to be enabled".into(),
            ));
        }
        Ok(Self {
            calibration,
            enabled,
            bypass: bypass_evaluation,
        })
    }

    pub fn calibration(&self) -> &Calibration {
        &self.calibration
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether every candidate scores below the low threshold.
    ///
    /// Consults no bypass flag. `None` means these scores cannot say: no candidates, or no reranker
    /// score on one of them.
    pub fn all_below_low_band(&self, items: &[Evidence]) -> Option<bool> {
        Some(self.best_score(items)? < self.calibration.low_threshold)
    }

    fn best_score(&self, items: &[Evidence]) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        let scores: Option<Vec<f64>> = items
            .iter()
            .map(|item| relevance_score(item, &self.calibration))
            .collect();
        maximum(&scores?)
    }

    /// Whether the expensive evaluation may be skipped for this candidate set.
    pub fn evaluate(&self, items: &[Evidence]) -> GateDecision {
        let best_score = self.best_score(items);
        let reason = match best_score {
            _ if !self.enabled => GateReason::Disabled,
            _ if items.is_empty() => GateReason::NoCandidates,
            None => GateReason::MissingRerankerScore,
            Some(best) if best >= self.calibration.low_threshold => GateReason::SomeAboveLowBand,
            // The band says nothing here is relevant, but skipping a stage on that basis is a
            // separate decision with its own switch.
            Some(_) if !self.bypass => GateReason::BypassDisabled,
            Some(_) => GateReason::AllBelowLowBand,
        };
        GateDecision { reason, best_score }
    }
}

/// What the gate-plus-refinement startup check looks at.
#[derive(Clone, Copy, Debug)]
pub struct RefinementBudget {
    pub gate_enabled: bool,
    pub refinement_enabled: bool,
    pub max_sources: u64,
    pub max_chunk_tokens: u64,
    pub context_budget_tokens: u64,
}

/// Startup check for the gate-plus-refinement interaction.
///
/// When refinement allocates a shared context budget greedily and the gate skips an item, that item
/// still costs its full unrefined size, so one over-costed early source can push later, relevant
/// ones out. The risk exists only when both are enabled.
pub fn check_refinement_context_budget(check: RefinementBudget) -> Result<(), ConfigurationError> {
    let worst_case = check.max_sources * check.max_chunk_tokens;
    let both = check.gate_enabled && check.refinement_enabled;
    if !both || worst_case <= check.context_budget_tokens {
        return Ok(());
    }
    Err(ConfigurationError(format!(
        "gate and refinement are both enabled, so a skipped source still costs its unrefined size: \
         {} sources x {} tokens = {worst_case} exceeds the context budget of {}",
        check.max_sources, check.max_chunk_tokens, check.context_budget_tokens
    )))
}
