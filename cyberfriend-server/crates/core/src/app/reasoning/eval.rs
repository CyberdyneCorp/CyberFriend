//! Measuring the thing, deterministically.
//!
//! - **Abstention is a scored outcome, not a failure.** If "I found nothing" counts against a
//!   configuration, tuning drives the system towards confabulation.
//! - **Report per-example deltas, not aggregates.** "Helped on 3, hurt on 7" is invisible in a mean.
//!
//! Comparing two runs across different dataset versions is an error rather than a caveat.
use std::collections::{BTreeMap, BTreeSet};

use indexmap::{IndexMap, IndexSet};

use super::contract::AnswerPath;

fn top(retrieved: &[i64], k: usize) -> &[i64] {
    &retrieved[..k.min(retrieved.len())]
}

fn hits(retrieved: &[i64], relevant: &IndexSet<i64>) -> usize {
    let distinct: BTreeSet<_> = retrieved.iter().collect();
    distinct
        .into_iter()
        .filter(|id| relevant.contains(*id))
        .count()
}

pub fn recall_at_k(retrieved: &[i64], relevant: &IndexSet<i64>, k: usize) -> f64 {
    if relevant.is_empty() {
        return 0.0;
    }
    hits(top(retrieved, k), relevant) as f64 / relevant.len() as f64
}

pub fn precision_at_k(retrieved: &[i64], relevant: &IndexSet<i64>, k: usize) -> f64 {
    let top = top(retrieved, k);
    if top.is_empty() {
        return 0.0;
    }
    hits(top, relevant) as f64 / top.len() as f64
}

pub fn reciprocal_rank(retrieved: &[i64], relevant: &IndexSet<i64>) -> f64 {
    let first = retrieved.iter().position(|id| relevant.contains(id));
    first.map_or(0.0, |index| 1.0 / (index + 1) as f64)
}

pub fn mean_reciprocal_rank(results: &[(Vec<i64>, IndexSet<i64>)]) -> f64 {
    if results.is_empty() {
        return 0.0;
    }
    let ranks = results
        .iter()
        .map(|(r, relevant)| reciprocal_rank(r, relevant));
    ranks.sum::<f64>() / results.len() as f64
}

/// Binary-gain DCG: a hit at rank i contributes 1 / log2(i + 1).
pub fn dcg_at_k(retrieved: &[i64], relevant: &IndexSet<i64>, k: usize) -> f64 {
    let ranked = top(retrieved, k).iter().zip(2..);
    ranked
        .filter(|(id, _)| relevant.contains(*id))
        .map(|(_, rank): (_, i32)| 1.0 / f64::from(rank).log2())
        .sum()
}

pub fn ndcg_at_k(retrieved: &[i64], relevant: &IndexSet<i64>, k: usize) -> f64 {
    let best: Vec<_> = relevant.iter().copied().collect();
    let ideal = dcg_at_k(&best, relevant, k);
    if ideal == 0.0 {
        return 0.0;
    }
    dcg_at_k(retrieved, relevant, k) / ideal
}

/// The four ways an answer-or-abstain decision can land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbstentionOutcome {
    CorrectAnswer,
    CorrectAbstention,
    /// Answered a question nothing in the corpus supports: far worse than a missed answer.
    Confabulation,
    MissedAnswer,
}

impl AbstentionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CorrectAnswer => "correct_answer",
            Self::CorrectAbstention => "correct_abstention",
            Self::Confabulation => "confabulation",
            Self::MissedAnswer => "missed_answer",
        }
    }

    pub fn correct(self) -> bool {
        matches!(self, Self::CorrectAnswer | Self::CorrectAbstention)
    }
}

/// Scores one example. Abstaining on an unanswerable question is a success.
pub fn score_abstention(answerable: bool, abstained: bool) -> AbstentionOutcome {
    match (answerable, abstained) {
        (true, true) => AbstentionOutcome::MissedAnswer,
        (true, false) => AbstentionOutcome::CorrectAnswer,
        (false, true) => AbstentionOutcome::CorrectAbstention,
        (false, false) => AbstentionOutcome::Confabulation,
    }
}

/// One example's outcome, keyed by a stable id so runs can be matched.
#[derive(Clone, Debug, PartialEq)]
pub struct ExampleResult {
    pub example_id: String,
    pub metrics: BTreeMap<String, f64>,
    pub abstention: AbstentionOutcome,
    pub path: AnswerPath,
    pub seconds: f64,
    pub model_calls: u32,
    pub prompt_tokens: u64,
}

impl ExampleResult {
    pub fn new(example_id: impl Into<String>) -> Self {
        Self {
            example_id: example_id.into(),
            metrics: BTreeMap::new(),
            abstention: AbstentionOutcome::CorrectAnswer,
            path: AnswerPath::Fixed,
            seconds: 0.0,
            model_calls: 0,
            prompt_tokens: 0,
        }
    }
}

/// One evaluation run, pinned to the dataset version it scored.
#[derive(Clone, Debug, PartialEq)]
pub struct RunReport {
    pub dataset_version: String,
    pub results: Vec<ExampleResult>,
}

/// Per-question cost and latency.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PathCost {
    pub questions: f64,
    pub seconds: f64,
    pub model_calls: f64,
    pub prompt_tokens: f64,
}

impl RunReport {
    pub fn by_id(&self) -> IndexMap<&str, &ExampleResult> {
        let results = self.results.iter();
        results.map(|r| (r.example_id.as_str(), r)).collect()
    }

    pub fn abstention_accuracy(&self) -> f64 {
        if self.results.is_empty() {
            return 0.0;
        }
        let correct = self.results.iter().filter(|r| r.abstention.correct());
        correct.count() as f64 / self.results.len() as f64
    }

    /// One path's cost, so the loop's price is visible next to whatever quality it bought.
    pub fn cost(&self, path: AnswerPath) -> PathCost {
        let rows: Vec<_> = self.results.iter().filter(|r| r.path == path).collect();
        if rows.is_empty() {
            return PathCost::default();
        }
        let count = rows.len() as f64;
        let mean = |of: fn(&ExampleResult) -> f64| rows.iter().map(|r| of(r)).sum::<f64>() / count;
        PathCost {
            questions: count,
            seconds: mean(|r| r.seconds),
            model_calls: mean(|r| f64::from(r.model_calls)),
            prompt_tokens: mean(|r| r.prompt_tokens as f64),
        }
    }

    fn metrics(&self) -> BTreeSet<&str> {
        let metrics = self.results.iter().flat_map(|r| r.metrics.keys());
        metrics.map(String::as_str).collect()
    }

    fn ids(&self) -> BTreeSet<&str> {
        self.results.iter().map(|r| r.example_id.as_str()).collect()
    }
}

/// Two runs scored different datasets. Their numbers are not comparable.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot compare runs over different datasets: '{before}' and '{after}'")]
pub struct DatasetMismatch {
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExampleDelta {
    pub example_id: String,
    pub metric: String,
    pub before: f64,
    pub after: f64,
}

impl ExampleDelta {
    pub fn change(&self) -> f64 {
        self.after - self.before
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub shared_metrics: Vec<String>,
    pub only_in_before: Vec<String>,
    pub only_in_after: Vec<String>,
    pub only_in_before_examples: Vec<String>,
    pub only_in_after_examples: Vec<String>,
    pub deltas: Vec<ExampleDelta>,
}

impl Comparison {
    pub fn helped(&self, metric: &str) -> Vec<&ExampleDelta> {
        self.changed(metric, |change| change > 0.0)
    }

    pub fn hurt(&self, metric: &str) -> Vec<&ExampleDelta> {
        self.changed(metric, |change| change < 0.0)
    }

    fn changed(&self, metric: &str, counts: fn(f64) -> bool) -> Vec<&ExampleDelta> {
        let of_metric = self.deltas.iter().filter(|d| d.metric == metric);
        of_metric.filter(|d| counts(d.change())).collect()
    }
}

/// Compares two runs example by example.
///
/// Only the metric intersection is compared, and what each side had that the other lacked is
/// reported: a metric in one run only is a change in what was measured.
pub fn compare(before: &RunReport, after: &RunReport) -> Result<Comparison, DatasetMismatch> {
    if before.dataset_version != after.dataset_version {
        return Err(DatasetMismatch {
            before: before.dataset_version.clone(),
            after: after.dataset_version.clone(),
        });
    }
    let owned = |names: BTreeSet<&str>| names.into_iter().map(str::to_owned).collect::<Vec<_>>();
    let (before_ids, after_ids) = (before.ids(), after.ids());
    let (before_metrics, after_metrics) = (before.metrics(), after.metrics());
    let shared: BTreeSet<_> = &before_metrics & &after_metrics;
    let (before_by_id, after_by_id) = (before.by_id(), after.by_id());

    let mut deltas = Vec::new();
    for id in &before_ids & &after_ids {
        let (old, new) = (&before_by_id[id].metrics, &after_by_id[id].metrics);
        let scored_twice = shared
            .iter()
            .filter_map(|metric| Some((*metric, *old.get(*metric)?, *new.get(*metric)?)));
        deltas.extend(scored_twice.map(|(metric, before, after)| ExampleDelta {
            example_id: id.into(),
            metric: metric.into(),
            before,
            after,
        }));
    }
    Ok(Comparison {
        only_in_before: owned(&before_metrics - &after_metrics),
        only_in_after: owned(&after_metrics - &before_metrics),
        shared_metrics: owned(shared),
        only_in_before_examples: owned(&before_ids - &after_ids),
        only_in_after_examples: owned(&after_ids - &before_ids),
        deltas,
    })
}
