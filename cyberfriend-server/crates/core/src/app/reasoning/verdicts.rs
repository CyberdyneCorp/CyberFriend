//! What the critic is allowed to say.
//!
//! The evaluator returns a verdict and a score, never prose: free-form text leaves nothing to route
//! on, and is model output being read as an instruction by the next stage. An enumerated verdict
//! makes the corrective policy a pure function over a finite domain.

/// The complete set of judgements the evaluator may return.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Verdict {
    /// The evidence answers the question.
    Sufficient,
    /// Some of the question is covered. Partial evidence scores high, because it genuinely answers
    /// part, which is why a gate calibrated against uncovered data waves it through as complete.
    Partial,
    /// Results came back and none of them bear on the question.
    Irrelevant,
    /// Retrieval returned nothing at all.
    Empty,
    /// The question admits several readings; the evidence cannot settle it.
    Ambiguous,
    /// The corpus cannot answer this, and retrying will not change that.
    Unanswerable,
}

impl Verdict {
    pub const ALL: [Self; 6] = [
        Self::Sufficient,
        Self::Partial,
        Self::Irrelevant,
        Self::Empty,
        Self::Ambiguous,
        Self::Unanswerable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sufficient => "sufficient",
            Self::Partial => "partial",
            Self::Irrelevant => "irrelevant",
            Self::Empty => "empty",
            Self::Ambiguous => "ambiguous",
            Self::Unanswerable => "unanswerable",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|verdict| verdict.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
#[error("assessment score must be in [0, 1], got {0:?}")]
pub struct ScoreOutOfRange(pub f64);

/// An assessment's score, from 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub struct Score(f64);

impl Score {
    pub fn new(value: f64) -> Result<Self, ScoreOutOfRange> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ScoreOutOfRange(value))
        }
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

/// A verdict, its score, and what it cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Assessment {
    pub verdict: Verdict,
    pub score: Score,
    /// Zero when a cheap signal reached the verdict: an empty result set, or the relevance gate.
    /// Provenance is recorded from this number.
    pub model_calls: u32,
    pub prompt_tokens: u64,
    pub suggested_query: Option<String>,
    pub completion_tokens: u64,
    pub model: String,
}

impl Assessment {
    /// A verdict reached without a model, scored 0; set the rest with struct update syntax.
    pub fn new(verdict: Verdict) -> Self {
        Self {
            verdict,
            score: Score::default(),
            model_calls: 0,
            prompt_tokens: 0,
            suggested_query: None,
            completion_tokens: 0,
            model: String::new(),
        }
    }
}
