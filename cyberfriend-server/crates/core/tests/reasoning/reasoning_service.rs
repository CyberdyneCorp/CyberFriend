//! The answer service: routing, and one contract from both paths.
use std::sync::Arc;

use cyberfriend_core::{
    app::reasoning::{
        agent_loop::ReasoningLoop,
        budgets::Budget,
        contract::{AnswerPath, DecisionMaker, RunAnswerService, RunRecord},
        fixed::{CorrectiveDriver, FixedPath},
        service::ReasoningAnswerService,
        verdicts::Verdict,
    },
    ports::answers::AnswerService,
    testing::reasoning::{
        CitingSynthesizer, FakePlanner, FakeRetrieval, Records, ScriptedCritic, evidence, question,
    },
};

const ROUTINE: &str = "what happened in infra";
const SEVERAL: &str = "what do I need to do today";

fn build(retrieval: &Arc<FakeRetrieval>) -> (ReasoningAnswerService, Arc<Records>) {
    let writer = Arc::new(CitingSynthesizer::default());
    let driver = || {
        CorrectiveDriver::new(
            retrieval.clone(),
            ScriptedCritic::saying(&[Verdict::Sufficient]),
        )
        .with_budget(Budget::with_attempts(4).unwrap())
    };
    let planner = FakePlanner::planning(&["first", "second"]);
    let records = Arc::new(Records::default());
    let service = ReasoningAnswerService::new(
        Arc::new(FixedPath::new(driver(), writer.clone())),
        Arc::new(ReasoningLoop::new(driver(), planner, writer)),
    )
    .with_recorder(records.clone());
    (service, records)
}

fn serving(windows: i64) -> Arc<FakeRetrieval> {
    FakeRetrieval::serving((1..=windows).map(|id| vec![evidence(id)]))
}

async fn record_of(retrieval: &Arc<FakeRetrieval>, text: &str) -> RunRecord {
    let (service, records) = build(retrieval);
    service.answer(&question(text)).await.unwrap();
    let mut records = records.0.get();
    assert_eq!(records.len(), 1);
    records.remove(0)
}

#[tokio::test]
async fn the_service_satisfies_the_answer_port() {
    let port: Arc<dyn AnswerService> = Arc::new(build(&serving(1)).0);
    assert!(!port.answer(&question(ROUTINE)).await.unwrap().abstained);
}

#[tokio::test]
async fn a_routine_question_takes_the_fixed_path() {
    let retrieval = serving(1);
    let record = record_of(&retrieval, "what happened in infra yesterday").await;
    assert_eq!(record.path, AnswerPath::Fixed);
    assert_eq!(retrieval.count(), 1);
}

#[tokio::test]
async fn a_question_with_sub_goals_takes_the_loop() {
    let retrieval = serving(2);
    let record = record_of(&retrieval, SEVERAL).await;
    assert_eq!(record.path, AnswerPath::Loop);
    assert_eq!(retrieval.count(), 2);
}

#[tokio::test]
async fn routing_is_recorded_as_costing_no_model_call() {
    let record = record_of(&serving(1), ROUTINE).await;
    let route = record.decisions_named("route")[0];
    assert_eq!(route.made_by(), DecisionMaker::Classifier);
    assert_eq!(route.model_calls(), 0);
}

#[tokio::test]
async fn both_paths_return_the_identical_contract_shape() {
    let mut paths = Vec::new();
    for (windows, text) in [(1, ROUTINE), (2, SEVERAL)] {
        let (service, records) = build(&serving(windows));
        let outcome = service.answer_run(&question(text)).await.unwrap();
        assert!(!outcome.answer.citations.is_empty(), "{text}");
        assert!(!outcome.answer.abstained, "{text}");
        assert!(outcome.record.status.successful(), "{text}");
        assert!(outcome.record.spend.attempts >= 1, "{text}");
        assert_eq!(records.0.get(), std::slice::from_ref(&outcome.record));
        paths.push(outcome.record.path);
    }
    assert_eq!(paths, [AnswerPath::Fixed, AnswerPath::Loop]);
}

#[tokio::test]
async fn answer_returns_only_the_answer_while_the_record_is_kept() {
    let (service, records) = build(&serving(1));
    let answer = service.answer(&question(ROUTINE)).await.unwrap();
    assert_eq!(answer.text, "here is what I found");
    assert_eq!(records.0.lock().len(), 1);
}
