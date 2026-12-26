//! Tracing: what it must never cost, and who is not traced.
//!
//! A trace must never change an answer, and must never outlive the content it quotes. What the
//! Langfuse adapter does is tested with that adapter.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        optout::{OptOutRegistry, PersonPurge},
        reasoning::{
            agent_loop::ReasoningLoop,
            budgets::Budget,
            contract::{NoRunTracer, RunAnswerService, RunTrace, RunTracer},
            fixed::{CorrectiveDriver, FixedPath},
            service::ReasoningAnswerService,
            tracing::{OptOutAwareTracer, TraceWithdrawal, TracedAnswerService},
            verdicts::Verdict,
        },
    },
    domain::identity::PersonRef,
    ports::{
        answers::AnswerService,
        tracing::{TraceFinder, TraceIndex},
    },
    testing::{
        Shared,
        optout_registry::FakeRegistry,
        reasoning::{
            CitingSynthesizer, FakePlanner, FakeRetrieval, ScriptedCritic, evidence, question,
        },
        traces::{CapturingTracer, ExplodingTracer, FakeDeleter, FakeTraceIndex, run_trace},
    },
};

/// The reasoning service behind the tracer's seam, as composition builds it.
fn traced(windows: &[i64], tracer: Arc<dyn RunTracer>) -> TracedAnswerService {
    let writer = Arc::new(CitingSynthesizer::default());
    let retrieval = FakeRetrieval::serving([windows.iter().copied().map(evidence).collect()]);
    let driver = || {
        let critic = ScriptedCritic::saying(&[Verdict::Sufficient]);
        CorrectiveDriver::new(retrieval.clone(), critic)
            .with_budget(Budget::with_attempts(4).unwrap())
    };
    let planner = FakePlanner::planning(&["first", "second"]);
    let reasoning = ReasoningAnswerService::new(
        Arc::new(FixedPath::new(driver(), writer.clone())),
        Arc::new(ReasoningLoop::new(driver(), planner, writer)),
    );
    TracedAnswerService::new(Arc::new(reasoning), tracer)
}

// --- what a trace carries ---------------------------------------------

#[tokio::test]
async fn a_trace_carries_the_question_the_answer_and_the_evidence() {
    let tracer = Arc::new(CapturingTracer::default());
    let asked = question("what happened in infra yesterday");
    let answer = traced(&[1], tracer.clone()).answer(&asked).await.unwrap();

    let traces = tracer.0.get();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].question.text, asked.text);
    assert_eq!(traces[0].answer.text, answer.text);
    assert_eq!(traces[0].evidence[0].text, evidence(1).text);
}

/// Dropping the evidence when the service rebuilds the outcome would leave every trace holding an
/// answer with nothing behind it, and the message index with nothing to withdraw.
#[tokio::test]
async fn the_evidence_survives_the_service_rebuilding_the_outcome() {
    let tracer = Arc::new(CapturingTracer::default());
    let service = traced(&[1, 2], tracer.clone());
    let asked = question("what happened in infra");
    let outcome = service.answer_run(&asked).await.unwrap();
    assert!(!outcome.evidence.is_empty());
    assert_eq!(tracer.0.lock()[0].evidence.len(), outcome.evidence.len());
}

#[tokio::test]
async fn no_tracer_configured_exports_nothing_and_still_answers() {
    let service = traced(&[1], Arc::new(NoRunTracer));
    let asked = question("what happened in infra");
    assert!(!service.answer(&asked).await.unwrap().text.is_empty());
}

/// Guarded at the seam as well as in the adapter.
#[tokio::test]
async fn a_tracer_that_raises_does_not_cost_the_person_their_answer() {
    let service = traced(&[1], Arc::new(ExplodingTracer));
    let answer = service.answer(&question("what happened in infra")).await;
    let answer = answer.unwrap();
    assert!(!answer.text.is_empty());
    assert!(!answer.abstained);
}

// --- who is not traced ------------------------------------------------

fn trace_of(person_id: i64) -> RunTrace {
    run_trace(PersonRef::new("discord", person_id))
}

/// How many traces of one person's question leave, with person 7 opted out.
async fn exported(person_id: i64) -> usize {
    let registry = FakeRegistry::default();
    let opted_out = PersonRef::new("discord", 7);
    registry.excluded.lock().insert(opted_out);
    let inner = Arc::new(CapturingTracer::default());
    let tracer = OptOutAwareTracer::new(inner.clone(), Arc::new(registry));
    tracer.trace(&trace_of(person_id)).await.unwrap();
    inner.0.lock().len()
}

#[tokio::test]
async fn an_opted_out_asker_is_never_exported() {
    assert_eq!(exported(7).await, 0);
}

#[tokio::test]
async fn a_person_who_has_not_opted_out_is_exported() {
    assert_eq!(exported(8).await, 1);
}

struct Unreadable;

#[async_trait]
impl OptOutRegistry for Unreadable {
    async fn record_opt_out(&self, _: &PersonRef, _: &str) -> anyhow::Result<()> {
        unreachable!("tracing only reads")
    }

    async fn clear_opt_out(&self, _: &PersonRef) -> anyhow::Result<()> {
        unreachable!("tracing only reads")
    }

    async fn is_opted_out(&self, _: &PersonRef) -> anyhow::Result<bool> {
        anyhow::bail!("registry unavailable")
    }

    async fn purge_person(&self, _: &PersonRef) -> anyhow::Result<PersonPurge> {
        unreachable!("tracing only reads")
    }
}

/// Failing the other way would export on exactly the errors nobody sees.
#[tokio::test]
async fn an_unreadable_optout_registry_withholds_rather_than_exports() {
    let inner = Arc::new(CapturingTracer::default());
    let tracer = OptOutAwareTracer::new(inner.clone(), Arc::new(Unreadable));
    tracer.trace(&trace_of(1)).await.unwrap();
    assert!(inner.0.lock().is_empty());
}

// --- deletion ---------------------------------------------------------

#[tokio::test]
async fn deleting_a_traced_message_deletes_its_trace() {
    let index = Arc::new(FakeTraceIndex::holding(42, &["trace-a", "trace-b"]));
    let deleter = Arc::new(FakeDeleter::default());
    let withdrawal = TraceWithdrawal::new(index.clone(), deleter.clone(), None);
    assert!(withdrawal.mark_message(42).await.unwrap());
    assert_eq!(withdrawal.retry_pending().await.unwrap(), 2);
    assert_eq!(deleter.deleted.get(), ["trace-a", "trace-b"]);
    assert_eq!(index.confirmed.get(), ["trace-a", "trace-b"]);
}

#[tokio::test]
async fn a_message_that_was_never_traced_deletes_nothing() {
    let index = Arc::new(FakeTraceIndex::default());
    let deleter = Arc::new(FakeDeleter::default());
    let withdrawal = TraceWithdrawal::new(index, deleter.clone(), None);
    assert!(!withdrawal.mark_message(42).await.unwrap());
    withdrawal.retry_pending().await.unwrap();
    assert!(deleter.deleted.lock().is_empty());
}

#[tokio::test]
async fn an_unreachable_destination_leaves_the_deletion_pending() {
    let index = Arc::new(FakeTraceIndex::holding(42, &["trace-a"]));
    let deleter = Arc::new(FakeDeleter::default());
    deleter.unreachable.set(true);
    let withdrawal = TraceWithdrawal::new(index.clone(), deleter.clone(), None);

    assert!(withdrawal.mark_message(42).await.unwrap());
    assert_eq!(withdrawal.retry_pending().await.unwrap(), 0);
    assert!(index.confirmed.lock().is_empty());
    assert_eq!(index.pending(), ["trace-a"]);

    // The sweep finishes the job once it comes back.
    deleter.unreachable.set(false);
    assert_eq!(withdrawal.retry_pending().await.unwrap(), 1);
    assert_eq!(deleter.deleted.get(), ["trace-a"]);
    assert_eq!(index.confirmed.get(), ["trace-a"]);
}

/// What a search finds for each person; `None` when the destination refuses it.
struct FakeFinder(BTreeMap<i64, Option<Vec<String>>>);

#[async_trait]
impl TraceFinder for FakeFinder {
    async fn find_traces_by_user(&self, platform_user_id: i64) -> Option<Vec<String>> {
        self.0.get(&platform_user_id).cloned().unwrap_or_default()
    }
}

struct Search {
    index: Arc<FakeTraceIndex>,
    deleter: Arc<FakeDeleter>,
    withdrawal: TraceWithdrawal,
}

/// Person 7 opted out, and the destination answers a search for them with `found`.
fn searching(found: Option<Vec<String>>) -> Search {
    let index = Arc::new(FakeTraceIndex {
        searches: Shared::new(vec![7]),
        ..FakeTraceIndex::default()
    });
    let deleter = Arc::new(FakeDeleter::default());
    let finder = FakeFinder(BTreeMap::from([(7, found)]));
    let withdrawal = TraceWithdrawal::new(index.clone(), deleter.clone(), Some(Arc::new(finder)));
    Search {
        index,
        deleter,
        withdrawal,
    }
}

#[tokio::test]
async fn found_traces_are_marked_and_then_deleted() {
    let search = searching(Some(vec!["old-a".into(), "old-b".into()]));
    assert_eq!(search.withdrawal.search_askers().await.unwrap(), 2);
    assert_eq!(search.withdrawal.retry_pending().await.unwrap(), 2);
    assert_eq!(search.deleter.deleted.get(), ["old-a", "old-b"]);
}

#[tokio::test]
async fn a_search_the_destination_refused_stays_open() {
    let search = searching(None);
    assert_eq!(search.withdrawal.search_askers().await.unwrap(), 0);
    assert_eq!(search.index.open_asker_searches(10).await.unwrap(), [7]);
}
