//! The reasoning loop: several lines of enquiry, one permission scope.
use std::sync::Arc;

use cyberfriend_core::{
    app::reasoning::{
        agent_loop::ReasoningLoop,
        budgets::Budget,
        contract::{AnswerPath, DecisionMaker, RunOutcome, RunStatus, TerminalCause},
        fixed::CorrectiveDriver,
        service::LoopPath,
        verdicts::Verdict,
    },
    ports::answers::Question,
    testing::reasoning::{
        CitingSynthesizer, FakePlanner, FakeRetrieval, ScriptedCritic, channels, evidence,
        evidence_in, question,
    },
};

struct Run<'a> {
    retrieval: &'a Arc<FakeRetrieval>,
    plan: &'a [&'a str],
    verdict: Verdict,
    attempts: u32,
}

impl<'a> Run<'a> {
    fn planning(retrieval: &'a Arc<FakeRetrieval>, plan: &'a [&'a str]) -> Self {
        Self {
            retrieval,
            plan,
            verdict: Verdict::Sufficient,
            attempts: 6,
        }
    }

    async fn ask(self, question: &Question) -> RunOutcome {
        let critic = ScriptedCritic::saying(&[self.verdict]);
        let driver = CorrectiveDriver::new(self.retrieval.clone(), critic)
            .with_budget(Budget::with_attempts(self.attempts).unwrap());
        let planner = FakePlanner::planning(self.plan);
        let writer = Arc::new(CitingSynthesizer::default());
        let loop_ = ReasoningLoop::new(driver, planner, writer);
        loop_.run(question, true).await.unwrap()
    }
}

#[tokio::test]
async fn a_question_with_several_sub_goals_retrieves_once_for_each() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)], vec![evidence(2)]]);
    let plan = ["what was asked of me", "what did I answer"];
    let run = Run::planning(&retrieval, &plan);
    let outcome = run.ask(&question("what do I need to do today")).await;

    assert_eq!(retrieval.queries(), plan);
    let cited: Vec<_> = outcome
        .answer
        .citations
        .iter()
        .map(|c| c.message_id)
        .collect();
    assert_eq!(cited, [10, 20]);
    assert_eq!(outcome.record.sub_questions, plan);
    assert_eq!(outcome.record.path, AnswerPath::Loop);
}

#[tokio::test]
async fn a_simple_lookup_is_not_expanded_into_several_retrievals() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let plan = ["what happened in infra"];
    let outcome = Run::planning(&retrieval, &plan)
        .ask(&question(plan[0]))
        .await;

    assert_eq!(retrieval.count(), 1);
    assert_eq!(outcome.record.sub_questions, plan);
}

#[tokio::test]
async fn a_planner_returning_nothing_asks_the_question_as_it_stands() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let asked = question("who owns deploys");
    let outcome = Run::planning(&retrieval, &[]).ask(&asked).await;

    assert_eq!(retrieval.queries(), ["who owns deploys"]);
    assert_eq!(outcome.record.sub_questions, ["who owns deploys"]);
}

/// The permission scope is resolved once and holds for the whole run: a step that reached past the
/// viewer would show up as content in the answer.
#[tokio::test]
async fn a_restricted_viewer_sees_no_restricted_content_at_any_step() {
    let private = vec![evidence_in(7, 300), evidence_in(8, 300)];
    let mixed = [vec![evidence(1)], private.clone()].concat();
    let retrieval = FakeRetrieval::serving([mixed, private]);
    let run = Run::planning(&retrieval, &["first line", "second line"]);
    let outcome = run.ask(&question("what happened")).await;

    assert_eq!(retrieval.count(), 2);
    for viewer in retrieval.viewers() {
        assert_eq!(viewer.visible_channels, channels(&[100]));
    }
    assert_eq!(outcome.answer.source_channels(), channels(&[100]));
    assert_eq!(outcome.record.evidence_window_ids, [1]);
}

#[tokio::test]
async fn the_budget_is_a_whole_run_bound_not_a_per_step_allowance() {
    let retrieval = FakeRetrieval::serving((1..10).map(|id| vec![evidence(id)]));
    let run = Run {
        attempts: 2,
        ..Run::planning(&retrieval, &["a", "b", "c", "d", "e"])
    };
    let outcome = run.ask(&question("what happened")).await;

    assert_eq!(retrieval.count(), 2);
    assert!(outcome.answer.partial);
    assert_eq!(outcome.record.cause, TerminalCause::BudgetExhausted);
}

#[tokio::test]
async fn finding_nothing_across_every_line_is_a_successful_abstention() {
    let retrieval = FakeRetrieval::serving([vec![]]);
    let run = Run {
        verdict: Verdict::Unanswerable,
        ..Run::planning(&retrieval, &["a", "b"])
    };
    let outcome = run.ask(&question("what happened")).await;

    assert!(outcome.answer.abstained);
    assert_eq!(outcome.record.status, RunStatus::Abstained);
    assert!(outcome.record.status.successful());
    assert_eq!(outcome.record.cause, TerminalCause::CorpusEmpty);
}

#[tokio::test]
async fn a_dependency_failure_mid_run_is_reported_as_a_failure() {
    let retrieval = FakeRetrieval::failing();
    let run = Run::planning(&retrieval, &["a", "b"]);
    let outcome = run.ask(&question("what happened")).await;

    assert_eq!(outcome.record.status, RunStatus::Failed);
    assert_eq!(outcome.record.cause, TerminalCause::DependencyFailed);
}

#[tokio::test]
async fn planning_is_recorded_with_the_model_calls_it_cost() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let run = Run::planning(&retrieval, &["a"]);
    let outcome = run.ask(&question("what happened")).await;

    let plan = outcome.record.decisions_named("plan")[0];
    assert_eq!(plan.made_by(), DecisionMaker::Model);
    assert_eq!(plan.model_calls(), 1);
}
