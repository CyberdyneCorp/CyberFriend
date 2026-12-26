//! The fixed corrective path, end to end, with fakes in place of models.
use std::sync::Arc;

use cyberfriend_core::{
    app::reasoning::{
        budgets::Budget,
        contract::{
            AnswerPath, DEPENDENCY_FAILED_TEXT, DecisionMaker, NOTHING_FOUND, RunOutcome,
            RunRecord, RunStatus, TerminalCause,
        },
        evidence::Evidence,
        fixed::{CorrectiveDriver, FixedPath, SUFFICIENCY},
        gate::{Calibration, CalibrationSample, CoverageBucket, RelevanceGate},
        service::CorpusPath,
        verdicts::Verdict,
    },
    domain::search::RelevanceSource,
    ports::answers::Question,
    testing::reasoning::{
        CitingSynthesizer, FakeRetrieval, ScriptedCritic, channels, evidence, evidence_in,
        question, question_seen_by,
    },
};

const DEPLOY: &str = "what happened with the deploy";

/// One run of the fixed path; what a test does not set has the default of the type.
struct Run {
    retrieval: Arc<FakeRetrieval>,
    critic: Arc<ScriptedCritic>,
    synthesizer: CitingSynthesizer,
    budget: Budget,
    gate: RelevanceGate,
}

impl Run {
    fn over(retrieval: &Arc<FakeRetrieval>) -> Self {
        Self {
            retrieval: retrieval.clone(),
            critic: ScriptedCritic::saying(&[Verdict::Sufficient]),
            synthesizer: CitingSynthesizer::default(),
            budget: Budget::DEFAULT,
            gate: RelevanceGate::default(),
        }
    }

    fn judged_by(self, critic: &Arc<ScriptedCritic>) -> Self {
        Self {
            critic: critic.clone(),
            ..self
        }
    }

    fn attempts(self, attempts: u32) -> Self {
        Self {
            budget: Budget::with_attempts(attempts).unwrap(),
            ..self
        }
    }

    async fn ask(self, question: &Question) -> RunOutcome {
        let driver = CorrectiveDriver::new(self.retrieval, self.critic)
            .with_gate(self.gate)
            .with_budget(self.budget);
        let path = FixedPath::new(driver, Arc::new(self.synthesizer));
        path.run(question).await.unwrap()
    }
}

fn one_each(windows: std::ops::Range<i64>) -> Arc<FakeRetrieval> {
    FakeRetrieval::serving(windows.map(|id| vec![evidence(id)]))
}

fn calibrated_gate() -> RelevanceGate {
    let samples = [
        (CoverageBucket::Covered, 0.7),
        (CoverageBucket::Partial, 0.5),
        (CoverageBucket::UncoveredFar, 0.05),
    ]
    .map(|(bucket, score)| CalibrationSample { bucket, score });
    RelevanceGate::new(Calibration::from_samples(&samples).unwrap(), true, true).unwrap()
}

fn far_below() -> Vec<Evidence> {
    vec![Evidence {
        score: 0.01,
        relevance_source: RelevanceSource::Reranked,
        ..evidence(1)
    }]
}

fn cited(outcome: &RunOutcome) -> Vec<i64> {
    let citations = outcome.answer.citations.iter();
    citations.map(|c| c.message_id).collect()
}

#[tokio::test]
async fn sufficient_evidence_answers_without_a_second_retrieval() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1), evidence(2)]]);
    let outcome = Run::over(&retrieval).ask(&question(DEPLOY)).await;

    assert_eq!(retrieval.count(), 1);
    assert_eq!(outcome.record.status, RunStatus::Answered);
    assert_eq!(outcome.record.cause, TerminalCause::EvidenceSufficient);
    assert_eq!(outcome.record.path, AnswerPath::Fixed);
    assert_eq!(cited(&outcome), [10, 20]);
    assert!(!outcome.answer.partial);
}

#[tokio::test]
async fn a_weak_first_pass_is_corrected_and_then_answered() {
    let retrieval = FakeRetrieval::serving([vec![], vec![evidence(1)]]);
    let critic = ScriptedCritic::saying(&[Verdict::Irrelevant, Verdict::Sufficient]);
    let run = Run::over(&retrieval).judged_by(&critic);
    let outcome = run.ask(&question(DEPLOY)).await;

    assert_eq!(retrieval.count(), 2);
    assert_eq!(outcome.record.status, RunStatus::Answered);
    assert_ne!(outcome.record.queries[0], outcome.record.queries[1]);
}

#[tokio::test]
async fn widening_never_changes_the_channel_preference() {
    let retrieval = one_each(1..4);
    let critic = ScriptedCritic::saying(&[Verdict::Partial, Verdict::Partial, Verdict::Sufficient]);
    let run = Run::over(&retrieval).judged_by(&critic);
    run.ask(&question(DEPLOY)).await;

    let calls = retrieval.calls.get();
    assert!(calls.iter().all(|(_, query)| query.channels.is_none()));
    let limits: Vec<_> = calls.iter().map(|(_, query)| query.limit).collect();
    assert_eq!(limits, [20, 40, 50]);
}

/// A public reply may only rest on what everyone receiving it can read.
#[tokio::test]
async fn retrieval_is_scoped_to_the_audience_not_the_asker() {
    let retrieval = FakeRetrieval::serving([vec![evidence_in(1, 100), evidence_in(2, 300)]]);
    let asked = question_seen_by(DEPLOY, &[100, 300], &[100]);
    let outcome = Run::over(&retrieval).ask(&asked).await;

    assert_eq!(retrieval.viewers()[0].visible_channels, channels(&[100]));
    assert_eq!(outcome.answer.source_channels(), channels(&[100]));
}

/// The other half of the intersection: an audience that reads more lends the asker nothing.
#[tokio::test]
async fn an_audience_that_reads_more_does_not_widen_the_asker() {
    let retrieval = FakeRetrieval::serving([vec![evidence_in(1, 100), evidence_in(2, 300)]]);
    let asked = question_seen_by(DEPLOY, &[100], &[100, 300]);
    let outcome = Run::over(&retrieval).ask(&asked).await;

    assert_eq!(retrieval.viewers()[0].visible_channels, channels(&[100]));
    assert_eq!(outcome.answer.source_channels(), channels(&[100]));
}

#[tokio::test]
async fn the_same_viewer_is_used_at_every_step() {
    let retrieval = FakeRetrieval::serving([vec![], vec![], vec![evidence(1)]]);
    let critic = ScriptedCritic::saying(&[
        Verdict::Irrelevant,
        Verdict::Irrelevant,
        Verdict::Sufficient,
    ]);
    let run = Run::over(&retrieval).judged_by(&critic);
    run.ask(&question_seen_by(DEPLOY, &[100, 200], &[100, 200]))
        .await;

    let viewers = retrieval.viewers();
    assert!(!viewers.is_empty());
    for viewer in viewers {
        assert_eq!(viewer.visible_channels, channels(&[100, 200]));
    }
}

/// The critic never concedes and the policy always asks for another go. The driver is what stops.
#[tokio::test]
async fn a_policy_that_would_loop_forever_still_terminates() {
    let retrieval = one_each(1..20);
    let critic = ScriptedCritic::suggesting(Verdict::Irrelevant);
    let run = Run::over(&retrieval).judged_by(&critic).attempts(3);
    let outcome = run.ask(&question(DEPLOY)).await;

    assert_eq!(retrieval.count(), 3);
    assert_eq!(outcome.record.spend.attempts, 3);
    assert_eq!(outcome.record.cause, TerminalCause::BudgetExhausted);
    assert!(outcome.answer.partial);
}

/// Not silently capped by anything underneath.
#[tokio::test]
async fn raising_max_attempts_actually_yields_more_attempts() {
    for attempts in [2, 5, 9] {
        let retrieval = one_each(1..30);
        let critic = ScriptedCritic::suggesting(Verdict::Irrelevant);
        // The other bounds raised out of the way: the default model-call budget would otherwise
        // stop the longest run first.
        let budget = Budget {
            max_model_calls: 100,
            max_tool_calls: 100,
            ..Budget::with_attempts(attempts).unwrap()
        };
        let run = Run {
            budget,
            ..Run::over(&retrieval).judged_by(&critic)
        };
        run.ask(&question(DEPLOY)).await;
        assert_eq!(retrieval.count(), attempts as usize);
    }
}

/// Re-retrieving what the run already holds is not progress.
#[tokio::test]
async fn a_round_adding_no_new_evidence_ends_the_run() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let critic = ScriptedCritic::suggesting(Verdict::Irrelevant);
    let run = Run::over(&retrieval).judged_by(&critic).attempts(6);
    let outcome = run.ask(&question(DEPLOY)).await;

    assert_eq!(retrieval.count(), 2);
    assert_eq!(outcome.record.cause, TerminalCause::NoProgress);
    assert!(outcome.record.spend.attempts < 6);
}

/// A repeat costs an attempt only if it is allowed to happen.
#[tokio::test]
async fn an_equivalent_query_is_not_issued_again() {
    let retrieval = FakeRetrieval::serving([vec![]]);
    let critic = ScriptedCritic::saying(&[Verdict::Empty]);
    let run = Run::over(&retrieval).judged_by(&critic).attempts(8);
    let outcome = run.ask(&question("deploy")).await;

    assert!(retrieval.count() < 8);
    assert!(outcome.record.spend.attempts < 8);
    let mut decisions = outcome.record.decisions.iter();
    assert!(decisions.any(|d| d.outcome() == "equivalent_query"));
    assert_eq!(outcome.record.cause, TerminalCause::CorpusEmpty);
}

#[tokio::test]
async fn an_empty_corpus_abstains_and_that_is_a_success() {
    let retrieval = FakeRetrieval::serving([vec![]]);
    let outcome = Run::over(&retrieval).ask(&question(DEPLOY)).await;

    assert!(outcome.answer.abstained);
    assert_eq!(outcome.answer.text, NOTHING_FOUND);
    assert_eq!(outcome.record.status, RunStatus::Abstained);
    assert!(outcome.record.status.successful());
}

#[tokio::test]
async fn a_dependency_failure_is_a_failure_not_an_absence() {
    let outcome = Run::over(&FakeRetrieval::failing())
        .ask(&question(DEPLOY))
        .await;

    assert_eq!(outcome.record.status, RunStatus::Failed);
    assert!(!outcome.record.status.successful());
    assert_eq!(outcome.record.cause, TerminalCause::DependencyFailed);
    assert_eq!(outcome.answer.text, DEPENDENCY_FAILED_TEXT);
    assert_ne!(outcome.answer.text, NOTHING_FOUND);
}

/// Identical replies, and the same observable behaviour producing them: same attempts, same
/// retrievals, same decisions, same model calls. Only the operator record differs.
#[tokio::test]
async fn access_blocked_and_corpus_empty_are_indistinguishable_to_the_asker() {
    let run = async |access_blocked, visible: &[i64]| {
        let retrieval = Arc::new(FakeRetrieval {
            access_blocked,
            ..FakeRetrieval::default()
        });
        let critic = ScriptedCritic::saying(&[Verdict::Empty]);
        let asked = question_seen_by("deploy", visible, visible);
        let outcome = Run::over(&retrieval).judged_by(&critic).ask(&asked).await;
        (outcome, retrieval.count())
    };
    let (empty, empty_calls) = run(false, &[100]).await;
    let (blocked, blocked_calls) = run(true, &[]).await;

    assert_eq!(empty.answer, blocked.answer);
    assert_eq!(empty_calls, blocked_calls);
    let spent = |record: &RunRecord| (record.spend.attempts, record.spend.model_calls);
    assert_eq!(spent(&empty.record), spent(&blocked.record));
    let shape = |record: &RunRecord| -> Vec<_> {
        let decisions = record.decisions.iter();
        let shown = decisions.map(|d| (d.name().to_owned(), d.outcome().to_owned(), d.made_by()));
        shown.collect()
    };
    assert_eq!(shape(&empty.record), shape(&blocked.record));
    assert_eq!(empty.record.cause, TerminalCause::CorpusEmpty);
    assert_eq!(blocked.record.cause, TerminalCause::AccessBlocked);
}

/// No early exit on an empty visible set: it would make that run observably faster than a genuine
/// search, which is the disclosure the shared wording exists to close.
#[tokio::test]
async fn a_viewer_who_can_read_nothing_still_searches() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let asked = question_seen_by(DEPLOY, &[], &[]);
    let outcome = Run::over(&retrieval).ask(&asked).await;

    assert_eq!(retrieval.viewers()[0].visible_channels, channels(&[]));
    assert!(outcome.answer.abstained);
}

#[tokio::test]
async fn citations_the_run_never_retrieved_are_dropped() {
    let run = Run {
        synthesizer: CitingSynthesizer {
            cite: Some(vec![1, 999]),
            ..CitingSynthesizer::default()
        },
        ..Run::over(&FakeRetrieval::serving([vec![evidence(1)]]))
    };
    assert_eq!(cited(&run.ask(&question(DEPLOY)).await), [10]);
}

#[tokio::test]
async fn an_answer_resting_on_nothing_is_not_delivered_as_an_answer() {
    let run = Run {
        synthesizer: CitingSynthesizer {
            cite: Some(vec![]),
            text: "everyone agreed to ship on Friday".into(),
            ..CitingSynthesizer::default()
        },
        ..Run::over(&FakeRetrieval::serving([vec![evidence(1)]]))
    };
    let outcome = run.ask(&question(DEPLOY)).await;

    assert!(outcome.answer.abstained);
    assert_eq!(outcome.answer.text, NOTHING_FOUND);
    assert!(!outcome.record.decisions_named("grounding").is_empty());
}

#[tokio::test]
async fn an_empty_result_is_judged_without_a_model() {
    let critic = ScriptedCritic::saying(&[Verdict::Sufficient]);
    let run = Run::over(&FakeRetrieval::serving([vec![]])).judged_by(&critic);
    let outcome = run.ask(&question(DEPLOY)).await;

    let sufficiency = outcome.record.decisions_named(SUFFICIENCY)[0];
    assert_eq!(sufficiency.made_by(), DecisionMaker::EmptyResult);
    assert_eq!(sufficiency.model_calls(), 0);
    assert_eq!(critic.calls.get(), 0);
}

/// The provenance record must show the cheap signal, not a model.
#[tokio::test]
async fn the_relevance_gate_decides_with_zero_model_calls() {
    let critic = ScriptedCritic::saying(&[Verdict::Sufficient]);
    let run = Run {
        gate: calibrated_gate(),
        ..Run::over(&FakeRetrieval::serving([far_below()]))
    };
    let run = run.judged_by(&critic).attempts(1);
    let outcome = run.ask(&question(DEPLOY)).await;

    let sufficiency = outcome.record.decisions_named(SUFFICIENCY)[0];
    assert_eq!(sufficiency.made_by(), DecisionMaker::RelevanceGate);
    assert_eq!(sufficiency.model_calls(), 0);
    assert_eq!(sufficiency.detail(), "all_below_low_band: best score 0.01");
    assert_eq!(critic.calls.get(), 0);
}

#[tokio::test]
async fn a_model_judged_run_attributes_the_decision_to_the_model() {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let outcome = Run::over(&retrieval).ask(&question(DEPLOY)).await;

    let sufficiency = outcome.record.decisions_named(SUFFICIENCY)[0];
    assert_eq!(sufficiency.made_by(), DecisionMaker::Model);
    assert_eq!(sufficiency.model_calls(), 1);
    assert!(outcome.record.spend.model_calls >= 1);
}

/// The same unanswerable question with the gate on and off. What the gate saves is a model call and
/// its prompt tokens; what must not change is the outcome.
#[tokio::test]
async fn the_gate_reaches_the_same_outcome_more_cheaply() {
    let run = async |gate| {
        let critic = ScriptedCritic::saying(&[Verdict::Irrelevant]);
        let run = Run {
            gate,
            ..Run::over(&FakeRetrieval::serving([far_below()]))
        };
        let run = run.judged_by(&critic).attempts(1);
        run.ask(&question(DEPLOY)).await
    };
    let gated = run(calibrated_gate()).await;
    let plain = run(RelevanceGate::default()).await;

    assert_eq!(gated.answer.abstained, plain.answer.abstained);
    assert_eq!(gated.answer.partial, plain.answer.partial);
    let (gated, plain) = (gated.record.spend, plain.record.spend);
    assert!(gated.model_calls < plain.model_calls);
    assert!(gated.prompt_tokens < plain.prompt_tokens);
}
