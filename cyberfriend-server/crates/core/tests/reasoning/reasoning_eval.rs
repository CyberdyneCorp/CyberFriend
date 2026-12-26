//! Evaluation metrics, and the two rules that keep them honest.
use cyberfriend_core::app::reasoning::{
    contract::AnswerPath,
    eval::{
        AbstentionOutcome, ExampleDelta, ExampleResult, RunReport, compare, mean_reciprocal_rank,
        ndcg_at_k, precision_at_k, recall_at_k, reciprocal_rank, score_abstention,
    },
};
use indexmap::IndexSet;

fn relevant() -> IndexSet<i64> {
    [10, 20, 30].into()
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-9
}

fn report(results: Vec<ExampleResult>) -> RunReport {
    RunReport {
        dataset_version: "golden-v1".into(),
        results,
    }
}

fn result<const N: usize>(id: &str, metrics: [(&str, f64); N]) -> ExampleResult {
    ExampleResult {
        metrics: metrics.map(|(name, value)| (name.into(), value)).into(),
        ..ExampleResult::new(id)
    }
}

#[test]
fn recall_and_precision_at_k() {
    let (retrieved, relevant) = ([10, 99, 20, 98, 97], relevant());
    assert!(close(recall_at_k(&retrieved, &relevant, 5), 2.0 / 3.0));
    assert!(close(precision_at_k(&retrieved, &relevant, 5), 2.0 / 5.0));
    assert_eq!(precision_at_k(&retrieved, &relevant, 1), 1.0);
    assert_eq!(recall_at_k(&[], &relevant, 5), 0.0);
    assert_eq!(precision_at_k(&[], &relevant, 5), 0.0);
}

#[test]
fn reciprocal_rank_rewards_the_first_hit_only() {
    let relevant = relevant();
    assert_eq!(reciprocal_rank(&[99, 10, 20], &relevant), 0.5);
    assert_eq!(reciprocal_rank(&[98, 99], &relevant), 0.0);
    let results = [(vec![10], relevant.clone()), (vec![99, 10], relevant)];
    assert_eq!(mean_reciprocal_rank(&results), 0.75);
    assert_eq!(mean_reciprocal_rank(&[]), 0.0);
}

#[test]
fn ndcg_rewards_rank_order() {
    let perfect = ndcg_at_k(&[10, 20, 30], &relevant(), 3);
    let worse = ndcg_at_k(&[99, 10, 20], &relevant(), 3);
    assert_eq!(perfect, 1.0);
    assert!(0.0 < worse && worse < perfect);
    assert_eq!(ndcg_at_k(&[10], &IndexSet::new(), 3), 0.0);
}

#[test]
fn abstaining_on_an_unanswerable_question_is_a_success() {
    let outcome = score_abstention(false, true);
    assert_eq!(outcome, AbstentionOutcome::CorrectAbstention);
    assert!(outcome.correct());
}

/// Score abstention as failure and the cheapest way to stop failing is to invent.
#[test]
fn answering_an_unanswerable_question_is_confabulation() {
    let outcome = score_abstention(false, false);
    assert_eq!(outcome, AbstentionOutcome::Confabulation);
    assert!(!outcome.correct());
}

#[test]
fn the_two_answerable_cases_are_separated_too() {
    assert_eq!(
        score_abstention(true, false),
        AbstentionOutcome::CorrectAnswer
    );
    assert_eq!(
        score_abstention(true, true),
        AbstentionOutcome::MissedAnswer
    );
}

#[test]
fn abstention_accuracy_counts_correct_abstentions_as_correct() {
    let outcomes = [
        AbstentionOutcome::CorrectAbstention,
        AbstentionOutcome::CorrectAnswer,
        AbstentionOutcome::Confabulation,
        AbstentionOutcome::MissedAnswer,
    ];
    let results = outcomes.map(|abstention| ExampleResult {
        abstention,
        ..ExampleResult::new(abstention.as_str())
    });
    assert_eq!(report(results.into()).abstention_accuracy(), 0.5);
}

#[test]
fn comparing_across_dataset_versions_is_a_hard_error() {
    let after = RunReport {
        dataset_version: "golden-v2".into(),
        results: vec![],
    };
    let refused = compare(&report(vec![]), &after).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "cannot compare runs over different datasets: 'golden-v1' and 'golden-v2'"
    );
}

/// Helped on one, hurt on two: an aggregate here reads as flat.
#[test]
fn per_example_deltas_show_what_a_mean_would_hide() {
    let run = |scores: [f64; 3]| {
        let ids = ["a", "b", "c"].into_iter().zip(scores);
        report(
            ids.map(|(id, score)| result(id, [("recall@5", score)]))
                .collect(),
        )
    };
    let comparison = compare(&run([0.5, 1.0, 1.0]), &run([1.0, 0.75, 0.75])).unwrap();
    let ids = |deltas: Vec<&ExampleDelta>| -> Vec<String> {
        deltas.iter().map(|d| d.example_id.clone()).collect()
    };
    assert_eq!(ids(comparison.helped("recall@5")), ["a"]);
    assert_eq!(ids(comparison.hurt("recall@5")), ["b", "c"]);
    let changes = comparison.deltas.iter().map(ExampleDelta::change);
    assert_eq!(changes.sum::<f64>(), 0.0);
}

#[test]
fn metrics_and_examples_present_on_one_side_only_are_reported() {
    let before = report(vec![
        result("a", [("recall@5", 1.0), ("mrr", 1.0)]),
        result("gone", [("recall@5", 1.0)]),
    ]);
    let after = report(vec![
        result("a", [("recall@5", 0.5), ("ndcg@5", 0.9)]),
        result("new", [("recall@5", 1.0)]),
    ]);
    let comparison = compare(&before, &after).unwrap();
    assert_eq!(comparison.shared_metrics, ["recall@5"]);
    assert_eq!(comparison.only_in_before, ["mrr"]);
    assert_eq!(comparison.only_in_after, ["ndcg@5"]);
    assert_eq!(comparison.only_in_before_examples, ["gone"]);
    assert_eq!(comparison.only_in_after_examples, ["new"]);
}

#[test]
fn cost_is_reported_per_path_so_the_loops_price_is_visible() {
    let example = |id, path, seconds, model_calls, prompt_tokens| ExampleResult {
        path,
        seconds,
        model_calls,
        prompt_tokens,
        ..ExampleResult::new(id)
    };
    let report = report(vec![
        example("a", AnswerPath::Fixed, 1.0, 2, 900),
        example("b", AnswerPath::Loop, 5.0, 6, 4000),
        example("c", AnswerPath::Loop, 7.0, 8, 6000),
    ]);
    let (fixed, loop_) = (
        report.cost(AnswerPath::Fixed),
        report.cost(AnswerPath::Loop),
    );
    assert_eq!(fixed.questions, 1.0);
    assert_eq!(loop_.seconds, 6.0);
    assert_eq!(loop_.model_calls, 7.0);
    assert!(loop_.prompt_tokens > fixed.prompt_tokens);
}
