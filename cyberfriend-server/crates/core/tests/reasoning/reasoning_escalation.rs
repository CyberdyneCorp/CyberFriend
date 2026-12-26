//! An abstaining fixed run escalates to the loop that can reach external tools.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        reasoning::{
            contract::{
                AnswerPath, RunAnswerService, RunOutcome, RunRecord, RunStatus, TerminalCause,
            },
            service::{CorpusPath, ExternalScope, LoopPath, ReasoningAnswerService},
        },
        routing::{Route, RoutingDecision},
    },
    ports::answers::{Answer, Question},
    testing::{Shared, reasoning::question},
};

/// A path that returns a fixed status and counts how often it ran.
struct StubPath {
    status: RunStatus,
    can_reach_outside: bool,
    runs: Shared<usize>,
}

fn stub(status: RunStatus, can_reach_outside: bool) -> Arc<StubPath> {
    Arc::new(StubPath {
        status,
        can_reach_outside,
        runs: Shared::default(),
    })
}

impl StubPath {
    fn outcome(&self) -> RunOutcome {
        *self.runs.lock() += 1;
        let cause = TerminalCause::EvidenceSufficient;
        RunOutcome {
            answer: Answer::new("stub"),
            record: RunRecord::new(AnswerPath::Fixed, self.status, cause),
            evidence: Vec::new(),
        }
    }
}

#[async_trait]
impl CorpusPath for StubPath {
    async fn run(&self, _question: &Question) -> anyhow::Result<RunOutcome> {
        Ok(self.outcome())
    }
}

#[async_trait]
impl LoopPath for StubPath {
    fn can_reach_outside(&self) -> bool {
        self.can_reach_outside
    }

    async fn run(&self, _: &Question, _consult_outside: bool) -> anyhow::Result<RunOutcome> {
        Ok(self.outcome())
    }

    async fn run_external(
        &self,
        _: &Question,
        _: &ExternalScope<'_>,
    ) -> anyhow::Result<RunOutcome> {
        Ok(self.outcome())
    }
}

async fn ask(fixed: &Arc<StubPath>, loop_: &Arc<StubPath>, text: &str) -> RunOutcome {
    let always_fixed = |_: &str| RoutingDecision {
        route: Route::Fixed,
        signals: BTreeSet::new(),
        model_calls: 0,
    };
    let service = ReasoningAnswerService::new(fixed.clone(), loop_.clone())
        .with_classifier(Arc::new(always_fixed));
    service.answer_run(&question(text)).await.unwrap()
}

/// The fixed path carries nearly every question and searches only the corpus. Without escalation
/// every external tool is unreachable for exactly the questions it exists for.
#[tokio::test]
async fn an_abstaining_fixed_run_escalates_to_the_tool_capable_loop() {
    let fixed = stub(RunStatus::Abstained, false);
    let loop_ = stub(RunStatus::Answered, true);
    let outcome = ask(&fixed, &loop_, "who wrote the novel Dune").await;

    assert_eq!(loop_.runs.get(), 1);
    assert_eq!(outcome.record.status, RunStatus::Answered);
    let mut decisions = outcome.record.decisions.iter();
    assert!(decisions.any(|d| d.outcome() == "fixed_abstained_trying_external_tools"));
}

/// The team's own conversations always win when they have an answer.
#[tokio::test]
async fn a_corpus_answer_is_never_second_guessed_by_the_web() {
    let fixed = stub(RunStatus::Answered, false);
    let loop_ = stub(RunStatus::Answered, true);
    ask(&fixed, &loop_, "when is the espresso machine repair").await;
    assert_eq!(loop_.runs.get(), 0);
}

#[tokio::test]
async fn no_escalation_without_external_tools() {
    let fixed = stub(RunStatus::Abstained, false);
    let loop_ = stub(RunStatus::Answered, false);
    ask(&fixed, &loop_, "anything").await;
    assert_eq!(loop_.runs.get(), 0);
}

/// An escalation that finds nothing says nothing the first run did not.
#[tokio::test]
async fn an_escalation_that_also_abstains_keeps_the_original() {
    let fixed = stub(RunStatus::Abstained, false);
    let loop_ = stub(RunStatus::Abstained, true);
    let outcome = ask(&fixed, &loop_, "anything").await;
    assert_eq!(loop_.runs.get(), 1);
    assert_eq!(outcome.record.status, RunStatus::Abstained);
}
