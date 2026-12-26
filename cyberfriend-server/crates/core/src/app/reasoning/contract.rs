//! One answer contract, produced identically by both paths.
//!
//! [`Answer`] is what the Discord surface sees; [`RunRecord`] is what an operator sees. Splitting
//! them lets the two outcomes that must be indistinguishable to a requester ("the corpus holds
//! nothing" and "the relevant content was not yours to read") stay distinguishable to an operator.
//!
//! Provenance is validated rather than described: a decision attributed to a model with no model
//! call, or to a cheap signal with one, cannot be constructed.
use std::sync::Arc;

use async_trait::async_trait;

use super::{budgets::Spend, evidence::Evidence, policy::BlockedAction};
use crate::ports::answers::{Answer, AnswerService, Question};

/// The single wording for every run that ends without an answer. Two would turn the reply into an
/// oracle for the existence of content the requester may not read.
pub const NOTHING_FOUND: &str = "I couldn't find anything about that in the messages you can see.";

/// Said only when retrieval itself failed. Rendering that as "I found nothing" reports an absence
/// of activity that was never established.
pub const DEPENDENCY_FAILED_TEXT: &str = "I couldn't search just now - the message index didn't \
     answer. Try again in a moment.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnswerPath {
    Fixed,
    Loop,
}

impl AnswerPath {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Loop => "loop",
        }
    }
}

/// Answered and abstained are both successes. Failure is a third thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunStatus {
    Answered,
    Abstained,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Abstained => "abstained",
            Self::Failed => "failed",
        }
    }

    /// Abstention is a success: scoring "I found nothing" as failure tunes a system into
    /// confabulating.
    pub fn successful(self) -> bool {
        self != Self::Failed
    }
}

/// Why the run ended, for operators only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TerminalCause {
    EvidenceSufficient,
    CorpusEmpty,
    AccessBlocked,
    ConfigurationBlocked,
    BudgetExhausted,
    NoProgress,
    DependencyFailed,
}

impl TerminalCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EvidenceSufficient => "evidence_sufficient",
            Self::CorpusEmpty => "corpus_empty",
            Self::AccessBlocked => "access_blocked",
            Self::ConfigurationBlocked => "configuration_blocked",
            Self::BudgetExhausted => "budget_exhausted",
            Self::NoProgress => "no_progress",
            Self::DependencyFailed => "dependency_failed",
        }
    }
}

/// What determined a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecisionMaker {
    Model,
    RelevanceGate,
    Heuristic,
    EmptyResult,
    Policy,
    Driver,
    Classifier,
}

impl DecisionMaker {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::RelevanceGate => "relevance_gate",
            Self::Heuristic => "heuristic",
            Self::EmptyResult => "empty_result",
            Self::Policy => "policy",
            Self::Driver => "driver",
            Self::Classifier => "classifier",
        }
    }

    pub fn is_model(self) -> bool {
        self == Self::Model
    }
}

/// A decision whose maker and model calls contradict each other.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MisattributedDecision(pub String);

/// One significant decision, and what it cost to reach.
///
/// The fields are private because the maker and the model calls must agree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    name: String,
    outcome: String,
    made_by: DecisionMaker,
    model_calls: u32,
    detail: String,
}

impl Decision {
    pub fn new(
        name: impl Into<String>,
        outcome: impl Into<String>,
        made_by: DecisionMaker,
        model_calls: u32,
    ) -> Result<Self, MisattributedDecision> {
        let decision = Self::unchecked(name.into(), outcome.into(), made_by, model_calls);
        let name = &decision.name;
        if made_by.is_model() && model_calls < 1 {
            return Err(MisattributedDecision(format!(
                "decision '{name}' is attributed to a model but records {model_calls} model calls"
            )));
        }
        if !made_by.is_model() && model_calls > 0 {
            return Err(MisattributedDecision(format!(
                "decision '{name}' was made by {} yet records {model_calls} model calls; a cheap \
                 signal costs none",
                made_by.as_str()
            )));
        }
        Ok(decision)
    }

    fn unchecked(name: String, outcome: String, made_by: DecisionMaker, model_calls: u32) -> Self {
        Self {
            name,
            outcome,
            made_by,
            model_calls,
            detail: String::new(),
        }
    }

    /// A stage's decision: a model's if it made calls, a heuristic's if it made none.
    pub fn by_stage(name: &str, outcome: impl Into<String>, model_calls: u32) -> Self {
        let made_by = if model_calls > 0 {
            DecisionMaker::Model
        } else {
            DecisionMaker::Heuristic
        };
        Self::unchecked(name.into(), outcome.into(), made_by, model_calls)
    }

    /// Reached by the run's own machinery, so no model call was paid for it.
    pub fn driver(name: &str, outcome: impl Into<String>) -> Self {
        Self::unchecked(name.into(), outcome.into(), DecisionMaker::Driver, 0)
    }

    pub fn classifier(name: &str, outcome: impl Into<String>) -> Self {
        Self::unchecked(name.into(), outcome.into(), DecisionMaker::Classifier, 0)
    }

    pub fn policy(name: &str, outcome: impl Into<String>) -> Self {
        Self::unchecked(name.into(), outcome.into(), DecisionMaker::Policy, 0)
    }

    pub fn relevance_gate(name: &str, outcome: impl Into<String>) -> Self {
        Self::unchecked(name.into(), outcome.into(), DecisionMaker::RelevanceGate, 0)
    }

    pub fn empty_result(name: &str, outcome: impl Into<String>) -> Self {
        Self::unchecked(name.into(), outcome.into(), DecisionMaker::EmptyResult, 0)
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn outcome(&self) -> &str {
        &self.outcome
    }

    pub fn made_by(&self) -> DecisionMaker {
        self.made_by
    }

    pub fn model_calls(&self) -> u32 {
        self.model_calls
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// The operator-facing account of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub path: AnswerPath,
    pub status: RunStatus,
    pub cause: TerminalCause,
    pub spend: Spend,
    pub decisions: Vec<Decision>,
    pub queries: Vec<String>,
    pub sub_questions: Vec<String>,
    pub evidence_window_ids: Vec<i64>,
    pub blocked_actions: Vec<BlockedAction>,
    /// What the run was for ([`features`](super::features)), set where the route is decided. Empty
    /// only on a record no answer service has named yet.
    pub feature: String,
}

impl RunRecord {
    pub fn new(path: AnswerPath, status: RunStatus, cause: TerminalCause) -> Self {
        Self {
            path,
            status,
            cause,
            spend: Spend::default(),
            decisions: Vec::new(),
            queries: Vec::new(),
            sub_questions: Vec::new(),
            evidence_window_ids: Vec::new(),
            blocked_actions: Vec::new(),
            feature: String::new(),
        }
    }

    pub fn model_calls(&self) -> u32 {
        self.decisions.iter().map(Decision::model_calls).sum()
    }

    pub fn decisions_named(&self, name: &str) -> Vec<&Decision> {
        self.decisions.iter().filter(|d| d.name == name).collect()
    }
}

/// What every path returns: the answer, and the record behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunOutcome {
    pub answer: Answer,
    pub record: RunRecord,
    /// The evidence the run held, carried for tracing and read by nothing else. The record keeps
    /// ids only because it is what gets logged; a tracer needs the messages each item came from, to
    /// withdraw the trace when one is deleted.
    pub evidence: Vec<Evidence>,
}

impl RunOutcome {
    /// The same outcome, its record named by the feature it was for.
    #[must_use]
    pub fn named(mut self, feature: &str) -> Self {
        self.record.feature = feature.into();
        self
    }
}

pub trait RunRecorder: Send + Sync {
    fn record(&self, run: &RunRecord);
}

/// A finished run, in full, for study rather than for operation.
///
/// Distinct from [`RunRecord`] because it carries content, so wherever it is sent inherits the
/// corpus's confidentiality.
#[derive(Clone, Debug, PartialEq)]
pub struct RunTrace {
    pub question: Question,
    pub answer: Answer,
    pub record: RunRecord,
    pub evidence: Vec<Evidence>,
    /// The language the answer is given in, as a short code (`en`, `pt`).
    pub language: String,
}

/// Records finished runs. Tracing observes; it never feeds a run.
#[async_trait]
pub trait RunTracer: Send + Sync {
    /// Must not block long. An error costs an operator a trace, never a requester an answer: the
    /// one caller, [`export_run`](super::tracing::export_run), logs it.
    async fn trace(&self, run: &RunTrace) -> anyhow::Result<()>;
}

/// The default. Exports nothing, because nobody configured anywhere to.
pub struct NoRunTracer;

#[async_trait]
impl RunTracer for NoRunTracer {
    async fn trace(&self, _: &RunTrace) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Default sink. Structured, so the cause is queryable, and never replied.
pub struct LoggingRunRecorder;

impl RunRecorder for LoggingRunRecorder {
    fn record(&self, run: &RunRecord) {
        let blocked: Vec<_> = run
            .blocked_actions
            .iter()
            .map(|b| b.action.as_str())
            .collect();
        tracing::info!(
            path = run.path.as_str(),
            status = run.status.as_str(),
            cause = run.cause.as_str(),
            attempts = run.spend.attempts,
            model_calls = run.spend.model_calls,
            tool_calls = run.spend.tool_calls,
            prompt_tokens = run.spend.prompt_tokens,
            elapsed_seconds = (run.spend.elapsed_seconds * 1000.0).round_ties_even() / 1000.0,
            evidence = run.evidence_window_ids.len(),
            ?blocked,
            "reasoning.run"
        );
    }
}

/// An answer service that also returns the record behind the answer.
///
/// Every answer service in the chain implements it, so the outermost one, the tracer's seam, sees
/// the run whichever service answered it. Implementing it is implementing [`AnswerService`].
#[async_trait]
pub trait RunAnswerService: Send + Sync {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome>;
}

#[async_trait]
impl<T: RunAnswerService + ?Sized> AnswerService for T {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        Ok(self.answer_run(question).await?.answer)
    }
}

/// A service that records no run, given a record: unnamed, which is what an unnamed record means.
pub struct Unrecorded(pub Arc<dyn AnswerService>);

#[async_trait]
impl RunAnswerService for Unrecorded {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        Ok(answered(self.0.answer(question).await?, ""))
    }
}

/// The outcome of an answer given without either reasoning path.
///
/// Obligations, decisions and the self-description are answered from rows or configuration, so
/// nothing is spent. A route that retrieves and synthesises on its own (catch-up, said-by) uses
/// [`answered_with`].
pub fn answered(answer: Answer, feature: &str) -> RunOutcome {
    answered_with(
        answer,
        feature,
        TerminalCause::EvidenceSufficient,
        Spend::default(),
        Vec::new(),
        Vec::new(),
    )
}

/// [`answered`], with what the route spent, decided and held, so its trace is as complete as a
/// reasoning path's.
pub fn answered_with(
    answer: Answer,
    feature: &str,
    cause: TerminalCause,
    spend: Spend,
    decisions: Vec<Decision>,
    evidence: Vec<Evidence>,
) -> RunOutcome {
    let status = if cause == TerminalCause::DependencyFailed {
        RunStatus::Failed
    } else {
        status_of(&answer)
    };
    let mut evidence_window_ids: Vec<_> = evidence.iter().map(|e| e.window_id).collect();
    evidence_window_ids.sort_unstable();
    evidence_window_ids.dedup();
    RunOutcome {
        answer,
        record: RunRecord {
            feature: feature.into(),
            spend,
            decisions,
            evidence_window_ids,
            ..RunRecord::new(AnswerPath::Fixed, status, cause)
        },
        evidence,
    }
}

/// How a run that could look ended.
pub fn status_of(answer: &Answer) -> RunStatus {
    if answer.abstained {
        RunStatus::Abstained
    } else {
        RunStatus::Answered
    }
}

/// The one abstention answer, whatever ended the run.
pub fn abstention_answer() -> Answer {
    Answer {
        abstained: true,
        ..Answer::new(NOTHING_FOUND)
    }
}

pub fn failure_answer() -> Answer {
    Answer::new(DEPENDENCY_FAILED_TEXT)
}
