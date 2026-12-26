//! The fixed corrective path, and the driver both paths share.
//!
//! Topology: `retrieve -> evaluate -> {answer | correct -> retrieve} -> answer`. No planning step,
//! the model never chooses what happens next, and the number of retrievals is bounded by the driver.
//!
//! The driver owns the budget. [`CorrectivePolicy`] is never handed the ledger, so a policy that
//! asks for another attempt forever still stops here.
use std::sync::Arc;

use async_trait::async_trait;

use super::{
    budgets::{Budget, BudgetLedger, ModelCharge},
    contract::{
        AnswerPath, Decision, RunOutcome, RunRecord, RunStatus, TerminalCause, abstention_answer,
        failure_answer, status_of,
    },
    errors::RetrievalUnavailable,
    evidence::{Evidence, EvidenceLedger},
    gate::RelevanceGate,
    policy::{
        Action, ActionContext, BlockedAction, CorrectivePolicy, MAX_RESULT_LIMIT, PolicyDecision,
        apply_action,
    },
    ports::{Critic, RetrievalTool, Synthesizer},
    scope::retrieval_viewer,
    service::CorpusPath,
    stages::prompt_context,
    verdicts::{Assessment, Score, Verdict},
};
use crate::{
    domain::{
        identity::{Channels, Viewer},
        search::SearchQuery,
    },
    ports::answers::{Answer, Question},
    pyjson,
};

/// Decision name under which every sufficiency judgement is recorded, cheap signal or model.
pub const SUFFICIENCY: &str = "sufficiency";

/// Stage name under which every synthesis model call is recorded.
pub const SYNTHESIS_STAGE: &str = "synthesis";

/// What one corrective cycle concluded, before any answer is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatherResult {
    pub cause: TerminalCause,
    pub access_blocked: bool,
    pub abstained: bool,
    pub queries: Vec<String>,
    pub decisions: Vec<Decision>,
    pub blocked_actions: Vec<BlockedAction>,
}

impl GatherResult {
    pub fn new(cause: TerminalCause) -> Self {
        Self {
            cause,
            access_blocked: false,
            abstained: false,
            queries: Vec::new(),
            decisions: Vec::new(),
            blocked_actions: Vec::new(),
        }
    }

    pub fn has_answerable_evidence(&self) -> bool {
        self.cause == TerminalCause::EvidenceSufficient
    }

    fn finish(mut self, cause: TerminalCause) -> Self {
        self.cause = cause;
        self
    }
}

/// Intent only. No channel set: permission is not a field on this object.
pub fn initial_query(question: &str) -> SearchQuery {
    SearchQuery::new(question)
}

/// Retrieve, evaluate, correct, within bounds it alone enforces.
pub struct CorrectiveDriver {
    retrieval: Arc<dyn RetrievalTool>,
    critic: Arc<dyn Critic>,
    policy: CorrectivePolicy,
    gate: RelevanceGate,
    budget: Budget,
}

impl CorrectiveDriver {
    /// The default policy and budget, and a gate that is off.
    pub fn new(retrieval: Arc<dyn RetrievalTool>, critic: Arc<dyn Critic>) -> Self {
        Self {
            retrieval,
            critic,
            policy: CorrectivePolicy::default(),
            gate: RelevanceGate::default(),
            budget: Budget::DEFAULT,
        }
    }

    #[must_use]
    pub fn with_policy(mut self, policy: CorrectivePolicy) -> Self {
        self.policy = policy;
        self
    }

    #[must_use]
    pub fn with_gate(mut self, gate: RelevanceGate) -> Self {
        self.gate = gate;
        self
    }

    #[must_use]
    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn new_ledger(&self) -> BudgetLedger {
        BudgetLedger::new(self.budget)
    }

    /// Runs the cycle until the driver, the policy, or progress stops it.
    pub async fn gather(
        &self,
        question: &str,
        viewer: &Viewer,
        mut query: SearchQuery,
        spend: &mut BudgetLedger,
        evidence: &mut EvidenceLedger,
    ) -> anyhow::Result<GatherResult> {
        let mut state = GatherResult::new(TerminalCause::NoProgress);
        let mut first = true;
        loop {
            if let Some((cause, reason)) = before_retrieval(&query, spend, evidence) {
                state.decisions.push(Decision::driver("stop", reason));
                return Ok(state.finish(cause));
            }
            state.queries.push(query.text.clone());
            let result = self.retrieval.retrieve(viewer, &query).await?;
            spend.charge_tool_calls(1);
            state.access_blocked |= result.access_blocked;
            let net_new = evidence.add(result.items.clone(), Some(&result.source_system));
            if !first && net_new == 0 {
                // Another attempt would cost money to arrive in the same place.
                let stop = Decision::driver("stop", "no_new_evidence");
                state.decisions.push(stop);
                return Ok(state.finish(TerminalCause::NoProgress));
            }
            first = false;

            let assessment = self
                .assess(question, &query, &result.items, spend, &mut state)
                .await?;
            let context = self.context(&query, evidence, spend);
            let decision = self.policy.decide(assessment.verdict, &context)?;
            state.decisions.push(
                Decision::policy("correction", decision.action.as_str())
                    .with_detail(assessment.verdict.as_str()),
            );
            if let Some(cause) = terminal_cause(assessment.verdict, &decision, spend, &state) {
                state.abstained = decision.action == Action::Abstain;
                state.blocked_actions.extend(decision.blocked);
                return Ok(state.finish(cause));
            }
            state.blocked_actions.extend(decision.blocked);
            let suggestion = assessment.suggested_query.as_deref();
            query = apply_action(query, decision.action, suggestion);
        }
    }

    fn context(
        &self,
        query: &SearchQuery,
        evidence: &EvidenceLedger,
        spend: &BudgetLedger,
    ) -> ActionContext {
        let attempts = self.budget.max_attempts.get();
        ActionContext {
            evidence_count: evidence.len(),
            // Reported so the policy can decline an action it could not complete; the driver
            // re-checks regardless.
            attempts_remaining: attempts.saturating_sub(spend.attempts()),
            has_time_range: query.since.is_some(),
            result_headroom: query.limit < MAX_RESULT_LIMIT,
            ..ActionContext::default()
        }
    }

    /// Judges the candidates, paying for a model call only when one is needed.
    async fn assess(
        &self,
        question: &str,
        query: &SearchQuery,
        items: &[Evidence],
        spend: &mut BudgetLedger,
        state: &mut GatherResult,
    ) -> anyhow::Result<Assessment> {
        if items.is_empty() {
            state.decisions.push(
                Decision::empty_result(SUFFICIENCY, Verdict::Empty.as_str())
                    .with_detail("retrieval returned no candidates"),
            );
            return Ok(Assessment::new(Verdict::Empty));
        }
        let gate = self.gate.evaluate(items);
        if gate.skip_evaluation() {
            let best = gate.best_score.unwrap_or(0.0);
            let (reason, shown) = (gate.reason.as_str(), pyjson::float(best));
            state.decisions.push(
                Decision::relevance_gate(SUFFICIENCY, Verdict::Irrelevant.as_str())
                    .with_detail(format!("{reason}: best score {shown}")),
            );
            return Ok(Assessment {
                score: Score::new(best)?,
                ..Assessment::new(Verdict::Irrelevant)
            });
        }
        let started = spend.now();
        let assessment = self.critic.assess(question, query, items).await?;
        spend.charge_model_call(ModelCharge {
            stage: SUFFICIENCY,
            model: &assessment.model,
            calls: assessment.model_calls,
            prompt_tokens: assessment.prompt_tokens,
            completion_tokens: assessment.completion_tokens,
            started_at: Some(started),
        });
        let verdict = assessment.verdict.as_str();
        let decision = Decision::by_stage(SUFFICIENCY, verdict, assessment.model_calls);
        state.decisions.push(decision);
        Ok(assessment)
    }
}

/// The two driver-side stops, checked before a retrieval is issued.
fn before_retrieval(
    query: &SearchQuery,
    spend: &mut BudgetLedger,
    evidence: &mut EvidenceLedger,
) -> Option<(TerminalCause, String)> {
    if !evidence.note_query(query) {
        return Some((TerminalCause::NoProgress, "equivalent_query".into()));
    }
    let reached = spend.begin_attempt().err()?;
    let reason = format!("budget_{}", reached.as_str());
    Some((TerminalCause::BudgetExhausted, reason))
}

/// Why the cycle ends with this decision, or `None` when it goes on.
fn terminal_cause(
    verdict: Verdict,
    decision: &PolicyDecision,
    spend: &BudgetLedger,
    state: &GatherResult,
) -> Option<TerminalCause> {
    match decision.action {
        Action::Answer => Some(answer_cause(verdict, decision, spend)),
        Action::Abstain if decision.blocked_by_configuration() => {
            Some(TerminalCause::ConfigurationBlocked)
        }
        Action::Abstain => Some(nothing_found_cause(state.access_blocked)),
        _ => None,
    }
}

/// Why the run stopped retrieving and answered.
///
/// Answering is also the fallback when a corrective action is unavailable. Recording that as having
/// found enough would hide a truncated run, and the answer would not be marked partial.
fn answer_cause(
    verdict: Verdict,
    decision: &PolicyDecision,
    spend: &BudgetLedger,
) -> TerminalCause {
    if verdict == Verdict::Sufficient {
        TerminalCause::EvidenceSufficient
    } else if decision.blocked_by_configuration() {
        TerminalCause::ConfigurationBlocked
    } else if spend.exhausted().is_some() {
        TerminalCause::BudgetExhausted
    } else {
        TerminalCause::NoProgress
    }
}

/// For the operator record only: both produce the identical reply.
fn nothing_found_cause(access_blocked: bool) -> TerminalCause {
    if access_blocked {
        TerminalCause::AccessBlocked
    } else {
        TerminalCause::CorpusEmpty
    }
}

/// Turns held evidence into a grounded answer, or abstains.
///
/// Citations are resolved against evidence the run actually holds, so neither an invented window id
/// nor remembered text (which carries none) can become one. An answer left with no citations is not
/// delivered as an answer.
pub async fn write_answer(
    synthesizer: &dyn Synthesizer,
    question: &Question,
    evidence: &EvidenceLedger,
    spend: &mut BudgetLedger,
    decisions: &mut Vec<Decision>,
    partial: bool,
) -> anyhow::Result<Answer> {
    let started = spend.now();
    let context = prompt_context(question);
    let grounded = synthesizer
        .synthesize(&question.text, &evidence.items(), &context)
        .await?;
    spend.charge_model_call(ModelCharge {
        stage: SYNTHESIS_STAGE,
        model: &grounded.model,
        calls: grounded.model_calls,
        prompt_tokens: grounded.prompt_tokens,
        completion_tokens: grounded.completion_tokens,
        started_at: Some(started),
    });
    let citations = evidence.citations(&grounded.cited_window_ids);
    if citations.is_empty() {
        decisions.push(Decision::driver("grounding", "no_resolvable_citations"));
        return Ok(abstention_answer());
    }
    Ok(Answer {
        citations,
        partial,
        ..Answer::new(grounded.text)
    })
}

/// The default path. One contract, produced without a reasoning loop.
pub struct FixedPath {
    driver: CorrectiveDriver,
    synthesizer: Arc<dyn Synthesizer>,
}

impl FixedPath {
    pub fn new(driver: CorrectiveDriver, synthesizer: Arc<dyn Synthesizer>) -> Self {
        Self {
            driver,
            synthesizer,
        }
    }
}

#[async_trait]
impl CorpusPath for FixedPath {
    async fn run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        let viewer = retrieval_viewer(question);
        let mut spend = self.driver.new_ledger();
        let mut evidence = EvidenceLedger::new();
        let query = initial_query(&question.text);
        let gathered = self
            .driver
            .gather(&question.text, &viewer, query, &mut spend, &mut evidence)
            .await;
        match gathered {
            Ok(gathered) => {
                let finished = FinishedCycle {
                    path: AnswerPath::Fixed,
                    gathered,
                    evidence,
                    sub_questions: Vec::new(),
                };
                finish_run(question, finished, spend, self.synthesizer.as_ref()).await
            }
            Err(error) => failed_run(AnswerPath::Fixed, &spend, error),
        }
    }
}

/// Everything a path has established before the answer is written.
pub struct FinishedCycle {
    pub path: AnswerPath,
    pub gathered: GatherResult,
    pub evidence: EvidenceLedger,
    pub sub_questions: Vec<String>,
}

/// Builds the shared contract from a finished cycle. Used by both paths.
pub async fn finish_run(
    question: &Question,
    cycle: FinishedCycle,
    mut spend: BudgetLedger,
    synthesizer: &dyn Synthesizer,
) -> anyhow::Result<RunOutcome> {
    let FinishedCycle {
        path,
        mut gathered,
        evidence,
        sub_questions,
    } = cycle;
    let mut decisions = std::mem::take(&mut gathered.decisions);
    let answer = if evidence.is_empty() || gathered.abstained {
        abstention_answer()
    } else {
        // A run that ran out of attempts or stopped making progress still answers from what it
        // holds, marked partial.
        let partial = !gathered.has_answerable_evidence();
        write_answer(
            synthesizer,
            question,
            &evidence,
            &mut spend,
            &mut decisions,
            partial,
        )
        .await?
    };
    let cause = recorded_cause(&gathered, answer.abstained);
    let record = RunRecord {
        spend: spend.spend(),
        decisions,
        queries: gathered.queries,
        sub_questions,
        evidence_window_ids: evidence.window_ids().into_iter().collect(),
        blocked_actions: gathered.blocked_actions,
        ..RunRecord::new(path, status_of(&answer), cause)
    };
    Ok(RunOutcome {
        // Every channel the run held evidence from, cited or not: a sentence can paraphrase a
        // window without citing it, and must not outlive a revocation for it.
        answer: Answer {
            consulted_channels: Some(consulted_channels(&evidence)),
            ..answer
        },
        record,
        evidence: evidence.items(),
    })
}

/// What an operator should act on: for a run that ends with nothing, the configuration, access or
/// the corpus. What mechanically ended the cycle stays in the decision trail.
fn recorded_cause(gathered: &GatherResult, abstained: bool) -> TerminalCause {
    if !abstained || gathered.cause == TerminalCause::ConfigurationBlocked {
        gathered.cause
    } else {
        nothing_found_cause(gathered.access_blocked)
    }
}

/// The channels a run's evidence came from, external sources included.
///
/// External evidence is filed under `ChannelRef(source_system, 0)` and kept: whether such a source
/// can be re-checked later is memory's decision to make.
pub fn consulted_channels(evidence: &EvidenceLedger) -> Channels {
    evidence.items().into_iter().map(|e| e.channel).collect()
}

/// A dependency failure, reported as a failure and never as "found nothing". Any other error is
/// handed back.
pub fn failed_run(
    path: AnswerPath,
    spend: &BudgetLedger,
    error: anyhow::Error,
) -> anyhow::Result<RunOutcome> {
    let unavailable = error.downcast::<RetrievalUnavailable>()?;
    let stop = Decision::driver("stop", "retrieval_unavailable").with_detail(unavailable.0);
    Ok(RunOutcome {
        // Nothing was retrieved, so the reply rests on no channel.
        answer: Answer {
            consulted_channels: Some(Channels::new()),
            ..failure_answer()
        },
        record: RunRecord {
            spend: spend.spend(),
            decisions: vec![stop],
            ..RunRecord::new(path, RunStatus::Failed, TerminalCause::DependencyFailed)
        },
        evidence: Vec::new(),
    })
}
