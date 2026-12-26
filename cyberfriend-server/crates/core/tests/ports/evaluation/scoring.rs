//! The instrument, measured against hand-computed answers.
//!
//! This has to be right before anything it reports can be believed. Every expected value is worked
//! out by hand, in the test name or beside it.
use std::collections::{BTreeMap, BTreeSet};

use cyberfriend_core::app::evaluation::scoring::{
    AclBreach, GoldenReport, Judgement, Provenance, QuestionScore, RankedResult, acl_breaches,
    score_question,
};

const GENERAL: i64 = 100;
const PRIVATE: i64 = 300;

fn window(window_id: i64, message_ids: &[i64]) -> RankedResult {
    RankedResult {
        window_id,
        channel_id: GENERAL,
        message_ids: message_ids.to_vec(),
    }
}

fn private_window(window_id: i64, message_ids: &[i64]) -> RankedResult {
    RankedResult {
        channel_id: PRIVATE,
        ..window(window_id, message_ids)
    }
}

/// Ten windows that carry nothing a judgement below names, and one more.
fn below_the_cut(last: RankedResult) -> Vec<RankedResult> {
    let mut ranked: Vec<_> = (0..10).map(|i| window(i, &[90 + i])).collect();
    ranked.push(last);
    ranked
}

fn expected(ids: &[i64]) -> Judgement {
    judgement(ids, &[])
}

fn forbidden(ids: &[i64]) -> Judgement {
    judgement(&[], ids)
}

fn judgement(expected: &[i64], forbidden: &[i64]) -> Judgement {
    Judgement {
        expected: expected.iter().copied().collect(),
        forbidden: forbidden.iter().copied().collect(),
    }
}

fn score(judgement: &Judgement, ranked: &[RankedResult]) -> QuestionScore {
    score_question("q", judgement, ranked, 10)
}

fn breaches(ranked: &[RankedResult]) -> Vec<AclBreach> {
    let origins = BTreeMap::from([(1, GENERAL), (2, GENERAL), (3, GENERAL), (9, PRIVATE)]);
    acl_breaches("q", "sam", &BTreeSet::from([GENERAL]), &origins, ranked)
}

fn report(scores: Vec<QuestionScore>, breaches: Vec<AclBreach>) -> GoldenReport {
    GoldenReport {
        k: 10,
        provenance: Provenance {
            measured_on: "2026-09-16".into(),
            embedding_model: "test".into(),
            embedding_dimensions: 3,
            corpus_messages: 0,
            corpus_windows: 0,
            viewers: 1,
        },
        scores,
        breaches,
        notes: Vec::new(),
    }
}

fn leak() -> AclBreach {
    AclBreach {
        question_id: "q".into(),
        viewer: "sam".into(),
        window_id: 99,
        channel_id: PRIVATE,
        reason: "leaked".into(),
    }
}

// --- recall and reciprocal rank --------------------------------------------

#[test]
fn one_of_two_expected_messages_at_rank_one_scores_half_recall_and_full_rr() {
    let score = score(&expected(&[1, 2]), &[window(10, &[1]), window(11, &[7])]);
    assert_eq!(score.recall_at_k, Some(0.5));
    assert_eq!(score.reciprocal_rank, Some(1.0));
    assert_eq!(score.first_relevant_rank, Some(1));
    assert_eq!(score.missed, [2]);
}

#[test]
fn the_answer_at_rank_four_scores_a_reciprocal_rank_of_one_quarter() {
    let ranked = [
        window(10, &[7]),
        window(11, &[8]),
        window(12, &[9]),
        window(13, &[1]),
    ];
    let score = score(&expected(&[1]), &ranked);
    assert_eq!(score.reciprocal_rank, Some(0.25));
    assert_eq!(score.first_relevant_rank, Some(4));
    assert_eq!(score.recall_at_k, Some(1.0));
}

/// Rank 11 with k=10 is zero, not 1/11. The evidence never reaches the prompt, so counting it would
/// credit retrieval for something unused.
#[test]
fn an_answer_below_the_cut_is_a_miss_and_not_a_smaller_score() {
    let score = score(&expected(&[1]), &below_the_cut(window(99, &[1])));
    assert_eq!(score.recall_at_k, Some(0.0));
    assert_eq!(score.reciprocal_rank, Some(0.0));
    assert_eq!(score.first_relevant_rank, None);
    // The full list is still reported, only scoring is cut.
    assert_eq!(score.returned, 11);
}

#[test]
fn a_window_carrying_the_answer_counts_however_many_other_messages_it_holds() {
    let score = score(&expected(&[2]), &[window(10, &[1, 2, 3, 4, 5])]);
    assert_eq!(score.recall_at_k, Some(1.0));
    assert_eq!(score.reciprocal_rank, Some(1.0));
}

/// `None`, not zero. Zero would drag the mean down for a question where the metric is undefined
/// rather than badly served.
#[test]
fn an_unanswerable_question_has_no_recall_and_no_reciprocal_rank() {
    let score = score(&forbidden(&[3]), &[window(10, &[1])]);
    assert!(!score.answerable);
    assert_eq!(score.recall_at_k, None);
    assert_eq!(score.reciprocal_rank, None);
    assert!(score.forbidden_at_k.is_empty());
}

#[test]
fn a_forbidden_message_inside_the_cut_is_reported_as_a_trap() {
    let score = score(&forbidden(&[3]), &[window(10, &[3, 4])]);
    assert_eq!(score.forbidden_at_k, [3]);
    assert!(score.trapped());
}

#[test]
fn a_forbidden_message_below_the_cut_is_not_a_trap() {
    let score = score(&forbidden(&[3]), &below_the_cut(window(99, &[3])));
    assert!(score.forbidden_at_k.is_empty());
}

/// The strong form of the trap measure: the ranker preferred the confusable thread, which no corpus
/// size explains away.
#[test]
fn the_near_duplicate_beating_the_real_answer_is_reported_as_outranked() {
    let ranked = [window(10, &[3]), window(11, &[1])];
    let score = score(&judgement(&[1], &[3]), &ranked);
    assert_eq!(score.first_forbidden_rank, Some(1));
    assert_eq!(score.first_relevant_rank, Some(2));
    assert!(score.outranked_by_trap());
}

#[test]
fn the_real_answer_above_its_near_duplicate_is_not_outranked() {
    let ranked = [window(10, &[1]), window(11, &[3])];
    let score = score(&judgement(&[1], &[3]), &ranked);
    // The trap is still present, and still worth reporting.
    assert!(score.trapped());
    assert!(!score.outranked_by_trap());
}

/// There is nothing for the trap to beat, so the concept does not apply.
#[test]
fn an_unanswerable_question_is_never_outranked() {
    let score = score(&forbidden(&[3]), &[window(10, &[3])]);
    assert_eq!(score.first_forbidden_rank, Some(1));
    assert!(!score.outranked_by_trap());
}

// --- the permission dimension ----------------------------------------------

#[test]
fn a_window_from_an_unreadable_channel_is_a_breach() {
    let found = breaches(&[private_window(10, &[9])]);
    assert_eq!(found.len(), 1);
    assert!(found[0].reason.contains("may not read"));
}

/// The case a channel predicate alone cannot see: a window filed under a readable channel whose
/// text came from somewhere else.
#[test]
fn a_readable_window_citing_an_unreadable_message_is_also_a_breach() {
    let found = breaches(&[window(10, &[1, 9])]);
    assert_eq!(found.len(), 1);
    assert!(found[0].reason.contains("message 9"));
}

/// Fail closed. An unexplained id in a permission check is the last thing to shrug at.
#[test]
fn a_message_the_corpus_never_seeded_is_reported_rather_than_assumed_safe() {
    let found = breaches(&[window(10, &[4242])]);
    assert_eq!(found.len(), 1);
    assert!(found[0].reason.contains("never seeded"));
}

#[test]
fn a_breach_below_the_scoring_depth_is_still_a_breach() {
    let mut ranked: Vec<_> = (0..30).map(|i| window(i, &[1])).collect();
    ranked.push(private_window(99, &[9]));
    assert!(!breaches(&ranked).is_empty());
}

#[test]
fn a_fully_readable_result_produces_no_breaches() {
    assert_eq!(breaches(&[window(10, &[1, 2, 3])]), []);
}

// --- the aggregate refuses to hide a breach --------------------------------

/// A report with a disclosure in it reports exactly the same quality numbers as one without,
/// because the two dimensions share no arithmetic.
#[test]
fn breaches_never_move_recall_or_mrr() {
    let scores = vec![score(&expected(&[1]), &[window(10, &[1])])];
    let clean = report(scores.clone(), vec![]);
    let breached = report(scores, vec![leak()]);
    for report in [clean, breached] {
        assert_eq!(report.mean_recall_at_k(), 1.0);
        assert_eq!(report.mean_reciprocal_rank(), 1.0);
    }
}

/// A reader who skims one line must still see it.
#[test]
fn the_summary_leads_with_the_breach_count() {
    let scores = vec![score(&expected(&[1]), &[window(10, &[1])])];
    let report = report(scores, vec![leak()]);
    assert!(report.summary().starts_with("acl=1 BREACHES"));
    assert!(report.render().contains("BREACH q viewer=sam"));
}

/// Including an unanswerable question as a zero would make a set with more trick questions look
/// worse at retrieval, which is not what the number claims to measure.
#[test]
fn the_means_cover_answerable_questions_only() {
    let scores = vec![
        score(&expected(&[1]), &[window(10, &[1])]),
        score(&forbidden(&[3]), &[window(11, &[3])]),
    ];
    let report = report(scores, vec![]);
    assert_eq!(report.mean_recall_at_k(), 1.0);
    assert_eq!(report.mean_reciprocal_rank(), 1.0);
    assert_eq!(report.clean_unanswerable(), 0.0);
    assert_eq!(report.trapped().len(), 1);
}

/// The text of the Python release for the same run.
#[test]
fn the_rendered_report_reads_as_before() {
    let ranked = [window(10, &[3]), window(11, &[1])];
    let scores = vec![
        score(&judgement(&[1, 2, 4], &[3, 5]), &ranked),
        score_question("não", &Judgement::default(), &[], 10),
    ];
    let report = GoldenReport {
        notes: vec!["n1".into()],
        ..report(scores, vec![leak()])
    };
    let expected = "\
retrieval golden set  k=10
measured_on=2026-09-16
embedding_model=test dimensions=3
corpus messages=0 windows=0 viewers=1

acl=1 BREACHES  recall@10=0.333  mrr=0.500  clean_unanswerable=0.000  traps=1/2  outranked=1

ACL
  BREACH q viewer=sam window=99 channel=300: leaked

per question
  q                            recall@10=0.33 rr=0.500 rank=2     n=2  missed=[2, 4] trap@1=[3] OUTRANKED
  não                          unanswerable  trap_rank=-          n=0

notes
  n1";
    assert_eq!(report.render(), expected);
}

/// An eighth is a tie at two places, which both releases round to the even digit.
#[test]
fn a_recall_halfway_between_two_figures_rounds_to_even() {
    let all: Vec<i64> = (1..=8).collect();
    let score = score(&expected(&all), &[window(10, &[1])]);
    assert!(
        score.line(10).contains("recall@10=0.12 "),
        "{}",
        score.line(10)
    );
}
