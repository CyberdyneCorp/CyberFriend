//! The reasoning loop: the minority path, for questions with sub-goals.
//!
//! It plans a question into separable lines of enquiry and runs the same corrective cycle for each,
//! against **one shared budget**: a per-step one would let the planner multiply the cost of a run by
//! emitting more steps. The viewer is resolved once, before planning, and threaded through every
//! retrieval.
//!
//! A run may also be offered federated tools, and call one. Both happen once, from the person's
//! question, *before* anything is retrieved: asking afterwards would put content written by anyone
//! in the server between the question and the tools.
//!
//! A call is proposed by a model and disposed of by a guard. The loop never learns whether a refusal
//! was a missing permit or a missing confirmation: a refused, failed or slow call is a run that
//! answers from what it has.
use std::sync::Arc;

use async_trait::async_trait;

use super::{
    budgets::{BudgetLedger, ModelCharge},
    contract::{
        AnswerPath, Decision, RunOutcome, RunRecord, TerminalCause, abstention_answer, status_of,
    },
    evidence::EvidenceLedger,
    fixed::{
        CorrectiveDriver, FinishedCycle, GatherResult, consulted_channels, failed_run, finish_run,
        initial_query, write_answer,
    },
    ports::{
        ExternalTool, FederatedSurface, Planner, Synthesizer, ToolCall, ToolCompletion, ToolSurface,
    },
    scope::retrieval_viewer,
    service::{ExternalScope, LoopPath},
    stages::prompt_context,
};
use crate::{
    app::authorization::{ActionOrigin, InvocationRequest},
    domain::identity::Viewer,
    ports::answers::{Answer, Question},
    pytext,
};

pub const DEFAULT_MAX_SUB_QUESTIONS: usize = 3;

/// Decision name under which the offered federated tools are recorded.
pub const FEDERATION: &str = "federation";

/// Decision name under which what came of those tools is recorded. Separate from [`FEDERATION`], so
/// a record tells "offered and not wanted" from "wanted and refused" from "wanted and answered".
pub const FEDERATION_CALL: &str = "federation_call";

/// Decision and model-usage name for decomposing a question.
pub const PLAN_STAGE: &str = "plan";

/// The outcome of a call that was made and answered.
const INVOKED: &str = "invoked";

/// Said when a question sent only outside comes back with nothing. Not `NOTHING_FOUND`, which is a
/// claim about messages this run never searched.
pub const NOTHING_EXTERNAL: &str =
    "I couldn't get an answer from the outside sources I can reach just now.";

const CAUSE_PRECEDENCE: [TerminalCause; 6] = [
    TerminalCause::EvidenceSufficient,
    TerminalCause::ConfigurationBlocked,
    TerminalCause::AccessBlocked,
    TerminalCause::BudgetExhausted,
    TerminalCause::NoProgress,
    TerminalCause::CorpusEmpty,
];

/// Folds the per-sub-question cycles into the one shape both paths return.
///
/// The reported cause is the most actionable one: evidence found anywhere makes the run answerable;
/// otherwise a configuration or access cause outranks a plain empty corpus.
pub fn combine(results: Vec<GatherResult>) -> GatherResult {
    let found = |cause: &TerminalCause| results.iter().any(|r| r.cause == *cause);
    let cause = CAUSE_PRECEDENCE.into_iter().find(found);
    let mut combined = GatherResult::new(cause.unwrap_or(TerminalCause::CorpusEmpty));
    combined.abstained = true;
    for result in results {
        combined.access_blocked |= result.access_blocked;
        combined.abstained &= result.abstained;
        combined.queries.extend(result.queries);
        combined.decisions.extend(result.decisions);
        combined.blocked_actions.extend(result.blocked_actions);
    }
    combined
}

/// Plan, gather per sub-question, answer once from everything gathered.
pub struct ReasoningLoop {
    driver: CorrectiveDriver,
    planner: Arc<dyn Planner>,
    synthesizer: Arc<dyn Synthesizer>,
    max_sub_questions: usize,
    /// `None` is the whole of "this deployment has no federation".
    tools: Option<Arc<dyn ToolSurface>>,
}

/// What one run is spending and holding.
struct Run {
    spend: BudgetLedger,
    evidence: EvidenceLedger,
}

impl ReasoningLoop {
    pub fn new(
        driver: CorrectiveDriver,
        planner: Arc<dyn Planner>,
        synthesizer: Arc<dyn Synthesizer>,
    ) -> Self {
        Self {
            driver,
            planner,
            synthesizer,
            max_sub_questions: DEFAULT_MAX_SUB_QUESTIONS,
            tools: None,
        }
    }

    #[must_use]
    pub fn with_max_sub_questions(mut self, limit: usize) -> Self {
        self.max_sub_questions = limit;
        self
    }

    #[must_use]
    pub fn with_tools(mut self, tools: Arc<dyn ToolSurface>) -> Self {
        self.tools = Some(tools);
        self
    }

    fn new_run(&self) -> Run {
        Run {
            spend: self.driver.new_ledger(),
            evidence: EvidenceLedger::new(),
        }
    }

    /// Asks the tool surface what this question may see, and records it.
    ///
    /// No decision means the deployment has no federation at all, which is how a record tells
    /// "nothing was relevant" from "nothing is wired".
    fn offer_tools(
        &self,
        question: &Question,
        scope: &ExternalScope<'_>,
    ) -> (Vec<ExternalTool>, Option<Decision>) {
        let Some(tools) = &self.tools else {
            return (Vec::new(), None);
        };
        // The question, and only the question. Scoping only narrows: the surface's own routing
        // decided what may be offered at all.
        let mut offered = tools.offer(&question.text);
        offered.retain(|tool| scope.admits(tool));
        let mut names: Vec<_> = offered.iter().map(|t| t.qualified_name.as_str()).collect();
        names.sort_unstable();
        tracing::info!(count = names.len(), tools = ?names, "reasoning.federation.offered");
        let outcome = format!("{}_tools_offered", names.len());
        let decision = Decision::driver(FEDERATION, outcome).with_detail(names.join(", "));
        (offered, Some(decision))
    }

    /// Asks the model whether a tool is wanted, and calls the one it names.
    ///
    /// Once per run, whatever the model asks for: there is no second round in which a tool result
    /// could ask for another. That is the cost bound, and it is structural. Everything here
    /// degrades to a decision on the record and a run that carries on.
    async fn call_tool(
        &self,
        question: &Question,
        offered: &[ExternalTool],
        run: &mut Run,
    ) -> anyhow::Result<Vec<Decision>> {
        let Some(surface) = self.tools.as_ref().and_then(|tools| tools.federated()) else {
            return Ok(Vec::new());
        };
        if offered.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(reached) = run.spend.exhausted() {
            // Checked before the model is asked: a proposal a run cannot afford to act on is money
            // spent on nothing.
            let outcome = format!("budget_{}", reached.as_str());
            return Ok(vec![Decision::driver(FEDERATION_CALL, outcome)]);
        }
        let started = run.spend.now();
        let Some(proposal) = propose(surface, question, offered).await else {
            return Ok(vec![Decision::driver(FEDERATION_CALL, "proposal_failed")]);
        };
        run.spend.charge_model_call(ModelCharge {
            stage: FEDERATION_CALL,
            model: &proposal.model,
            prompt_tokens: proposal.prompt_tokens,
            completion_tokens: proposal.completion_tokens,
            started_at: Some(started),
            ..ModelCharge::default()
        });
        let Some(call) = proposal.call else {
            let unwanted = Decision::by_stage(FEDERATION_CALL, "no_tool_requested", 1);
            return Ok(vec![unwanted]);
        };
        let requested =
            Decision::by_stage(FEDERATION_CALL, "tool_requested", 1).with_detail(&call.name);
        if !offered.iter().any(|tool| tool.qualified_name == call.name) {
            // The surface re-checks against its own routing, which is wider than a narrowed offer.
            let refused = Decision::driver(FEDERATION_CALL, "not_offered").with_detail(&call.name);
            return Ok(vec![requested, refused]);
        }
        // Charged before the call, so a tool that hangs costs what one that answered would have.
        run.spend.charge_tool_calls(1);
        let started = run.spend.now();
        let name = call.name.clone();
        let invoked = invoke(surface, question, call, &mut run.evidence).await?;
        let failed = invoked.outcome() != INVOKED;
        run.spend
            .record_tool(&name, invoked.outcome(), failed, started);
        Ok(vec![requested, invoked])
    }

    /// Decomposes the question, or falls back to asking it as it stands.
    ///
    /// This is where memory does its work, turning "and last month?" into a lookup. What the planner
    /// writes is only ever a query: retrieval under this run's viewer decides what comes back.
    async fn plan(
        &self,
        question: &Question,
        spend: &mut BudgetLedger,
    ) -> anyhow::Result<(Decision, Vec<String>)> {
        let started = spend.now();
        let context = prompt_context(question);
        let plan = self
            .planner
            .plan(&question.text, self.max_sub_questions, &context)
            .await?;
        spend.charge_model_call(ModelCharge {
            stage: PLAN_STAGE,
            model: &plan.model,
            calls: plan.model_calls,
            prompt_tokens: plan.prompt_tokens,
            completion_tokens: plan.completion_tokens,
            started_at: Some(started),
        });
        let mut sub_questions = plan.sub_questions;
        sub_questions.truncate(self.max_sub_questions);
        if sub_questions.is_empty() {
            sub_questions.push(question.text.clone());
        }
        let outcome = format!("{}_sub_questions", sub_questions.len());
        let decision = Decision::by_stage(PLAN_STAGE, outcome, plan.model_calls);
        Ok((decision, sub_questions))
    }

    /// One corrective cycle per sub-question, until the shared budget runs out.
    async fn gather_each(
        &self,
        sub_questions: &[String],
        viewer: &Viewer,
        run: &mut Run,
    ) -> anyhow::Result<Vec<GatherResult>> {
        let mut results = Vec::new();
        for sub in sub_questions {
            let query = initial_query(sub);
            let gathered = self
                .driver
                .gather(sub, viewer, query, &mut run.spend, &mut run.evidence)
                .await?;
            results.push(gathered);
            if run.spend.exhausted().is_some() {
                break;
            }
        }
        Ok(results)
    }

    async fn external_answer(
        &self,
        question: &Question,
        scope: &ExternalScope<'_>,
        run: &mut Run,
        decisions: &mut Vec<Decision>,
    ) -> anyhow::Result<Answer> {
        let answer = if run.evidence.external().is_empty() {
            abstention_answer()
        } else if scope.verbatim {
            verbatim_answer(&run.evidence)
        } else {
            let writer = self.synthesizer.as_ref();
            write_answer(
                writer,
                question,
                &run.evidence,
                &mut run.spend,
                decisions,
                false,
            )
            .await?
        };
        if answer.abstained {
            return Ok(Answer {
                text: NOTHING_EXTERNAL.into(),
                ..answer
            });
        }
        Ok(answer)
    }
}

#[async_trait]
impl LoopPath for ReasoningLoop {
    fn can_reach_outside(&self) -> bool {
        self.tools.is_some()
    }

    async fn run(&self, question: &Question, consult_outside: bool) -> anyhow::Result<RunOutcome> {
        let viewer = retrieval_viewer(question);
        let mut run = self.new_run();
        // Offered either way: an offer sends nothing anywhere, and tells an operator an empty offer
        // from a federation that is not wired.
        let (offered, offer) = self.offer_tools(question, &ExternalScope::default());
        let mut leading: Vec<_> = offer.into_iter().collect();
        if consult_outside {
            // Before planning and retrieval, so that nothing anyone in the server wrote is in
            // context when a call to another system is chosen.
            leading.extend(self.call_tool(question, &offered, &mut run).await?);
        } else if !offered.is_empty() {
            leading.push(Decision::driver(FEDERATION_CALL, "deferred_corpus_first"));
        }
        let (plan, sub_questions) = self.plan(question, &mut run.spend).await?;
        leading.push(plan);

        let results = match self.gather_each(&sub_questions, &viewer, &mut run).await {
            Ok(results) => results,
            Err(error) => return failed_run(AnswerPath::Loop, &run.spend, error),
        };
        let truncated = results.len() < sub_questions.len();
        let mut gathered = combine(results);
        leading.append(&mut gathered.decisions);
        gathered.decisions = leading;
        if !run.evidence.external().is_empty() {
            // Abstaining would say "I couldn't find anything" over evidence in hand. The cause stays
            // `corpus_empty`, so the record still says where the silence was.
            gathered.abstained = false;
        }
        if truncated {
            // Whatever was found does not cover the plan, and the answer says so.
            gathered.cause = TerminalCause::BudgetExhausted;
        }
        let cycle = FinishedCycle {
            path: AnswerPath::Loop,
            gathered,
            evidence: run.evidence,
            sub_questions,
        };
        finish_run(question, cycle, run.spend, self.synthesizer.as_ref()).await
    }

    async fn run_external(
        &self,
        question: &Question,
        scope: &ExternalScope<'_>,
    ) -> anyhow::Result<RunOutcome> {
        let mut run = self.new_run();
        let (offered, offer) = self.offer_tools(question, scope);
        let mut decisions: Vec<_> = offer.into_iter().collect();
        decisions.extend(self.call_tool(question, &offered, &mut run).await?);
        decisions.push(Decision::driver("corpus", "skipped_external_only"));
        let answer = self
            .external_answer(question, scope, &mut run, &mut decisions)
            .await?;
        let cause = if !answer.abstained {
            TerminalCause::EvidenceSufficient
        } else if offered.is_empty() {
            TerminalCause::ConfigurationBlocked
        } else {
            TerminalCause::NoProgress
        };
        let record = RunRecord {
            spend: run.spend.spend(),
            decisions,
            evidence_window_ids: run.evidence.window_ids().into_iter().collect(),
            ..RunRecord::new(AnswerPath::Loop, status_of(&answer), cause)
        };
        Ok(RunOutcome {
            answer: Answer {
                consulted_channels: Some(consulted_channels(&run.evidence)),
                ..answer
            },
            record,
            evidence: run.evidence.items(),
        })
    }
}

/// The model's request, or `None` if asking for it failed.
///
/// The completion's own prose is discarded by the caller: this model has been given no evidence, so
/// anything it wrote would be its own knowledge.
async fn propose(
    surface: &dyn FederatedSurface,
    question: &Question,
    offered: &[ExternalTool],
) -> Option<ToolCompletion> {
    let tools: Vec<_> = offered.iter().map(ExternalTool::definition).collect();
    surface
        .propose(&question.text, &tools)
        .await
        .inspect_err(|error| tracing::warn!(%error, "reasoning.federation.proposal_failed"))
        .ok()
}

/// Takes the model's request to the guard, and folds in what comes back.
async fn invoke(
    surface: &dyn FederatedSurface,
    question: &Question,
    call: ToolCall,
    evidence: &mut EvidenceLedger,
) -> anyhow::Result<Decision> {
    let tool = call.name;
    let request = InvocationRequest {
        // The asker's own values, so a guard can refuse one the model invented.
        asker_values: question.asker_values.clone(),
        // From the audience, never the arguments: who reads the reply decides what may be shown.
        private: question.audience.is_private(),
        direct: question.audience.is_direct(),
        ..InvocationRequest::new(
            question.asker.person.clone(),
            &question.text,
            &tool,
            call.arguments,
            // True because the call is proposed before anything is retrieved: the model that named
            // this tool had the person's question in front of it and nothing else.
            ActionOrigin::RequesterRequest,
        )
    };
    let outcome = match surface.invoke(request).await {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::warn!(tool, %error, "reasoning.federation.call_failed");
            return Ok(Decision::driver(FEDERATION_CALL, "call_failed"));
        }
    };
    if !outcome.invoked {
        // The reason is not logged or acted on here: a loop that could read a refusal is a loop that
        // could try to route around it.
        tracing::info!(tool, "reasoning.federation.not_invoked");
        return Ok(Decision::driver(FEDERATION_CALL, "not_invoked").with_detail(outcome.detail));
    }
    let item = evidence.add_external(
        &outcome.text,
        &outcome.source_system,
        &outcome.attribution,
        "",
    )?;
    tracing::info!(
        tool,
        source_system = item.source_system,
        window_id = item.window_id,
        "reasoning.federation.invoked"
    );
    Ok(Decision::driver(FEDERATION_CALL, INVOKED).with_detail(outcome.source_system))
}

/// The external results' own lines, cited, with no model in between.
///
/// Each result opens with the adapter's line naming what it is, which the citation heading already
/// says. What is left is the figure, its time and its source: a model could only round one or lose
/// the other.
pub fn verbatim_answer(evidence: &EvidenceLedger) -> Answer {
    let items = evidence.external();
    let mut lines: Vec<&str> = Vec::new();
    for item in &items {
        let body: Vec<_> = pytext::lines(pytext::strip(&item.text))
            .filter(|line| !pytext::strip(line).is_empty())
            .collect();
        match body.as_slice() {
            [_, rest @ ..] if !rest.is_empty() => lines.extend(rest),
            only => lines.extend(only),
        }
    }
    let ids: Vec<_> = items.iter().map(|item| item.window_id).collect();
    Answer {
        citations: evidence.citations(&ids),
        ..Answer::new(lines.join("\n"))
    }
}
