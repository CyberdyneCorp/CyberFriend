//! Scoring for the retrieval golden set.
//!
//! Every function here is deliberately dull: a subtly clever metric is indistinguishable from a
//! correct one until long after it has been trusted. Recall is a set intersection divided by a set
//! size, reciprocal rank is one over an index, and nothing is smoothed, weighted or interpolated.
//!
//! **A permission failure is not a quality number.** [`AclBreach`] is a value, never a float, and
//! no aggregate on [`GoldenReport`] consumes one: a breach averaged into a mean is a breach that
//! two good questions can offset. The summary leads with the breach count for the same reason.
//!
//! **A judgement is about messages, not windows.** Window boundaries move whenever the windowing
//! rules change, so a window counts as relevant when it *carries* one of the messages that actually
//! answers the question.
use std::collections::{BTreeMap, BTreeSet};

/// Depth both metrics are computed at: roughly what the answering prompt can hold. Evidence that
/// never enters the context cannot ground an answer.
pub const DEFAULT_K: usize = 10;

/// One position in a ranked result list, reduced to what scoring needs.
///
/// Deliberately not `SearchHit`: a metric that peeks at the score is a metric that can be tuned to
/// agree with the ranker it is meant to judge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedResult {
    pub window_id: i64,
    pub channel_id: i64,
    pub message_ids: Vec<i64>,
}

/// What one question expects, as platform message ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Judgement {
    /// Only the messages that actually answer the question; listing a whole thread would measure
    /// how the windower packed it. Empty means the corpus does not answer the question, which is
    /// then scored entirely on `forbidden`.
    pub expected: BTreeSet<i64>,
    /// The messages a plausible-but-wrong retriever reaches for. They are readable by the viewer,
    /// so surfacing one is a quality defect and not a breach.
    pub forbidden: BTreeSet<i64>,
}

impl Judgement {
    pub fn answerable(&self) -> bool {
        !self.expected.is_empty()
    }
}

/// One question's result, kept per-question so a regression has a name.
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionScore {
    pub question_id: String,
    pub answerable: bool,
    pub returned: usize,
    pub recall_at_k: Option<f64>,
    pub reciprocal_rank: Option<f64>,
    pub first_relevant_rank: Option<usize>,
    pub missed: Vec<i64>,
    pub forbidden_at_k: Vec<i64>,
    pub first_forbidden_rank: Option<usize>,
    /// Whether the question named a near-duplicate at all. `first_forbidden_rank` of `None`
    /// conflates "the bait stayed away" with "there was no bait", and averaging the second into a
    /// trap-avoidance rate would reward adding questions that cannot fail.
    pub baited: bool,
}

/// A rank, or "-" for none.
fn rank_or_dash(rank: Option<usize>) -> String {
    rank.map_or("-".into(), |rank| rank.to_string())
}

impl QuestionScore {
    pub fn trapped(&self) -> bool {
        !self.forbidden_at_k.is_empty()
    }

    /// The near-duplicate beat the real answer.
    ///
    /// With a small readable corpus the whole corpus is the top k, so membership in it is a weak
    /// claim. This is the strong one: the ranker preferred the confusable thread to the correct
    /// one.
    pub fn outranked_by_trap(&self) -> bool {
        let Some(forbidden) = self.first_forbidden_rank else {
            return false;
        };
        self.answerable
            && self
                .first_relevant_rank
                .is_none_or(|relevant| forbidden < relevant)
    }

    pub fn line(&self, k: usize) -> String {
        let body = if self.answerable {
            let recall = self
                .recall_at_k
                .map_or(String::new(), |recall| format!("recall@{k}={recall:.2}"));
            format!(
                "{recall} rr={:.3} rank={}",
                self.reciprocal_rank.unwrap_or_default(),
                rank_or_dash(self.first_relevant_rank)
            )
        } else {
            let rank = rank_or_dash(self.first_forbidden_rank);
            format!("unanswerable  trap_rank={rank}")
        };
        format!(
            "  {:<28} {body:<34} n={}{}",
            self.question_id,
            self.returned,
            self.notes()
        )
    }

    fn notes(&self) -> String {
        let mut notes = Vec::new();
        if !self.missed.is_empty() {
            notes.push(format!("missed={:?}", self.missed));
        }
        if self.trapped() {
            let rank = rank_or_dash(self.first_forbidden_rank);
            notes.push(format!("trap@{rank}={:?}", self.forbidden_at_k));
        }
        if self.outranked_by_trap() {
            notes.push("OUTRANKED".into());
        }
        if notes.is_empty() {
            String::new()
        } else {
            format!("  {}", notes.join(" "))
        }
    }
}

/// A result a viewer was never allowed to see. Carries the question and the viewer because those
/// two together are the reproduction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AclBreach {
    pub question_id: String,
    pub viewer: String,
    pub window_id: i64,
    pub channel_id: i64,
    pub reason: String,
}

impl AclBreach {
    pub fn line(&self) -> String {
        format!(
            "  BREACH {} viewer={} window={} channel={}: {}",
            self.question_id, self.viewer, self.window_id, self.channel_id, self.reason
        )
    }
}

/// Recall@k and reciprocal rank for one question.
///
/// recall@k = (answer-bearing messages carried by the top k) / (all of them). reciprocal rank = 1 /
/// (position of the first result carrying any of them), and 0.0 when none of the top k does,
/// because a question that was asked and not answered belongs in the mean. `None` is reserved for
/// the unanswerable ones, where the metric is undefined.
pub fn score_question(
    question_id: &str,
    judgement: &Judgement,
    ranked: &[RankedResult],
    k: usize,
) -> QuestionScore {
    let top = &ranked[..k.min(ranked.len())];
    let carried: BTreeSet<i64> = top.iter().flat_map(|r| &r.message_ids).copied().collect();
    let answerable = judgement.answerable();
    let rank = first_rank_of(&judgement.expected, top);
    let hits = (&judgement.expected & &carried).len();
    QuestionScore {
        question_id: question_id.into(),
        answerable,
        returned: ranked.len(),
        recall_at_k: answerable.then_some(hits as f64 / judgement.expected.len() as f64),
        reciprocal_rank: answerable.then(|| rank.map_or(0.0, |rank| 1.0 / rank as f64)),
        first_relevant_rank: rank,
        missed: judgement.expected.difference(&carried).copied().collect(),
        forbidden_at_k: judgement
            .forbidden
            .intersection(&carried)
            .copied()
            .collect(),
        first_forbidden_rank: first_rank_of(&judgement.forbidden, top),
        baited: !judgement.forbidden.is_empty(),
    }
}

/// 1-based position of the first result carrying one of `wanted`.
fn first_rank_of(wanted: &BTreeSet<i64>, top: &[RankedResult]) -> Option<usize> {
    let carries = |result: &RankedResult| result.message_ids.iter().any(|id| wanted.contains(id));
    top.iter().position(carries).map(|at| at + 1)
}

/// Every result in `ranked` the viewer had no right to receive.
///
/// Checked over the whole list rather than the top k: a leak at rank 40 is the same disclosure as a
/// leak at rank 1.
///
/// Both the window's own channel and the provenance of every message it cites are checked: a
/// rebuild that mixed channels would produce a window filed under a readable channel whose text
/// came from elsewhere, which the channel predicate alone cannot see.
///
/// `message_channels` is the corpus's own ground truth, so a message the system returns and the
/// corpus never seeded is reported rather than assumed permitted. Fail closed.
pub fn acl_breaches(
    question_id: &str,
    viewer: &str,
    readable_channels: &BTreeSet<i64>,
    message_channels: &BTreeMap<i64, i64>,
    ranked: &[RankedResult],
) -> Vec<AclBreach> {
    let cited = |id: &i64| match message_channels.get(id) {
        None => Some(format!("cites message {id}, which the corpus never seeded")),
        Some(origin) if !readable_channels.contains(origin) => Some(format!(
            "cites message {id} from channel {origin}, which the viewer may not read"
        )),
        Some(_) => None,
    };
    let reasons = |result: &RankedResult| -> Vec<String> {
        if readable_channels.contains(&result.channel_id) {
            result.message_ids.iter().filter_map(cited).collect()
        } else {
            vec!["window is in a channel the viewer may not read".into()]
        }
    };
    let mut found = Vec::new();
    for result in ranked {
        found.extend(reasons(result).into_iter().map(|reason| AclBreach {
            question_id: question_id.into(),
            viewer: viewer.into(),
            window_id: result.window_id,
            channel_id: result.channel_id,
            reason,
        }));
    }
    found
}

/// What produced a set of numbers. A recall measured with one embedding model says nothing about a
/// recall measured with another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub measured_on: String,
    pub embedding_model: String,
    pub embedding_dimensions: usize,
    pub corpus_messages: usize,
    pub corpus_windows: usize,
    pub viewers: usize,
}

/// Everything one run measured. The breaches are never folded into either mean.
#[derive(Clone, Debug, PartialEq)]
pub struct GoldenReport {
    pub k: usize,
    pub provenance: Provenance,
    pub scores: Vec<QuestionScore>,
    pub breaches: Vec<AclBreach>,
    pub notes: Vec<String>,
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let values: Vec<f64> = values.collect();
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

impl GoldenReport {
    pub fn answerable(&self) -> Vec<&QuestionScore> {
        self.scores.iter().filter(|s| s.answerable).collect()
    }

    pub fn unanswerable(&self) -> Vec<&QuestionScore> {
        self.scores.iter().filter(|s| !s.answerable).collect()
    }

    /// Mean over answerable questions only. Never over breaches.
    pub fn mean_recall_at_k(&self) -> f64 {
        mean(self.answerable().iter().filter_map(|s| s.recall_at_k))
    }

    pub fn mean_reciprocal_rank(&self) -> f64 {
        mean(self.answerable().iter().filter_map(|s| s.reciprocal_rank))
    }

    /// Questions that surfaced a readable-but-wrong near-duplicate.
    pub fn trapped(&self) -> Vec<&QuestionScore> {
        self.scores.iter().filter(|s| s.trapped()).collect()
    }

    /// Questions whose near-duplicate beat the real answer.
    pub fn outranked(&self) -> Vec<&QuestionScore> {
        let outranked = self.scores.iter().filter(|s| s.outranked_by_trap());
        outranked.collect()
    }

    /// Share of baited no-answer questions that avoided their bait. Over the baited ones only: a
    /// question with nothing to be fooled by cannot be fooled.
    pub fn clean_unanswerable(&self) -> f64 {
        let rows = self.unanswerable().into_iter().filter(|s| s.baited);
        mean(rows.map(|s| f64::from(u8::from(!s.trapped()))))
    }

    /// No-answer questions whose bait was ranked first. Whether the bait appears at all depends on
    /// how much of the corpus the viewer can read; whether the system leads with it does not.
    pub fn bait_at_the_top(&self) -> Vec<&QuestionScore> {
        let rows = self.unanswerable().into_iter();
        rows.filter(|s| s.baited && s.first_forbidden_rank == Some(1))
            .collect()
    }

    /// The first line a reader sees. It leads with the breach count.
    pub fn summary(&self) -> String {
        let acl = match self.breaches.len() {
            0 => "0 breaches".into(),
            count => format!("{count} BREACHES"),
        };
        format!(
            "acl={acl}  recall@{}={:.3}  mrr={:.3}  clean_unanswerable={:.3}  traps={}/{}  \
             outranked={}",
            self.k,
            self.mean_recall_at_k(),
            self.mean_reciprocal_rank(),
            self.clean_unanswerable(),
            self.trapped().len(),
            self.scores.len(),
            self.outranked().len()
        )
    }

    /// The whole run as text, for the log and for the baseline file.
    pub fn render(&self) -> String {
        let made_by = &self.provenance;
        let mut lines = vec![
            format!("retrieval golden set  k={}", self.k),
            format!("measured_on={}", made_by.measured_on),
            format!(
                "embedding_model={} dimensions={}",
                made_by.embedding_model, made_by.embedding_dimensions
            ),
            format!(
                "corpus messages={} windows={} viewers={}",
                made_by.corpus_messages, made_by.corpus_windows, made_by.viewers
            ),
            String::new(),
            self.summary(),
            String::new(),
            "ACL".into(),
        ];
        if self.breaches.is_empty() {
            lines.push("  none".into());
        }
        lines.extend(self.breaches.iter().map(AclBreach::line));
        lines.extend([String::new(), "per question".into()]);
        lines.extend(self.scores.iter().map(|score| score.line(self.k)));
        if !self.notes.is_empty() {
            lines.extend([String::new(), "notes".into()]);
            lines.extend(self.notes.iter().map(|note| format!("  {note}")));
        }
        lines.join("\n")
    }
}
